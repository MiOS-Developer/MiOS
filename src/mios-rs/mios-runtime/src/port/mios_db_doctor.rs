// AI-hint: Checks SQLite files and the PostgreSQL cluster for corruption and repairs them, reindexing before any page-level recovery.
// AI-related: usr/lib/greenboot/check/wanted.d/55-mios-db-check.sh, src/mios-rs/mios-runtime/src/support.rs
use crate::support::{float_repr, quiet_pipe, run, Finished, Json, Outcome};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-db-doctor.py", main)];

const HEADER: &[u8; 16] = b"SQLite format 3\0";
/// Read in place of the user's sqliterc, whose output would make a sound database look corrupt.
const NO_RC: &str = "/dev/null";
/// Python's sqlite3 module stands in on an image without the sqlite3 command: PATH MODE WAIT SQL.
const SQLITE_MODULE: &str = r#"
import json, os, sqlite3, sys, urllib.parse
path, mode, wait, sql = sys.argv[1:]
try:
    if mode == "ro":
        path = "file:" + urllib.parse.quote(os.fsencode(path)) + "?mode=ro"
    rows = sqlite3.connect(path, timeout=int(wait) / 1000, uri=mode == "ro").execute(sql).fetchall()
except sqlite3.Error as why:
    sys.exit(str(why))
print(json.dumps([{"row": row[0]} for row in rows]))
"#;
const USAGE: &str = "usage: mios-db-doctor.py [-h] [--check] [--repair]
                         [--db-type {sqlite,postgres,all}]
                         [--sqlite-path [SQLITE_PATH ...]]
                         [--pg-data-dir PG_DATA_DIR] [--pg-host PG_HOST]
                         [--pg-port PG_PORT] [--pg-db PG_DB] [--json] [--mock]
";
const HELP: &str = "
MiOS Database Corruption Detector & Automated Repair Engine

options:
  -h, --help            show this help message and exit
  --check               Check database integrity (default)
  --repair              Execute automated non-destructive repair
  --db-type {sqlite,postgres,all}
                        Target database type (default: all)
  --sqlite-path [SQLITE_PATH ...]
                        Explicit SQLite database files or search directories
  --pg-data-dir PG_DATA_DIR
                        PostgreSQL data directory
  --pg-host PG_HOST     PostgreSQL host
  --pg-port PG_PORT     PostgreSQL port
  --pg-db PG_DB         PostgreSQL database
  --json                Output report in JSON format
  --mock                Mock execution mode for CI / tests
";
const OPTIONS: [&str; 11] = [
    "--help",
    "--check",
    "--repair",
    "--db-type",
    "--sqlite-path",
    "--pg-data-dir",
    "--pg-host",
    "--pg-port",
    "--pg-db",
    "--json",
    "--mock",
];
const AMCHECK: &str = "
CREATE EXTENSION IF NOT EXISTS amcheck;
SELECT c.relname, bt_index_check(c.oid, true)
FROM pg_index i
JOIN pg_class c ON c.oid = i.indexrelid
JOIN pg_am a ON a.oid = c.relam
WHERE a.amname = 'btree' AND c.relnamespace = 'public'::regnamespace;
";

type Row = Vec<(String, Json)>;

struct Doctor {
    repair: bool,
    json: bool,
    mock: bool,
    db_type: String,
    sqlite_paths: Vec<String>,
    pg_data_dir: String,
    pg_host: String,
    pg_port: i64,
    pg_db: String,
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let port = std::env::var("MIOS_PORTS_PGVECTOR_INTERNAL").unwrap_or_else(|_| "5432".into());
    let Some(port) = integer(&port) else {
        eprintln!("[mios-db-doctor] FATAL ERROR: MIOS_PORTS_PGVECTOR_INTERNAL is not a number");
        return 1;
    };
    let doctor = match parse(args, port) {
        Ok(Some(doctor)) => doctor,
        Ok(None) => {
            print!("{USAGE}{HELP}");
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}mios-db-doctor.py: error: {why}");
            return 2;
        }
    };
    match doctor.diagnose() {
        Ok((report, healthy)) => {
            let shown = if doctor.json {
                report.pretty(2, false, true) + "\n"
            } else {
                summary(&report)
            };
            if let Err(why) = std::io::stdout().write_all(shown.as_bytes()) {
                eprintln!("[mios-db-doctor] FATAL ERROR: {why}");
                return 1;
            }
            i32::from(!healthy)
        }
        Err(why) => {
            eprintln!("[mios-db-doctor] FATAL ERROR: {why}");
            1
        }
    }
}

