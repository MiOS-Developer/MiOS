// AI-hint: Copies the canonical-owned mios.toml sections into the root and bootstrap copies, and answers the journal, process and container inspection verbs.
// AI-related: usr/libexec/mios/mios-sync-toml, usr/libexec/mios/mios-sysview, usr/share/mios/mios.toml
use crate::support::{run, standard_flags, Finished, Json, Outcome};
use std::{
    ffi::OsString,
    fs, io,
    io::{Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-sync-toml", sync_main),
    ("mios-sysview", sysview_main),
];

const PROJECTED: [&str; 4] = ["ports", "colors", "debloat", "xbox_features"];
const CANONICAL: &str = "usr/share/mios/mios.toml";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// A reader that went away must not stop the work, so a failed write is dropped.
fn say(text: &str) {
    let _ = io::stdout().write_all(text.as_bytes());
}

/// The checkout this program is installed in, else the one in the current directory. Started through
/// miosd, which belongs to the machine and not to the checkout, the current directory comes first.
fn repo_root() -> Outcome<PathBuf> {
    let mut program = PathBuf::from(std::env::args_os().next().unwrap_or_default());
    if program.components().count() == 1 {
        let path = std::env::var_os("PATH").unwrap_or_default();
        program = std::env::split_paths(&path)
            .map(|dir| dir.join(&program))
            .find(|file| file.is_file())
            .unwrap_or(program);
    }
    // The link's own path, not its target: the link sits in the tree to project.
    let program = std::path::absolute(program)?;
    let folder = program.parent().unwrap_or(&program).canonicalize()?;
    let root = folder.ancestors().nth(3).unwrap_or(Path::new("/"));
    let mut found = [root.to_owned(), std::env::current_dir()?];
    if program.ends_with("miosd") {
        found.reverse();
    }
    found
        .into_iter()
        .find(|dir| dir.join(CANONICAL).is_file())
        .ok_or_else(|| format!("cannot locate the mios.git checkout root ({CANONICAL})").into())
}

/// `named` outranks `[bootstrap].bootstrap_repo`, which outranks the sibling checkout.
/// `[urls]` has a key of the same name, so only the `[bootstrap]` table is read.
fn bootstrap_repo(root: &Path, canon: &str, named: &str) -> Option<PathBuf> {
    let raw = canon
        .lines()
        .skip_while(|line| line.trim_end() != "[bootstrap]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .find_map(|line| {
            let value = line.trim_start().strip_prefix("bootstrap_repo")?;
            let value = value.trim_start().strip_prefix('=')?.trim_start();
            Some(value.strip_prefix('"')?.split_once('"')?.0)
        })
        .filter(|raw| !raw.is_empty())
        .unwrap_or("C:/mios-bootstrap");
    let mounted = raw
        .split_once(":/")
        .filter(|(drive, _)| drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
        .map(|(drive, rest)| format!("/mnt/{}/{rest}", drive.to_lowercase()).into());
    let sibling = root.parent().unwrap_or(root).join("mios-bootstrap");
    [
        (!named.is_empty()).then(|| named.into()),
        mounted,
        Some(sibling),
    ]
    .into_iter()
    .flatten()
    .find(|dir: &PathBuf| dir.join("mios.toml").is_file())
}

/// The section from its header to its last content line. Comments right above the next
/// header introduce that header, so they are not part of this section.
fn section_span(lines: &[&str], section: &str) -> Option<std::ops::Range<usize>> {
    let header = format!("[{section}]");
    let start = lines.iter().position(|line| line.trim() == header)?;
    let mut end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with('['))
        .map_or(lines.len(), |offset| start + 1 + offset);
    while end - 1 > start && matches!(lines[end - 1].trim_start().chars().next(), None | Some('#'))
    {
        end -= 1;
    }
    Some(start..end)
}

/// `target` with each projected section taken from `canon` in the target's line endings,
/// or None when they already agree.
fn project(canon: &str, target: &str) -> Option<String> {
    let eol = if target.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let canon: Vec<&str> = canon.split_inclusive('\n').collect();
    let content = |lines: &[&str]| -> Vec<String> {
        lines
            .iter()
            .map(|line| line.trim_end_matches(['\r', '\n']).to_owned())
            .collect()
    };
    let mut text = target.to_owned();
    for section in PROJECTED {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let (Some(from), Some(to)) = (section_span(&canon, section), section_span(&lines, section))
        else {
            continue;
        };
        let block = content(&canon[from]);
        if block != content(&lines[to.clone()]) {
            text = lines[..to.start].concat() + &block.join(eol) + eol + &lines[to.end..].concat();
        }
    }
    (text != target).then_some(text)
}

