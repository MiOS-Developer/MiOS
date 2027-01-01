// AI-hint: Views, creates, replaces in and inserts into text files directly, answering agents with one JSON envelope per call.
// AI-related: usr/libexec/mios/mios-everything, usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py, usr/share/mios/mios.toml
use crate::support::{self, Json};
use std::{
    collections::HashMap,
    env, fs, io,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-text-edit", main)];

const HELP: &str = "\
usage: mios-text-edit view [PATH] [--start N] [--end M] [--depth D]
       mios-text-edit create PATH --content TEXT
       mios-text-edit str_replace PATH --old TEXT --new TEXT
       mios-text-edit insert PATH --line N --content TEXT

view         print a file with line numbers (first 200 lines by default) or list a directory (depth 2)
create       create a new file and its parent directories; fails if PATH exists
str_replace  exact-match replace; the old text must occur once
insert       insert after 1-indexed line N (0 = prepend)

TEXT is a literal, @FILE to read a file, or - for stdin.";

const MAX_LIST_ENTRIES: usize = 500;
const DEFAULT_HEAD_LINES: i64 = 200;
const DENIED_PREFIXES: &str = "/etc/,/usr/,/boot/,/sys/,/proc/,/dev/,/run/,/lib/,/lib64/,/sbin/,\
/bin/,/mnt/c/Windows/,/mnt/c/Program Files/,/mnt/c/Program Files (x86)/";

type Fields = Vec<(&'static str, Json)>;

enum Stop {
    /// An `ok: false` envelope on stdout.
    Refused(Fields),
    /// No envelope: the reason goes to stderr.
    Broken(String),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Stop::Broken(error.to_string())
    }
}

fn refused(error: impl Into<String>) -> Stop {
    Stop::Refused(vec![("error", text(error))])
}

fn refused_with(error: impl Into<String>, note: &str) -> Stop {
    Stop::Refused(vec![("error", text(error)), ("note", text(note))])
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn count(value: usize) -> Json {
    Json::Int(value as i64)
}

fn whole(value: &str) -> Result<i64, Stop> {
    let bad = |_| Stop::Broken(format!("not a whole number: {value:?}"));
    value.trim().parse().map_err(bad)
}

fn limit(name: &str) -> Result<u64, Stop> {
    match env::var(name) {
        Ok(value) => Ok(whole(&value)?.max(0) as u64),
        Err(_) => Ok(1 << 20),
    }
}

/// `path` with every symlink followed, also where the end of it does not exist yet.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    let parts = |path: &Path| -> Vec<PathBuf> {
        let parts = path.components().rev();
        parts.map(|part| PathBuf::from(part.as_os_str())).collect()
    };
    let mut todo = parts(&std::path::absolute(path)?);
    let mut done = PathBuf::from("/");
    let mut hops = 0;
    while let Some(part) = todo.pop() {
        if part.components().next() == Some(Component::ParentDir) {
            done.pop();
            continue;
        }
        done.push(part);
        // The kernel gives up after 40 links too, so a longer chain can never be opened.
        if let (Ok(target), true) = (fs::read_link(&done), hops < 40) {
            hops += 1;
            done.pop();
            todo.extend(parts(&target));
        }
    }
    Ok(done)
}

fn check_writable(path: &str) -> Result<(), Stop> {
    if path.is_empty() {
        return Err(refused("empty_path"));
    }
    let real = real_path(Path::new(path)).map_err(|e| refused(format!("realpath_failed:{e}")))?;
    let real = real.to_string_lossy();
    let lower = real.to_lowercase();
    let named = env::var("MIOS_TEXT_EDIT_WRITE_DENIED_PREFIXES").unwrap_or_default();
    let denied = match named.trim() {
        "" => DENIED_PREFIXES,
        named => named,
    };
    let mut denied = denied.split(',').map(str::trim).filter(|p| !p.is_empty());
    match denied.find(|p| real.starts_with(p) || lower.starts_with(&p.to_lowercase())) {
        Some(prefix) => Err(refused(format!("write_denied_prefix:{prefix}"))),
        None => Ok(()),
    }
}

