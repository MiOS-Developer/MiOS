// AI-hint: Runs SQL scripts on SQLite files other programs own, reading without creating or changing any file beside them.
// AI-related: src/mios-rs/mios-runtime/src/shared/mios_owui_accounts.rs, src/mios-rs/mios-runtime/src/port/mios_daemon.rs
use crate::support::{Json, Outcome};
use rusqlite::{
    backup::Backup, config::DbConfig, fallible_iterator::FallibleIterator, types::ValueRef, Batch,
    Connection, Error, ErrorCode, OpenFlags,
};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Closing any descriptor of a file drops every lock this process has on it, so one database is open at a time.
static ONE: Mutex<()> = Mutex::new(());

pub struct Sqlite<'a> {
    pub path: &'a Path,
    /// How long to wait for another program's lock.
    pub wait: Duration,
    /// When to give up a script that still runs.
    pub limit: Option<Duration>,
}

impl Sqlite<'_> {
    /// The rows of every statement of `script`, each an object. Nothing is written or created, not even the
    /// shared memory of a write-ahead log.
    pub fn read(&self, script: &str) -> Outcome<Vec<Json>> {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        self.view(|db| rows(db, script))
    }

    /// As `read`, on a database that is there and may change. The first error ends the script and undoes its
    /// open transaction.
    pub fn write(&self, script: &str) -> Outcome<Vec<Json>> {
        self.run(OpenFlags::SQLITE_OPEN_READ_WRITE, script)
    }

    /// As `write`, making the database when there is none.
    pub fn create(&self, script: &str) -> Outcome<Vec<Json>> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
        self.run(flags, script)
    }

    /// One consistent state of the database, while others write, into the empty file `target`.
    pub fn copy_to(&self, target: &Path) -> Outcome<()> {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        self.view(|db| {
            File::options().write(true).truncate(true).open(target)?;
            let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let mut copy = Connection::open_with_flags(target, flags).map_err(said)?;
            let backup = Backup::new(db, &mut copy).map_err(said)?;
            // The steps wait for a lock themselves, for as long as `wait` says.
            let pause = Duration::from_millis(20);
            let end = Instant::now() + self.wait;
            loop {
                use rusqlite::backup::StepResult::{Busy, Done, Locked};
                match backup.step(-1).map_err(said)? {
                    Done => break,
                    Busy | Locked if Instant::now() > end => {
                        return Err("database is locked".into())
                    }
                    _ => std::thread::sleep(pause),
                }
            }
            drop(backup);
            copy.close().map_err(|(_, error)| said(error))?;
            Ok(File::open(target)?.sync_all()?)
        })
    }

    fn run(&self, flags: OpenFlags, script: &str) -> Outcome<Vec<Json>> {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let path = if self.path == Path::new(":memory:") {
            self.path.to_owned()
        } else {
            std::path::absolute(self.path)?
        };
        rows(&self.open(&path, flags)?, script)
    }

    fn open(&self, path: &Path, flags: OpenFlags) -> Outcome<Connection> {
        let flags = flags | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut db = Connection::open_with_flags(path, flags).map_err(said)?;
        db.busy_timeout(self.wait).map_err(said)?;
        // The bundled build turns this on; the owners of these files run without it.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, false)
            .map_err(said)?;
        if let Some(limit) = self.limit {
            let end = Instant::now() + limit;
            db.progress_handler(10_000, Some(move || Instant::now() > end))
                .map_err(said)?;
        }
        Ok(db)
    }

    /// Calls `work` with a connection that leaves every file as it is.
    fn view<T>(&self, work: impl Fn(&Connection) -> Outcome<T>) -> Outcome<T> {
        let path = std::path::absolute(self.path)?;
        for _ in 0..5 {
            let mut head = Vec::new();
            let file = File::open(&path).map_err(|_| "unable to open database file")?;
            file.take(20).read_to_end(&mut head)?;
            let logs = head.starts_with(b"SQLite format 3\0") && head.get(19) == Some(&2);
            let read_only = OpenFlags::SQLITE_OPEN_READ_ONLY;
            let uri = |how: &str| {
                let flags = read_only | OpenFlags::SQLITE_OPEN_URI;
                self.open(Path::new(&format!("file:{}?{how}", escaped(&path))), flags)
            };
            if !logs {
                return work(&self.open(&path, read_only)?);
            }
            if beside(&path, "-shm").exists() {
                return work(&uri("mode=ro&readonly_shm=1")?);
            }
            // Nobody has the database open, and SQLite would make the shared memory file to read it. What a writer
            // that starts meanwhile may spoil is read again.
            let before = versions(&path);
            let done = if before[1].is_some_and(|log| log.0 > 0) {
                let private = tempfile::tempdir()?;
                let copy = private.path().join("db");
                fs::copy(&path, &copy)?;
                fs::copy(beside(&path, "-wal"), beside(&copy, "-wal"))?;
                work(&self.open(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?)
            } else {
                uri("mode=ro&immutable=1").and_then(|db| work(&db))
            };
            if before == versions(&path) && !beside(&path, "-shm").exists() {
                return done;
            }
        }
        Err("the database keeps changing".into())
    }
}

