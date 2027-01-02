// AI-hint: Lays the MiOS profiles, colour scheme and edges over a Windows Terminal settings.json, renders the WSL terminal profile template, and projects the scheme and edges for the Xbox image.
// AI-related: usr/libexec/mios/win/wt_profile_inject.py, usr/share/mios/mios.toml, usr/share/mios/wsl/terminal-profile.json, etc/wsl-distribution.conf, automation/65-bake-hyprland.sh, automation/98-drift-checks.sh
use super::{
    base::{layer_paths, load_merged, tree},
    value::{repr, Dict, Value},
};
use crate::dict;
use mios_resolver::{layers::fragments, palette::palette_defaults};
use mios_runtime::support::{quiet_pipe, Json, Outcome};
use regex::Regex;
use std::{
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub const TOOLS: &[mios_runtime::Tool] = &[("wt_profile_inject.py", main)];

/// WSL's [windowsterminal].profileTemplate; WSL adds the profile's name and command line.
const GOLDEN: &str = "usr/share/mios/wsl/terminal-profile.json";
const TAG: &str = "[wt_profile_inject]";
const WSL_GUID: &str = "{a4b89f81-9b1c-4e8a-b86a-6b45a98d0001}";
const SSH_GUID: &str = "{a4b89f81-9b1c-4e8a-b86a-6b45a98d0002}";
const SERIAL_GUID: &str = "{a4b89f81-9b1c-4e8a-b86a-6b45a98d0003}";
const SERIAL_COMMAND: &str = "powershell.exe -NoExit -Command \"Write-Host 'Connecting to MiOS Serial Console...'; plink.exe -serial COM1 -sercfg 115200,8,n,1,N\"";
const USAGE: &str = "usage: wt_profile_inject.py [-h] [--settings-json PATH] [--ssh-port PORT] [--ssh-user USER] [--toml-config PATH]
                            [--set-default] [--dry-run] [--mock] [--json] [--check-fixture ROOT | --write-fixture ROOT]";
const HELP: &str = "
MiOS Windows Terminal Profile & Color Scheme Injector

  --settings-json PATH  Windows Terminal settings.json (default: found below %LOCALAPPDATA%)
  --ssh-port PORT       host SSH port of the loopback profile (default: 2222)
  --ssh-user USER       host SSH user (default: mios)
  --toml-config PATH    mios.toml layered above the user tier
  --set-default         make MiOS WSL the default profile
  --dry-run             merge without writing
  --mock                merge into empty settings without reading or writing a file
  --json                print the result as JSON
  --check-fixture ROOT  compare ROOT's WSL terminal profile template with the vendor-tier render
  --write-fixture ROOT  regenerate that template";

/// Windows Terminal's colour scheme, projected from the layered palette.
pub fn color_scheme(data: &Value) -> Outcome<Value> {
    let palette = palette_defaults();
    let mut scheme = Dict::new();
    scheme.insert("name", required(data, "theme.terminal.scheme_name")?);
    let mut add = |field: &str, key: &str| -> Outcome<()> {
        let color = match data.at("colors").and_then(|colors| colors.get(key)) {
            Some(color) => color.to_string(),
            None => (*palette.get(key).unwrap_or(&"")).to_owned(),
        };
        let digits = color.strip_prefix('#').unwrap_or_default();
        if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("SSOT Windows Terminal color {field} is invalid").into());
        }
        scheme.insert(field, color);
        Ok(())
    };
    add("background", "bg")?;
    add("foreground", "fg")?;
    add("cursorColor", "cursor")?;
    add("selectionBackground", "muted")?;
    let ansi = [
        ("black", "Black", "black"),
        ("red", "Red", "red"),
        ("green", "Green", "green"),
        ("yellow", "Yellow", "yellow"),
        ("blue", "Blue", "blue"),
        ("purple", "Purple", "magenta"),
        ("cyan", "Cyan", "cyan"),
        ("white", "White", "white"),
    ];
    for (index, (field, title, color)) in ansi.into_iter().enumerate() {
        add(field, &format!("ansi_{index}_{color}"))?;
        let bright = format!("ansi_{}_bright_{color}", index + 8);
        add(&format!("bright{title}"), &bright)?;
    }
    Ok(scheme.into())
}

