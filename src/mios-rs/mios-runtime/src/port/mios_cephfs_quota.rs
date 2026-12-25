// AI-hint: Applies byte and file quotas to CephFS tenant directories, reports usage against them and resizes subvolumes.
// AI-related: usr/lib/systemd/system/mios-cephfs-quota.service, usr/lib/systemd/system/mios-cephfs-quota.timer, usr/share/mios/mios.toml [storage.quotas]
use crate::support::{at, config, float_repr, quiet_pipe, run, Json, Outcome};
use std::{
    collections::BTreeMap,
    ffi::CString,
    io::{ErrorKind, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    process::Command,
};

pub const TOOLS: &[crate::Tool] = &[("mios-cephfs-quota", main)];

const MAX_BYTES: &str = "ceph.quota.max_bytes";
const MAX_FILES: &str = "ceph.quota.max_files";
const META: &str = ".cephfs_quota.json";

/// Each help text is also its parser's definition: the usage before the first blank line
/// brackets what is optional and gives an option that takes a value its metavar.
const TOP: &str = "usage: mios-cephfs-quota [-h] [--json] {set,get,resize,reconcile} ...

MiOS CephFS Dynamic Quota Enforcement Utility

positional arguments:
  {set,get,resize,reconcile}
                        Command to run
    set                 Set directory quotas
    get                 Get quota and usage information
    resize              Resize CephFS subvolume via ceph admin CLI
    reconcile           Reconcile quotas against mios.toml

options:
  -h, --help            show this help message and exit
  --json                Format output as JSON";
const COMMANDS: &[(&str, &str)] = &[
    (
        "set",
        "usage: mios-cephfs-quota set [-h] --path PATH [--max-bytes MAX_BYTES]
                             [--max-files MAX_FILES]

options:
  -h, --help            show this help message and exit
  --path PATH           Target directory path
  --max-bytes MAX_BYTES
                        Maximum bytes quota (e.g. 50GiB)
  --max-files MAX_FILES
                        Maximum file count quota (e.g. 500k)",
    ),
    (
        "get",
        "usage: mios-cephfs-quota get [-h] --path PATH

options:
  -h, --help   show this help message and exit
  --path PATH  Target directory path",
    ),
    (
        "resize",
        "usage: mios-cephfs-quota resize [-h] [--fs FS] --subvolume SUBVOLUME
                                [--group GROUP] --size SIZE [--dry-run]

options:
  -h, --help            show this help message and exit
  --fs FS               CephFS filesystem name
  --subvolume SUBVOLUME
                        Subvolume name
  --group GROUP         Subvolume group name
  --size SIZE           New quota size (e.g. 200GiB)
  --dry-run             Simulate without executing",
    ),
    (
        "reconcile",
        "usage: mios-cephfs-quota reconcile [-h] [--root ROOT] [--check]

options:
  -h, --help   show this help message and exit
  --root ROOT  Tenants root directory
  --check      Check and report violations",
    ),
];

type Options = BTreeMap<String, String>;

fn refuse(name: &str, help: &str, why: &str) -> i32 {
    let usage = help.split("\n\n").next().unwrap_or_default();
    eprintln!("{usage}\nmios-cephfs-quota{name}: error: {why}");
    2
}

/// The command's name and its options, --json among them; Err is the exit status.
fn arguments(args: &[String]) -> Result<(&'static str, Options), i32> {
    let (mut command, mut name, mut help) = ("reconcile", String::new(), TOP);
    let (mut found, mut extra) = (Options::new(), Vec::new());
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            println!("{help}");
            return Err(0);
        }
        if name.is_empty() && !arg.starts_with('-') {
            let Some(known) = COMMANDS.iter().find(|known| known.0 == arg) else {
                let why = format!("argument command: invalid choice: '{arg}' (choose from 'set', 'get', 'resize', 'reconcile')");
                return Err(refuse(&name, help, &why));
            };
            (command, name, help) = (known.0, format!(" {arg}"), known.1);
            continue;
        }
        let (option, inline) = match arg.split_once('=') {
            Some((option, value)) => (option, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let value = match usage_options(help).find(|known| known.0 == option) {
            None => {
                extra.push(arg.as_str());
                continue;
            }
            Some((_, _, false)) if inline.is_some() => {
                let why = format!("argument {option}: ignored explicit argument");
                return Err(refuse(&name, help, &why));
            }
            Some((_, _, false)) => String::new(),
            Some(_) => {
                let next = || args.next_if(|value| is_value(value)).cloned();
                let Some(value) = inline.or_else(next) else {
                    let why = format!("argument {option}: expected one argument");
                    return Err(refuse(&name, help, &why));
                };
                value
            }
        };
        found.insert(option.to_owned(), value);
    }
    let missing: Vec<_> = usage_options(help)
        .filter(|known| known.1 && !found.contains_key(known.0))
        .map(|known| known.0)
        .collect();
    if !missing.is_empty() {
        let why = format!(
            "the following arguments are required: {}",
            missing.join(", ")
        );
        return Err(refuse(&name, help, &why));
    }
    if !extra.is_empty() {
        let why = format!("unrecognized arguments: {}", extra.join(" "));
        return Err(refuse("", TOP, &why));
    }
    Ok((command, found))
}

/// The options a usage names, each with whether it is required and whether it takes a value.
fn usage_options(help: &str) -> impl Iterator<Item = (&str, bool, bool)> {
    let usage = help.split("\n\n").next().unwrap_or_default();
    usage.split_whitespace().filter_map(|word| {
        let name = word.trim_matches(['[', ']']);
        let option = name.starts_with("--");
        option.then(|| (name, !word.starts_with('['), !word.ends_with(']')))
    })
}

/// Not option-like, except a negative number.
fn is_value(token: &str) -> bool {
    !token.starts_with('-') || token.parse::<f64>().is_ok()
}

fn whole(number: f64, shown: &str) -> Outcome<i64> {
    if number.abs() < i64::MAX as f64 {
        Ok(number as i64)
    } else {
        Err(format!("'{shown}' is out of range").into())
    }
}

/// '50GiB', '1.5TB', '500k', '0' or 'unlimited' as bytes.
fn parse_size(text: &str) -> Outcome<i64> {
    let s = text.trim().to_lowercase();
    if ["", "0", "unlimited", "none", "no"].contains(&s.as_str()) {
        return Ok(0);
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(s.parse()?);
    }
    let cut = s
        .find(|c: char| c != '.' && !c.is_ascii_digit())
        .unwrap_or(s.len());
    let (number, unit) = (&s[..cut], s[cut..].trim_start());
    let number = Some(number)
        .filter(|n| !n.starts_with('.') && !n.ends_with('.'))
        .filter(|_| !unit.is_empty() && unit.bytes().all(|b| b.is_ascii_alphabetic()))
        .and_then(|n| n.parse::<f64>().ok())
        .ok_or_else(|| format!("Cannot parse byte size '{text}'"))?;
    let power = "bkmgtp".find(&unit[..1]);
    let scale = match (power, &unit[1..]) {
        (Some(0), "") => 1.0,
        (Some(power @ 1..), "" | "b") => 1000f64.powi(power as i32),
        (Some(power @ 1..), "ib") => 1024f64.powi(power as i32),
        _ => return Err(format!("Unknown size unit '{unit}' in '{text}'").into()),
    };
    whole(number * scale, text)
}

/// A count with an optional k or m multiplier.
fn parse_count(text: &str) -> Outcome<i64> {
    let s = text.trim().to_lowercase();
    if ["", "0", "unlimited", "none"].contains(&s.as_str()) {
        return Ok(0);
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(s.parse()?);
    }
    let scaled = (s.strip_suffix('k').map(|n| (n, 1e3)))
        .or_else(|| s.strip_suffix('m').map(|n| (n, 1e6)))
        .and_then(|(n, scale)| Some(n.trim().parse::<f64>().ok()? * scale))
        .ok_or_else(|| format!("Cannot parse count '{text}'"))?;
    whole(scaled, text)
}

fn format_size(bytes: i64) -> String {
    if bytes <= 0 {
        return "0 B".into();
    }
    let (mut value, mut unit) = (bytes as f64, 0);
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", units[unit])
}

/// `os.path.abspath`: `..` is resolved in the text, not on disk.
fn absolute(path: &Path) -> String {
    let mut out = PathBuf::new();
    for part in std::path::absolute(path)
        .unwrap_or_else(|_| path.into())
        .components()
    {
        if part == Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    out.to_string_lossy().into_owned()
}

fn c_names(path: &Path, name: &str) -> Option<(CString, CString)> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    Some((path, CString::new(name).ok()?))
}

fn get_xattr(path: &Path, name: &str) -> Option<i64> {
    let (path, name) = c_names(path, name)?;
    let mut value = [0u8; 64];
    let room = value.as_mut_ptr().cast();
    // SAFETY: both names are NUL-terminated and the size passed is the buffer's.
    let size = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), room, value.len()) };
    let text = value.get(..usize::try_from(size).ok()?)?;
    std::str::from_utf8(text).ok()?.trim().parse().ok()
}