/// Length, time of change and inode of the database and of its write-ahead log.
fn versions(path: &Path) -> [Option<(u64, i64, i64, u64)>; 2] {
    [path.to_owned(), beside(path, "-wal")].map(|path| {
        let of = fs::metadata(path).ok()?;
        Some((of.len(), of.mtime(), of.mtime_nsec(), of.ino()))
    })
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn escaped(path: &Path) -> String {
    let one = |byte: &u8| match byte {
        b'/' | b'.' | b'-' | b'_' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => {
            char::from(*byte).to_string()
        }
        byte => format!("%{byte:02X}"),
    };
    path.as_os_str().as_bytes().iter().map(one).collect()
}

fn rows(db: &Connection, script: &str) -> Outcome<Vec<Json>> {
    let mut found = Vec::new();
    let mut batch = Batch::new(db, script);
    while let Some(mut statement) = batch.next().map_err(said)? {
        let names: Vec<_> =
            (statement.column_names().iter().map(|name| name.to_string())).collect();
        let mut rows = statement.raw_query();
        while let Some(row) = rows.next().map_err(said)? {
            let cell = |(i, name): (usize, &String)| Ok((name.clone(), json(row.get_ref(i)?)));
            let cells: Result<_, Error> = names.iter().enumerate().map(cell).collect();
            found.push(Json::Dict(cells.map_err(said)?));
        }
    }
    Ok(found)
}

fn json(value: ValueRef) -> Json {
    match value {
        ValueRef::Null => Json::Null,
        ValueRef::Integer(n) => Json::Int(n),
        ValueRef::Real(n) => Json::Float(n),
        ValueRef::Text(text) | ValueRef::Blob(text) => {
            Json::Str(String::from_utf8_lossy(text).into_owned())
        }
    }
}

/// The first column of each row as text, "" for NULL.
pub fn first(rows: &[Json]) -> Vec<String> {
    let text = |row: &Json| match row {
        Json::Dict(cells) => match cells.first() {
            Some((_, Json::Str(text))) => text.clone(),
            Some((_, Json::Null)) | None => String::new(),
            Some((_, other)) => other.dumps(false, false),
        },
        _ => String::new(),
    };
    rows.iter().map(text).collect()
}

/// SQLite's own words, without the statement: that may hold a secret.
fn said(error: Error) -> String {
    let missing = "unable to open database file";
    match error {
        Error::SqliteFailure(code, _) if code.code == ErrorCode::CannotOpen => missing.into(),
        Error::SqliteFailure(_, Some(text)) => text,
        Error::SqlInputError { msg, .. } => msg,
        Error::SqliteFailure(code, None) => code.to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn at(path: &Path) -> Sqlite<'_> {
        Sqlite {
            path,
            wait: Duration::from_millis(100),
            limit: None,
        }
    }

    /// Every file of a directory: its bytes, inode and time of change.
    fn files(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u64, i64, i64)> {
        let one = |entry: std::io::Result<fs::DirEntry>| {
            let path = entry.unwrap().path();
            let of = fs::metadata(&path).unwrap();
            let state = (
                fs::read(&path).unwrap(),
                of.ino(),
                of.mtime(),
                of.mtime_nsec(),
            );
            (path, state)
        };
        fs::read_dir(dir).unwrap().map(one).collect()
    }

    fn said(done: Outcome<Vec<Json>>) -> String {
        done.unwrap_err().to_string()
    }

    const ALL: &str = "SELECT a FROM t ORDER BY a;";

    #[test]
    fn scripts_give_their_rows_and_undo_what_an_error_leaves_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a ?#%é.db");
        let db = at(&path);
        assert_eq!(said(db.write("SELECT 1;")), "unable to open database file");
        assert_eq!(said(db.read("SELECT 1;")), "unable to open database file");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        db.create("CREATE TABLE t(a, b);\nINSERT INTO t VALUES(1, 'x;\ny'), (NULL, 2.5);")
            .unwrap();
        let rows = db
            .read("SELECT a, b FROM t;\n-- done\nSELECT count(*) AS n FROM t")
            .unwrap();
        assert_eq!(
            Json::List(rows.clone()).dumps(false, false),
            "[{\"a\": 1, \"b\": \"x;\\ny\"}, {\"a\": null, \"b\": 2.5}, {\"n\": 2}]"
        );
        assert_eq!(first(&rows), ["1", "", "2"]);
        let broken = "BEGIN; DELETE FROM t; SELECT secret FROM t; COMMIT;";
        assert_eq!(said(db.write(broken)), "no such column: secret");
        assert_eq!(first(&db.read("SELECT count(*) FROM t").unwrap()), ["2"]);
        assert_eq!(
            said(db.read("DELETE FROM t;")),
            "attempt to write a readonly database"
        );
        assert_eq!(first(&db.write("PRAGMA foreign_keys;").unwrap()), ["0"]);
        let endless =
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i FROM n) SELECT count(*) FROM n;";
        let hurried = Sqlite {
            limit: Some(Duration::from_millis(50)),
            ..at(&path)
        };
        assert_eq!(said(hurried.read(endless)), "interrupted");
    }

    #[test]
    fn reading_leaves_every_file_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = at(&path);
        db.create("PRAGMA journal_mode=WAL; CREATE TABLE t(a); INSERT INTO t VALUES(1);")
            .unwrap();
        let unchanged = |expected: &[&str]| {
            let before = files(dir.path());
            assert_eq!(first(&db.read(ALL).unwrap()), expected);
            let copy = tempfile::NamedTempFile::new().unwrap();
            db.copy_to(copy.path()).unwrap();
            assert_eq!(first(&at(copy.path()).read(ALL).unwrap()), expected);
            assert_eq!(files(dir.path()), before);
            before.len()
        };
        // Closed cleanly: the database alone.
        assert_eq!(unchanged(&["1"]), 1);
        // Another program has it open, with rows only its log holds, and is in the middle of a write.
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA wal_autocheckpoint=0; INSERT INTO t VALUES(2); BEGIN IMMEDIATE; INSERT INTO t VALUES(3);")
            .unwrap();
        assert_eq!(unchanged(&["1", "2"]), 3);
        assert_eq!(said(db.write("DELETE FROM t;")), "database is locked");
        writer.execute_batch("COMMIT;").unwrap();
        // That program died: its log is left, with or without the shared memory.
        let crashed = dir.path().join("crashed");
        fs::create_dir(&crashed).unwrap();
        for name in ["db", "db-wal", "db-shm"] {
            fs::copy(dir.path().join(name), crashed.join(name)).unwrap();
        }
        let path = crashed.join("db");
        for name in ["db-shm", "none"] {
            let before = files(&crashed);
            assert_eq!(first(&at(&path).read(ALL).unwrap()), ["1", "2", "3"]);
            assert_eq!(files(&crashed), before);
            let _ = fs::remove_file(crashed.join(name));
        }
    }

    #[test]
    fn a_locked_or_damaged_database_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = at(&path);
        db.create("CREATE TABLE t(a); INSERT INTO t VALUES(1);")
            .unwrap();
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        assert_eq!(said(db.read(ALL)), "database is locked");
        drop(writer);
        let mut bytes = fs::read(&path).unwrap();
        bytes[4096..].fill(0xff);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(said(db.read(ALL)), "database disk image is malformed");
        fs::write(&path, "no database at all, only text").unwrap();
        assert_eq!(said(db.read(ALL)), "file is not a database");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
}
