// AI-hint: Creates, lists, prunes and rolls back snapshots under a workspace's .snap directory by copying the tree with its metadata.
// AI-related: usr/lib/systemd/system/mios-ceph-snap.service, usr/lib/systemd/system/mios-ceph-snap.timer
use crate::support::{quiet_pipe, Json, Outcome};
use std::{
    ffi::{CString, OsString},
    fmt::Display,
    fs,
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Instant,
};

pub const TOOLS: &[crate::Tool] = &[("mios-ceph-snap", main)];

const PROGRAM: &str = "mios-ceph-snap";
/// Each action, the options it takes besides --help, and its usage.
const ACTIONS: [(&str, &[&str], &str); 4] = [
    (
        "create",
        &["--name", "--json"],
        "[--name NAME] [--json] path",
    ),
    (
        "rollback",
        &["--name", "--json"],
        "--name NAME [--json] path",
    ),
    ("list", &["--json"], "[--json] path"),
    (
        "prune",
        &["--hourly", "--daily", "--weekly", "--json"],
        "[--hourly HOURLY] [--daily DAILY] [--weekly WEEKLY] [--json] path",
    ),
];

#[derive(Debug)]
struct Request {
    action: &'static str,
    path: String,
    name: Option<String>,
    json: bool,
    /// Hourly, daily, weekly.
    keep: [i64; 3],
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
    let help = |status| {
        println!("usage: {PROGRAM} [-h] {{create,rollback,list,prune}} ...\n\nMiOS CephFS Atomic Snapshot Manager\n");
        for (action, _, usage) in ACTIONS {
            println!("  {action} [-h] {usage}");
        }
        status
    };
    let Some(first) = args.first() else {
        return help(1);
    };
    if first == "-h" || (first.len() > 2 && "--help".starts_with(first.as_str())) {
        return help(0);
    }
    let Some(action) = ACTIONS.iter().find(|a| a.0 == first) else {
        eprintln!("{PROGRAM}: error: invalid choice: '{first}' (choose from create, rollback, list, prune)");
        return 2;
    };
    let usage = format!("usage: {PROGRAM} {} [-h] {}", action.0, action.2);
    let request = match parse(action.0, action.1, &args[1..]) {
        Ok(Some(request)) => request,
        Ok(None) => {
            println!("{usage}");
            return 0;
        }
        Err(error) => {
            eprintln!("{usage}\n{PROGRAM} {}: error: {error}", action.0);
            return 2;
        }
    };
    let shown = perform(&request).and_then(|text| Ok(writeln!(io::stdout(), "{text}")?));
    match shown {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{PROGRAM}: {error}");
            1
        }
    }
}

/// None when help was asked for.
fn parse(
    action: &'static str,
    options: &[&'static str],
    args: &[String],
) -> Result<Option<Request>, String> {
    // A lone dash, a negative number or text with a space is a value, as argparse reads it;
    // `--name=two words` is still the option.
    let is_flag = |arg: &str| {
        let inline = arg.split_once('=').is_some_and(|(flag, _)| {
            flag.len() > 2 && options.iter().any(|option| option.starts_with(flag))
        });
        inline
            || arg.strip_prefix('-').is_some_and(|rest| {
                !rest.is_empty()
                    && !rest.contains(' ')
                    && !rest.starts_with(|c: char| c.is_ascii_digit())
            })
    };
    let (mut paths, mut name, mut json, mut keep) = (Vec::new(), None, false, [12, 7, 4]);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            paths.extend(args.by_ref());
            break;
        }
        if !is_flag(arg) {
            paths.push(arg);
            continue;
        }
        if arg == "-h" {
            return Ok(None);
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
        let mut known = options
            .iter()
            .chain(&["--help"])
            .filter(|o| flag.len() > 2 && o.starts_with(flag));
        let option = match (known.next(), known.next()) {
            (Some(option), None) => *option,
            (None, _) => return Err(format!("unrecognized arguments: {arg}")),
            _ => return Err(format!("ambiguous option: {flag}")),
        };
        if option == "--help" || option == "--json" {
            if inline.is_some() {
                return Err(format!("argument {option}: takes no value"));
            }
            if option == "--help" {
                return Ok(None);
            }
            json = true;
            continue;
        }
        let value = inline
            .or_else(|| args.next().map(String::as_str).filter(|v| !is_flag(v)))
            .ok_or_else(|| format!("argument {option}: expected one argument"))?;
        let slot = match option {
            "--hourly" => 0,
            "--daily" => 1,
            "--weekly" => 2,
            _ => {
                name = Some(value.to_owned());
                continue;
            }
        };
        keep[slot] = value
            .trim()
            .parse()
            .map_err(|_| format!("argument {option}: invalid int value: '{value}'"))?;
    }
    let path = match paths[..] {
        [path] => path.clone(),
        [] => return Err("the following arguments are required: path".into()),
        _ => return Err(format!("unrecognized arguments: {}", paths[1])),
    };
    if action == "rollback" && name.is_none() {
        return Err("the following arguments are required: --name".into());
    }
    Ok(Some(Request {
        action,
        path,
        name,
        json,
        keep,
    }))
}