/// [theme].padding and [theme].scrollbar_state as a Windows Terminal profile writes them. Padding is one number,
/// "left-right, top-bottom" or "left, top, right, bottom".
pub fn wt_edge(data: &Value) -> Outcome<(String, String)> {
    let raw = match &data["theme"]["padding"] {
        Value::Null => String::new(),
        raw => raw.to_string(),
    };
    let side = |text: &str| -> Option<u32> {
        let text = text.trim_matches(' ');
        let digits = text.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| text.parse().ok())?
    };
    let sides: Option<Vec<_>> = raw.split(',').map(side).collect();
    let [l, t, r, b] = match sides.as_deref() {
        _ if raw.trim_matches(' ') != raw => None,
        Some(&[all]) => Some([all; 4]),
        Some(&[x, y]) => Some([x, y, x, y]),
        Some(&[l, t, r, b]) => Some([l, t, r, b]),
        _ => None,
    }
    .ok_or_else(|| format!("[theme].padding: '{raw}' is not a non-negative integer WT padding"))?;
    let padding = if l == t && t == r && r == b {
        l.to_string()
    } else if l == r && t == b {
        format!("{l}, {t}")
    } else {
        format!("{l}, {t}, {r}, {b}")
    };
    let state = &data["theme"]["scrollbar_state"];
    if !["visible", "hidden", "always"].contains(&state.text()) {
        return Err(format!(
            "[theme].scrollbar_state: '{state}' is not one of visible, hidden, always"
        )
        .into());
    }
    Ok((padding, state.to_string()))
}

fn required(data: &Value, path: &str) -> Outcome<Value> {
    let value = data.at(path).cloned();
    value.ok_or_else(|| format!("mios.toml: {path} is missing").into())
}

/// What every MiOS profile looks like, from [theme] and [theme.font].
fn look(data: &Value, scheme: &Value) -> Outcome<Value> {
    let (padding, scrollbar) = wt_edge(data)?;
    let or = |path: &str, default: Value| data.at(path).cloned().unwrap_or(default);
    let int = |path: &str, default: i64| match or(path, default.into()) {
        Value::Int(value) => Ok(value),
        Value::Float(value) => Ok(value as i64),
        other => other
            .text()
            .trim()
            .parse()
            .map_err(|_| format!("mios.toml: {path} must be an integer")),
    };
    let opacity = int("theme.opacity", 50)?;
    let unfocused = required(data, "theme.unfocused_opacity")?;
    for value in [Some(opacity), unfocused.as_int()] {
        if !value.is_some_and(|value| (0..=100).contains(&value)) {
            return Err("[theme] opacity must be an integer from 0 to 100".into());
        }
    }
    Ok(dict! {
        "colorScheme" => &scheme["name"],
        "font" => dict! {
            "face" => or("theme.font.family", "GeistMono Nerd Font Mono".into()).to_string(),
            "size" => int("theme.font.size", 12)?,
            "weight" => or("theme.font.weight", "normal".into()).to_string(),
        },
        "padding" => padding,
        "scrollbarState" => scrollbar,
        "useAcrylic" => or("theme.acrylic", true.into()).truthy(),
        "opacity" => opacity,
        "unfocusedAppearance" => dict! {
            "opacity" => unfocused,
            "useAcrylic" => required(data, "theme.unfocused_acrylic")?,
        },
        "systemBackdrop" => or("theme.system_backdrop", "acrylic".into()).to_string(),
    })
}

fn mios_profiles(look: &Value, ssh_port: i64, ssh_user: &str) -> Vec<Value> {
    let ssh = format!("ssh -p {ssh_port} {ssh_user}@127.0.0.1");
    [
        (WSL_GUID, "MiOS WSL (Development)", "mios.cmd terminal"),
        (SSH_GUID, "MiOS Host SSH", &ssh),
        (SERIAL_GUID, "MiOS Serial Console", SERIAL_COMMAND),
    ]
    .into_iter()
    .map(|(guid, name, command)| {
        let mut profile = Dict::new();
        profile.insert("guid", guid);
        profile.insert("name", name);
        profile.insert("commandline", command);
        profile.insert("colorScheme", &look["colorScheme"]);
        profile.insert("hidden", false);
        update(&mut profile, look);
        profile.into()
    })
    .collect()
}