fn sync(root: &Path, named: &str, check: bool, required: bool) -> Outcome<i32> {
    let read = |path: &Path| {
        fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
    };
    let canon = read(&root.join(CANONICAL))?;
    let mut targets = vec![root.join("mios.toml")];
    match bootstrap_repo(root, &canon, named) {
        Some(dir) => targets.push(dir.join("mios.toml")),
        None => {
            eprintln!(
                "[mios-sync-toml] ERROR: bootstrap repository mios-bootstrap not found alongside"
            );
            if check || required {
                return Ok(1);
            }
        }
    }
    let label = PROJECTED.map(|section| format!("[{section}]")).join(", ");
    let mut stale = false;
    for target in targets.iter().filter(|target| target.is_file()) {
        let shown = target.display();
        match project(&canon, &read(target)?) {
            None => say(&format!("[mios-sync-toml] up-to-date: {shown}\n")),
            Some(_) if check => {
                stale = true;
                say(&format!(
                    "[mios-sync-toml] DRIFT: {shown} -- {label} differ from canonical\n"
                ));
            }
            Some(text) => {
                let mut partial = OsString::from(target);
                partial.push(".tmp");
                fs::write(&partial, text)
                    .and_then(|()| fs::rename(&partial, target))
                    .map_err(|error| format!("{shown}: {error}"))?;
                say(&format!(
                    "[mios-sync-toml] projected {label} into {shown}\n"
                ));
            }
        }
    }
    Ok(i32::from(stale))
}

fn sync_main(args: &[String]) -> i32 {
    let about = "Copy the canonical-owned mios.toml sections into the root and bootstrap copies; --check only reports drift.";
    if let Some(code) = standard_flags("mios-sync-toml", about, args) {
        return code;
    }
    let named = std::env::var("MIOS_BOOTSTRAP_ROOT").unwrap_or_default();
    let required = ["MIOS_REQUIRE_BOOTSTRAP", "MIOS_DRIFT_REQUIRE_TOOLS"]
        .iter()
        .any(|key| std::env::var(key).as_deref() == Ok("1"));
    let check = args.iter().any(|arg| arg == "--check");
    repo_root()
        .and_then(|root| sync(&root, named.trim(), check, required))
        .unwrap_or_else(|error| {
            eprintln!("[mios-sync-toml] {error}");
            1
        })
}

/// The journal rejects a bare `10m`; it accepts `10 min ago`. Other forms pass through.
fn journal_since(since: &str) -> String {
    let since = since.trim();
    let count = since.trim_end_matches(|c: char| !c.is_ascii_digit());
    let unit = match since[count.len()..].trim_start() {
        "s" => "sec",
        "m" => "min",
        "h" => "hour",
        "d" => "day",
        _ => return since.into(),
    };
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return since.into();
    }
    format!("{count} {unit} ago")
}