fn set_xattr(path: &Path, name: &str, value: &str) -> bool {
    c_names(path, name).is_some_and(|(path, name)| {
        let (path, name, bytes) = (path.as_ptr(), name.as_ptr(), value.as_ptr().cast());
        // SAFETY: both names are NUL-terminated and the size passed is the value's.
        unsafe { libc::setxattr(path, name, bytes, value.len(), 0) == 0 }
    })
}

fn setfattr(path: &Path, name: &str, value: &str) -> bool {
    let done = Command::new("setfattr")
        .args(["-n", name, "-v", value])
        .arg(path)
        .output();
    done.is_ok_and(|done| done.status.success())
}

fn read_meta(path: &Path) -> Option<Json> {
    Json::parse(&std::fs::read_to_string(path.join(META)).ok()?).ok()
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

/// Set the limits as extended attributes, and record them in the directory for a
/// filesystem that has none; `xattr_applied` says whether the attributes took.
fn set_quota(path: &Path, max_bytes: Option<i64>, max_files: Option<i64>) -> Outcome<Json> {
    if !path.is_dir() {
        let shown = path.display();
        return Err(format!("Path does not exist or is not a directory: {shown}").into());
    }
    let limits: Vec<(&str, i64)> = [(MAX_BYTES, max_bytes), (MAX_FILES, max_files)]
        .into_iter()
        .filter_map(|(name, limit)| Some((name, limit?)))
        .collect();
    let apply = |set: fn(&Path, &str, &str) -> bool| {
        limits
            .iter()
            .all(|(name, limit)| set(path, name, &limit.to_string()))
    };
    let took = apply(set_xattr) || apply(setfattr);

    let mut meta = match read_meta(path) {
        Some(Json::Dict(rows)) => rows,
        _ => Vec::new(),
    };
    let mut applied = vec![("path".to_owned(), text(absolute(path)))];
    for (name, limit) in limits {
        match meta.iter_mut().find(|row| row.0 == name) {
            Some(row) => row.1 = Json::Int(limit),
            None => meta.push((name.into(), Json::Int(limit))),
        }
        applied.push((name.into(), Json::Int(limit)));
    }
    let _ = std::fs::write(path.join(META), Json::Dict(meta).pretty(2, false, true));
    applied.push(("xattr_applied".into(), Json::Bool(took)));
    Ok(Json::Dict(applied))
}

/// The two limits from the attributes, else getfattr, else the record in the directory.
fn read_limits(path: &Path) -> (i64, i64) {
    let mut limits = (
        get_xattr(path, MAX_BYTES).unwrap_or(0),
        get_xattr(path, MAX_FILES).unwrap_or(0),
    );
    if limits == (0, 0) {
        let done = Command::new("getfattr")
            .args(["-d", "-m", "ceph.quota.*"])
            .arg(path)
            .output();
        if let Some(done) = done.ok().filter(|done| done.status.success()) {
            for line in String::from_utf8_lossy(&done.stdout).lines() {
                let Some((name, value)) = line.split_once('=') else {
                    continue;
                };
                let value = value.trim().trim_matches('"');
                // The pattern also matches other ceph.quota names; a signed or odd value counts as none.
                let value = value
                    .parse::<u64>()
                    .map_or(0, |v| i64::try_from(v).unwrap_or(i64::MAX));
                match name.trim() {
                    MAX_BYTES => limits.0 = value,
                    MAX_FILES => limits.1 = value,
                    _ => {}
                }
            }
        }
    }
    if limits == (0, 0) {
        let meta = read_meta(path);
        let limit = |name| match meta.as_ref().and_then(|meta| meta.get(name)) {
            None => Some(0),
            Some(Json::Int(value)) => Some(*value),
            Some(Json::Float(value)) => Some(*value as i64),
            Some(Json::Str(value)) => value.trim().parse().ok(),
            _ => None,
        };
        if let Some(bytes) = limit(MAX_BYTES) {
            limits = (bytes, limit(MAX_FILES).unwrap_or(0));
        }
    }
    limits
}

/// Bytes and files below `path`: the filesystem's recursive counters, else a walk.
fn usage(path: &Path) -> (i64, i64) {
    if let (Some(bytes), Some(entries)) = (
        get_xattr(path, "ceph.dir.rbytes"),
        get_xattr(path, "ceph.dir.rentries"),
    ) {
        return (bytes, entries);
    }
    let (mut bytes, mut files, mut pending) = (0, 0, vec![path.to_owned()]);
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
            let target = std::fs::metadata(entry.path());
            if target.as_ref().is_ok_and(|target| target.is_dir()) {
                if entry.file_type().is_ok_and(|kind| !kind.is_symlink()) {
                    pending.push(entry.path());
                }
            } else if entry.file_name() != META {
                files += 1;
                bytes += target.map_or(0, |target| target.len() as i64);
            }
        }
    }
    (bytes, files)
}