fn update(into: &mut Dict, from: &Value) {
    for (key, value) in from.as_dict().into_iter().flat_map(Dict::items) {
        into.insert(key, value);
    }
}

fn table<'a>(value: Option<&'a mut Value>, what: &str) -> Outcome<&'a mut Dict> {
    let table = value.and_then(Value::as_dict_mut);
    table.ok_or_else(|| format!("settings.json: {what} is not an object").into())
}

/// The value at `key`, replaced by `empty` when it is absent or of another type.
fn entry<'a>(dict: &'a mut Dict, key: &str, empty: Value) -> Option<&'a mut Value> {
    let kind = dict.get(key).map(Value::type_name);
    if kind != Some(empty.type_name()) {
        dict.insert(key, empty);
    }
    dict.get_mut(key)
}

fn list<'a>(dict: &'a mut Dict, key: &str) -> Outcome<&'a mut Vec<Value>> {
    match entry(dict, key, Value::List(Vec::new())) {
        Some(Value::List(rows)) => Ok(rows),
        _ => Err(format!("settings.json: {key} is not a list").into()),
    }
}

/// Merge the profiles and the scheme into `settings` and give every profile the same look.
/// Returns how many MiOS profiles were added and updated.
fn merge(
    settings: &mut Value,
    profiles: &[Value],
    look: &Value,
    scheme: &Value,
    set_default: bool,
) -> Outcome<(i64, i64)> {
    let settings = table(Some(settings), "the document")?;
    let held = table(
        entry(settings, "profiles", dict! {"defaults" => Value::dict()}),
        "profiles",
    )?;
    let rows = list(held, "list")?;
    let mut updated = 0;
    'profiles: for profile in profiles {
        for row in rows.iter_mut() {
            let row = table(Some(row), "a profile")?;
            let same = |key: &str| row.get(key) == profile.get(key);
            if same("guid") || same("name") {
                update(row, profile);
                updated += 1;
                continue 'profiles;
            }
        }
        rows.push(profile.clone());
    }
    let restyle = |appearance: &mut Dict| -> Outcome<()> {
        for key in [
            "colorScheme",
            "font",
            "padding",
            "scrollbarState",
            "opacity",
            "useAcrylic",
        ] {
            appearance.insert(key, &look[key]);
        }
        let unfocused = entry(appearance, "unfocusedAppearance", Value::dict());
        update(
            table(unfocused, "unfocusedAppearance")?,
            &look["unfocusedAppearance"],
        );
        Ok(())
    };
    for row in rows {
        restyle(table(Some(row), "a profile")?)?;
    }
    if !held.contains("defaults") {
        held.insert("defaults", Value::dict());
    }
    restyle(table(held.get_mut("defaults"), "profiles.defaults")?)?;
    if set_default {
        settings.insert("defaultProfile", WSL_GUID);
    }
    let schemes = list(settings, "schemes")?;
    let mut at = schemes.len();
    for (index, row) in schemes.iter_mut().enumerate() {
        if table(Some(row), "a scheme")?.get("name") == scheme.get("name") {
            at = index;
            break;
        }
    }
    schemes.splice(at..(at + 1).min(schemes.len()), [scheme.clone()]);
    Ok((profiles.len() as i64 - updated, updated))
}

fn locate_settings() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty());
    let known = [
        "Packages/Microsoft.WindowsTerminal_8wekyb3d8bbwe/LocalState/settings.json",
        "Microsoft/Windows Terminal/settings.json",
    ];
    local
        .and_then(|dir| {
            let files = known.iter().map(|below| Path::new(&dir).join(below));
            files.into_iter().find(|path| path.exists())
        })
        .unwrap_or_else(|| "C:\\mios\\scratch\\settings.json".into())
}

