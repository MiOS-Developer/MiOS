// AI-hint: Starts one Windows program (.exe or .msi) the user picked, in Proton or Wine, with a private menu profile for a shared Field drive.
// AI-related: usr/bin/mios-winapp, usr/share/applications/mios-winapp.desktop, usr/share/applications/mios-field.desktop
use super::{cu_base::which, mios_discord_send::executable};
use crate::support::{quiet_pipe, Outcome};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::DirBuilderExt,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

pub const TOOLS: &[crate::Tool] = &[("mios-winapp", main)];

const USAGE: &str =
    "usage: mios-winapp [-h] [--runtime {auto,valve,ge,wine}] [--field] [--check] [file] ...";
const HELP: &str = "
Launch an explicitly selected Windows program on the MiOS desktop.

  file                  the .exe or .msi; the words after it go to the program
  --runtime {auto,valve,ge,wine}
  --field               open Field root or local PortableApps
  --check               resolve only, without executing";
const FIELD_APP: &str = "PortableApps/PortableApps.com/PortableAppsPlatform.exe";

#[derive(Debug, Default, PartialEq)]
struct Call {
    /// Empty or "auto" for any.
    runtime: String,
    field: bool,
    check: bool,
    file: Option<PathBuf>,
    args: Vec<OsString>,
}

/// None when help is asked. Options end at the file: every word after it is the program's.
fn parse(mut words: &[OsString]) -> Result<Option<Call>, String> {
    const OPTIONS: [&str; 4] = ["--runtime", "--field", "--check", "--help"];
    let known = |word: &str| {
        let name = word.split('=').next().filter(|name| name.len() > 2)?;
        OPTIONS.into_iter().find(|option| option.starts_with(name))
    };
    let dashed = |word: &str| {
        let number = word.ends_with(|c: char| c.is_ascii_digit())
            && !word.contains(['e', 'E'])
            && word.parse::<f64>().is_ok();
        let plain = word.contains(' ') || number;
        word.len() > 1 && word.starts_with('-') && (known(word).is_some() || !plain)
    };
    let (mut call, mut unknown) = (Call::default(), Vec::new());
    while let [word, rest @ ..] = words {
        let text = word.to_string_lossy();
        if text == "--" || !dashed(&text) {
            // One `--` is dropped, before the file or right after it.
            let (file, args) = match (&*text, rest) {
                ("--", []) => break,
                ("--", [file, args @ ..]) => (file, args),
                (_, [dashes, args @ ..]) if dashes == "--" => (word, args),
                _ => (word, rest),
            };
            // The parts of a path carry no slash at its end, so `app.exe/` is the file too.
            call.file = Some(Path::new(file).components().collect());
            call.args = args.to_vec();
            break;
        }
        words = rest;
        let value = text.split_once('=').map(|(_, value)| value.to_owned());
        match known(&text) {
            Some("--runtime") => {
                let kind = match (value, words) {
                    (Some(kind), _) => kind,
                    (None, [next, rest @ ..]) if !dashed(&next.to_string_lossy()) => {
                        words = rest;
                        next.to_string_lossy().into_owned()
                    }
                    _ => return Err("argument --runtime: expected one argument".into()),
                };
                if !["auto", "valve", "ge", "wine"].contains(&&*kind) {
                    return Err(format!(
                        "argument --runtime: invalid choice: '{kind}' (choose from auto, valve, ge, wine)"
                    ));
                }
                call.runtime = kind;
            }
            Some(name) if value.is_some() => {
                let given = value.unwrap_or_default();
                return Err(format!(
                    "argument {name}: ignored explicit argument '{given}'"
                ));
            }
            Some("--field") => call.field = true,
            Some("--check") => call.check = true,
            Some(_) => return Ok(None),
            None if text.starts_with("-h") => return Ok(None),
            None => unknown.push(text.into_owned()),
        }
    }
    if unknown.is_empty() {
        Ok(Some(call))
    } else {
        Err(format!("unrecognized arguments: {}", unknown.join(" ")))
    }
}