/// None when help was asked for.
fn parse(args: &[String], pg_port: i64) -> Result<Option<Doctor>, String> {
    let mut doctor = Doctor {
        repair: false,
        json: false,
        mock: false,
        db_type: "all".into(),
        sqlite_paths: Vec::new(),
        pg_data_dir: "/var/lib/mios/pgvector".into(),
        pg_host: "127.0.0.1".into(),
        pg_port,
        pg_db: "mios".into(),
    };
    let mut unknown = Vec::new();
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        let (typed, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let mut near = OPTIONS
            .into_iter()
            .filter(|option| typed.len() > 2 && option.starts_with(typed));
        let name = match (near.next(), near.next()) {
            _ if typed == "-h" => "--help",
            (Some(name), None) => name,
            _ => {
                unknown.push(arg.as_str());
                continue;
            }
        };
        if name == "--sqlite-path" {
            doctor.sqlite_paths = match inline {
                Some(path) => vec![path],
                None => {
                    std::iter::from_fn(|| rest.next_if(|next| is_value(next)).cloned()).collect()
                }
            };
            continue;
        }
        if let "--help" | "--check" | "--repair" | "--json" | "--mock" = name {
            if let Some(value) = inline {
                return Err(format!(
                    "argument {name}: ignored explicit argument '{value}'"
                ));
            }
            match name {
                "--help" => return Ok(None),
                "--repair" => doctor.repair = true,
                "--json" => doctor.json = true,
                "--mock" => doctor.mock = true,
                _ => {}
            }
            continue;
        }
        let value = inline
            .or_else(|| rest.next_if(|next| is_value(next)).cloned())
            .ok_or_else(|| format!("argument {name}: expected one argument"))?;
        match name {
            "--db-type" if !["sqlite", "postgres", "all"].contains(&value.as_str()) => {
                return Err(format!("argument --db-type: invalid choice: '{value}' (choose from 'sqlite', 'postgres', 'all')"));
            }
            "--db-type" => doctor.db_type = value,
            "--pg-data-dir" => doctor.pg_data_dir = value,
            "--pg-host" => doctor.pg_host = value,
            "--pg-port" => {
                doctor.pg_port = integer(&value)
                    .ok_or_else(|| format!("argument --pg-port: invalid int value: '{value}'"))?
            }
            _ => doctor.pg_db = value,
        }
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    if doctor.sqlite_paths.is_empty() {
        doctor.sqlite_paths = vec!["/var/lib/mios".into(), "/etc/mios".into()];
    }
    Ok(Some(doctor))
}

/// A decimal as Python's int() reads it, single underscores between digits included.
fn integer(text: &str) -> Option<i64> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.split('_').any(str::is_empty) {
        return None;
    }
    text.replace('_', "").parse().ok()
}

/// Whether argparse reads `arg` as a value: a lone dash and negative numbers are not options.
fn is_value(arg: &str) -> bool {
    arg.strip_prefix('-').is_none_or(|rest| {
        rest.is_empty()
            || (rest.contains(|c: char| c.is_ascii_digit())
                && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
                && rest.matches('.').count() < 2
                && !rest.ends_with('.'))
    })
}