/// The settings with their comments dropped; an absent file, or one that then does not parse, counts as empty.
/// Well-formed settings this program cannot hold are an error, so the caller never replaces them.
fn load_settings(path: &Path) -> Outcome<Value> {
    if path.exists() {
        let bytes = fs::read(path)?;
        let text: String = bytes.utf8_chunks().map(|chunk| chunk.valid()).collect();
        let text = text.replace('\r', "\n");
        let text = Regex::new(r"(?s)/\*.*?\*/")?.replace_all(&text, "");
        // `://` is a URL inside a string.
        let text = Regex::new(r"(?m)(^|[^:])//.*$")?.replace_all(&text, "$1");
        let why = match Json::parse_exact(&text) {
            Ok(settings) => return Ok(settings.into()),
            Err(e) => e.to_string(),
        };
        let beyond = ["maximum recursion depth", "number out of range"];
        if beyond.iter().any(|limit| why.contains(limit)) {
            return Err(format!("{}: {why}; left unchanged", path.display()).into());
        }
    }
    Ok(dict! {
        "$schema" => "https://aka.ms/terminal-profiles-schema",
        "profiles" => dict! {"defaults" => Value::dict(), "list" => Vec::<Value>::new()},
        "schemes" => Vec::<Value>::new(),
    })
}

/// Replace `path` with `text`, on disk on return. An existing file's mode is kept; a new one is 0644.
pub fn write_public(path: &Path, text: &str) -> io::Result<()> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir)?;
    let mode = fs::metadata(path).map_or(0o644, |old| old.permissions().mode() & 0o7777);
    let mut made = tempfile::Builder::new()
        .prefix(".mios-write.")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    made.write_all(text.as_bytes())?;
    made.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    made.as_file().sync_all()?;
    made.persist(path)?;
    File::open(dir)?.sync_all()
}

/// None when `path` holds exactly `rendered`, else a line naming the file and its first differing line.
pub fn golden_diff(path: &Path, rendered: &str) -> Option<String> {
    let file = path.display();
    let committed = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            return Some(format!(
                "{file}: cannot read the committed golden ({e}); run --write-fixture"
            ))
        }
    };
    if committed == rendered {
        return None;
    }
    let lines = |text: &'_ str| -> Vec<String> {
        let lines = text.lines().chain(["<end of file>"]);
        lines.map(repr).collect()
    };
    let (old, new) = (lines(&committed), lines(rendered));
    let first = old.iter().zip(&new).enumerate();
    Some(match first.into_iter().find(|(_, (old, new))| old != new) {
        Some((at, (old, new))) => format!(
            "{file}:{}: committed {old}, generator renders {new}",
            at + 1
        ),
        None => format!("{file}: differs from the generator only in line endings"),
    })
}

/// The WSL terminal profile template, from the vendor tier alone.
fn fixture() -> Outcome<String> {
    let named = |name: &str, below: &str| {
        let set = std::env::var_os(name).filter(|value| !value.is_empty());
        set.map_or_else(|| tree().join(below), PathBuf::from)
    };
    let mut files = vec![named("MIOS_VENDOR_TOML", "usr/share/mios/mios.toml")];
    files.extend(fragments(&named(
        "MIOS_VENDOR_TOML_D",
        "usr/lib/mios/mios.d",
    )));
    let data = load_merged(Some(&files))?;
    let scheme = color_scheme(&data)?;
    let template = dict! {"profiles" => vec![look(&data, &scheme)?], "schemes" => vec![scheme]};
    Ok(template.json().pretty(4, false, true) + "\n")
}