/// The file with its links resolved, once its name and its first bytes both say program or installer.
fn program(file: Option<&Path>) -> Result<PathBuf, String> {
    let kind = |path: &Path| {
        let ending = path.extension()?;
        ["exe", "msi"]
            .into_iter()
            .find(|kind| ending.eq_ignore_ascii_case(kind))
    };
    let file = file
        .filter(|path| path.is_file() && kind(path).is_some())
        .ok_or("select an existing .exe or .msi, or use --field [mount directory]")?;
    let exe = file.canonicalize().map_err(|e| e.to_string())?;
    let magic: &[u8] = match kind(&exe).ok_or("unexpected file target")? {
        "msi" => b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1",
        _ => b"MZ",
    };
    let mut start = Vec::new();
    fs::File::open(&exe)
        .and_then(|file| file.take(8).read_to_end(&mut start))
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    if !start.starts_with(magic) {
        return Err("invalid executable or installer header".into());
    }
    Ok(exe)
}

/// What can run the program, best first: Steam's Proton, community builds newest first, then Wine.
fn runtimes(steam: &Path, wine: Option<PathBuf>) -> Vec<(&'static str, PathBuf)> {
    let version = |name: &str| -> Vec<u64> {
        let name = name.split("-x86").next().unwrap_or_default();
        let digits = name.split(|c: char| !c.is_ascii_digit());
        digits.filter_map(|number| number.parse().ok()).collect()
    };
    let folder = steam.join("compatibilitytools.d");
    let mut builds: Vec<_> = fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("GE-Proton"))
        .collect();
    builds.sort_by_cached_key(|name| Reverse(version(name)));
    let valve = steam.join("steamapps/common/Proton - Experimental/proton");
    std::iter::once(("valve", valve))
        .chain(
            builds
                .iter()
                .map(|name| ("ge", folder.join(name).join("proton"))),
        )
        .chain(wine.map(|path| ("wine", path)))
        .collect()
}

/// Keep the native menu, skip the extra Win7 taskbar owner window. The file keeps its encoding and line ends.
fn linux_menu(raw: &[u8]) -> Outcome<Vec<u8>> {
    const SECTION: &str = "[DisplayOptions]";
    const SETTING: &str = "Windows7TaskbarIcon=False";
    let (text, encode): (String, fn(&str) -> Vec<u8>) = match raw {
        [0xff, 0xfe, rest @ ..] => {
            let units = rest.chunks(2).map(|pair| match pair {
                [low, high] => Ok(u16::from_le_bytes([*low, *high])),
                _ => Err("the UTF-16 menu settings end inside a character"),
            });
            let units: Vec<u16> = units.collect::<Result<_, _>>()?;
            (String::from_utf16(&units)?, |text| {
                let units = std::iter::once(0xfeff).chain(text.encode_utf16());
                units.flat_map(u16::to_le_bytes).collect()
            })
        }
        [0xef, 0xbb, 0xbf, rest @ ..] => (std::str::from_utf8(rest)?.to_owned(), |text| {
            [b"\xef\xbb\xbf", text.as_bytes()].concat()
        }),
        // Any other code page: bytes to the characters of the same number and back.
        _ => (raw.iter().map(|byte| char::from(*byte)).collect(), |text| {
            text.chars().map(|c| c as u8).collect()
        }),
    };
    let crlf = text.is_empty() || text.contains("\r\n");
    let end = if crlf { "\r\n" } else { "\n" };
    let line = regex::Regex::new(r"[^\r\n]*(?:\r\n|\r|\n)|[^\r\n]+")?;
    let lines = line.find_iter(&text).map(|line| line.as_str().to_owned());
    let mut lines: Vec<String> = lines.collect();
    let (mut section, mut active, mut found) = (None, false, false);
    for (at, line) in lines.iter_mut().enumerate() {
        if line.trim_start().starts_with('[') {
            active = line.trim().eq_ignore_ascii_case(SECTION);
            section = if active { Some(at) } else { section };
        } else if active
            && line
                .split_once('=')
                .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("Windows7TaskbarIcon"))
        {
            let kept = line.trim_end_matches(['\r', '\n']).len();
            line.replace_range(..kept, SETTING);
            found = true;
        }
    }
    match section {
        None => lines.insert(0, format!("{SECTION}{end}{SETTING}{end}")),
        Some(_) if found => {}
        Some(at) => {
            if !lines[at].ends_with('\n') {
                lines[at].push_str(end);
            }
            lines.insert(at + 1, format!("{SETTING}{end}"));
        }
    }
    Ok(encode(&lines.concat()))
}

