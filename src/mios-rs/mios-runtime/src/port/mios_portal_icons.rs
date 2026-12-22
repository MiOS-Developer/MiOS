// AI-hint: Repairs a user's GLib-made browser alias that bypasses the MiOS Portal launcher, and publishes coarse CPU package power for unprivileged readers.
// AI-related: usr/bin/mios-portal, usr/lib/systemd/system/mios-power-sampler.service, usr/share/mios/quickshell/Sysmon.qml, usr/libexec/mios/mios-sysmon-line, usr/share/mios/mios.toml [desktop.topbar.sysmon]
use crate::support::{self, Outcome};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{ErrorKind, Read, Seek, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-portal-repair-xdg", repair_main),
    ("mios-power-sampler", sampler_main),
];

const PORTAL: &str = "mios-portal.desktop";
const WEB: [&str; 4] = [
    "x-scheme-handler/http",
    "x-scheme-handler/https",
    "text/html",
    "application/xhtml+xml",
];
const MAX_SIZE: u64 = 1 << 20;

/// Always succeeds: a missing, unrecognised or explicitly managed preference is left alone.
fn repair_main(args: &[String]) -> i32 {
    // SAFETY: getuid cannot fail and touches no memory.
    let user = unsafe { libc::getuid() };
    let ([binary, title], true) = (args, user != 0) else {
        return 0;
    };
    let home = std::env::home_dir().unwrap_or_default();
    let base = |name: &str, default: &str| {
        std::env::var_os(name)
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| home.join(default), PathBuf::from)
    };
    let config = base("XDG_CONFIG_HOME", ".config");
    let data = base("XDG_DATA_HOME", ".local/share");
    if config.is_absolute() && data.is_absolute() {
        let packaged = Path::new("/usr/share/applications").join(PORTAL);
        let _ = desktop_entry(&packaged, 0).and_then(|shipped| {
            repair(
                &config,
                &data,
                user,
                &shipped,
                |kind| browser_for("xdg-mime", kind),
                binary,
                title,
            )
        });
    }
    0
}

fn read_regular(path: &Path, owner: u32) -> Outcome<(Metadata, String)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != owner {
        return Err("not an owned regular file".into());
    }
    let mut text = String::new();
    if file.take(MAX_SIZE + 1).read_to_string(&mut text)? as u64 > MAX_SIZE {
        return Err("desktop settings file is too large".into());
    }
    Ok((info, text))
}

fn desktop_entry(path: &Path, owner: u32) -> Outcome<HashMap<String, String>> {
    parse_entry(&read_regular(path, owner)?.1)
}

/// The [Desktop Entry] keys as Python's strict configparser reads them: [DEFAULT] shows through, an indented
/// line continues the value above, and a repeated section or key, or a line it cannot place, is an error.
fn parse_entry(text: &str) -> Outcome<HashMap<String, String>> {
    let mut sections = HashSet::new();
    let mut values: HashMap<(&str, &str), String> = HashMap::new();
    let (mut section, mut key, mut indent) = (None, None, 0);
    for line in text.split('\n') {
        let value = line.trim();
        if value.is_empty() || value.starts_with(['#', ';']) {
            continue;
        }
        let depth = line.chars().take_while(|c| c.is_whitespace()).count();
        if let Some(held) = key
            .filter(|_| depth > indent)
            .and_then(|k| values.get_mut(&k))
        {
            held.push('\n');
            held.push_str(value);
            continue;
        }
        indent = depth;
        if let Some(end) = value
            .rfind(']')
            .filter(|e| *e > 1 && value.starts_with('['))
        {
            let name = &value[1..end];
            if !sections.insert(name) && name != "DEFAULT" {
                return Err("repeated section".into());
            }
            (section, key) = (Some(name), None);
            continue;
        }
        let (name, value) = value.split_once(['=', ':']).ok_or("not a key")?;
        let id = (section.ok_or("key outside a section")?, name.trim_end());
        if id.1.is_empty() || values.insert(id, value.trim().into()).is_some() {
            return Err("nameless or repeated key".into());
        }
        key = Some(id);
    }
    if !sections.contains("Desktop Entry") {
        return Err("no [Desktop Entry]".into());
    }
    let mut entry = HashMap::new();
    for wanted in ["DEFAULT", "Desktop Entry"] {
        let rows = values.iter().filter(|row| row.0 .0 == wanted);
        entry.extend(rows.map(|(id, value)| (id.1.to_owned(), value.clone())));
    }
    Ok(entry)
}