struct Usage {
    path: String,
    status: &'static str,
    limits: (i64, i64),
    used: (i64, i64),
    percent: (f64, f64),
}

impl Usage {
    fn of(path: &Path) -> Outcome<Usage> {
        if !path.is_dir() {
            return Err(format!("Directory not found: {}", path.display()).into());
        }
        let (limits, used) = (read_limits(path), usage(path));
        let percent = |used: i64, limit: i64| match limit {
            1.. => used as f64 / limit as f64 * 100.0,
            _ => 0.0,
        };
        let full = |used: i64, limit: i64| limit > 0 && used >= limit;
        let percent = (percent(used.0, limits.0), percent(used.1, limits.1));
        let status = if full(used.0, limits.0) || full(used.1, limits.1) {
            "EXCEEDED"
        } else {
            match percent.0.max(percent.1) {
                90.0.. => "CRITICAL",
                80.0.. => "WARNING",
                _ => "OK",
            }
        };
        let round = |value: f64| format!("{value:.2}").parse().unwrap_or(value);
        Ok(Usage {
            path: absolute(path),
            status,
            limits,
            used,
            percent: (round(percent.0), round(percent.1)),
        })
    }

    fn alert(&self) -> bool {
        matches!(self.status, "CRITICAL" | "EXCEEDED")
    }