/// Text read from a file, unlike stdin, has every line end turned into `\n`.
fn unix_lines(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

fn resolve(spec: &str) -> Result<String, Stop> {
    if spec == "-" {
        return Ok(io::read_to_string(io::stdin())?);
    }
    match spec.strip_prefix('@') {
        Some(file) => fs::read_to_string(file)
            .map(unix_lines)
            .map_err(|e| Stop::Broken(format!("{file}: {e}"))),
        None => Ok(spec.to_owned()),
    }
}

fn read_body(path: &str) -> Result<String, Stop> {
    let bytes = fs::read(path).map_err(|e| Stop::Broken(format!("{path}: {e}")))?;
    String::from_utf8(bytes)
        .map(unix_lines)
        .map_err(|_| refused("binary_file_not_supported"))
}

fn write_body(path: &str, body: &str) -> Result<(), Stop> {
    fs::write(path, body).map_err(|e| refused(format!("write_failed:{e}")))
}

/// Up to five paths mios-everything knows for a missing file's name; nothing after two seconds.
fn candidates(path: &str) -> Vec<Json> {
    let base = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if base.chars().count() < 3 || base.starts_with('-') {
        return Vec::new();
    }
    let spawned = Command::new("mios-everything")
        .args(["-n", "5", base])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = spawned else {
        return Vec::new();
    };
    let (send, receive) = mpsc::channel();
    // Its own children can hold the pipe open after it is killed, so the read is never joined.
    if let Some(pipe) = child.stdout.take() {
        std::thread::spawn(move || send.send(io::read_to_string(pipe)));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    let found = receive.recv_timeout(Duration::from_secs(2));
    // A closed pipe does not mean that it has exited, so the wait has the same limit.
    let status = loop {
        match child.try_wait() {
            Ok(None) if found.is_ok() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(Some(status)) => break Some(status),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let (Ok(Ok(found)), Some(true)) = (found, status.map(|status| status.success())) else {
        return Vec::new();
    };
    let lines = found.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.take(5).map(text).collect()
}

fn list(dir: &Path, prefix: &str, depth: i64, entries: &mut Vec<String>) {
    if depth <= 0 {
        return;
    }
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        if entry.path().is_dir() {
            dirs.push((format!("{prefix}{name}/"), entry.path(), is_link));
        } else {
            files.push(format!("{prefix}{name}"));
        }
    }
    entries.extend(dirs.iter().map(|dir| dir.0.clone()));
    entries.append(&mut files);
    for (prefix, path, _) in dirs.iter().filter(|dir| !dir.2) {
        if entries.len() > MAX_LIST_ENTRIES {
            return;
        }
        list(path, prefix, depth - 1, entries);
    }
}

fn view(path: &str, options: &Options) -> Result<Fields, Stop> {
    let max = limit("MIOS_TEXT_EDIT_MAX_READ_BYTES")?;
    let Ok(meta) = fs::metadata(path) else {
        let mut fields = vec![("error", text("not_found"))];
        let found = candidates(path);
        if !found.is_empty() {
            let note =
                "path missing; mios-everything matched these -- retry text_view on one of them";
            fields.extend([("candidates", Json::List(found)), ("note", text(note))]);
        }
        return Err(Stop::Refused(fields));
    };
    if meta.is_file() && meta.len() > max {
        return Err(refused_with(
            format!("file_too_large:{}>{max}", meta.len()),
            "raise MIOS_TEXT_EDIT_MAX_READ_BYTES or use --start/--end to slice",
        ));
    }
    if meta.is_dir() {
        let depth = options.get("--depth").map_or(Ok(2), |d| whole(d))?;
        let mut entries = Vec::new();
        list(Path::new(path), "", depth, &mut entries);
        if entries.len() > MAX_LIST_ENTRIES {
            entries.truncate(MAX_LIST_ENTRIES);
            entries.push(format!("... truncated at {MAX_LIST_ENTRIES} entries"));
        }
        entries.sort();
        let entries = entries.into_iter().map(Json::Str).collect();
        return Ok(vec![
            ("kind", text("dir")),
            ("entries", Json::List(entries)),
        ]);
    }
    let body = read_body(path)?;
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let total = lines.len() as i64;
    let bound = |name| {
        let given = options.get(name).filter(|value| !value.is_empty());
        given.map(|value| whole(value)).transpose()
    };
    let start = bound("--start")?.unwrap_or(1).max(1);
    let end = bound("--end")?.unwrap_or(start.saturating_add(DEFAULT_HEAD_LINES - 1));
    let end = end.min(total);
    let mut fields = vec![("kind", text("file")), ("total_lines", Json::Int(total))];
    if start > total {
        let note = format!("start={start} > total_lines={total}");
        fields.extend([("result", text("")), ("note", text(note))]);
        return Ok(fields);
    }
    // A negative end counts back from the last line.
    let stop = if end < 0 { (total + end).max(0) } else { end };
    let (mut result, mut bytes) = (String::new(), 0);
    for (number, line) in (1..=stop).zip(&lines).skip(start as usize - 1) {
        result.push_str(&format!("{number:>5}\t{line}"));
        bytes += line.len();
    }
    fields.extend([
        (
            "shown_range",
            Json::List(vec![Json::Int(start), Json::Int(end)]),
        ),
        ("result", text(result)),
        ("bytes", count(bytes)),
    ]);
    Ok(fields)
}

fn create(path: &str, options: &Options) -> Result<Fields, Stop> {
    let max = limit("MIOS_TEXT_EDIT_MAX_WRITE_BYTES")?;
    check_writable(path)?;
    if Path::new(path).exists() {
        return Err(refused("exists"));
    }
    let content = resolve(&options["--content"])?;
    if content.len() as u64 > max {
        let size = content.chars().count();
        return Err(refused(format!("content_too_large:{size}>{max}")));
    }
    if let Some(slash) = path.rfind('/') {
        fs::create_dir_all(&path[..=slash]).map_err(|e| refused(format!("mkdir_failed:{e}")))?;
    }
    write_body(path, &content)?;
    let lines = content.matches('\n').count() + usize::from(!content.ends_with('\n'));
    Ok(vec![
        ("bytes", count(content.len())),
        ("lines", count(lines)),
    ])
}

/// The checks str_replace and insert make before they read their arguments.
fn check_editable(path: &str) -> Result<(), Stop> {
    let max = limit("MIOS_TEXT_EDIT_MAX_WRITE_BYTES")?;
    check_writable(path)?;
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() > max => {
            Err(refused(format!("file_too_large:{}>{max}", meta.len())))
        }
        Ok(meta) if meta.is_file() => Ok(()),
        _ => Err(refused("not_found")),
    }
}

fn str_replace(path: &str, options: &Options) -> Result<Fields, Stop> {
    check_editable(path)?;
    let (old, new) = (resolve(&options["--old"])?, resolve(&options["--new"])?);
    if old.is_empty() {
        return Err(refused("old_empty"));
    }
    let body = read_body(path)?;
    match body.matches(&old).count() {
        0 => return Err(refused("old_not_found")),
        1 => {}
        many => {
            return Err(refused_with(
                format!("old_ambiguous:{many}_matches"),
                "supply a larger old block to make it unique",
            ))
        }
    }
    let body = body.replacen(&old, &new, 1);
    write_body(path, &body)?;
    let delta = new.len() as i64 - old.len() as i64;
    Ok(vec![
        ("delta", Json::Int(delta)),
        ("new_bytes", count(body.len())),
    ])
}

fn insert(path: &str, options: &Options) -> Result<Fields, Stop> {
    check_editable(path)?;
    let line = whole(&options["--line"])?;
    if line < 0 {
        return Err(refused("line_negative"));
    }
    let mut content = resolve(&options["--content"])?;
    if !content.ends_with('\n') {
        content.push('\n');
    }
    let mut body = read_body(path)?;
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let total = lines.len();
    if line > total as i64 {
        return Err(refused(format!("line_past_eof:{line}>{total}")));
    }
    let offset = lines[..line as usize].iter().map(|line| line.len()).sum();
    body.insert_str(offset, &content);
    write_body(path, &body)?;
    Ok(vec![
        ("inserted_after_line", Json::Int(line)),
        ("new_total_lines", count(total + 1)),
    ])
}

type Options = HashMap<&'static str, String>;
type Verb = fn(&str, &Options) -> Result<Fields, Stop>;

fn usage(error: &str) -> i32 {
    eprintln!("mios-text-edit: error: {error} (see --help)");
    2
}

fn help() -> i32 {
    println!("{HELP}");
    0
}

/// The path and the options `known` names, which may be shortened or joined by `=`; or the exit status.
fn parse(args: &[String], known: &[&'static str]) -> Result<(Option<String>, Options), i32> {
    let option = |arg: &str| {
        let name = arg.split('=').next().unwrap_or(arg);
        let mut known = known.iter().copied();
        known.find(|full| name.len() > 2 && full.starts_with(name))
    };
    // A dashed argument is still a value when it is a number or holds a space.
    let is_value = |arg: &str| {
        let Some(rest) = arg.strip_prefix('-') else {
            return true;
        };
        let number = rest.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        number || option(arg).is_none() && rest.contains(' ')
    };
    let (mut path, mut options) = (None, Options::new());
    let mut args = args.iter();
    let mut only_values = false;
    while let Some(arg) = args.next() {
        if !only_values && arg == "--" {
            only_values = true;
        } else if only_values || is_value(arg) {
            if path.replace(arg.clone()).is_some() {
                return Err(usage(&format!("unrecognized arguments: {arg}")));
            }
        } else if arg == "-h" || arg == "--help" {
            return Err(help());
        } else if let Some(name) = option(arg) {
            let value = match arg.split_once('=') {
                Some((_, value)) => Some(value),
                None => args.next().map(String::as_str).filter(|v| is_value(v)),
            };
            let value = value.ok_or_else(|| usage(&format!("{name} needs a value")))?;
            options.insert(name, value.to_owned());
        } else {
            return Err(usage(&format!("unrecognized arguments: {arg}")));
        }
    }
    Ok((path, options))
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let verb = args.first().map_or("", String::as_str);
    let (run, known): (Verb, &[&'static str]) = match verb {
        "view" => (view, &["--start", "--end", "--depth"]),
        "create" => (create, &["--content"]),
        "str_replace" => (str_replace, &["--old", "--new"]),
        "insert" => (insert, &["--line", "--content"]),
        "-h" | "--help" => return help(),
        _ => return usage("choose view, create, str_replace or insert"),
    };
    let (path, options) = match parse(&args[1..], known) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let path = match path {
        Some(path) if verb != "view" || !path.trim().is_empty() => path,
        None if verb != "view" => return usage("the path is required"),
        _ => ".".into(),
    };
    if verb != "view" {
        if let Some(name) = known.iter().find(|name| !options.contains_key(*name)) {
            return usage(&format!("{name} is required"));
        }
    } else if options.get("--depth").is_some_and(|d| whole(d).is_err()) {
        return usage("--depth needs a whole number");
    }
    let (ok, fields) = match run(&path, &options) {
        Ok(fields) => (true, fields),
        Err(Stop::Refused(fields)) => (false, fields),
        Err(Stop::Broken(error)) => {
            eprintln!("mios-text-edit: {error}");
            return 1;
        }
    };
    let head = [
        ("ok", Json::Bool(ok)),
        ("verb", text(verb)),
        ("path", text(path)),
    ];
    let rows = head.into_iter().chain(fields);
    let envelope = Json::Dict(rows.map(|(key, value)| (key.into(), value)).collect());
    println!("{}", envelope.dumps(false, true));
    i32::from(!ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Args<'a> = &'a [(&'static str, &'a str)];

    fn told(result: Result<Fields, Stop>) -> (bool, String) {
        let (ok, fields) = match result {
            Ok(fields) => (true, fields),
            Err(Stop::Refused(fields)) => (false, fields),
            Err(Stop::Broken(error)) => panic!("{error}"),
        };
        let rows = fields.into_iter().map(|(key, value)| (key.into(), value));
        (ok, Json::Dict(rows.collect()).dumps(false, true))
    }

    #[test]
    fn files_are_viewed_and_edited_outside_system_paths() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        let (dir, binary) = (root.join("work"), root.join("binary"));
        let file = dir.join("new/deep/a.txt");
        fs::write(&binary, b"a\r\nb\xff").unwrap();
        let edit = |run: Verb, path: &Path, options: Args| {
            let options = options.iter().map(|(k, v)| (*k, v.to_string())).collect();
            told(run(path.to_str().unwrap(), &options))
        };
        // Each step works on what the steps before it left.
        let steps: &[(Verb, Args, bool, &str)] = &[
            (
                create,
                &[("--content", "one\ntwo\nh\u{e9}")],
                true,
                r#"{"bytes": 11, "lines": 3}"#,
            ),
            (
                create,
                &[("--content", "x")],
                false,
                r#"{"error": "exists"}"#,
            ),
            (
                insert,
                &[("--line", "1"), ("--content", "x")],
                true,
                r#"{"inserted_after_line": 1, "new_total_lines": 4}"#,
            ),
            (
                insert,
                &[("--line", "9"), ("--content", "x")],
                false,
                r#"{"error": "line_past_eof:9>4"}"#,
            ),
            (
                str_replace,
                &[("--old", "two"), ("--new", "2")],
                true,
                r#"{"delta": -2, "new_bytes": 11}"#,
            ),
            (
                str_replace,
                &[("--old", "\n"), ("--new", "")],
                false,
                r#"{"error": "old_ambiguous:3_matches", "note": "supply a larger old block to make it unique"}"#,
            ),
            (
                view,
                &[("--start", "2")],
                true,
                r#"{"kind": "file", "total_lines": 4, "shown_range": [2, 4], "result": "    2\tx\n    3\t2\n    4\th\u00e9", "bytes": 7}"#,
            ),
        ];
        for (run, options, ok, json) in steps {
            let got = edit(*run, &file, options);
            assert_eq!(got, (*ok, json.to_string()), "{options:?}");
        }
        let listed = r#"{"kind": "dir", "entries": ["new/", "new/deep/"]}"#;
        assert_eq!(edit(view, &dir, &[]), (true, listed.into()));
        fs::write(dir.join("one"), "1").unwrap();
        let listed = r#"{"kind": "dir", "entries": ["new/", "one"]}"#;
        let got = edit(view, &dir, &[("--depth", "1")]);
        assert_eq!(got, (true, listed.into()), "depth 1 listing");
        let got = edit(str_replace, &binary, &[("--old", "a"), ("--new", "b")]);
        let refusal = r#"{"error": "binary_file_not_supported"}"#;
        assert_eq!(got, (false, refusal.into()));
        assert_eq!(fs::read(&binary).unwrap(), b"a\r\nb\xff");

        let (link, dangling) = (root.join("link"), root.join("dangling"));
        std::os::unix::fs::symlink("/etc", &link).unwrap();
        std::os::unix::fs::symlink("link/mios-none", &dangling).unwrap();
        let dots = format!("{}/{}ETC/x", root.display(), "../".repeat(20));
        for path in [link.join("missing/x"), dangling, dots.into()] {
            // Only the check: a broken guard must not make this test write there.
            let got = told(check_writable(path.to_str().unwrap()).map(|()| Vec::new()));
            let denied = r#"{"error": "write_denied_prefix:/etc/"}"#;
            assert_eq!(got, (false, denied.into()), "{}", path.display());
        }
        assert!(check_writable(root.join("a").to_str().unwrap()).is_ok());
    }
}