impl Doctor {
    /// The report, and whether every store is healthy or repaired.
    fn diagnose(&self) -> Outcome<(Json, bool)> {
        let start = Instant::now();
        let mut stores = Vec::new();
        if self.db_type != "postgres" {
            let found = self.find_sqlite();
            // Without its tool a sound database must not be reported, or repaired, as corrupt.
            if !found.is_empty() && !self.mock {
                sqlite(Path::new(":memory:"), false, "SELECT 1;")?;
            }
            for path in &found {
                stores.push(Json::Dict(if self.repair {
                    self.repair_sqlite(path)?
                } else {
                    self.check_sqlite(path)
                }));
            }
        }
        let postgres = match (self.db_type.as_str(), self.repair) {
            ("sqlite", _) => Json::Null,
            (_, true) => Json::Dict(self.repair_postgres()?),
            (_, false) => Json::Dict(self.check_postgres()?),
        };
        let healthy = stores
            .iter()
            .chain([&postgres])
            .filter_map(|store| store.get("status")?.as_str())
            .all(|status| matches!(status, "healthy" | "repaired"));
        let report = Json::Dict(vec![
            ("timestamp".into(), now()),
            field("mode", if self.repair { "repair" } else { "check" }),
            field("db_type", &self.db_type),
            field(
                "overall_status",
                if healthy { "healthy" } else { "corrupt" },
            ),
            ("sqlite_databases".into(), Json::List(stores)),
            ("postgres".into(), postgres),
            ("total_elapsed_ms".into(), millis(start)),
        ]);
        Ok((report, healthy))
    }

    fn find_sqlite(&self) -> Vec<PathBuf> {
        if self.mock {
            return vec![
                "/var/lib/mios/kanban.sqlite".into(),
                "/var/lib/mios/telemetry.db".into(),
            ];
        }
        let mut found = Vec::new();
        for path in &self.sqlite_paths {
            let path = absolute(path);
            if path.is_dir() {
                walk(&path, &mut found);
            } else if is_sqlite(&path) {
                found.push(path);
            }
        }
        found.sort();
        found.dedup();
        found
    }

    fn check_sqlite(&self, path: &Path) -> Row {
        let start = Instant::now();
        let mut errors = Vec::new();
        let mut verdicts = ["unknown"; 2];
        for (index, pragma) in ["quick_check", "integrity_check"].into_iter().enumerate() {
            let rows = if self.mock {
                Ok(vec!["ok".into()])
            } else {
                sqlite(path, true, &format!("PRAGMA {pragma};"))
            };
            match rows {
                Ok(rows) => {
                    let sound = rows.first().is_some_and(|row| row == "ok");
                    verdicts[index] = if sound { "ok" } else { "fail" };
                    if !sound {
                        errors.extend(rows.into_iter().filter(|row| row != "ok"));
                    }
                }
                Err(why) => {
                    errors.push(format!("Connection/query error: {why}"));
                    verdicts[1] = "error";
                    break;
                }
            }
        }
        let healthy = errors.is_empty() && verdicts[1] == "ok";
        vec![
            field("path", &path.to_string_lossy()),
            field("type", "sqlite"),
            field("status", if healthy { "healthy" } else { "corrupt" }),
            ("errors".into(), texts(errors)),
            field("quick_check", verdicts[0]),
            field("integrity_check", verdicts[1]),
            ("elapsed_ms".into(), millis(start)),
        ]
    }