/// POSIX shell words without expansion or comments; None on an open quote or a trailing backslash.
fn shell_words(text: &str) -> Option<Vec<String>> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, ' ' | '\t' | '\r' | '\n') => words.extend(word.take()),
            (None | Some('"'), '\\') => {
                let next = chars.next()?;
                let word = word.get_or_insert_default();
                if quote.is_some() && !matches!(next, '"' | '\\') {
                    word.push(c);
                }
                word.push(next);
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// The handler XDG would use now; empty when `helper` fails or takes over two seconds. Its answer goes to a file,
/// not a pipe, so a process it leaves behind cannot hold up sign-in.
fn browser_for(helper: &str, kind: &str) -> Outcome<String> {
    let mut answer = tempfile::tempfile()?;
    let Ok(mut child) = Command::new(helper)
        .args(["query", "default", kind])
        .stdout(answer.try_clone()?)
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    else {
        return Ok(String::new());
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let done = loop {
        match child.try_wait()? {
            Some(status) => break status.success(),
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            None => {
                // SAFETY: the child is not reaped yet, so its process group is still ours.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                child.wait()?;
                break false;
            }
        }
    };
    let mut text = String::new();
    if done {
        answer.rewind()?;
        answer.take(MAX_SIZE).read_to_string(&mut text)?;
    }
    Ok(text.trim().into())
}

fn repair(
    config: &Path,
    data: &Path,
    user: u32,
    shipped: &HashMap<String, String>,
    browser_for: impl Fn(&str) -> Outcome<String>,
    binary: &str,
    title: &str,
) -> Outcome<bool> {
    let runs = |entry: &HashMap<String, String>, program: &str| {
        let words = entry.get("Exec").and_then(|exec| shell_words(exec));
        words.is_some_and(|words| words == [program, "%u"])
    };
    let is_true = |entry: &HashMap<String, String>, key: &str| {
        entry.get(key).is_some_and(|v| v.to_lowercase() == "true")
    };
    let applications = data.join("applications");
    if !runs(shipped, "/usr/bin/mios-portal")
        || is_true(shipped, "Hidden")
        || applications.join(PORTAL).symlink_metadata().is_ok()
    {
        return Ok(false);
    }
    let path = config.join("mimeapps.list");
    let (original, contents) = read_regular(&path, user)?;
    let mut lines: Vec<String> = contents.split_inclusive('\n').map(Into::into).collect();
    let mut rows = HashMap::new();
    let mut section = "";
    for (index, line) in contents.lines().enumerate() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
        }
        let Some((key, choices)) = line.split_once('=') else {
            continue;
        };
        if matches!(section, "Default Applications" | "Removed Associations")
            && WEB.contains(&key)
            && rows.insert((section, key), (index, choices)).is_some()
        {
            return Err("duplicate browser preference".into());
        }
    }
    for kind in WEB {
        let removed = rows.get(&("Removed Associations", kind));
        if removed.is_some_and(|row| row.1.split(';').any(|id| id == PORTAL)) {
            continue;
        }
        let Some((index, choices)) = rows.get(&("Default Applications", kind)) else {
            continue;
        };
        let legacy = choices.split(';').next().unwrap_or_default();
        let made_by_glib = legacy
            .strip_prefix("userapp-MiOS Portal-")
            .and_then(|rest| rest.strip_suffix(".desktop"))
            .is_some_and(|tag| !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric()));
        if !made_by_glib || browser_for(kind)? != legacy {
            continue;
        }
        let bypasses = desktop_entry(&applications.join(legacy), user).is_ok_and(|entry| {
            entry.get("Name").is_some_and(|name| name == title)
                && entry.get("Type").is_some_and(|kind| kind == "Application")
                && is_true(&entry, "NoDisplay")
                && runs(&entry, binary)
                && !is_true(&entry, "DBusActivatable")
        });
        // GLib writes unquoted, canonical keys. Replace only the first ID, preserving fallbacks and comments.
        let rest = lines[*index].strip_prefix(&format!("{kind}={legacy}"));
        let first_only = |r: &&str| r.starts_with(';') || matches!(*r, "" | "\n" | "\r\n");
        if let Some(rest) = rest.filter(first_only).filter(|_| bypasses) {
            lines[*index] = format!("{kind}={PORTAL}{rest}");
        }
    }
    let updated = lines.concat();
    if updated == contents {
        return Ok(false);
    }
    let mut temp = tempfile::Builder::new()
        .prefix(".mios-portal-mimeapps-")
        .tempfile_in(config)?;
    let mode = Permissions::from_mode(original.mode() & 0o777);
    temp.as_file().set_permissions(mode)?;
    temp.write_all(updated.as_bytes())?;
    temp.as_file().sync_all()?;
    // Do not clobber a change made while reading XDG's active handlers.
    let (current, latest) = read_regular(&path, user)?;
    let identity = |m: &Metadata| (m.ino(), m.dev(), m.mtime(), m.mtime_nsec());
    if latest != contents || identity(&current) != identity(&original) {
        return Ok(false);
    }
    temp.persist(&path)?;
    Ok(true)
}