fn perform(request: &Request) -> Outcome<String> {
    let mut volume = PathBuf::new();
    for part in std::env::current_dir()?.join(&request.path).components() {
        match part {
            std::path::Component::ParentDir => {
                volume.pop();
            }
            part => volume.push(part),
        }
    }
    let name = request.name.as_deref().unwrap_or_default();
    let (result, text) = match request.action {
        "create" => create(&volume, name)?,
        "rollback" => rollback(&volume, name)?,
        "list" => {
            let rows = list(&volume)?;
            let mut text = format!("Found {} snapshots for {}:", rows.len(), request.path);
            for row in &rows {
                let field = |key| match row.get(key) {
                    Some(Json::Str(value)) => value.clone(),
                    Some(Json::Null) => "None".into(),
                    Some(Json::Bool(value)) => if *value { "True" } else { "False" }.into(),
                    other => other.map_or_else(String::new, |v| v.dumps(false, true)),
                };
                text += &format!("\n  - {} (created: {})", field("name"), field("created_at"));
            }
            (Json::List(rows), text)
        }
        _ => prune(&volume, request.keep)?,
    };
    Ok(if request.json {
        result.pretty(2, false, true)
    } else {
        format!("[{PROGRAM}] {text}")
    })
}

fn create(volume: &Path, name: &str) -> Outcome<(Json, String)> {
    let start = Instant::now();
    if !volume.exists() {
        return Err(format!("Target volume path does not exist: {}", volume.display()).into());
    }
    let name = match name {
        "" => chrono::Utc::now().format("snap_%Y%m%d_%H%M%S").to_string(),
        name => name.to_owned(),
    };
    let snaps = volume.join(".snap");
    let target = snaps.join(&name);
    fs::create_dir_all(&snaps).map_err(|e| about(&snaps, e))?;
    if !target.exists() {
        fs::create_dir_all(&target).map_err(|e| about(&target, e))?;
        let mut items = entries(volume)?;
        items.retain(|item| item != ".snap");
        copy_items(volume, &target, &items)?;
    }
    let (latency, in_time, shown) = latency(start);
    let created = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f+00:00");
    let text = format!("Created snapshot '{name}' in {shown}ms");
    let meta_file = snaps.join(format!(".{name}.meta.json"));
    let meta = dict([
        ("snapshot_name", Json::Str(name)),
        ("volume_path", shown_path(volume)),
        ("snapshot_path", shown_path(&target)),
        ("created_at", Json::Str(created.to_string())),
        ("creation_latency_ms", latency),
        ("meets_latency_sla", in_time),
    ]);
    // The snapshot is complete without its metadata.
    let _ = fs::write(meta_file, meta.pretty(2, false, true));
    Ok((meta, text))
}