    /// A healthy database is never written to; any other is copied aside before the first write.
    fn repair_sqlite(&self, path: &Path) -> Outcome<Row> {
        let start = Instant::now();
        let check = Json::Dict(self.check_sqlite(path));
        let mut row = vec![
            field("path", &path.to_string_lossy()),
            field("type", "sqlite"),
        ];
        if healthy(&check) {
            row.extend([
                field("action", "none_needed"),
                field("status", "healthy"),
                field(
                    "message",
                    "Database is healthy; skipping repair to preserve data integrity.",
                ),
                ("elapsed_ms".into(), millis(start)),
            ]);
            return Ok(row);
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let backup = beside(path, &format!(".corrupt_backup_{stamp}"));
        fs::copy(path, &backup)
            .map_err(|why| format!("cannot copy to {}: {why}", backup.display()))?;
        let meta = fs::metadata(path)?;
        let times = fs::FileTimes::new()
            .set_accessed(meta.accessed()?)
            .set_modified(meta.modified()?);
        // A read-only handle is enough for the owner, and the copy may itself be read-only.
        fs::File::open(&backup)?.set_times(times)?;

        let sound = || healthy(&Json::Dict(self.check_sqlite(path)));
        let action = if ["REINDEX;", "VACUUM;"]
            .iter()
            .all(|sql| sqlite(path, false, sql).is_ok())
            && sound()
        {
            Some("reindex_and_vacuum")
        } else if recover(&backup, path).is_ok_and(|moved| moved) && sound() {
            Some("sqlite_recover_dump")
        } else {
            None
        };
        row.extend([
            field("action", action.unwrap_or("non_destructive")),
            field("status", outcome(action.is_some())),
            field("backup_path", &backup.to_string_lossy()),
            (
                "initial_errors".into(),
                check.get("errors").cloned().unwrap_or(Json::Null),
            ),
            ("repaired_at".into(), now()),
            ("elapsed_ms".into(), millis(start)),
        ]);
        Ok(row)
    }

    fn psql(&self, sql: &str) -> Outcome<Option<Finished>> {
        let port = self.pg_port.to_string();
        tool(&[
            "psql",
            "-h",
            &self.pg_host,
            "-p",
            &port,
            "-U",
            "postgres",
            "-d",
            &self.pg_db,
            "-c",
            sql,
        ])
    }

    fn check_postgres(&self) -> Outcome<Row> {
        let start = Instant::now();
        let mut errors = Vec::new();
        let mut blocks = 0;
        if !self.mock {
            if Path::new(&self.pg_data_dir).exists() {
                let done = tool(&["pg_checksums", "-c", "-D", &self.pg_data_dir])?;
                if let Some(done) = done.filter(|done| done.code != 0) {
                    let why = Some(text(&done.stderr)).filter(|why| !why.is_empty());
                    errors.push(format!(
                        "pg_checksums failed: {}",
                        why.unwrap_or_else(|| text(&done.stdout))
                    ));
                    blocks = 1;
                }
            }
            if let Some(done) = self.psql(AMCHECK)?.filter(|done| done.code != 0) {
                let why = text(&done.stderr);
                // A server that is not running yet is not a corrupt one.
                if !why.contains("Connection refused") {
                    errors.push(format!("amcheck error: {why}"));
                }
            }
        }
        let status = if errors.is_empty() {
            "healthy"
        } else {
            "corrupt"
        };
        let mut row = vec![
            field("target", &self.pg_data_dir),
            field("type", "postgres"),
            field("status", status),
        ];
        if self.mock {
            row.push(("checksums_enabled".into(), Json::Bool(true)));
        }
        row.extend([
            ("corrupted_blocks".into(), Json::Int(blocks)),
            ("errors".into(), texts(errors)),
            ("elapsed_ms".into(), millis(start)),
        ]);
        Ok(row)
    }

    fn repair_postgres(&self) -> Outcome<Row> {
        let start = Instant::now();
        let mut row = vec![
            field("target", &self.pg_data_dir),
            field("type", "postgres"),
            field("action", "reindex_database"),
        ];
        if self.mock {
            row.push(field("status", "repaired"));
        } else {
            let done = self
                .psql("REINDEX DATABASE mios;")?
                .ok_or("psql binary not found on PATH")?;
            row.push(field("status", outcome(done.code == 0)));
            let why = (done.code != 0).then(|| Json::Str(text(&done.stderr)));
            row.push(("error".into(), why.unwrap_or(Json::Null)));
        }
        row.extend([
            ("repaired_at".into(), now()),
            ("elapsed_ms".into(), millis(start)),
        ]);
        Ok(row)
    }
}

/// None when PATH has no such program.
fn tool(argv: &[&str]) -> Outcome<Option<Finished>> {
    installed(run(argv, None, None))
}

/// As `tool`, for arguments that may hold a file name that is not UTF-8.
fn output(program: &str, args: &[&OsStr]) -> Outcome<Option<Output>> {
    installed(Command::new(program).args(args).output())
}

fn installed<T>(done: std::io::Result<T>) -> Outcome<Option<T>> {
    match done {
        Ok(done) => Ok(Some(done)),
        Err(why)
            if matches!(
                why.kind(),
                ErrorKind::NotFound | ErrorKind::PermissionDenied
            ) =>
        {
            Ok(None)
        }
        Err(why) => Err(why.into()),
    }
}

/// The first column of every row `sql` returns.
fn sqlite(path: &Path, read_only: bool, sql: &str) -> Outcome<Vec<String>> {
    let (flag, mode, wait) = if read_only {
        ("-readonly", "ro", "5000")
    } else {
        ("-batch", "rw", "10000")
    };
    let timeout = format!(".timeout {wait}");
    let path = path.as_os_str();
    let command = ["-init", NO_RC, "-batch", flag, "-json", "-cmd", &timeout].map(OsStr::new);
    let module = ["-I", "-c", SQLITE_MODULE].map(OsStr::new);
    let rest = [path, mode.as_ref(), wait.as_ref(), sql.as_ref()];
    let done = match output("sqlite3", &[&command[..], &[path, sql.as_ref()]].concat())? {
        Some(done) => done,
        None => output("python3", &[&module[..], &rest].concat())?
            .ok_or("neither sqlite3 nor python3 found on PATH")?,
    };
    if !done.status.success() {
        return Err(text(&done.stderr).into());
    }
    let shown = text(&done.stdout);
    if shown.is_empty() {
        return Ok(Vec::new());
    }
    let Json::List(rows) = Json::parse(&shown)? else {
        return Err("sqlite3 did not print a list of rows".into());
    };
    Ok(rows
        .into_iter()
        .filter_map(|row| match row {
            Json::Dict(cells) => cells.into_iter().next()?.1.as_str().map(str::to_owned),
            _ => None,
        })
        .collect())
}

/// Rebuild what can be read of `backup` and move it over `path`; false when nothing was recovered.
fn recover(backup: &Path, path: &Path) -> Outcome<bool> {
    let rebuilt = beside(path, ".recovered");
    let mut dump = Command::new("sqlite3")
        .args(["-init", NO_RC])
        .arg(backup)
        .arg(".recover")
        .stdout(Stdio::piped())
        .spawn()?;
    let sql = dump.stdout.take().map_or_else(Stdio::null, Stdio::from);
    let loaded = Command::new("sqlite3")
        .args(["-init", NO_RC])
        .arg(&rebuilt)
        .stdin(sql)
        .stdout(Stdio::null())
        .status();
    dump.wait()?;
    if !loaded?.success() || fs::metadata(&rebuilt)?.len() == 0 {
        return Ok(false);
    }
    fs::rename(&rebuilt, path)?;
    Ok(true)
}

/// `path` with `end` added to its name.
fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(end);
    name.into()
}

