// AI-hint: Runs SQL scripts on SQLite files other programs own, reading without creating or changing any file beside them.
// AI-related: src/mios-rs/mios-runtime/src/shared/mios_owui_accounts.rs, src/mios-rs/mios-runtime/src/port/mios_daemon.rs
use crate::support::{Json, Outcome};
use rusqlite::{
    backup::Backup, config::DbConfig, fallible_iterator::FallibleIterator, ffi, types::ValueRef,
    Batch, Connection, Error, ErrorCode, OpenFlags,
};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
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
        // The log is beside the file itself, not beside a link to it. A pipe would be waited for.
        let path = fs::canonicalize(self.path).ok().filter(|p| p.is_file());
        let path = path.ok_or(MISSING)?;
        let end = Instant::now() + self.wait;
        loop {
            match self.look(&path, &work) {
                Ok(Some(found)) => return Ok(found),
                Ok(None) => {}
                // A program that has just opened the database makes the index of its log first.
                Err(why) if why.to_string() == UNREADY => {}
                Err(why) => return Err(why),
            }
            if Instant::now() > end {
                return Err("database is locked".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// One try of `view`; None when the files changed so that nothing can be said.
    fn look<T>(&self, path: &Path, work: impl Fn(&Connection) -> Outcome<T>) -> Outcome<Option<T>> {
        let file = File::open(path).map_err(|_| MISSING)?;
        let mut head = Vec::new();
        (&file).take(20).read_to_end(&mut head)?;
        let read_only = |how: &str| {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
            let uri = format!("file:{}?mode=ro{how}", escaped(path));
            work(&self.open(Path::new(&uri), flags)?)
        };
        let before = versions(path)?;
        // A page of 65536 bytes is written as 1. SQLite would take what is missing of a last page for zeros.
        let page = head.get(16..18).map_or(0, |size| match (size[0], size[1]) {
            (0, 1) => 65536,
            (high, low) => u64::from(high) << 8 | u64::from(low),
        });
        if head.starts_with(HEADER) && page > 0 && before[0].is_some_and(|of| of.0 % page != 0) {
            return Err("database disk image is malformed".into());
        }
        let done = if head.starts_with(HEADER) && head.get(19) == Some(&2) {
            // While SQLite's shared lock is held nobody who closes the database takes the files beside it away.
            if !share(&file)? {
                return Ok(None);
            }
            match versions(path)? {
                [_, Some(_), Some(_), _] => return read_only("&readonly_shm=1").map(Some),
                // SQLite would make the missing file to read these.
                [_, Some(log), None, _] if log.0 > 0 => self.apart(path, "-wal", &work),
                _ => read_only("&immutable=1"),
            }
        } else {
            match read_only("") {
                // A program died in the middle of a write, and only a writer may undo that in the file itself.
                Err(why) if why.to_string() == HALF_WRITTEN => self.apart(path, "-journal", &work),
                done => return done.map(Some),
            }
        };
        // A writer that started meanwhile may have spoiled this one.
        (before == versions(path)?).then_some(done).transpose()
    }

    /// Calls `work` with a private copy of the database and the file beside it.
    fn apart<T>(
        &self,
        path: &Path,
        suffix: &str,
        work: impl Fn(&Connection) -> Outcome<T>,
    ) -> Outcome<T> {
        let private = tempfile::tempdir()?;
        let copy = private.path().join("db");
        fs::copy(path, &copy)?;
        match fs::copy(beside(path, suffix), beside(&copy, suffix)) {
            // A writer came in between, which `look` sees.
            Err(why) if why.kind() == ErrorKind::NotFound => {}
            done => drop(done?),
        }
        work(&self.open(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?)
    }
}

const HEADER: &[u8] = b"SQLite format 3\0";
const MISSING: &str = "unable to open database file";
const UNREADY: &str = "the log of the database is not ready";
const HALF_WRITTEN: &str = "the database holds an unfinished change";

/// Takes SQLite's shared lock on a database until `file` is closed; false while another program has it alone. The
/// lock is the descriptor's, so no other close in this process drops it.
fn share(file: &File) -> Outcome<bool> {
    // SAFETY: flock is plain integers, for which zero is valid.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_RDLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    // SHARED_FIRST and SHARED_SIZE of SQLite's file format.
    (lock.l_start, lock.l_len) = (0x4000_0002, 510);
    // SAFETY: the descriptor is open and the kernel only reads the lock.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &lock) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EAGAIN | libc::EACCES | libc::EINTR) => Ok(false),
        _ => Err(error.into()),
    }
}

type Version = Option<(u64, i64, i64, u64)>;

/// Length, time of change and inode of the database and of the files SQLite keeps beside it. One that is there but
/// cannot be reached is an error: without it the database would look older than it is.
fn versions(path: &Path) -> Outcome<[Version; 4]> {
    let mut found = [None; 4];
    for (version, suffix) in found.iter_mut().zip(["", "-wal", "-shm", "-journal"]) {
        let file = beside(path, suffix);
        *version = match fs::metadata(&file) {
            Ok(of) => Some((of.len(), of.mtime(), of.mtime_nsec(), of.ino())),
            Err(why) if why.kind() == ErrorKind::NotFound => None,
            Err(why) => return Err(format!("{}: {why}", file.display()).into()),
        };
    }
    Ok(found)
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
        let names: Vec<_> = (statement.column_names().map(|name| name.to_string())).collect();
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
    match error {
        Error::SqliteFailure(code, _) if code.code == ErrorCode::CannotOpen => MISSING.into(),
        Error::SqliteFailure(code, _)
            if code.extended_code.get() == ffi::SQLITE_READONLY_RECOVERY =>
        {
            UNREADY.into()
        }
        Error::SqliteFailure(code, _)
            if code.extended_code.get() == ffi::SQLITE_READONLY_ROLLBACK =>
        {
            HALF_WRITTEN.into()
        }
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
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        for name in ["db-shm", "none"] {
            let before = files(&crashed);
            assert_eq!(first(&at(&link).read(ALL).unwrap()), ["1", "2", "3"]);
            assert_eq!(files(&crashed), before);
            let _ = fs::remove_file(crashed.join(name));
        }
        // Shared memory without a log, for which SQLite would make an empty one.
        fs::rename(crashed.join("db-wal"), crashed.join("db-shm")).unwrap();
        let before = files(&crashed);
        assert_eq!(first(&at(&path).read("SELECT 7;").unwrap()), ["7"]);
        assert_eq!(files(&crashed), before);
        // A log that is there but out of reach.
        std::os::unix::fs::symlink("db-wal", crashed.join("db-wal")).unwrap();
        assert!(said(at(&path).read(ALL)).contains("db-wal: "));
    }

    #[test]
    fn an_unfinished_change_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let big = "INSERT INTO t SELECT randomblob(900) FROM generate;";
        at(&path)
            .create("CREATE TABLE t(a); CREATE TABLE generate(i); INSERT INTO generate VALUES(1),(2),(3),(4),(5),(6),(7),(8);")
            .unwrap();
        let writer = Connection::open(&path).unwrap();
        let script = format!("PRAGMA cache_size=1; BEGIN; {}", big.repeat(20));
        writer.execute_batch(&script).unwrap();
        let crashed = dir.path().join("crashed");
        fs::create_dir(&crashed).unwrap();
        for name in ["db", "db-journal"] {
            fs::copy(dir.path().join(name), crashed.join(name)).unwrap();
        }
        let before = files(&crashed);
        let count = "SELECT count(*) FROM t; SELECT count(*) FROM generate;";
        let path = crashed.join("db");
        assert_eq!(first(&at(&path).read(count).unwrap()), ["0", "8"]);
        assert_eq!(files(&crashed), before);
    }

    #[test]
    fn a_program_that_keeps_opening_and_closing_spoils_no_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        if let Ok(path) = std::env::var("MIOS_TEST_SQLITE_WRITER") {
            if let Some(path) = path.strip_prefix("alone:") {
                let db = Connection::open(path).unwrap();
                db.execute_batch(
                    "PRAGMA locking_mode=EXCLUSIVE; PRAGMA journal_mode=WAL; CREATE TABLE t(a);",
                )
                .unwrap();
                let go = beside(Path::new(path), ".go");
                while !go.exists() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return db.execute_batch("INSERT INTO t VALUES(5);").unwrap();
            }
            loop {
                let db = Connection::open(&path).unwrap();
                db.busy_timeout(Duration::from_secs(5)).unwrap();
                db.execute_batch("UPDATE t SET a = a + 1;").unwrap();
            }
        }
        let db = Sqlite {
            wait: Duration::from_secs(10),
            ..at(&path)
        };
        db.create("PRAGMA journal_mode=WAL; CREATE TABLE t(a); INSERT INTO t VALUES(1);")
            .unwrap();
        // SQLite's locks are between processes.
        let me = std::env::current_exe().unwrap();
        let test = "a_program_that_keeps_opening_and_closing_spoils_no_read";
        let start = |path: String| {
            std::process::Command::new(&me)
                .arg(test)
                .env("MIOS_TEST_SQLITE_WRITER", path)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut writer = start(path.display().to_string());
        let end = Instant::now() + Duration::from_secs(1);
        let mut wrong = Vec::new();
        let mut last = 0;
        while Instant::now() < end {
            match db.read("SELECT a FROM t;") {
                Ok(rows) => {
                    let now = first(&rows)[0].parse().unwrap();
                    assert!(now >= last);
                    last = now;
                }
                Err(why) => wrong.push(why.to_string()),
            }
        }
        writer.kill().unwrap();
        writer.wait().unwrap();
        assert_eq!(wrong, Vec::<String>::new());
        assert!(last > 1);
        // One that keeps the database for itself is waited for.
        let path = dir.path().join("alone");
        let mut writer = start(format!("alone:{}", path.display()));
        while !beside(&path, "-wal").exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(said(at(&path).read(ALL)), "database is locked");
        let db = Sqlite { path: &path, ..db };
        let go = beside(&path, ".go");
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            fs::write(go, "").unwrap();
        });
        assert_eq!(first(&db.read(ALL).unwrap()), ["5"]);
        later.join().unwrap();
        writer.wait().unwrap();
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
        fs::write(&path, &bytes[..bytes.len() - 100]).unwrap();
        assert_eq!(
            said(db.read("SELECT 1;")),
            "database disk image is malformed"
        );
        fs::write(&path, "no database at all, only text").unwrap();
        assert_eq!(said(db.read(ALL)), "file is not a database");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
}