/// `shlex.quote`
fn quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        return text.into();
    }
    format!("'{}'", text.replace('\'', r#"'"'"'"#))
}

/// Run `script` in a login shell, which supplies the PATH the verbs expect.
fn shell(script: &str, stdout: Stdio, stderr: Stdio, limit: Duration) -> Outcome<i32> {
    use std::os::unix::process::ExitStatusExt;
    let mut child = Command::new("bash")
        .args(["-lc", script])
        .stdout(stdout)
        .stderr(stderr)
        .spawn()?;
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(0)));
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(format!("{script}: timed out after {} seconds", limit.as_secs()).into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn logs(unit: &str, since: &str, lines: usize, level: &str) -> Outcome<i32> {
    let since = quote(&journal_since(since));
    let mut script = format!("journalctl --no-pager -n {lines} --since {since}");
    if !unit.trim().is_empty() {
        script += &format!(" -u {}", quote(unit.trim()));
    }
    let level = level.trim().to_lowercase();
    if matches!(
        level.as_str(),
        "emerg" | "alert" | "crit" | "err" | "warning" | "notice" | "info" | "debug"
    ) {
        script += &format!(" -p {level}");
    }
    shell(&script, Stdio::inherit(), Stdio::inherit(), COMMAND_TIMEOUT)
}

/// Run `argv` in the time left before `deadline`; with none left it is not started.
fn step(argv: &[&str], input: Option<&[u8]>, deadline: Instant) -> Outcome<Finished> {
    let left = deadline.saturating_duration_since(Instant::now());
    let done = (!left.is_zero()).then(|| run(argv, input, Some(left)));
    match done {
        Some(Ok(done)) if !done.timed_out => Ok(done),
        Some(Err(error)) => Err(format!("process snapshot failed ({}: {error})", argv[0]).into()),
        _ => Err("process snapshot failed (TimeoutExpired)".into()),
    }
}

/// No shell here: start-up files must not delay a process snapshot.
fn processes(filter: &str, sort: &str, limit: usize) -> Outcome<i32> {
    let sort = match sort.to_lowercase().as_str() {
        "cpu" => "--sort=-pcpu",
        "pid" => "--sort=-pid",
        _ => "--sort=-rss",
    };
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let failed = |code: i32, stderr: &[u8], what: &str| {
        if stderr.is_empty() {
            eprintln!("mios-sysview: {what} failed");
        }
        let _ = io::stderr().write_all(stderr);
        Ok(code)
    };
    let columns = "pid,user,rss,pcpu,comm,args";
    let mut done = step(
        &["ps", "-eo", columns, sort, "--no-headers"],
        None,
        deadline,
    )?;
    if done.code != 0 {
        return failed(done.code, &done.stderr, "ps");
    }
    if !filter.trim().is_empty() {
        done = step(
            &["grep", "-i", "--", filter.trim()],
            Some(&done.stdout),
            deadline,
        )?;
        if !matches!(done.code, 0 | 1) {
            return failed(done.code, &done.stderr, "process filter");
        }
    }
    let shown: Vec<&[u8]> = done
        .stdout
        .split_inclusive(|byte| *byte == b'\n')
        .take(limit)
        .collect();
    let _ = io::stdout().write_all(&shown.concat());
    Ok(0)
}

/// The rows of the snapshot file, for a caller that cannot see the system's containers.
fn snapshot() -> Outcome<Vec<String>> {
    let path = std::env::var("MIOS_PODMAN_PS_SNAPSHOT")
        .unwrap_or_else(|_| "/var/lib/mios/podman-ps.json".into());
    let Json::List(rows) = Json::parse(&fs::read_to_string(path)?)? else {
        return Ok(Vec::new());
    };
    let text = |row: &Json, key: &str| match row.get(key) {
        Some(Json::List(names)) => {
            let names: Vec<_> = names.iter().filter_map(Json::as_str).collect();
            names.join(",")
        }
        value => value.and_then(Json::as_str).unwrap_or_default().to_owned(),
    };
    Ok(rows
        .iter()
        .map(|row| {
            let mut status = text(row, "Status");
            if status.is_empty() {
                status = text(row, "State");
            }
            format!("{}\t{status}\t{}", text(row, "Names"), text(row, "Image"))
        })
        .collect())
}

fn containers(name: &str) -> Outcome<i32> {
    // A file, not a pipe: a helper that outlives the timeout cannot hold it open.
    let mut held = tempfile::tempfile()?;
    let script = r"podman ps -a --format '{{.Names}}\t{{.Status}}\t{{.Image}}'";
    let stdout = held.try_clone()?.into();
    let listed = shell(script, stdout, Stdio::null(), Duration::from_secs(20));
    let mut bytes = Vec::new();
    if listed.is_ok() {
        held.rewind()?;
        io::Read::read_to_end(&mut held, &mut bytes)?;
    }
    let mut rows: Vec<String> = String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect();
    if rows.is_empty() {
        rows = snapshot().unwrap_or_default();
    }
    let name = name.trim().to_lowercase();
    rows.retain(|row| row.to_lowercase().contains(&name));
    say(&rows
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>());
    Ok(0)
}

fn container_restart(name: &str) -> Outcome<i32> {
    let name = name.trim();
    if name.is_empty() {
        eprintln!("mios-sysview: container-restart needs --name");
        return Ok(64);
    }
    let unit = format!("{}.service", name.strip_suffix(".service").unwrap_or(name));
    let managed = run(&["systemctl", "cat", &unit], None, None)
        .map_err(|error| format!("systemctl: {error}"))?
        .code
        == 0
        || ["/usr/share/containers/systemd", "/etc/containers/systemd"]
            .iter()
            .any(|dir| Path::new(dir).join(format!("{name}.container")).exists());
    let name = quote(name);
    let script = if managed {
        format!("mios-restart {name}")
    } else {
        format!("podman restart {name} && podman ps --filter name={name}")
    };
    shell(&script, Stdio::inherit(), Stdio::inherit(), COMMAND_TIMEOUT)
}

const USAGE: &str = "usage: mios-sysview logs [--unit U] [--since S] [--lines N] [--level L]
       mios-sysview proc [--filter F] [--sort rss|cpu|pid] [--limit N]
       mios-sysview containers [--name N]
       mios-sysview container-restart --name N
";

/// The value given for each `--name` of `known` (name, default); the last one given wins.
/// As in argparse, a unique prefix names an option and an option-like value is refused.
fn options<const N: usize>(
    known: [(&str, &str); N],
    args: &[String],
) -> Result<[String; N], String> {
    let mut values = known.map(|(_, default)| default.to_owned());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let matched: Vec<usize> = (0..N)
            .filter(|i| name.len() > 2 && format!("--{}", known[*i].0).starts_with(name))
            .collect();
        let [index] = matched[..] else {
            return Err(format!("unrecognized arguments: {arg}"));
        };
        let value = inline.or_else(|| args.next().map(String::as_str).filter(|v| is_value(v)));
        values[index] = value
            .ok_or_else(|| format!("argument --{}: expected one argument", known[index].0))?
            .to_owned();
    }
    Ok(values)
}