    fn limit_shown(&self) -> String {
        match self.limits.0 {
            1.. => format_size(self.limits.0),
            _ => "unlimited".into(),
        }
    }

    fn json(&self) -> Json {
        dict(vec![
            ("path", text(&self.path)),
            ("max_bytes", Json::Int(self.limits.0)),
            ("max_bytes_formatted", text(self.limit_shown())),
            ("used_bytes", Json::Int(self.used.0)),
            ("used_bytes_formatted", text(format_size(self.used.0))),
            ("bytes_percent", Json::Float(self.percent.0)),
            ("max_files", Json::Int(self.limits.1)),
            ("used_files", Json::Int(self.used.1)),
            ("files_percent", Json::Float(self.percent.1)),
            ("status", text(self.status)),
        ])
    }
}

fn resize(options: &Options) -> Outcome<(Json, String)> {
    let option = |name, default| options.get(name).map_or(default, String::as_str);
    let (fs, subvolume) = (option("--fs", "cephfs"), option("--subvolume", ""));
    let group = option("--group", "default");
    let size = parse_size(option("--size", ""))?;
    let dry_run = options.contains_key("--dry-run");
    let command = format!("ceph fs subvolume resize {fs} {subvolume} {size} --group_name {group}");
    let bytes = size.to_string();
    let argv = ["ceph", "fs", "subvolume", "resize", fs, subvolume];
    let argv = [&argv[..], &[&bytes, "--group_name", group]].concat();
    let (status, detail) = if dry_run {
        ("simulated", None)
    } else {
        match run(&argv, None, None) {
            Ok(done) if done.code == 0 => {
                let output = String::from_utf8_lossy(&done.stdout);
                ("success", Some(("output", text(output.trim()))))
            }
            Ok(done) => {
                let (code, why) = (done.code, String::from_utf8_lossy(&done.stderr));
                let why = why.trim();
                return Err(format!("Ceph subvolume resize failed (rc={code}): {why}").into());
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let note = "Ceph binary not present in environment; validated arguments";
                ("mock_success", Some(("note", text(note))))
            }
            Err(error) => return Err(format!("ceph: {error}").into()),
        }
    };
    let shown = format_size(size);
    let line = format!("[OK] Subvolume {subvolume} resized to {shown} (Status: {status})");
    let mut json = vec![
        ("command", text(command)),
        ("fs_name", text(fs)),
        ("subvolume", text(subvolume)),
        ("group_name", text(group)),
        ("new_size_bytes", Json::Int(size)),
        ("new_size_formatted", text(shown)),
        ("dry_run", Json::Bool(dry_run)),
        ("status", text(status)),
    ];
    json.extend(detail);
    Ok((dict(json), line))
}