fn private_dir(path: &Path) -> Outcome<()> {
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if !path.is_dir() => Err(format!("{}: {error}", path.display()).into()),
        _ => Ok(()),
    }
}

/// The words before the command that give shared Field media private menu preferences, with those prepared.
fn field_profile(exe: &Path, data: &Path, bwrap: Option<PathBuf>) -> Outcome<Vec<OsString>> {
    let app = Path::new(FIELD_APP);
    let named = |path: &Path| path.file_name().map(OsStr::to_ascii_lowercase);
    let Some(folder) = exe.parent().filter(|_| named(exe) == named(app)) else {
        return Ok(Vec::new());
    };
    let source = folder.join("Data");
    let own = data.join("mios/field-desktop").join(app);
    let (profile, wrapper) = if own.parent() == Some(folder) && !source.is_symlink() {
        (source.clone(), Vec::new())
    } else {
        let bwrap = bwrap
            .filter(|_| source.is_dir() && !source.is_symlink())
            .ok_or("Shared Field needs bubblewrap and a real PortableApps.com/Data directory.")?;
        let key = Sha256::digest(folder.as_os_str().as_bytes());
        let profile = data.join(format!("mios/field-profiles/{key:x}"));
        let words = ["--bind", "/", "/", "--bind"].map(OsString::from);
        let paths = [profile.clone().into(), source.clone().into(), "--".into()];
        let wrapper = std::iter::once(bwrap.into()).chain(words).chain(paths);
        (profile, wrapper.collect())
    };
    private_dir(&profile)?;
    let ini = profile.join("PortableAppsMenu.ini");
    let seed = if ini.exists() {
        ini.clone()
    } else {
        source.join("PortableAppsMenu.ini")
    };
    let raw = if seed.is_file() && !seed.is_symlink() {
        fs::read(&seed)?
    } else {
        Vec::new()
    };
    let updated = linux_menu(&raw)?;
    if updated != raw || !ini.exists() {
        let mut copy = tempfile::NamedTempFile::new_in(&profile)?;
        copy.write_all(&updated)?;
        copy.persist(&ini)?;
    }
    Ok(wrapper)
}

/// The command that becomes the program, with its folders made.
fn command(
    (kind, runner): (&str, &Path),
    (exe, args): (&Path, &[OsString]),
    field: bool,
    (data, steam): (&Path, &Path),
) -> Outcome<Command> {
    let mut words = vec![runner.into()];
    let mut vars: Vec<(&str, OsString)> = Vec::new();
    let mut default = |name: &'static str, value: &str| {
        if env::var_os(name).is_none() {
            vars.push((name, value.into()));
        }
    };
    default("WINEDEBUG", "-all");
    if field && kind != "wine" {
        default("PROTON_USE_WINED3D", "1");
        default("PROTON_USE_XALIA", "0");
    }
    let group = if field { "field" } else { "windows" };
    let runtime = match kind {
        "valve" => "proton",
        "ge" => "ge-proton",
        _ => "wine",
    };
    let state = data.join(format!("mios/{group}-{runtime}"));
    if kind == "wine" {
        vars.push(("WINEPREFIX", state.into()));
    } else {
        private_dir(&state)?;
        words.push("run".into());
        vars.push(("STEAM_COMPAT_DATA_PATH", state.into()));
        vars.push(("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam.into()));
    }
    if exe
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("msi"))
    {
        let windows = exe.as_os_str().as_bytes().iter();
        let windows = windows.map(|byte| if *byte == b'/' { b'\\' } else { *byte });
        words.extend(["msiexec.exe".into(), "/i".into()]);
        words.push(OsString::from_vec(
            b"Z:".iter().copied().chain(windows).collect(),
        ));
    } else {
        words.push(exe.into());
    }
    if field {
        words.splice(..0, field_profile(exe, data, which("bwrap"))?);
    }
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]).args(args).envs(vars);
    if kind != "wine" {
        command.env_remove("WINEPREFIX");
    }
    command.current_dir(exe.parent().unwrap_or(exe));
    Ok(command)
}