fn is_value(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('-') else {
        return true;
    };
    // `-5` and `-.5` are numbers to argparse; `-1e5` and `-inf` are not.
    let number = rest.ends_with(|c: char| c.is_ascii_digit())
        && rest.bytes().all(|b| b == b'.' || b.is_ascii_digit())
        && rest.matches('.').count() < 2;
    rest.is_empty() || text.contains(' ') || number
}

/// A row count, at least 1.
fn count(name: &str, text: &str) -> Result<usize, String> {
    let number: i64 = text
        .trim()
        .parse()
        .map_err(|_| format!("argument --{name}: invalid int value: '{text}'"))?;
    Ok(usize::try_from(number).unwrap_or(1).max(1))
}

fn sysview(verb: &str, args: &[String]) -> Result<Outcome<i32>, String> {
    Ok(match verb {
        "logs" => {
            let known = [
                ("unit", ""),
                ("since", "10m"),
                ("lines", "50"),
                ("level", ""),
            ];
            let [unit, since, lines, level] = options(known, args)?;
            logs(&unit, &since, count("lines", &lines)?, &level)
        }
        "proc" => {
            let known = [("filter", ""), ("sort", "rss"), ("limit", "20")];
            let [filter, sort, limit] = options(known, args)?;
            processes(&filter, &sort, count("limit", &limit)?)
        }
        "containers" => {
            let [name] = options([("name", "")], args)?;
            containers(&name)
        }
        "container-restart" => {
            let [name] = options([("name", "")], args)?;
            container_restart(&name)
        }
        _ => return Err(format!("argument cmd: invalid choice: '{verb}'")),
    })
}