/// Unreadable directories are skipped and linked ones not entered; a linked file counts.
fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            walk(&path, found);
            continue;
        }
        let name = entry.file_name();
        if [".db", ".sqlite", ".sqlite3"]
            .iter()
            .any(|end| name.as_encoded_bytes().ends_with(end.as_bytes()))
            && is_sqlite(&path)
        {
            found.push(path);
        }
    }
}

fn is_sqlite(path: &Path) -> bool {
    let mut head = [0; HEADER.len()];
    path.is_file()
        && fs::File::open(path).is_ok_and(|mut file| file.read_exact(&mut head).is_ok())
        && head == *HEADER
}

fn absolute(path: &str) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in std::path::absolute(path).unwrap_or_default().components() {
        if part == Component::ParentDir {
            clean.pop();
        } else {
            clean.push(part);
        }
    }
    clean
}

fn healthy(check: &Json) -> bool {
    check.get("status").and_then(Json::as_str) == Some("healthy")
}

fn outcome(repaired: bool) -> &'static str {
    if repaired {
        "repaired"
    } else {
        "unrecoverable"
    }
}

fn field(name: &str, value: &str) -> (String, Json) {
    (name.into(), Json::Str(value.into()))
}

fn texts(rows: Vec<String>) -> Json {
    Json::List(rows.into_iter().map(Json::Str).collect())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

fn now() -> Json {
    Json::Str(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false))
}