fn run(call: Call) -> Result<(), (i32, String)> {
    let usage = |why: String| (2, format!("{USAGE}\nmios-winapp: error: {why}"));
    let failed = |why: &dyn std::fmt::Display| (1, why.to_string());
    // Path::components drops doubled slashes, so --check prints a plain path.
    let place = |name: &str| Some(PathBuf::from(env::var_os(name)?).components().collect());
    let data: PathBuf = place("XDG_DATA_HOME")
        .or_else(|| Some(env::home_dir()?.join(".local/share")))
        .ok_or((1, "no home folder".into()))?;
    let steam: PathBuf =
        place("STEAM_COMPAT_CLIENT_INSTALL_PATH").unwrap_or_else(|| data.join("Steam"));
    let file = if call.field {
        let base = call.file.unwrap_or_else(|| data.join("mios/field-desktop"));
        Some(base.join(FIELD_APP))
    } else {
        call.file
    };
    let exe = program(file.as_deref()).map_err(usage)?;
    let in_field = |dir: &Path| {
        dir.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("portableapps"))
    };
    let field = call.field || exe.ancestors().skip(1).any(in_field);
    let (kind, runner) = runtimes(&steam, which("wine"))
        .into_iter()
        .find(|(kind, path)| ["auto", "", kind].contains(&&*call.runtime) && executable(path))
        .ok_or_else(|| {
            usage(
                "requested runtime unavailable. Install Proton through Steam or Fedora Wine."
                    .into(),
            )
        })?;
    if call.check {
        let words = [kind.as_ref(), runner.as_os_str(), exe.as_os_str()];
        let line = [words.join(OsStr::new(" ")).as_bytes(), b"\n"].concat();
        return std::io::stdout().write_all(&line).map_err(|e| failed(&e));
    }
    // SAFETY: geteuid cannot fail and has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Err((1, "Run Windows apps as the signed-in desktop user.".into()));
    }
    let mut command = command((kind, &runner), (&exe, &call.args), field, (&data, &steam))
        .map_err(|e| failed(&e))?;
    let error = command.exec();
    Err(failed(&format!(
        "{}: {error}",
        command.get_program().display()
    )))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    // The raw words, because a file name need not be UTF-8.
    let words: Vec<OsString> = env::args_os().collect();
    let words = &words[words.len().saturating_sub(args.len())..];
    let done = match parse(words) {
        Ok(Some(call)) => run(call),
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            Ok(())
        }
        Err(why) => Err((2, format!("{USAGE}\nmios-winapp: error: {why}"))),
    };
    done.map_or_else(
        |(code, why)| {
            eprintln!("{why}");
            code
        },
        |()| 0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_end_at_the_file_and_the_rest_belongs_to_the_program() {
        let shown = |line: &str| {
            let words: Vec<OsString> = line.split('|').map(OsString::from).collect();
            match parse(&words) {
                Ok(None) => "help".into(),
                Err(why) => why,
                Ok(Some(call)) => {
                    let args = call.args.join(OsStr::new("|"));
                    let file = call.file.unwrap_or_else(|| "none".into());
                    let on = |set, name| if set { name } else { "" };
                    let (field, check) = (on(call.field, " field"), on(call.check, " check"));
                    let (file, args) = (file.display(), args.display());
                    format!("{}{field}{check} {file} {args}", call.runtime)
                }
            }
        };
        for (line, want) in [
            ("a.exe", " a.exe "),
            ("--runtime|ge|a.exe|--check|-h", "ge a.exe --check|-h"),
            ("--run=wine|--fi|--che", "wine field check none "),
            ("--|a.exe|--|x", " a.exe --|x"),
            ("a.exe|--|x|--|y", " a.exe x|--|y"),
            ("--check|--", " check none "),
            ("-my app.exe|x", " -my app.exe x"),
            ("--check|-h|a.exe", "help"),
            (
                "--runtime|--check",
                "argument --runtime: expected one argument",
            ),
            (
                "--runtime|steam|-h",
                "argument --runtime: invalid choice: 'steam' (choose from auto, valve, ge, wine)",
            ),
            (
                "--check=1",
                "argument --check: ignored explicit argument '1'",
            ),
            ("a.exe/|x/", " a.exe x/"),
            ("-1.5|x", " -1.5 x"),
            ("-1e3|-inf|a.exe", "unrecognized arguments: -1e3 -inf"),
            ("-x|--no|a.exe", "unrecognized arguments: -x --no"),
        ] {
            assert_eq!(shown(line), want, "{line}");
        }
    }

    #[test]
    fn a_program_needs_both_its_name_and_its_header() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        fs::write(at("a.EXE"), "MZ..").unwrap();
        fs::write(at("a.msi"), b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1..").unwrap();
        fs::write(at("b.msi"), "MZ..").unwrap();
        fs::write(at("b.exe"), "#!/bin/sh").unwrap();
        fs::write(at("a.txt"), "MZ..").unwrap();
        for (link, target) in [("link.exe", "a.txt"), ("link.msi", "a.EXE")] {
            std::os::unix::fs::symlink(at(target), at(link)).unwrap();
        }
        let select = "select an existing .exe or .msi, or use --field [mount directory]";
        for (name, want) in [
            ("a.EXE", Ok("a.EXE")),
            ("a.msi", Ok("a.msi")),
            ("link.msi", Ok("a.EXE")),
            ("link.exe", Err("unexpected file target")),
            ("b.msi", Err("invalid executable or installer header")),
            ("b.exe", Err("invalid executable or installer header")),
            ("a.txt", Err(select)),
            ("absent.exe", Err(select)),
        ] {
            let want = want
                .map(|name| at(name).canonicalize().unwrap())
                .map_err(str::to_owned);
            assert_eq!(program(Some(&at(name))), want, "{name}");
        }
        assert_eq!(program(None), Err(select.into()));
    }

    #[test]
    fn only_the_menu_setting_changes_in_every_encoding() {
        let text = "[DisplayOptions]\r\nWindows7TaskbarIcon=True\r\nTheme=Bl\u{fc}e\r\n[Other]\r\nWindows7TaskbarIcon=True\r\n";
        let want = text.replacen("True", "False", 1);
        let utf16 = |text: &str| -> Vec<u8> {
            format!("\u{feff}{text}")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect()
        };
        let latin = |text: &str| -> Vec<u8> { text.chars().map(|c| c as u8).collect() };
        let marked = |text: &str| format!("\u{feff}{text}").into_bytes();
        let plain = |text: &str| text.as_bytes().to_vec();
        let set = "[DisplayOptions]\nWindows7TaskbarIcon=False\n";
        for (raw, want) in [
            (latin(text), latin(&want)),
            (marked(text), marked(&want)),
            (utf16(text), utf16(&want)),
            (plain(""), plain(&set.replace('\n', "\r\n"))),
            (plain("[Other]\n"), plain(&format!("{set}[Other]\n"))),
            (plain("[DisplayOptions]"), plain(set)),
            (
                plain(" [displayoptions] \n windows7taskbaricon = 1"),
                plain(" [displayoptions] \nWindows7TaskbarIcon=False"),
            ),
        ] {
            let got = linux_menu(&raw).unwrap();
            assert_eq!(got, want, "{raw:?}");
            assert_eq!(
                linux_menu(&got).unwrap(),
                got,
                "a second pass changes nothing"
            );
        }
        for broken in [&b"\xff\xfe["[..], b"\xff\xfe\x00\xd8", b"\xef\xbb\xbf\xff"] {
            assert!(linux_menu(broken).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn shared_field_media_gets_a_private_profile_and_keeps_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let place = |base: &str| {
            let exe = data.join(base).join(FIELD_APP);
            let folder = exe.with_file_name("Data");
            fs::create_dir_all(&folder).unwrap();
            (exe, folder.join("PortableAppsMenu.ini"))
        };
        let before = "[DisplayOptions]\nWindows7TaskbarIcon=True\n";
        let (shared, ini) = place("usb");
        fs::write(&ini, before).unwrap();
        let bwrap = || Some("/usr/bin/bwrap".into());
        let wrap = field_profile(&shared, data, bwrap()).unwrap();
        let [.., profile, source, last] = &wrap[..] else {
            panic!("{wrap:?}")
        };
        assert_eq!(wrap[..5], ["/usr/bin/bwrap", "--bind", "/", "/", "--bind"]);
        assert_eq!(
            (source.as_os_str(), last),
            (ini.parent().unwrap().as_os_str(), &"--".into())
        );
        let copy = Path::new(profile).join("PortableAppsMenu.ini");
        assert_eq!(fs::read_to_string(&ini).unwrap(), before);
        assert!(fs::read_to_string(&copy).unwrap().contains("Icon=False"));

        let (own, ini) = place("mios/field-desktop");
        assert!(field_profile(&own, data, None).unwrap().is_empty());
        assert!(ini.is_file(), "the local copy keeps its settings in place");
        let other = shared.with_file_name("7z.exe");
        assert!(field_profile(&other, data, None).unwrap().is_empty());
        assert!(field_profile(&shared, data, None).is_err(), "no bubblewrap");
        let source = shared.with_file_name("Data");
        fs::rename(&source, data.join("moved")).unwrap();
        std::os::unix::fs::symlink(data.join("moved"), &source).unwrap();
        assert!(
            field_profile(&shared, data, bwrap()).is_err(),
            "a linked Data"
        );
    }

    #[test]
    fn each_runtime_gets_its_own_prefix_and_an_installer_goes_through_msiexec() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let shown = |kind: &str, exe: &str, field: bool| {
            let made = (Path::new("/r"), Path::new(exe), ["-x".into()]);
            let command = command(
                (kind, made.0),
                (made.1, &made.2),
                field,
                (data, "/s".as_ref()),
            );
            let command = command.unwrap();
            let words: Vec<_> = command.get_args().map(|w| w.to_str().unwrap()).collect();
            assert_eq!(command.get_program(), "/r");
            assert_eq!(command.get_current_dir(), made.1.parent());
            let var = |name: &str| {
                let (_, value) = command.get_envs().find(|(key, _)| *key == name)?;
                let value = value.map_or("unset", |value| value.to_str().unwrap());
                Some(value.replace(data.to_str().unwrap(), "DATA"))
            };
            let vars = [
                "WINEPREFIX",
                "STEAM_COMPAT_DATA_PATH",
                "STEAM_COMPAT_CLIENT_INSTALL_PATH",
                "PROTON_USE_WINED3D",
            ];
            let vars = vars.map(|name| var(name).unwrap_or("-".into()));
            format!("{} {}", words.join("|"), vars.join(" "))
        };
        for (kind, exe, field, want) in [
            (
                "wine",
                "/d/a.exe",
                false,
                "/d/a.exe|-x DATA/mios/windows-wine - - -",
            ),
            (
                "wine",
                "/d/a.exe",
                true,
                "/d/a.exe|-x DATA/mios/field-wine - - -",
            ),
            (
                "valve",
                "/d/a.exe",
                false,
                "run|/d/a.exe|-x unset DATA/mios/windows-proton /s -",
            ),
            (
                "ge",
                "/d/a.exe",
                true,
                "run|/d/a.exe|-x unset DATA/mios/field-ge-proton /s 1",
            ),
            (
                "wine",
                "/d e/a.MSI",
                false,
                "msiexec.exe|/i|Z:\\d e\\a.MSI|-x DATA/mios/windows-wine - - -",
            ),
        ] {
            assert_eq!(shown(kind, exe, field), want);
        }
        use std::os::unix::fs::PermissionsExt;
        let mode = |name: &str| {
            data.join(name)
                .metadata()
                .map(|m| m.permissions().mode() & 0o777)
        };
        assert_eq!(mode("mios/field-ge-proton").unwrap(), 0o700);
        assert!(
            mode("mios/field-wine").is_err(),
            "Wine makes its own prefix"
        );
    }

    #[test]
    fn the_newest_community_build_comes_before_wine() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "GE-Proton9-27",
            "GE-Proton10-3-x86_64",
            "GE-Proton10-12",
            "Other-99",
        ] {
            fs::create_dir_all(dir.path().join("compatibilitytools.d").join(name)).unwrap();
        }
        let found = runtimes(dir.path(), Some("/usr/bin/wine".into()));
        let shown: Vec<_> = found
            .iter()
            .map(|(kind, path)| format!("{kind} {}", path.parent().unwrap().display()))
            .map(|row| row.rsplit('/').next().unwrap().to_owned())
            .collect();
        let builds = ["GE-Proton10-12", "GE-Proton10-3-x86_64", "GE-Proton9-27"];
        assert_eq!(shown[1..4], builds);
        assert_eq!((found[0].0, found[4].0, found.len()), ("valve", "wine", 5));
    }
}