fn rollback(volume: &Path, name: &str) -> Outcome<(Json, String)> {
    let start = Instant::now();
    let target = volume.join(".snap").join(name);
    if !target.exists() {
        return Err(format!("Snapshot '{name}' not found at {}", target.display()).into());
    }
    // Read before anything moves, so an unreadable snapshot leaves the volume alone.
    let saved = entries(&target)?;
    let trash = volume.join(format!(
        ".snap_trash_{}",
        chrono::Utc::now().timestamp_millis()
    ));
    fs::create_dir_all(&trash).map_err(|e| about(&trash, e))?;
    for item in entries(volume)? {
        if item != ".snap" && !item.as_bytes().starts_with(b".snap_trash") {
            let _ = fs::rename(volume.join(&item), trash.join(&item));
        }
    }
    // A failed restore returns here and leaves the displaced files in the trash directory.
    copy_items(&target, volume, &saved)?;
    let (latency, in_time, shown) = latency(start);
    remove_tree(&trash);
    let result = dict([
        ("status", Json::Str("rolled_back".into())),
        ("snapshot_name", Json::Str(name.into())),
        ("volume_path", shown_path(volume)),
        ("rollback_latency_ms", latency),
        ("meets_latency_sla", in_time),
    ]);
    Ok((result, format!("Rolled back to '{name}' in {shown}ms")))
}

/// Snapshot names in name order, which is the order pruning removes them in.
fn names(snaps: &Path) -> Outcome<Vec<OsString>> {
    if !snaps.exists() {
        return Ok(Vec::new());
    }
    let mut names = entries(snaps)?;
    names.retain(|name| !name.as_bytes().starts_with(b".") && snaps.join(name).is_dir());
    names.sort_unstable();
    Ok(names)
}

fn meta_path(snaps: &Path, name: &OsString) -> PathBuf {
    let mut file = OsString::from(".");
    file.push(name);
    file.push(".meta.json");
    snaps.join(file)
}

fn list(volume: &Path) -> Outcome<Vec<Json>> {
    let snaps = volume.join(".snap");
    let row = |name: &OsString| {
        let meta = fs::read_to_string(meta_path(&snaps, name))
            .ok()
            .and_then(|text| Json::parse(&text).ok())
            .unwrap_or(Json::Null);
        let field = |key, default| meta.get(key).cloned().unwrap_or(default);
        dict([
            ("name", Json::Str(name.to_string_lossy().into())),
            ("path", shown_path(&snaps.join(name))),
            ("created_at", field("created_at", Json::Str(String::new()))),
            (
                "creation_latency_ms",
                field("creation_latency_ms", Json::Float(0.0)),
            ),
        ])
    };
    Ok(names(&snaps)?.iter().map(row).collect())
}