/// The coarseness floor: never publish finer than this, whatever the SSOT says.
const MIN_INTERVAL_S: f64 = 1.0;
const QUANTUM_UW: f64 = 100_000.0;
const REDISCOVER: Duration = Duration::from_secs(60);
const OUT_NAME: &str = "cpu_package_uw";

fn sampler_main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let doc = "Publish a coarse CPU package power reading for unprivileged readers without exposing RAPL energy_uj.";
    if let Some(status) = support::standard_flags("mios-power-sampler", doc, args) {
        return status;
    }
    match sample(args.iter().any(|arg| arg == "--once")) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios-power-sampler: {error}");
            1
        }
    }
}

extern "C" fn stop(_: libc::c_int) {
    // SAFETY: _exit is async-signal-safe.
    unsafe { libc::_exit(0) }
}

fn sample(once: bool) -> Outcome<()> {
    // SAFETY: the handler only calls _exit and no other thread runs.
    unsafe { libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t) };
    let root = std::env::var("MIOS_POWER_ROOT").unwrap_or_default();
    let out = std::env::var("MIOS_POWER_DIR").unwrap_or_else(|_| "/run/mios/power".into());
    let out = Path::new(&out);
    let mut step = interval()?;
    let Some((mut path, mut range)) = package_zone(&root) else {
        withdraw(out)?;
        eprintln!("mios-power-sampler: no RAPL package zone; nothing to publish");
        return Ok(());
    };
    let mut last = (read_int(&path)?, Instant::now());
    let mut configured = last.1;
    loop {
        std::thread::sleep(step);
        let Ok(energy) = read_int(&path) else {
            withdraw(out)?;
            let Some(zone) = package_zone(&root) else {
                return Ok(());
            };
            (path, range) = zone;
            last = (read_int(&path)?, Instant::now());
            continue;
        };
        let now = Instant::now();
        if let Some(uw) = quantised_uw(energy - last.0, now - last.1, range) {
            publish(out, uw)?;
        }
        last = (energy, now);
        if once {
            return Ok(());
        }
        // SSOT edits to the interval take effect here.
        if now - configured >= REDISCOVER {
            (step, configured) = (interval()?, now);
        }
    }
}

/// [desktop.topbar.sysmon].power_interval_s, clamped to the floor; anything unusable is the floor.
fn interval() -> Outcome<Duration> {
    let seconds = match std::env::var("MIOS_POWER_INTERVAL_S") {
        Ok(text) => text.trim().parse().ok(),
        Err(_) => support::config().ok().and_then(|config| {
            let value = support::at(&config, "desktop.topbar.sysmon.power_interval_s")?;
            value
                .as_float()
                .or_else(|| value.as_integer().map(|n| n as f64))
                .or_else(|| value.as_str()?.trim().parse().ok())
        }),
    };
    let seconds = MIN_INTERVAL_S.max(seconds.unwrap_or(MIN_INTERVAL_S));
    Ok(Duration::try_from_secs_f64(seconds)?)
}