fn sysview_main(args: &[String]) -> i32 {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        say(USAGE);
        return 0;
    }
    let (verb, rest) = match args.split_first() {
        Some((verb, rest)) => (verb.as_str(), rest),
        None => ("", args),
    };
    match sysview(verb, rest) {
        Ok(Ok(code)) => code,
        Ok(Err(error)) => {
            eprintln!("mios-sysview: {error}");
            1
        }
        Err(error) => {
            eprintln!("{USAGE}mios-sysview: error: {error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANON: &str = "[urls]\nbootstrap_repo = \"https://example.invalid/x.git\"\n\n# Ports.\n[ports]\nhermes = 8720 # gateway\nllm = 8500\n\n# Firewall.\n[ports.lan_firewall]\nopen = [1]\n\n[colors]\nbg = \"#000\"\n\n[bootstrap]\nbootstrap_repo = \"\"\n";

    fn checkout(target: &str) -> tempfile::TempDir {
        let held = tempfile::tempdir().unwrap();
        fs::create_dir_all(held.path().join("mios/usr/share/mios")).unwrap();
        fs::create_dir(held.path().join("mios-bootstrap")).unwrap();
        fs::write(held.path().join("mios").join(CANONICAL), CANON).unwrap();
        fs::write(held.path().join("mios/mios.toml"), target).unwrap();
        fs::write(held.path().join("mios-bootstrap/mios.toml"), CANON).unwrap();
        held
    }

    #[test]
    fn projection_keeps_the_copys_other_text_and_line_endings() {
        let copy = "[ports]\r\nhermes = 1\r\n\r\n# Own note.\r\n[ports.lan_firewall]\r\nopen = [2]\r\n[colors]\r\nbg = \"#000\"";
        let expected = "[ports]\r\nhermes = 8720 # gateway\r\nllm = 8500\r\n\r\n# Own note.\r\n[ports.lan_firewall]\r\nopen = [2]\r\n[colors]\r\nbg = \"#000\"";
        let held = checkout(copy);
        let root = held.path().join("mios");
        assert_eq!(sync(&root, "", true, false).unwrap(), 1);
        assert_eq!(fs::read_to_string(root.join("mios.toml")).unwrap(), copy);
        assert_eq!(sync(&root, "", false, false).unwrap(), 0);
        assert_eq!(
            fs::read_to_string(root.join("mios.toml")).unwrap(),
            expected
        );
        assert!(!root.join("mios.toml.tmp").exists());
        assert_eq!(sync(&root, "", true, false).unwrap(), 0);
    }

    #[test]
    fn a_missing_bootstrap_repo_fails_only_a_check_or_a_strict_run() {
        let held = checkout(CANON);
        let root = held.path().join("mios");
        let moved = held.path().join("elsewhere");
        fs::rename(held.path().join("mios-bootstrap"), &moved).unwrap();
        assert_eq!(sync(&root, "", true, false).unwrap(), 1);
        assert_eq!(sync(&root, "", false, true).unwrap(), 1);
        assert_eq!(sync(&root, "", false, false).unwrap(), 0);
        assert_eq!(
            sync(&root, &moved.display().to_string(), true, true).unwrap(),
            0
        );
    }

    #[test]
    fn journal_spans_and_quoting_match_python() {
        for (given, expected) in [
            (" 10m ", "10 min ago"),
            ("2 d", "2 day ago"),
            ("-1h", "-1h"),
            ("m", "m"),
            ("yesterday", "yesterday"),
            ("5 min ago", "5 min ago"),
        ] {
            assert_eq!(journal_since(given), expected);
        }
        assert_eq!(quote("a b'c"), r#"'a b'"'"'c'"#);
        assert_eq!(
            (quote(""), quote("x.service")),
            ("''".into(), "x.service".into())
        );
    }

    #[test]
    fn option_errors_are_reported_before_anything_runs() {
        let parse = |line: &[&str]| {
            let args: Vec<String> = line.iter().map(|arg| arg.to_string()).collect();
            options([("lines", "50"), ("level", "")], &args)
        };
        assert_eq!(
            parse(&["--lin", "-5", "--level=-x"]).unwrap(),
            ["-5".to_owned(), "-x".to_owned()]
        );
        for bad in [
            &["--l", "1"][..],
            &["--lines"],
            &["--lines", "-n"],
            &["--lines", "-1e5"],
            &["x"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(count("lines", "-5"), Ok(1));
        assert!(count("lines", "ten").is_err());
    }

    #[test]
    fn a_command_past_its_limit_is_ended() {
        let started = Instant::now();
        let limit = Duration::from_millis(300);
        assert!(shell("sleep 9", Stdio::null(), Stdio::null(), limit).is_err());
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn a_snapshot_step_ends_at_the_deadline_and_never_starts_after_it() {
        let error = |argv: &[&str], deadline| step(argv, None, deadline).err().unwrap().to_string();
        let started = Instant::now();
        let soon = started + Duration::from_millis(30);
        assert!(error(&["sleep", "9"], soon).contains("TimeoutExpired"));
        assert!(started.elapsed() < Duration::from_secs(4));
        // A program that does not exist can only be reported as missing when it was started.
        assert!(error(&["/nonexistent/ps"], started).contains("TimeoutExpired"));
        let later = Instant::now() + Duration::from_secs(9);
        assert!(!error(&["/nonexistent/ps"], later).contains("TimeoutExpired"));
    }
}