fn prune(volume: &Path, [hourly, daily, weekly]: [i64; 3]) -> Outcome<(Json, String)> {
    let snaps = volume.join(".snap");
    let found = names(&snaps)?;
    let keep = usize::try_from(hourly.max(daily.saturating_add(weekly))).unwrap_or(0);
    let excess = &found[..found.len().saturating_sub(keep)];
    for name in excess {
        remove_tree(&snaps.join(name));
        let _ = fs::remove_file(meta_path(&snaps, name));
    }
    let (pruned, remaining) = (excess.len() as i64, names(&snaps)?.len() as i64);
    let mut rows = vec![
        ("pruned".to_owned(), Json::Int(pruned)),
        ("remaining".to_owned(), Json::Int(remaining)),
    ];
    if snaps.exists() {
        let policy = dict([
            ("keep_hourly", Json::Int(hourly)),
            ("keep_daily", Json::Int(daily)),
            ("keep_weekly", Json::Int(weekly)),
        ]);
        rows.push(("retention_policy".to_owned(), policy));
    }
    let text = format!("Pruned {pruned} snapshots, {remaining} remaining");
    Ok((Json::Dict(rows), text))
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn shown_path(path: &Path) -> Json {
    Json::Str(path.to_string_lossy().into())
}

/// Milliseconds since `start`, whether they meet the 10 ms target, and their text.
fn latency(start: Instant) -> (Json, Json, String) {
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let shown = format!("{ms:.3}");
    (
        Json::Float(shown.parse().unwrap_or(ms)),
        Json::Bool(ms < 10.0),
        shown,
    )
}

fn about(path: &Path, error: impl Display) -> String {
    format!("{}: {error}", path.display())
}

fn entries(dir: &Path) -> Result<Vec<OsString>, String> {
    fs::read_dir(dir)
        .and_then(|rows| rows.map(|row| row.map(|r| r.file_name())).collect())
        .map_err(|e| about(dir, e))
}

/// Removes all it can and skips the rest. A symlink in place of `dir` is left alone, with its target.
fn remove_tree(dir: &Path) {
    let held = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir);
    if let Ok(held) = held {
        // Through the open directory, so that swapping a parent for a symlink cannot redirect it.
        let inside = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
        for item in entries(&inside).unwrap_or_default() {
            let path = inside.join(item);
            if fs::remove_file(&path).is_err() {
                remove_tree(&path);
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

/// Copies the named items, following a symlink at this level only; stops at the first item that fails.
fn copy_items(from: &Path, to: &Path, items: &[OsString]) -> Result<(), String> {
    for item in items {
        let named = from.join(item);
        let source = fs::canonicalize(&named).map_err(|e| about(&named, e))?;
        let mut failed = Vec::new();
        if source.is_dir() {
            copy_tree(&source, &to.join(item), &mut failed);
        } else if let Err(error) = copy_file(&source, &to.join(item)) {
            failed.push(about(&named, error));
        }
        if !failed.is_empty() {
            return Err(failed.join("; "));
        }
    }
    Ok(())
}

/// Copies everything it can and records what it could not.
fn copy_tree(from: &Path, to: &Path, failed: &mut Vec<String>) {
    let items = match entries(from) {
        Ok(items) => items,
        Err(error) => return failed.push(error),
    };
    if let Err(error) = fs::create_dir(to) {
        return failed.push(about(to, error));
    }
    for item in items {
        let (source, copy) = (from.join(&item), to.join(&item));
        let done = fs::symlink_metadata(&source).and_then(|meta| {
            if meta.is_dir() {
                copy_tree(&source, &copy, failed);
                Ok(())
            } else if meta.is_symlink() {
                std::os::unix::fs::symlink(fs::read_link(&source)?, &copy)?;
                copy_metadata(&source, &copy)
            } else {
                copy_file(&source, &copy)
            }
        });
        if let Err(error) = done {
            failed.push(about(&source, error));
        }
    }
    if let Err(error) = copy_metadata(from, to) {
        failed.push(about(from, error));
    }
}

fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    // Opening a FIFO would block.
    if !fs::metadata(from)?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut source = fs::File::open(from)?;
    let mut copy = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(to)?;
    io::copy(&mut source, &mut copy)?;
    copy_metadata(from, to)
}

/// Times, extended attributes and mode of `from` itself. The mode is last: a read-only file takes no attributes.
fn copy_metadata(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    let (source, copy) = (
        CString::new(from.as_os_str().as_bytes())?,
        CString::new(to.as_os_str().as_bytes())?,
    );
    let time = |tv_sec, tv_nsec| libc::timespec { tv_sec, tv_nsec };
    let times = [
        time(meta.atime(), meta.atime_nsec()),
        time(meta.mtime(), meta.mtime_nsec()),
    ];
    // SAFETY: the path is NUL-terminated and `times` holds the two entries the call reads.
    let set = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            copy.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    copy_attributes(&source, &copy)?;
    if meta.is_symlink() {
        return Ok(());
    }
    fs::set_permissions(to, meta.permissions())
}

fn copy_attributes(from: &CString, to: &CString) -> io::Result<()> {
    const UNSUPPORTED: [i32; 3] = [libc::ENOTSUP, libc::ENODATA, libc::EINVAL];
    const REFUSED: [i32; 2] = [libc::EPERM, libc::EACCES];
    let failure = |allowed: &[i32]| {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(code) if UNSUPPORTED.contains(&code) || allowed.contains(&code) => Ok(()),
            _ => Err(error),
        }
    };
    // SAFETY: a zero size only asks how long the list is.
    let size = unsafe { libc::llistxattr(from.as_ptr(), std::ptr::null_mut(), 0) };
    if size == 0 {
        return Ok(());
    }
    // The kernel's limit for one list and for one value.
    let (mut list, mut value) = (vec![0_u8; 65536], vec![0_u8; 65536]);
    // SAFETY: the pointer and length describe `list`.
    let size = unsafe { libc::llistxattr(from.as_ptr(), list.as_mut_ptr().cast(), list.len()) };
    let Ok(size) = usize::try_from(size) else {
        return failure(&[]);
    };
    for name in list[..size].split_inclusive(|byte| *byte == 0) {
        let name = name.as_ptr().cast();
        // SAFETY: each name keeps its NUL; the kernel writes and then reads at most `value.len()` bytes.
        let done = unsafe {
            let got = libc::lgetxattr(from.as_ptr(), name, value.as_mut_ptr().cast(), value.len());
            got >= 0
                && libc::lsetxattr(to.as_ptr(), name, value.as_ptr().cast(), got as usize, 0) == 0
        };
        if !done {
            failure(&REFUSED)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn call(args: &[&str]) -> Outcome<String> {
        let args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        let action = ACTIONS.iter().find(|a| a.0 == args[0]).unwrap();
        perform(&parse(action.0, action.1, &args[1..])?.unwrap())
    }

    fn sorted(dir: &Path) -> Vec<OsString> {
        let mut names = entries(dir).unwrap();
        names.sort();
        names
    }

    #[test]
    fn a_volume_is_snapshotted_rolled_back_listed_and_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let (root, volume) = (dir.path(), dir.path().to_str().unwrap());
        let snaps = root.join(".snap");
        for (action, want) in [
            ("list", "[]"),
            ("prune", "{\n  \"pruned\": 0,\n  \"remaining\": 0\n}"),
        ] {
            let shown = call(&[action, volume, "--json"]).unwrap();
            assert_eq!(shown, want, "{action} without snapshots");
        }

        // A rollback restores content, mode, times and attributes.
        fs::create_dir(root.join("d")).unwrap();
        let file = root.join("d/x");
        fs::write(&file, "old").unwrap();
        let (path, key) = (
            CString::new(file.as_os_str().as_bytes()).unwrap(),
            c"user.k".as_ptr(),
        );
        // Not every filesystem takes attributes.
        let tagged =
            unsafe { libc::lsetxattr(path.as_ptr(), key, c"v".as_ptr().cast(), 1, 0) } == 0;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        symlink("nowhere", root.join("d/dangling")).unwrap();
        symlink("d/x", root.join("top")).unwrap();
        let state = || {
            let meta = fs::metadata(&file).unwrap();
            let text = fs::read_to_string(&file).unwrap();
            (text, meta.mode(), meta.mtime(), meta.mtime_nsec())
        };
        let before = state();
        for name in 0..30 {
            fs::write(root.join(format!("d/{name}")), "kept").unwrap();
        }
        // One slow run on a busy machine says nothing, so the fastest of five is held to the target.
        let fastest = |action: &str, latency: &str| {
            let run = |n: u8| {
                let name = format!("s{n}");
                let shown = call(&[action, volume, "--name", &name, "--json"]).unwrap();
                let shown = Json::parse(&shown).unwrap();
                let Some(Json::Float(ms)) = shown.get(latency) else {
                    panic!("no {latency}: {shown:?}")
                };
                let in_time = shown.get("meets_latency_sla");
                assert_eq!(in_time, Some(&Json::Bool(*ms < 10.0)), "{action} {ms}");
                *ms
            };
            let best = (1..=5).map(run).fold(f64::MAX, f64::min);
            assert!(best < 10.0, "{action} took {best} ms");
        };
        fastest("create", "creation_latency_ms");
        fs::remove_file(root.join("d/7")).unwrap();
        fs::remove_file(&file).unwrap();
        fs::write(&file, "new").unwrap();
        fs::write(root.join("extra"), "").unwrap();
        let shown = call(&["rollback", volume, "--name=s1", "--json"]).unwrap();
        let shown = Json::parse(&shown).unwrap();
        assert_eq!(
            shown.get("status").and_then(Json::as_str),
            Some("rolled_back")
        );
        assert_eq!(state(), before);
        assert_eq!(fs::read_to_string(root.join("d/7")).unwrap(), "kept");
        fastest("rollback", "rollback_latency_ms");
        assert_eq!(state(), before);
        assert_eq!(
            fs::read_link(root.join("d/dangling")).unwrap(),
            Path::new("nowhere")
        );
        // The top level follows links.
        assert!(!root.join("top").is_symlink());
        if tagged {
            let mut value = [0_u8; 4];
            let got = unsafe { libc::lgetxattr(path.as_ptr(), key, value.as_mut_ptr().cast(), 4) };
            assert_eq!((got, value[0]), (1, b'v'));
        }
        assert_eq!(sorted(root), [".snap", "d", "top"]);

        // Failures are reported and keep the data.
        fs::write(snaps.join("file"), "").unwrap();
        symlink("none", root.join("dangling")).unwrap();
        let absent = format!("{volume}/none");
        for (args, want) in [
            (
                ["rollback", volume, "--name", "ghost"],
                format!("Snapshot 'ghost' not found at {volume}/.snap/ghost"),
            ),
            (
                ["rollback", volume, "--name", "file"],
                format!("{volume}/.snap/file: Not a directory (os error 20)"),
            ),
            (
                ["create", &absent, "--name", "s"],
                format!("Target volume path does not exist: {absent}"),
            ),
            (
                ["create", volume, "--name", "s"],
                format!("{volume}/dangling: No such file or directory (os error 2)"),
            ),
        ] {
            assert_eq!(call(&args).unwrap_err().to_string(), want, "{args:?}");
        }
        assert_eq!(sorted(root), [".snap", "d", "dangling", "top"]);
        assert!(!snaps.join(".s.meta.json").exists());

        fs::remove_dir_all(&snaps).unwrap();
        for (name, meta) in [
            ("p1", r#"{"created_at": "then"}"#),
            ("p2", "{bad"),
            ("p3", r#"{"created_at": null}"#),
        ] {
            fs::create_dir_all(snaps.join(name)).unwrap();
            fs::write(snaps.join(format!(".{name}.meta.json")), meta).unwrap();
        }
        fs::create_dir(snaps.join("p1/deep")).unwrap();
        symlink(root, snaps.join("p1/deep/out")).unwrap();
        symlink(root, snaps.join("a-link")).unwrap();
        assert_eq!(
            call(&["list", volume]).unwrap(),
            format!("[mios-ceph-snap] Found 4 snapshots for {volume}:\n  - a-link (created: )\n  - p1 (created: then)\n  - p2 (created: )\n  - p3 (created: None)")
        );
        let keep_one = ["--hourly", "-1", "--daily=1", "--weekly", "0"];
        assert_eq!(
            call(&[&["prune", volume][..], &keep_one].concat()).unwrap(),
            "[mios-ceph-snap] Pruned 3 snapshots, 2 remaining"
        );
        assert_eq!(sorted(&snaps), [".p3.meta.json", "a-link", "p3"]);
        fs::remove_file(snaps.join("a-link")).unwrap();
        for name in 0..25 {
            fs::create_dir(snaps.join(format!("q{name}"))).unwrap();
        }
        let day = ["--hourly", "12", "--daily", "7", "--weekly", "4"];
        assert_eq!(
            call(&[&["prune", volume][..], &day].concat()).unwrap(),
            "[mios-ceph-snap] Pruned 14 snapshots, 12 remaining"
        );
    }

    #[test]
    fn the_command_line_is_checked() {
        for (args, status) in [
            (&["bogus"][..], 2),
            (&["rollback", "v"], 2),
            (&["create", "v", "extra"], 2),
            (&["create", "v", "--name", "--json"], 2),
            (&["prune", "v", "--hourly", "x"], 2),
            (&["prune", "v", "--h", "1"], 2),
            (&["prune", "--help"], 0),
            (&[], 1),
        ] {
            let args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
            assert_eq!(main(&args), status, "{args:?}");
        }
        let args = ["v", "--na=two words"].map(str::to_owned);
        let request = parse("create", ACTIONS[0].1, &args).unwrap().unwrap();
        assert_eq!(request.name.as_deref(), Some("two words"));
    }
}