fn millis(start: Instant) -> Json {
    Json::Float((start.elapsed().as_secs_f64() * 100_000.0).round() / 100.0)
}

fn summary(report: &Json) -> String {
    let show = |row: &Json, key: &str| match row.get(key) {
        Some(Json::Float(value)) => float_repr(*value),
        Some(Json::Str(value)) => value.clone(),
        _ => String::new(),
    };
    let stores = match report.get("sqlite_databases") {
        Some(Json::List(rows)) => rows.as_slice(),
        _ => &[],
    };
    let mut out = format!(
        "[mios-db-doctor] Mode: {} | Status: {}\n[mios-db-doctor] Checked {} SQLite databases:\n",
        show(report, "mode").to_uppercase(),
        show(report, "overall_status").to_uppercase(),
        stores.len()
    );
    let line = |row: &Json| format!("{} ({}ms)\n", show(row, "status"), show(row, "elapsed_ms"));
    for row in stores {
        out += &format!("  - {}: {}", show(row, "path"), line(row));
    }
    if let Some(row @ Json::Dict(_)) = report.get("postgres") {
        out += &format!(
            "[mios-db-doctor] Checked PostgreSQL ({}): {}",
            show(row, "target"),
            line(row)
        );
    }
    out + &format!(
        "[mios-db-doctor] Finished in {}ms\n",
        show(report, "total_elapsed_ms")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn doctor(args: &[&str]) -> Result<Option<Doctor>, String> {
        parse(
            &args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>(),
            5432,
        )
    }

    fn keys(row: &Json) -> Vec<&str> {
        match row {
            Json::Dict(rows) => rows.iter().map(|row| row.0.as_str()).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn arguments_follow_the_original() {
        let asked = doctor(&["--rep", "--sqlite-path", "a", "b", "--pg-port=9", "--json"])
            .unwrap()
            .unwrap();
        assert!(asked.repair && asked.json && !asked.mock);
        assert_eq!(
            (asked.sqlite_paths, asked.pg_port),
            (vec!["a".into(), "b".into()], 9)
        );
        assert_eq!(
            doctor(&["--sqlite-path"]).unwrap().unwrap().sqlite_paths,
            ["/var/lib/mios", "/etc/mios"]
        );
        assert!(doctor(&["-h"]).unwrap().is_none());
        for (args, why) in [
            (
                &["--db-type", "x"][..],
                "argument --db-type: invalid choice: 'x' (choose from 'sqlite', 'postgres', 'all')",
            ),
            (
                &["--pg-port", "z"],
                "argument --pg-port: invalid int value: 'z'",
            ),
            (&["--pg-port"], "argument --pg-port: expected one argument"),
            (
                &["--json=1"],
                "argument --json: ignored explicit argument '1'",
            ),
            (&["foo", "--bogus"], "unrecognized arguments: foo --bogus"),
        ] {
            assert_eq!(doctor(args).err().as_deref(), Some(why));
        }
    }

    #[test]
    fn ports_are_read_as_python_integers() {
        for (text, port) in [("1_0", 10), (" +5432 ", 5432), ("-1", -1), ("007", 7)] {
            assert_eq!(integer(text), Some(port), "{text}");
        }
        for text in ["", "_1", "1_", "1__0", "+_1", "+-1", "1.0"] {
            assert_eq!(integer(text), None, "{text}");
        }
    }

    #[test]
    fn a_dash_and_negative_numbers_are_values() {
        for arg in ["-", "-1", "-.5", "x", ""] {
            assert!(is_value(arg), "{arg}");
        }
        for arg in ["-h", "--json", "-1.", "-1.2.3", "--", "-1a"] {
            assert!(!is_value(arg), "{arg}");
        }
    }

    #[test]
    fn a_database_beyond_repair_is_backed_up_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.db");
        let mut body = HEADER.to_vec();
        body.extend([0xff; 200]);
        fs::write(&path, &body).unwrap();
        let row = Json::Dict(doctor(&[]).unwrap().unwrap().repair_sqlite(&path).unwrap());
        assert_eq!(
            row.get("status").and_then(Json::as_str),
            Some("unrecoverable")
        );
        let backup = row.get("backup_path").and_then(Json::as_str).unwrap();
        assert_eq!(fs::read(backup).unwrap(), body);
        assert_eq!(fs::read(&path).unwrap(), body);
    }

    #[test]
    fn mock_reports_keep_their_shape() {
        let (report, healthy) = doctor(&["--mock", "--repair"])
            .unwrap()
            .unwrap()
            .diagnose()
            .unwrap();
        assert!(healthy);
        assert_eq!(
            keys(&report),
            [
                "timestamp",
                "mode",
                "db_type",
                "overall_status",
                "sqlite_databases",
                "postgres",
                "total_elapsed_ms"
            ]
        );
        assert_eq!(
            keys(report.get("postgres").unwrap()),
            [
                "target",
                "type",
                "action",
                "status",
                "repaired_at",
                "elapsed_ms"
            ]
        );
        let shown = summary(&report);
        assert!(shown.starts_with(
            "[mios-db-doctor] Mode: REPAIR | Status: HEALTHY\n[mios-db-doctor] Checked 2 SQLite databases:\n  - /var/lib/mios/kanban.sqlite: healthy ("
        ));
    }

    #[test]
    fn only_real_sqlite_files_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        let mut body = HEADER.to_vec();
        body.extend([0; 84]);
        for name in ["b.db", "sub/a.sqlite3", "plain", "notes.txt"] {
            fs::write(root.join(name), &body).unwrap();
        }
        fs::write(root.join("junk.db"), [b'x'; 99]).unwrap();
        fs::write(root.join("empty.db"), b"").unwrap();
        let root = root.to_str().unwrap();
        let mut asked = doctor(&[]).unwrap().unwrap();
        asked.sqlite_paths = vec![
            root.into(),
            format!("{root}/sub/../b.db"),
            format!("{root}/plain"),
            format!("{root}/absent"),
        ];
        assert_eq!(
            asked.find_sqlite(),
            ["b.db", "plain", "sub/a.sqlite3"].map(|name| Path::new(root).join(name))
        );
    }

    #[test]
    fn a_sound_database_is_healthy_with_whichever_reader_is_installed() {
        if sqlite(Path::new(":memory:"), false, "SELECT 1;").is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for name in [&b"a b%41?#.db"[..], b"\xff.db"] {
            let path = dir.path().join(OsStr::from_bytes(name));
            sqlite(&path, false, "CREATE TABLE t(a);").unwrap();
            let mut asked = doctor(&["--db-type", "sqlite", "--repair"])
                .unwrap()
                .unwrap();
            asked.sqlite_paths = vec![dir.path().to_str().unwrap().into()];
            assert!(asked.find_sqlite().contains(&path));
            assert!(asked.diagnose().unwrap().1);
            assert!(sqlite(&path, true, "CREATE TABLE u(a);").is_err());
        }
    }

    #[test]
    fn a_database_that_cannot_be_read_is_corrupt() {
        let row = Json::Dict(
            doctor(&[])
                .unwrap()
                .unwrap()
                .check_sqlite(Path::new("/nonexistent/x.db")),
        );
        assert!(!healthy(&row));
        assert_eq!(
            row.get("quick_check").and_then(Json::as_str),
            Some("unknown")
        );
        assert_eq!(
            row.get("integrity_check").and_then(Json::as_str),
            Some("error")
        );
    }
}