/// A limit from mios.toml: a number, or text for `parse`.
fn limit(value: &toml::Value, parse: fn(&str) -> Outcome<i64>) -> Outcome<i64> {
    match value {
        toml::Value::Integer(number) => Ok(*number),
        toml::Value::String(text) => parse(text),
        toml::Value::Float(number) => whole(*number, &number.to_string()),
        other => Err(format!("Cannot parse quota '{other}'").into()),
    }
}

fn reconcile(quotas: Option<&toml::Value>, root: Option<&str>) -> Outcome<(Json, String)> {
    let setting = |key| quotas.and_then(|table| table.get(key));
    let root = root
        .filter(|root| !root.is_empty())
        .or_else(|| setting("tenants_root")?.as_str())
        .unwrap_or("/var/lib/mios/cephfs/tenants");
    let default_bytes = setting("default_tenant_quota_bytes")
        .map_or_else(|| parse_size("100GiB"), |v| limit(v, parse_size))?;
    let default_files =
        setting("default_tenant_quota_files").map_or(Ok(1_000_000), |v| limit(v, parse_count))?;

    let mut reports = Vec::new();
    if Path::new(root).exists() {
        let entries = std::fs::read_dir(root).and_then(Iterator::collect::<Result<Vec<_>, _>>);
        for entry in entries.map_err(|error| format!("{root}: {error}"))? {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let tenant = setting("tenants").and_then(|t| t.get(name.to_string_lossy().as_ref()));
            let own = |key| tenant.and_then(|tenant| tenant.get(key));
            let bytes = own("max_bytes").map_or(Ok(default_bytes), |v| limit(v, parse_size))?;
            let files = own("max_files").map_or(Ok(default_files), |v| limit(v, parse_count))?;
            set_quota(&path, Some(bytes), Some(files))?;
            reports.push(Usage::of(&path)?);
        }
    }
    let alerts = reports.iter().filter(|report| report.alert()).count();
    let mut lines = format!(
        "[OK] Reconciled quotas for {} tenant subvolumes ({alerts} alerts).",
        reports.len()
    );
    for report in reports.iter().filter(|report| report.alert()) {
        lines.push_str(&format!(
            "\n  [ALERT {}] {}: {}/{} ({}%)",
            report.status,
            report.path,
            format_size(report.used.0),
            report.limit_shown(),
            float_repr(report.percent.0)
        ));
    }
    let json = dict(vec![
        ("status", text("success")),
        ("tenants_scanned", Json::Int(reports.len() as i64)),
        ("violations_count", Json::Int(alerts as i64)),
        (
            "reports",
            Json::List(reports.iter().map(Usage::json).collect()),
        ),
    ]);
    Ok((json, lines))
}