fn read_int(path: &Path) -> Outcome<i64> {
    Ok(fs::read_to_string(path)?.trim().parse()?)
}

/// The energy_uj path and counter range (0 when unknown) of the first readable RAPL package zone.
fn package_zone(root: &str) -> Option<(PathBuf, i64)> {
    let mut zones: Vec<_> = fs::read_dir(format!("{root}/sys/class/powercap"))
        .ok()?
        .flatten()
        .filter(|zone| {
            let name = zone.file_name();
            // intel-rapl:0, not the intel-rapl:0:0 subzones
            name.to_str()
                .and_then(|name| name.strip_prefix("intel-rapl:"))
                .is_some_and(|index| !index.contains(':'))
        })
        .map(|zone| zone.path())
        .collect();
    zones.sort();
    zones.into_iter().find_map(|zone| {
        let name = fs::read_to_string(zone.join("name")).ok()?;
        let energy = zone.join("energy_uj");
        if !name.trim().starts_with("package") || read_int(&energy).is_err() {
            return None;
        }
        Some((
            energy,
            read_int(&zone.join("max_energy_range_uj")).unwrap_or(0),
        ))
    })
}

/// Average power over `elapsed` in microwatts, rounded to the quantum; None if unusable.
fn quantised_uw(mut energy: i64, elapsed: Duration, range: i64) -> Option<i64> {
    if energy < 0 {
        // The counter wrapped.
        if range <= 0 {
            return None;
        }
        energy += range;
    }
    let uw = energy as f64 / elapsed.as_secs_f64();
    (uw > 0.0 && uw < 2e9).then(|| ((uw / QUANTUM_UW).round_ties_even() * QUANTUM_UW) as i64)
}

fn publish(dir: &Path, uw: i64) -> std::io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir)?;
    let temp = dir.join(format!("{OUT_NAME}.tmp"));
    let mut file = File::create(&temp)?;
    writeln!(file, "{uw}")?;
    file.set_permissions(Permissions::from_mode(0o644))?;
    fs::rename(&temp, dir.join(OUT_NAME))
}