#[derive(Default)]
struct Args {
    settings: Option<PathBuf>,
    ssh_port: Option<i64>,
    ssh_user: Option<String>,
    toml: Option<PathBuf>,
    set_default: bool,
    dry_run: bool,
    mock: bool,
    json: bool,
    /// The root of the template to handle, and whether to write it.
    fixture: Option<(PathBuf, bool)>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let flag = match name {
            "--set-default" => Some(&mut parsed.set_default),
            "--dry-run" => Some(&mut parsed.dry_run),
            "--mock" => Some(&mut parsed.mock),
            "--json" => Some(&mut parsed.json),
            _ => None,
        };
        if let (Some(flag), None) = (flag, &given) {
            *flag = true;
            continue;
        }
        let mut value = || {
            let next = || {
                args.next()
                    .filter(|value| !value.starts_with("--"))
                    .cloned()
            };
            let value = given.clone().or_else(next);
            value.ok_or_else(|| format!("argument {name}: expected one argument"))
        };
        let path = |text: String| Some(PathBuf::from(text)).filter(|p| !p.as_os_str().is_empty());
        match name {
            "--settings-json" => parsed.settings = path(value()?),
            "--toml-config" => parsed.toml = path(value()?),
            "--ssh-user" => parsed.ssh_user = Some(value()?),
            "--ssh-port" => {
                let text = value()?;
                let port = text.trim().parse();
                let why = |_| format!("argument --ssh-port: invalid int value: {}", repr(&text));
                parsed.ssh_port = Some(port.map_err(why)?);
            }
            "--check-fixture" | "--write-fixture" => {
                let write = name == "--write-fixture";
                if parsed.fixture.as_ref().is_some_and(|had| had.1 != write) {
                    return Err("--check-fixture and --write-fixture exclude each other".into());
                }
                parsed.fixture = Some((value()?.into(), write));
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    Ok(parsed)
}

fn handle_fixture(root: &Path, write: bool) -> Outcome<i32> {
    let (path, text) = (root.join(GOLDEN), fixture()?);
    if write {
        write_public(&path, &text)?;
    } else if let Some(why) = golden_diff(&path, &text) {
        eprintln!("{TAG} DRIFT {why}");
        return Ok(1);
    }
    Ok(0)
}

fn inject(args: &Args, mut layers: Vec<PathBuf>) -> Outcome<Value> {
    layers.extend(args.toml.clone());
    let data = load_merged(Some(&layers))?;
    let scheme = color_scheme(&data)?;
    let look = look(&data, &scheme)?;
    let user = args.ssh_user.as_deref().unwrap_or("mios");
    let mut profiles = mios_profiles(&look, args.ssh_port.unwrap_or(2222), user);
    let path = args.settings.clone().unwrap_or_else(locate_settings);
    let mut settings = if args.mock {
        Value::dict()
    } else {
        load_settings(&path)?
    };
    let (added, updated) = merge(&mut settings, &profiles, &look, &scheme, args.set_default)?;
    if !args.mock && !args.dry_run {
        if path.exists() {
            let mut backup = path.clone().into_os_string();
            backup.push(".bak");
            fs::write(backup, fs::read(&path)?)?;
        }
        write_public(&path, &settings.json().pretty(4, false, true))?;
    }
    for profile in profiles.iter_mut().filter_map(Value::as_dict_mut) {
        profile.insert("startingDirectory", Value::Null);
        profile.insert("icon", Value::Null);
    }
    Ok(dict! {
        "status" => "success",
        "settings_path" => path.display().to_string(),
        "profiles_added" => added,
        "profiles_updated" => updated,
        "injected_profiles" => profiles,
        "scheme_injected" => &scheme["name"],
        "default_profile_set" => args.set_default,
        "dry_run" => args.dry_run,
        "mock" => args.mock,
    })
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n{HELP}");
        return 0;
    }
    let args = match parse(args) {
        Ok(args) => args,
        Err(why) => {
            eprintln!("{USAGE}\nwt_profile_inject.py: error: {why}");
            return 2;
        }
    };
    if let Some((root, write)) = &args.fixture {
        return handle_fixture(root, *write).unwrap_or_else(|e| {
            eprintln!("{TAG} ERROR: {e}");
            1
        });
    }
    let (report, code) = match inject(&args, layer_paths()) {
        Ok(report) => (report, 0),
        Err(e) if args.json => {
            let error = dict! {"status" => "error", "error" => e.to_string()};
            (error, 1)
        }
        Err(e) => {
            eprintln!("{TAG} ERROR: {e}");
            return 1;
        }
    };
    if args.json {
        println!("{}", report.json().pretty(2, false, true));
        return code;
    }
    println!(
        "{TAG} SUCCESS: Injected MiOS profiles into {}",
        report["settings_path"]
    );
    println!(
        "  Added: {}, Updated: {}, Scheme: {}",
        report["profiles_added"], report["profiles_updated"], report["scheme_injected"]
    );
    for p in report["injected_profiles"].rows() {
        println!("  - {} ({}) -> {}", p["name"], p["guid"], p["commandline"]);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::testing::{live, put, repo, set, LAYERS};

    fn data(theme: &str) -> Value {
        let text = format!(
            "[theme]\nunfocused_opacity=37\nunfocused_acrylic=false\nscrollbar_state='hidden'\n{theme}\n[theme.terminal]\nscheme_name='MiOS'"
        );
        text.parse::<toml::Value>().unwrap().into()
    }

    #[test]
    fn padding_is_written_in_its_shortest_form() {
        let edge = |raw: &str| wt_edge(&data(&format!("padding={raw}")));
        for (raw, want) in [
            ("4", "4"),
            ("'007'", "7"),
            ("'4,4'", "4"),
            ("'1, 2, 1, 2'", "1, 2"),
            ("'1 ,2'", "1, 2"),
            ("'1, 2, 3, 4'", "1, 2, 3, 4"),
        ] {
            assert_eq!(edge(raw).unwrap(), (want.into(), "hidden".into()), "{raw}");
        }
        for raw in ["''", "' 1'", "'1,2,3'", "'-1'", "'1,'", "true", "1.5"] {
            let why = edge(raw).unwrap_err().to_string();
            assert!(why.ends_with("is not a non-negative integer WT padding"));
        }
        let mut wrong = data("padding=0");
        table(wrong.as_dict_mut().unwrap().get_mut("theme"), "")
            .unwrap()
            .insert("scrollbar_state", "auto");
        assert_eq!(
            wt_edge(&wrong).unwrap_err().to_string(),
            "[theme].scrollbar_state: 'auto' is not one of visible, hidden, always"
        );
    }

    #[test]
    fn a_scheme_takes_the_palette_and_refuses_a_bad_colour() {
        let mut data = data("padding=0");
        let palette = data.as_dict_mut().unwrap();
        let colors = dict! {"ansi_13_bright_magenta" => "#aBcDeF", "ansi_0_black" => "#123456"};
        palette.insert("colors", colors);
        let scheme = color_scheme(&data).unwrap();
        assert_eq!(scheme["black"].text(), "#123456");
        assert_eq!(scheme["brightPurple"].text(), "#aBcDeF");
        assert_eq!(scheme["cursorColor"].text(), "#F35C15");
        assert_eq!(scheme.as_dict().unwrap().len(), 21);
        let palette = data.as_dict_mut().unwrap();
        palette.insert("colors", dict! {"ansi_0_black" => "#12345"});
        assert_eq!(
            color_scheme(&data).unwrap_err().to_string(),
            "SSOT Windows Terminal color black is invalid"
        );
    }

    #[test]
    fn a_merge_keeps_what_others_set_and_repeats_unchanged() {
        let data = data("padding=0\nopacity=43");
        let scheme = color_scheme(&data).unwrap();
        let look = look(&data, &scheme).unwrap();
        let profiles = mios_profiles(&look, 2222, "mios");
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let text = r##"{ /* mine
            */ "$schema": "https://x/y", // note
            "profiles": {"list": [{"name": "cmd", "opacity": 100, "unfocusedAppearance": {"opacity": 100, "cursorShape": "bar"}},
                                  {"name": "MiOS Host SSH", "icon": "i"}]},
            "schemes": [{"name": "MiOS", "background": "#000000"}, {"name": "Campbell"}]}"##;
        fs::write(&file, text).unwrap();
        let mut settings = load_settings(&file).unwrap();
        let mut run = |default| merge(&mut settings, &profiles, &look, &scheme, default).unwrap();
        assert_eq!((run(false), run(true)), ((2, 1), (0, 3)));
        // Captured from the Python for the same input.
        let rows = settings["profiles"]["list"].rows();
        assert_eq!(
            rows[0].json().dumps(false, true),
            r##"{"name": "cmd", "opacity": 43, "unfocusedAppearance": {"opacity": 37, "cursorShape": "bar", "useAcrylic": false}, "colorScheme": "MiOS", "font": {"face": "GeistMono Nerd Font Mono", "size": 12, "weight": "normal"}, "padding": "0", "scrollbarState": "hidden", "useAcrylic": true}"##
        );
        assert_eq!(rows[1]["icon"].text(), "i");
        assert_eq!(rows[1]["systemBackdrop"].text(), "acrylic");
        assert_eq!(rows[2]["guid"].text(), WSL_GUID);
        assert_eq!(rows[3]["guid"].text(), SERIAL_GUID);
        let defaults = &settings["profiles"]["defaults"];
        assert_eq!(defaults["opacity"], Value::Int(43));
        let unfocused = "{'opacity': 37, 'useAcrylic': False}";
        assert_eq!(defaults["unfocusedAppearance"].repr(), unfocused);
        assert_eq!(settings["$schema"].text(), "https://x/y");
        assert_eq!(settings["defaultProfile"].text(), WSL_GUID);
        let names: Vec<_> = settings["schemes"].rows().iter().collect();
        assert!(names.len() == 2 && *names[0] == scheme);
        fs::write(&file, "{\"a\": 1, // x\r\"b\": 2}").unwrap();
        assert_eq!(load_settings(&file).unwrap()["b"], Value::Int(2));
        let deep = "[".repeat(400) + &"]".repeat(400);
        for text in [
            r#"{"a": "\ud800"}"#,
            r#"{"a": "\udc00"}"#,
            r#"{"a": 1e999}"#,
            &deep,
        ] {
            fs::write(&file, text).unwrap();
            assert!(load_settings(&file).is_err(), "{text}");
        }
        fs::write(&file, "{bad").unwrap();
        assert_eq!(load_settings(&file).unwrap()["schemes"].rows().len(), 0);
        let mut wrong = Value::List(Vec::new());
        assert!(merge(&mut wrong, &profiles, &look, &scheme, false).is_err());
        let mut data = data;
        for key in ["opacity", "unfocused_opacity"] {
            set(&mut data, &format!("theme.{key}"), 101);
            let why = super::look(&data, &scheme).unwrap_err().to_string();
            assert_eq!(why, "[theme] opacity must be an integer from 0 to 100");
            set(&mut data, &format!("theme.{key}"), 43);
        }
    }

    #[test]
    fn the_settings_file_takes_the_layers_and_is_kept_as_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        let before = r#"{"defaultProfile": "{initial-guid}", "schemes": [], "profiles": {"list": [
            {"guid": "{initial-guid}", "name": "PowerShell", "commandline": "powershell.exe"}]}}"#;
        let file = put(dir.path(), "settings.json", before);
        let own = "[theme]\npadding = \"3\"\nscrollbar_state = \"always\"\n[theme.edge]\nwm_gaps_outer_px = 7\n";
        let mut args = Args {
            settings: Some(file.clone()),
            toml: Some(put(dir.path(), "own.toml", own)),
            ..Args::default()
        };
        let layers = vec![repo().join(LAYERS[0])];
        let report = inject(&args, layers.clone()).unwrap();
        assert_eq!(report["status"].text(), "success");
        let counts = [&report["profiles_added"], &report["profiles_updated"]];
        assert_eq!(counts, [&Value::Int(3), &Value::Int(0)]);

        let made = load_settings(&file).unwrap();
        assert_eq!(made["defaultProfile"].text(), "{initial-guid}");
        let scheme = &live().0["theme"]["terminal"]["scheme_name"];
        assert_eq!(made["schemes"].rows()[0]["name"], *scheme);
        let names = [
            "PowerShell",
            "MiOS WSL (Development)",
            "MiOS Host SSH",
            "MiOS Serial Console",
        ];
        let rows = made["profiles"]["list"].rows();
        assert_eq!(
            rows.iter().map(|p| p["name"].text()).collect::<Vec<_>>(),
            names
        );
        assert_eq!(rows[0]["commandline"].text(), "powershell.exe");
        let font = "{'face': 'GeistMono Nerd Font Mono', 'size': 12, 'weight': 'normal'}";
        for row in &rows[1..] {
            let seen = [
                "padding",
                "scrollbarState",
                "useAcrylic",
                "opacity",
                "systemBackdrop",
                "font",
            ]
            .map(|key| row[key].to_string());
            assert_eq!(seen, ["3", "always", "True", "50", "acrylic", font]);
        }
        let backup = dir.path().join("settings.json.bak");
        assert_eq!(fs::read_to_string(backup).unwrap(), before);

        args.settings = Some(dir.path().join("none.json"));
        args.mock = true;
        assert_eq!(
            inject(&args, layers.clone()).unwrap()["mock"],
            Value::Bool(true)
        );
        assert!(!dir.path().join("none.json").exists());
        let vendor = layers[0].display().to_string();
        let none = dir.path().join("none.json").display().to_string();
        let line = [
            "--settings-json",
            &none,
            "--ssh-port",
            "2222",
            "--ssh-user",
            "mios",
        ];
        let line = [&line[..], &["--mock", "--json", "--toml-config", &vendor]].concat();
        assert_eq!(
            main(&line.into_iter().map(String::from).collect::<Vec<_>>()),
            0
        );
        assert!(!dir.path().join("none.json").exists());
    }

    #[test]
    fn the_wsl_template_follows_the_vendor_tier_and_a_changed_one_is_drift() {
        let conf = fs::read_to_string(repo().join("etc/wsl-distribution.conf")).unwrap();
        assert!(conf.contains(&format!("profileTemplate = /{GOLDEN}\n")));
        let dir = tempfile::tempdir().unwrap();
        let run = |option: &str| main(&[option.into(), dir.path().display().to_string()]);
        assert_eq!((run("--write-fixture"), run("--check-fixture")), (0, 0));
        let path = dir.path().join(GOLDEN);
        let text = fs::read_to_string(&path).unwrap();
        let vendor = load_merged(Some(&[repo().join(LAYERS[0])])).unwrap();
        let (padding, scrollbar) = wt_edge(&vendor).unwrap();
        let want = dict! {
            "colorScheme" => &vendor["theme"]["terminal"]["scheme_name"],
            "font" => dict! {"face" => "GeistMono Nerd Font Mono", "size" => 12, "weight" => "normal"},
            "padding" => padding.clone(), "scrollbarState" => scrollbar,
            "useAcrylic" => true, "opacity" => 50,
            "unfocusedAppearance" => dict! {"opacity" => 50, "useAcrylic" => true},
            "systemBackdrop" => "acrylic",
        };
        assert_eq!(
            Value::parse_json(&text).unwrap()["profiles"],
            vec![want].into()
        );
        let padding = format!("\"padding\": \"{padding}\"");
        fs::write(&path, text.replacen(&padding, "\"padding\": \"8\"", 1)).unwrap();
        assert_eq!(run("--check-fixture"), 1);
        let why = golden_diff(&path, &text).unwrap();
        let at = Regex::new(r#"terminal-profile\.json:\d+: committed '\s*"padding": "8",'"#);
        assert!(at.unwrap().is_match(&why), "{why}");
    }

    #[test]
    fn a_golden_names_its_first_drift_and_a_write_keeps_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/golden");
        assert!(golden_diff(&path, "x\n").unwrap().contains("cannot read"));
        write_public(&path, "x\ny\n").unwrap();
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(), 0o644);
        assert_eq!(golden_diff(&path, "x\ny\n"), None);
        let why = golden_diff(&path, "x\n").unwrap();
        assert!(why.ends_with(":2: committed 'y', generator renders '<end of file>'"));
        assert!(golden_diff(&path, "x\r\ny\r\n")
            .unwrap()
            .ends_with("line endings"));
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        write_public(&path, "z").unwrap();
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn arguments() {
        let parse = |line: &str| {
            let args: Vec<_> = line.split(' ').map(String::from).collect();
            parse(&args)
        };
        let args = parse("--ssh-port=7 --settings-json a --mock").unwrap();
        assert_eq!((args.ssh_port, args.mock), (Some(7), true));
        for line in [
            "--ssh-port x",
            "--settings-json --mock",
            "--mock=1",
            "extra",
            "--check-fixture a --write-fixture b",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
}