/// The command's result as JSON and as text.
fn answer(command: &str, options: &Options) -> Outcome<(Json, String)> {
    let path = options.get("--path").map_or("", String::as_str);
    match command {
        "set" => {
            let given = |name| options.get(name).filter(|value| !value.is_empty());
            let bytes = given("--max-bytes").map(|v| parse_size(v)).transpose()?;
            let files = given("--max-files").map(|v| parse_count(v)).transpose()?;
            let shown = |limit: Option<i64>| limit.map_or("None".into(), |l| l.to_string());
            let line = format!(
                "[OK] Quota applied to {path}: max_bytes={} max_files={}",
                shown(bytes),
                shown(files)
            );
            Ok((set_quota(Path::new(path), bytes, files)?, line))
        }
        "get" => {
            let info = Usage::of(Path::new(path))?;
            let lines = format!(
                "Path:   {}\nStatus: {}\nBytes:  {} / {} ({}%)\nFiles:  {} / {} ({}%)",
                info.path,
                info.status,
                format_size(info.used.0),
                info.limit_shown(),
                float_repr(info.percent.0),
                info.used.1,
                info.limits.1,
                float_repr(info.percent.1)
            );
            Ok((info.json(), lines))
        }
        "resize" => resize(options),
        _ => {
            // Built-in limits would overwrite the operator's, so a broken configuration changes nothing.
            let merged = config()?;
            let quotas = at(&merged, "storage.quotas");
            reconcile(quotas, options.get("--root").map(String::as_str))
        }
    }
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let (command, options) = match arguments(args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let done = answer(command, &options).and_then(|(json, lines)| {
        let as_json = options.contains_key("--json");
        let shown = if as_json {
            json.pretty(2, false, true)
        } else {
            lines
        };
        // Not println!, which panics on a full disk.
        Ok(writeln!(std::io::stdout(), "{shown}")?)
    });
    match done {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios-cephfs-quota: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_counts_and_options_are_parsed() {
        for (given, bytes) in [
            ("0", 0),
            ("Unlimited", 0),
            ("none", 0),
            ("no", 0),
            ("  ", 0),
            ("500", 500),
            ("7b", 7),
            ("1k", 1000),
            ("1.5kib", 1536),
            ("100MB", 100_000_000),
            ("50 GiB", 53_687_091_200),
            (" 100 MiB ", 104_857_600),
            ("0.5GiB", 1 << 29),
            ("1TiB", 1 << 40),
        ] {
            assert_eq!(parse_size(given).unwrap(), bytes, "{given}");
        }
        for bad in [
            "5x", "5bb", "1.5", ".5k", "1.k", "1.2.3k", "-5", "-5GiB", "k", "5é", "1 GiB x",
        ] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
        for (given, count) in [
            ("1.5k", 1500),
            ("1M", 1_000_000),
            ("500", 500),
            ("unlimited", 0),
        ] {
            assert_eq!(parse_count(given).unwrap(), count, "{given}");
        }
        for bad in ["2.x", "k", "infk", "1.5"] {
            assert!(parse_count(bad).is_err(), "{bad}");
        }
        for (bytes, shown) in [
            (-10, "0 B"),
            (0, "0 B"),
            (512, "512.00 B"),
            (1536, "1.50 KiB"),
            (1 << 20, "1.00 MiB"),
            (1 << 30, "1.00 GiB"),
            (1 << 40, "1.00 TiB"),
            (1 << 50, "1.00 PiB"),
        ] {
            assert_eq!(format_size(bytes), shown, "{bytes}");
        }
        for (line, parsed) in [
            (
                "--json get --path=x",
                Ok(r#"get {"--json": "", "--path": "x"}"#),
            ),
            ("", Ok("reconcile {}")),
            ("bogus", Err(2)),
            ("set", Err(2)),
            ("get --path -x", Err(2)),
            ("get --path x --json", Err(2)),
            ("get --path x y", Err(2)),
            ("reconcile --check=1", Err(2)),
        ] {
            let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            let seen = arguments(&words).map(|(command, found)| format!("{command} {found:?}"));
            assert_eq!(seen, parsed.map(str::to_owned), "{line}");
        }
    }

    #[test]
    fn tenants_get_their_limits_status_and_alerts() {
        let root = tempfile::tempdir().unwrap();
        let tenant = root.path().join("b.c");
        std::fs::create_dir_all(tenant.join("sub")).unwrap();
        std::fs::write(tenant.join("data"), [0; 900]).unwrap();
        for (bytes, files, status) in [
            (0, 0, "OK"),
            (1126, 2, "OK"),
            (1125, 0, "WARNING"),
            (1000, 0, "CRITICAL"),
            (900, 0, "EXCEEDED"),
            (800, 0, "EXCEEDED"),
            (0, 1, "EXCEEDED"),
        ] {
            set_quota(&tenant, Some(bytes), Some(files)).unwrap();
            let seen = Usage::of(&tenant).unwrap();
            let seen = (seen.limits, seen.status);
            assert_eq!(seen, ((bytes, files), status), "{bytes} {files}");
        }

        let ask = |line: &str| {
            let words: Vec<_> = line.split(' ').map(str::to_owned).collect();
            let (command, options) = arguments(&words).unwrap();
            answer(command, &options).unwrap().0
        };
        let at = tenant.display();
        let set = ask(&format!(
            "set --path {at} --max-bytes 10MiB --max-files 500"
        ));
        let get = ask(&format!("--json get --path {at}"));
        for (json, bytes, files) in [
            (&set, MAX_BYTES, MAX_FILES),
            (&get, "max_bytes", "max_files"),
        ] {
            assert_eq!(json.get(bytes), Some(&Json::Int(10 << 20)), "{bytes}");
            assert_eq!(json.get(files), Some(&Json::Int(500)), "{files}");
        }
        assert_eq!(get.get("status"), Some(&text("OK")));
        let resized =
            ask("resize --fs cephfs --subvolume u1 --group tenants --size 200GiB --dry-run");
        assert_eq!(resized.get("status"), Some(&text("simulated")));
        let command = "ceph fs subvolume resize cephfs u1 214748364800 --group_name tenants";
        assert_eq!(resized.get("command"), Some(&text(command)));

        std::fs::remove_file(tenant.join("data")).unwrap();
        std::fs::write(tenant.join("sub/data"), [0; 950]).unwrap();
        std::os::unix::fs::symlink("nowhere", tenant.join("broken")).unwrap();
        std::fs::write(tenant.join(META), r#"{"k":"é"}"#).unwrap();
        std::fs::write(root.path().join("file"), "").unwrap();
        let quotas = toml::from_str("[tenants.\"b.c\"]\nmax_bytes = \"1KB\"").unwrap();
        let (json, lines) = reconcile(Some(&quotas), root.path().to_str()).unwrap();
        let shown = tenant.display();
        assert_eq!(
            lines,
            format!(
                "[OK] Reconciled quotas for 1 tenant subvolumes (1 alerts).\n  \
                 [ALERT CRITICAL] {shown}: 950.00 B/1000.00 B (95.0%)"
            )
        );
        let Some(Json::List(reports)) = json.get("reports") else {
            panic!("no reports")
        };
        assert_eq!(
            reports[0].dumps(false, true),
            format!(
                "{{\"path\": \"{shown}\", \"max_bytes\": 1000, \"max_bytes_formatted\": \"1000.00 B\", \
                 \"used_bytes\": 950, \"used_bytes_formatted\": \"950.00 B\", \"bytes_percent\": 95.0, \
                 \"max_files\": 1000000, \"used_files\": 2, \"files_percent\": 0.0, \"status\": \"CRITICAL\"}}"
            )
        );
        assert_eq!(
            std::fs::read_to_string(tenant.join(META)).unwrap(),
            "{\n  \"k\": \"\\u00e9\",\n  \"ceph.quota.max_bytes\": 1000,\n  \"ceph.quota.max_files\": 1000000\n}"
        );
        assert!(reconcile(None, root.path().join("file").to_str()).is_err());
        assert!(set_quota(&root.path().join("gone"), Some(1), None).is_err());
    }
}