fn withdraw(dir: &Path) -> std::io::Result<()> {
    match fs::remove_file(dir.join(OUT_NAME)) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALIAS: &str = "userapp-MiOS Portal-H23XZ3.desktop";
    const BINARY: &str = "/usr/lib/mios/portal/firefox-bin";
    const HTTPS: &str = "x-scheme-handler/https";

    struct Home(tempfile::TempDir);

    impl Home {
        fn new(preferences: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("applications")).unwrap();
            let home = Home(dir);
            fs::write(home.list(), preferences).unwrap();
            home.alias(&format!(
                "[Desktop Entry]\nType=Application\nNoDisplay=true\nExec={BINARY} %u\nName=MiOS Portal\n"
            ));
            home
        }
        fn list(&self) -> PathBuf {
            self.0.path().join("mimeapps.list")
        }
        fn alias(&self, text: &str) {
            fs::write(self.0.path().join("applications").join(ALIAS), text).unwrap();
        }
        fn repair(&self, active: impl Fn(&str) -> Outcome<String>) -> Outcome<bool> {
            let shipped = parse_entry("[Desktop Entry]\nExec=/usr/bin/mios-portal %u\n").unwrap();
            let user = unsafe { libc::getuid() };
            let dir = self.0.path();
            repair(dir, dir, user, &shipped, active, BINARY, "MiOS Portal")
        }
    }

    #[test]
    fn only_an_active_generated_default_is_replaced() {
        let before = format!(
            "# keep comments\n[Default Applications]\n{HTTPS}={ALIAS};other.desktop;\r\n\
             x-scheme-handler/http=other.desktop;{ALIAS};\ntext/html={ALIAS};\n\
             x-scheme-handler/chrome={ALIAS};\n[Added Associations]\n{HTTPS}={ALIAS};"
        );
        let home = Home::new(&before);
        fs::set_permissions(home.list(), Permissions::from_mode(0o640)).unwrap();
        let active = |kind: &str| {
            Ok(if kind == HTTPS {
                ALIAS
            } else {
                "other.desktop"
            }
            .into())
        };
        assert!(home.repair(active).unwrap());
        let first = format!("{HTTPS}={ALIAS};other");
        assert_eq!(
            fs::read_to_string(home.list()).unwrap(),
            before.replace(&first, &format!("{HTTPS}={PORTAL};other"))
        );
        assert_eq!(
            home.list().metadata().unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(!home.repair(active).unwrap());
        assert_eq!(fs::read_dir(home.0.path()).unwrap().count(), 2);
    }

    #[test]
    fn other_choices_and_concurrent_edits_are_left_alone() {
        let active = |_: &str| Ok(ALIAS.to_owned());
        let before = format!("[Default Applications]\n{HTTPS}={ALIAS};\n");
        let unchanged =
            |home: &Home, text: &str| assert_eq!(fs::read_to_string(home.list()).unwrap(), text);

        let own = format!(
            "[Desktop Entry]\nType=Application\nNoDisplay=true\nExec={BINARY} %u\nName=MiOS Portal\n"
        );
        for (from, to) in [
            (BINARY, "/usr/bin/custom"),
            ("Type=Application", "Type=Link"),
            ("NoDisplay=true", "NoDisplay=false"),
            ("Name=MiOS Portal", "Name=Other"),
            ("Type=", "DBusActivatable=true\nType="),
        ] {
            let home = Home::new(&before);
            home.alias(&own.replace(from, to));
            assert!(!home.repair(active).unwrap(), "{to}");
            unchanged(&home, &before);
        }

        let removed = format!("{before}[Removed Associations]\n{HTTPS}={PORTAL};\n");
        let home = Home::new(&removed);
        assert!(!home.repair(active).unwrap());
        unchanged(&home, &removed);

        let repeated = format!("{before}{HTTPS}=other.desktop\n");
        let home = Home::new(&repeated);
        assert!(home.repair(active).is_err());
        unchanged(&home, &repeated);

        let home = Home::new(&before);
        let raced = home.repair(|_| {
            fs::write(home.list(), "changed").unwrap();
            Ok(ALIAS.into())
        });
        assert!(!raced.unwrap());
        unchanged(&home, "changed");

        let home = Home::new(&before);
        let target = home.0.path().join("target");
        fs::rename(home.list(), &target).unwrap();
        std::os::unix::fs::symlink(&target, home.list()).unwrap();
        assert!(home.repair(active).is_err());
        assert!(home.list().is_symlink());
        let user = target.metadata().unwrap().uid();
        assert!(read_regular(&target, user).is_ok());
        assert!(read_regular(&target, user + 1).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), before);
    }

    #[test]
    fn a_stuck_or_failing_helper_reads_as_no_handler() {
        let dir = tempfile::tempdir().unwrap();
        let ask = |body: &str| {
            let helper = dir.path().join("helper").display().to_string();
            // Written by another process: a descriptor held here could make running it fail as busy.
            let write = ["sh", "-c", "cat >\"$0\" && chmod 755 \"$0\"", &helper];
            let script = format!("#!/bin/sh\n{body}\n");
            support::run(&write, Some(script.as_bytes()), None).unwrap();
            let start = Instant::now();
            let answer = browser_for(&helper, HTTPS);
            assert!(start.elapsed() < Duration::from_secs(6), "{body}");
            answer
        };
        let args = format!("query default {HTTPS}");
        assert_eq!(ask("echo \" $* \"; echo noise >&2").unwrap(), args);
        assert_eq!(ask("echo x; exit 1").unwrap(), "");
        assert_eq!(ask("sleep 7 & echo x").unwrap(), "x");
        assert_eq!(ask("echo x; sleep 7; :").unwrap(), "");
        assert!(ask("printf '\\351'").is_err());
        assert_eq!(browser_for("/no/such/helper", HTTPS).unwrap(), "");
    }

    #[test]
    fn desktop_entries_read_as_configparser_reads_them() {
        let head = "[Desktop Entry]\n";
        for (text, exec, name) in [
            ("Exec=a %u\nName : x \n", Some("a %u"), Some("x")),
            (
                "Exec=a\n  %u\n\n# c\n; d\nName=y\n",
                Some("a\n%u"),
                Some("y"),
            ),
            ("  Exec=a\nName=n\n", Some("a"), Some("n")),
            ("exec=low\nExec=up\n", Some("up"), None),
            ("Exec=a:b=c\nName:z=1\n", Some("a:b=c"), Some("z=1")),
            ("Exec=\r\n", Some(""), None),
            ("Name=n\n[DEFAULT]\nExec=d\nName=e\n", Some("d"), Some("n")),
        ] {
            let entry = parse_entry(&format!("{head}{text}")).unwrap();
            let got = |key: &str| entry.get(key).map(String::as_str);
            assert_eq!((got("Exec"), got("Name")), (exec, name), "{text:?}");
        }
        for text in [
            "[Desktop Entry]\nExec=a\nExec=b\n",
            "[Desktop Entry]\nExec\n",
            "[Desktop Entry]\n=v\n",
            "[Desktop Entry]\nExec=a\n[]\n",
            "[Desktop Entry]\na=1\n[Desktop Entry]\nb=2\n",
            "[Desktop Entry]\nExec=a\n[Other]\nExec=b\nExec=c\n",
            "[Desktop Entry]junk]x\nExec=q\n",
            "Exec=a\n",
            "[X]\nExec=a\n",
            "\u{feff}[Desktop Entry]\nExec=a\n",
        ] {
            assert!(parse_entry(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn words_split_as_shlex_splits_them() {
        for (text, words) in [
            ("\"/usr/bin/a b\" %u", Some(vec!["/usr/bin/a b", "%u"])),
            ("a\\ b 'c d'e", Some(vec!["a b", "c de"])),
            ("''  \"\"", Some(vec!["", ""])),
            ("\"a\\b\\\"c\\\\\"", Some(vec!["a\\b\"c\\"])),
            ("a\\\nb 'a\\b' # b", Some(vec!["a\nb", "a\\b", "#", "b"])),
            ("", Some(vec![])),
            ("'x", None),
            ("a\\", None),
        ] {
            let want = words.map(|w| w.into_iter().map(String::from).collect::<Vec<_>>());
            assert_eq!(shell_words(text), want, "{text:?}");
        }
    }

    #[test]
    fn power_is_averaged_wrapped_and_quantised() {
        let second = Duration::from_secs(1);
        assert_eq!(quantised_uw(25_049_999, second, 0), Some(25_000_000));
        assert_eq!(quantised_uw(150_000, second, 0), Some(200_000));
        assert_eq!(quantised_uw(250_000, second, 0), Some(200_000));
        assert_eq!(
            quantised_uw(-95_000_000, second, 100_000_000),
            Some(5_000_000)
        );
        assert_eq!(quantised_uw(-1, second, 0), None);
        assert_eq!(quantised_uw(0, second, 0), None);
        assert_eq!(quantised_uw(2_000_000_000, second, 0), None);
        assert_eq!(quantised_uw(5, Duration::ZERO, 0), None);
    }

    #[test]
    fn a_package_zone_is_found_and_its_reading_published() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let zone = |name: &str, kind: &str, energy: &str| {
            let zone = dir.path().join("sys/class/powercap").join(name);
            fs::create_dir_all(&zone).unwrap();
            fs::write(zone.join("name"), kind).unwrap();
            fs::write(zone.join("energy_uj"), energy).unwrap();
        };
        assert!(package_zone(root).is_none());
        zone("intel-rapl:0", "psys\n", "1\n");
        zone("intel-rapl:0:0", "package-9\n", "1\n");
        zone("intel-rapl:1", "package-0\n", "broken\n");
        assert!(package_zone(root).is_none());
        zone("intel-rapl:2", "package-1\n", "7\n");
        let (energy, range) = package_zone(root).unwrap();
        assert!(energy.ends_with("intel-rapl:2/energy_uj"));
        assert_eq!((read_int(&energy).unwrap(), range), (7, 0));

        let out = dir.path().join("run/power");
        publish(&out, 5_000_000).unwrap();
        let file = out.join(OUT_NAME);
        assert_eq!(fs::read_to_string(&file).unwrap(), "5000000\n");
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        withdraw(&out).unwrap();
        withdraw(&out).unwrap();
        assert!(!file.exists());
    }
}
