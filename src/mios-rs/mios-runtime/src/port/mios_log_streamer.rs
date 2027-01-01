// AI-hint: Follows journald's error-level records, embeds each distinct line and batch-inserts them into the pgvector log table, resuming from a saved cursor that moves only past stored rows.
// AI-related: src/mios-rs/mios-runtime/src/shared/mios_db_login.rs, src/mios-rs/mios-runtime/src/shared/psi.rs, usr/lib/systemd/system/mios-log-streamer.service, usr/share/mios/postgres/schema-init.sql, usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py
use crate::{
    shared::{
        mios_db_login::{login_with, sign_in},
        psi::{switched_on, Governor, Limits, CRITICAL, NORMAL, PRESSURE_DIR, WARNING},
    },
    support::{self, at, Json, Outcome},
};
use chrono::{DateTime, Datelike, Utc};
use postgres::{types::ToSql, Client};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-log-streamer", main)];

const CURSOR_FILE: &str = "/var/lib/mios/log-streamer/cursor.state";
const SIGN_IN_LIMIT: Duration = Duration::from_secs(5);
/// The longest wait before the next try or the next batch of a backlog, in seconds.
const PATIENCE: f64 = 300.0;
/// What one record binds. A statement takes 65535 values.
const COLUMNS: usize = 8;
/// Also the option table: a line's first word is an option, and N or TEXT after it means a value.
const HELP: &str = "\
usage: mios-log-streamer [-h] [options]

Stream journald errors into the pgvector log table.

  --help                Show this help and exit
  --priority N          Highest priority number to ingest (0=emerg..7=debug)
  --batch-size N        Records per embedding call and insert
  --flush-interval N    Seconds until the next record flushes a partial batch
  --endpoint TEXT       OpenAI-compatible endpoint for embeddings
  --model TEXT          Embedding model name
  --cursor-file TEXT    Cursor state file (only the live journal has a default)
  --input-file TEXT     Read JSON lines from a file, or '-' for stdin, not journalctl
  --since TEXT          Where to start when no cursor is saved (e.g. '1 hour ago')
  --once                Process the available records and exit
  --mock                Both --mock-embeddings and --mock-db
  --mock-embeddings     Use hash-derived vectors, not the endpoint
  --mock-db             Store nothing and move no cursor
  --dry-run             Same as --mock-db
  --db-host TEXT        PostgreSQL host, in place of the sign-in's
  --db-port N           PostgreSQL port, in place of the sign-in's
  --db-name TEXT        PostgreSQL database name, in place of the sign-in's
  --db-user TEXT        PostgreSQL user, in place of the sign-in's
  --json                Print the summary as JSON
";

type Given = HashMap<&'static str, String>;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// Buffered readers retry a read that a signal broke; this ends the input instead. A signal that
/// came during an embedding or insert ends it too: the next journal line may be hours away.
struct UntilInterrupt(Box<dyn Read>);

impl Read for UntilInterrupt {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if interrupted() {
            return Ok(0);
        }
        match self.0.read(buf) {
            Err(e) if e.kind() == ErrorKind::Interrupted && interrupted() => Ok(0),
            other => other,
        }
    }
}

struct Record {
    unit: String,
    priority: i64,
    message: String,
    metadata: String,
    ts: DateTime<Utc>,
    cursor: Option<String>,
}

struct Streamer {
    priority: i64,
    batch_size: i64,
    flush_interval: f64,
    endpoint: String,
    model: String,
    dim: usize,
    table: String,
    exclude_units: Vec<String>,
    not_errors: regex::RegexSet,
    /// None moves no cursor.
    cursor_file: Option<PathBuf>,
    /// The records are journalctl's, so each has a cursor.
    live: bool,
    /// Keeps a batch until it is stored. Otherwise the first failure ends the run.
    follow: bool,
    mock_embeddings: bool,
    mock_db: bool,
    writer: Writer,
    pacing: Pacing,
}

#[derive(Debug, Default, PartialEq)]
struct Counts {
    records: i64,
    batches: i64,
    errors: i64,
    failed: bool,
}

fn parse_args(args: &[String]) -> Result<Given, String> {
    let options: Vec<(&str, bool)> = HELP
        .lines()
        .filter_map(|line| line.strip_prefix("  ")?.split_once(' '))
        .map(|(name, rest)| (name, rest.starts_with(['N', 'T'])))
        .collect();
    let mut given = Given::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (if arg == "-h" { "--help" } else { arg.as_str() }, None),
        };
        // An unambiguous prefix names an option, as argparse has it.
        let mut close: Vec<_> = options.iter().filter(|o| o.0.starts_with(name)).collect();
        close.retain(|o| o.0 == name || !options.iter().any(|exact| exact.0 == name));
        let (option, valued) = match close[..] {
            [found] if name.len() > 2 => *found,
            [a, b, ..] if name.len() > 2 => {
                let (a, b) = (a.0, b.0);
                return Err(format!("ambiguous option: {name} could match {a}, {b}"));
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        };
        let is_value = |next: &&String| {
            !next.starts_with('-')
                || *next == "-"
                || next.contains(' ')
                || next.parse::<f64>().is_ok()
        };
        let value = match (valued, inline) {
            (false, None) => String::new(),
            (false, Some(_)) => return Err(format!("argument {option}: takes no value")),
            (true, inline) => inline
                .or_else(|| args.next().filter(is_value).cloned())
                .ok_or_else(|| format!("argument {option}: expected one argument"))?,
        };
        let valid = match option {
            "--priority" | "--batch-size" | "--db-port" => value.trim().parse::<i64>().is_ok(),
            "--flush-interval" => value.trim().parse::<f64>().is_ok(),
            _ => true,
        };
        if !valid {
            return Err(format!("argument {option}: invalid number: '{value}'"));
        }
        given.insert(option, value);
        if option == "--help" {
            break;
        }
    }
    Ok(given)
}

fn main(args: &[String]) -> i32 {
    let given = match parse_args(args) {
        Ok(given) => given,
        Err(problem) => return refuse(&problem),
    };
    if given.contains_key("--help") {
        let _ = io::stdout().write_all(HELP.as_bytes());
        return 0;
    }
    stream(&given).unwrap_or_else(|e| {
        eprintln!("mios-log-streamer: {e}");
        1
    })
}

fn refuse(problem: &str) -> i32 {
    eprintln!("usage: mios-log-streamer [-h] [options]\nmios-log-streamer: error: {problem}");
    2
}

/// The merged SSOT without the layers that do not parse, so logs keep flowing on the others.
fn config() -> toml::Value {
    use mios_resolver::{layers, ports};
    support::config().unwrap_or_else(|_| {
        let mut paths = layers::resolve_layer_paths(None);
        paths.retain(|path| layers::merge_layer_files(&[path]).is_ok());
        let mut merged = layers::merge_layer_files(&paths)
            .unwrap_or_else(|_| toml::Value::Table(Default::default()));
        ports::derive_ports(&mut merged);
        merged
    })
}

fn stream(given: &Given) -> Outcome<i32> {
    // SAFETY: the handler only stores to an atomic. No SA_RESTART, so a blocked read returns.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
    let mut streamer = Streamer::new(&config(), given)?;
    if let Err(problem) = streamer.check(given) {
        return Ok(refuse(&problem));
    }
    let Ok(cursor) = streamer.saved_cursor() else {
        eprintln!("[mios-log-streamer] journal_cursor_unreadable; not advancing");
        return Ok(1);
    };
    let counts = streamer.run(given, cursor);
    let Counts {
        records,
        batches,
        errors,
        failed,
    } = counts;
    let text = if given.contains_key("--json") {
        let status = if failed || errors > 0 {
            "degraded"
        } else {
            "success"
        };
        let mock = streamer.mock_db || streamer.mock_embeddings;
        format!("{{\n  \"status\": \"{status}\",\n  \"records_processed\": {records},\n  \"batches_flushed\": {batches},\n  \"errors\": {errors},\n  \"mock_mode\": {mock}\n}}")
    } else {
        format!("[mios-log-streamer] Finished. Processed {records} records into {batches} batches (errors={errors}).")
    };
    let _ = writeln!(io::stdout(), "{text}");
    Ok(i32::from(failed))
}

/// Ends early when this program is interrupted.
fn pause(seconds: f64) {
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    while !interrupted() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(200)));
    }
}

/// The absolute `path`, without links as far as it exists.
fn real(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let known = |part: &Path| {
        let rest = path.strip_prefix(part).ok()?;
        Some(fs::canonicalize(part).ok()?.join(rest))
    };
    path.ancestors()
        .find_map(known)
        .unwrap_or_else(|| path.clone())
}

/// Where a run that is not the live journal's may keep a cursor: never in the live one's file.
fn private(path: Option<&String>, live: &Path) -> Option<PathBuf> {
    let path = PathBuf::from(path.filter(|path| !path.is_empty())?);
    (real(&path) != real(live)).then_some(path)
}

/// Slows down consecutive old batches only. One that has caught up always goes straight through.
struct Pacing {
    flush_interval: f64,
    /// The host's pressure. None without usable settings, and then the flush interval is the pace.
    governor: Option<Governor>,
    ready: Option<Instant>,
}

impl Pacing {
    fn new(config: &toml::Value, flush_interval: f64) -> Pacing {
        let setting = |key: &str| {
            let set = env::var(format!("MIOS_PSI_{}", key.to_uppercase()));
            let set = set.ok().filter(|text| !text.is_empty());
            set.or_else(|| at(config, &format!("psi.{key}")).map(scalar))
                .ok_or_else(|| format!("[psi].{key} is not set"))
        };
        let number = |key: &str| {
            let text = setting(key)?;
            let number = text.trim().parse();
            number.map_err(|_| format!("[psi].{key} is not a number"))
        };
        let governor = || {
            let limits = Limits::read(number).ok()?;
            let on = switched_on(&limits, setting).ok()?;
            let sound = limits.interval_s.is_finite();
            sound.then(|| Governor::new(PRESSURE_DIR.into(), limits, on))
        };
        Pacing {
            flush_interval,
            governor: governor(),
            ready: None,
        }
    }

    /// How long a batch whose last record is from `newest` has to wait; None when it is not old. The journal
    /// is in order, so one old record must not hold up a batch that has caught up.
    fn wait(&mut self, newest: DateTime<Utc>, now: DateTime<Utc>, clock: Instant) -> Option<f64> {
        let age = (now - newest).as_seconds_f64();
        if age <= self.flush_interval {
            self.ready = None;
            return None;
        }
        let left = self
            .ready
            .map(|ready| ready.saturating_duration_since(clock));
        Some(left.unwrap_or_default().as_secs_f64())
    }

    /// An old batch is stored: the next one comes a sample later, under pressure a flush interval later,
    /// and under critical pressure another sample after that.
    fn stored(&mut self, level: &str, clock: Instant) {
        let sample = self.governor.as_ref().map(|found| found.limits.interval_s);
        let mut gap = sample.unwrap_or(self.flush_interval);
        if matches!(level, WARNING | CRITICAL) {
            gap = gap.max(self.flush_interval);
        }
        if level == CRITICAL {
            gap += sample.unwrap_or_default();
        }
        self.ready = Some(clock + Duration::from_secs_f64(gap.min(PATIENCE)));
    }

    fn level(&mut self) -> &'static str {
        let sample = self.governor.as_mut().map(Governor::sample);
        sample.map_or(NORMAL, |sample| sample.level)
    }
}

/// One connection, signed in as every MiOS program does, that stays open between batches.
/// An error is a fixed code: the server's own text can quote a journal line or the login.
struct Writer {
    given: Vec<(&'static str, String)>,
    client: Option<Client>,
}

impl Writer {
    fn insert(&mut self, sql: &str, values: &[Option<String>], rows: usize) -> Result<(), String> {
        // A connection that had a failure is not used again.
        let client = self.client.take().filter(|client| !client.is_closed());
        let mut client = match client {
            Some(client) => client,
            None => self
                .connect()
                .map_err(|e| coded("database_signin_failed", e.downcast_ref()))?,
        };
        let values: Vec<_> = values.iter().map(|v| v as &(dyn ToSql + Sync)).collect();
        // One statement is one transaction.
        let stored = client
            .execute(sql, &values)
            .map_err(|e| coded("database_insert_unconfirmed", Some(&e)))?;
        if stored != rows as u64 {
            return Err("database_insert_count_unconfirmed".into());
        }
        self.client = Some(client);
        Ok(())
    }

    fn connect(&self) -> Outcome<Client> {
        let mut server = login_with(&self.given)?.config();
        server.application_name("mios-log-streamer");
        server.options("-c statement_timeout=15000 -c lock_timeout=5000 -c synchronous_commit=on");
        sign_in(server, SIGN_IN_LIMIT)
    }
}

/// `what`, with the server's error code when it gave one.
fn coded(what: &str, error: Option<&postgres::Error>) -> String {
    match error.and_then(postgres::Error::code) {
        Some(state) => format!("{what}:sqlstate={}", state.code()),
        None => what.to_owned(),
    }
}

/// The statement that stores `rows` records. Every value travels apart from it.
fn insert(table: &str, rows: usize) -> String {
    let quoted = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let table: Vec<_> = table.split('.').map(quoted).collect();
    let types = [
        "",
        "::int",
        "",
        "::jsonb",
        "::vector",
        "::timestamptz",
        "",
        "",
    ];
    let row = |row: usize| {
        let value = |(n, kind): (usize, &&str)| format!("${}::text{kind}", row * COLUMNS + n + 1);
        let values: Vec<_> = types.iter().enumerate().map(value).collect();
        format!("({})", values.join(", "))
    };
    format!(
        "INSERT INTO {} (unit, priority, message, metadata, emb, ts, origin_node, emb_version) VALUES {}",
        table.join("."),
        (0..rows).map(row).collect::<Vec<_>>().join(", ")
    )
}

impl Streamer {
    fn new(config: &toml::Value, given: &Given) -> Outcome<Streamer> {
        let pipe = |key: &str| at(config, &format!("logging.pipeline.{key}"));
        let number = |option: &str, key: &str, default: f64| -> Outcome<f64> {
            let set = given.get(option).cloned();
            set.or_else(|| pipe(key).map(scalar))
                .map_or(Ok(default), |text| {
                    let bad = |_| format!("[logging.pipeline].{key}: not a number").into();
                    text.trim().parse().map_err(bad)
                })
        };
        let text = |option: &str, default: String| given.get(option).cloned().unwrap_or(default);
        let list = |key: &str| -> Vec<String> {
            let rows = pipe(key).and_then(toml::Value::as_array);
            rows.into_iter().flatten().map(scalar).collect()
        };
        let mut exclude_units = list("exclude_units");
        if exclude_units.is_empty() {
            exclude_units
                .push(pipe("streamer_service").map_or("mios-log-streamer.service".into(), scalar));
        }
        // The environment file may carry the endpoint with its port placeholder unexpanded.
        let endpoint = env::var("MIOS_AI_ENDPOINT")
            .ok()
            .map(|raw| expand_vars(&raw))
            .filter(|url| !url.is_empty() && !url.contains("${"))
            .unwrap_or_else(|| {
                let port = at(config, "ports.agent_pipe").map_or("8700".into(), scalar);
                format!("http://localhost:{port}/v1")
            });
        let model = at(config, "ai.embed_model")
            .map(scalar)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "nomic-embed-text".into());
        let flag = |name: &str| given.contains_key(name);
        let mock_db = flag("--mock") || flag("--mock-db") || flag("--dry-run");
        let mock_embeddings = flag("--mock") || flag("--mock-embeddings");
        let input = given.get("--input-file");
        let cursor = given.get("--cursor-file");
        let cursor_file = if mock_db {
            None
        } else if mock_embeddings || input.is_some() {
            private(cursor, Path::new(CURSOR_FILE))
        } else {
            let named = cursor.filter(|path| !path.is_empty());
            Some(named.map_or(CURSOR_FILE.into(), PathBuf::from))
        };
        let login = [
            ("--db-host", "MIOS_PGVECTOR_HOST"),
            ("--db-port", "MIOS_PORTS_PGVECTOR"),
            ("--db-name", "MIOS_PGVECTOR_DB"),
            ("--db-user", "MIOS_PGVECTOR_USER"),
        ];
        let login = login.map(|(option, name)| Some((name, given.get(option)?.clone())));
        let flush_interval = number("--flush-interval", "flush_interval_s", 5.0)?;
        Ok(Streamer {
            priority: number("--priority", "min_priority", 3.0)? as i64,
            batch_size: number("--batch-size", "batch_size", 50.0)? as i64,
            flush_interval,
            endpoint: text("--endpoint", endpoint),
            model: text("--model", model),
            dim: number("", "embedding_dim", 768.0)? as usize,
            table: pipe("target_table").map_or("system_logs".into(), scalar),
            exclude_units,
            not_errors: regex::RegexSet::new(list("not_error_patterns"))?,
            cursor_file,
            live: input.is_none(),
            follow: !flag("--once") && input.is_none_or(|path| path == "-"),
            mock_embeddings,
            mock_db,
            writer: Writer {
                given: login.into_iter().flatten().collect(),
                client: None,
            },
            pacing: Pacing::new(config, flush_interval),
        })
    }

    fn check(&self, given: &Given) -> Result<(), String> {
        let most = (usize::from(u16::MAX) / COLUMNS) as i64;
        if !(1..=most).contains(&self.batch_size)
            || !self.flush_interval.is_finite()
            || self.flush_interval <= 0.0
        {
            return Err(format!(
                "batch-size must be 1..{most} and flush-interval positive"
            ));
        }
        let port = given.get("--db-port");
        if port.is_some_and(|port| !port.trim().parse().is_ok_and(|port: u16| port > 0)) {
            return Err("db-port must be 1..65535".into());
        }
        Ok(())
    }

    /// The record source; a missing input file reads as empty, a missing journalctl is an error.
    fn open(
        &self,
        given: &Given,
        cursor: Option<String>,
    ) -> io::Result<(Option<Child>, Box<dyn Read>)> {
        let input = given.get("--input-file").map(String::as_str);
        if let Some(path) = input.filter(|path| !path.is_empty()) {
            let source: Box<dyn Read> = match fs::File::open(path) {
                _ if path == "-" => Box::new(io::stdin()),
                Ok(file) => Box::new(file),
                Err(e) if e.kind() == ErrorKind::NotFound => Box::new(io::empty()),
                Err(e) => return Err(e),
            };
            return Ok((None, source));
        }
        let since = given.get("--since").filter(|since| !since.is_empty());
        let mut journal = Command::new("journalctl");
        journal.args(["-o", "json", "-p"]);
        journal.arg(format!("0..{}", self.priority));
        journal.arg("--no-pager");
        if self.follow {
            journal.arg("-f");
            if cursor.is_some() || since.is_some() {
                // All that came since, not only the last ten lines.
                journal.arg("--no-tail");
            }
        }
        if let Some(cursor) = cursor {
            journal.args(["--after-cursor", &cursor]);
        } else if let Some(since) = since {
            journal.args(["--since", since]);
        }
        let mut child = journal
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = child.stdout.take();
        Ok((
            Some(child),
            output.map_or(Box::new(io::empty()), |pipe| Box::new(pipe)),
        ))
    }

    /// None when there is no file yet. One that is there but is empty or does not read is an error: to start
    /// anew would skip what came since.
    fn saved_cursor(&self) -> io::Result<Option<String>> {
        let Some(path) = &self.cursor_file else {
            return Ok(None);
        };
        match fs::read_to_string(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Ok(text) if text.trim().is_empty() => Err(ErrorKind::InvalidData.into()),
            found => Ok(Some(found?.trim().to_owned())),
        }
    }

    /// Replaces the file, and returns when the disk has it.
    fn save_cursor(&self, cursor: Option<&str>) -> io::Result<()> {
        let (Some(path), Some(cursor)) = (&self.cursor_file, cursor.filter(|c| !c.is_empty()))
        else {
            return Ok(());
        };
        let folder = match path.parent() {
            Some(folder) if folder != Path::new("") => folder,
            _ => Path::new("."),
        };
        fs::create_dir_all(folder)?;
        let mut file = tempfile::Builder::new()
            .prefix(".cursor-")
            .tempfile_in(folder)?;
        file.write_all(cursor.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        fs::File::open(folder)?.sync_all()
    }

    /// Streams until the input ends, a failure does not go away or this program is interrupted.
    fn run(&mut self, given: &Given, cursor: Option<String>) -> Counts {
        let mut counts = Counts::default();
        let done = self.open(given, cursor).and_then(|(mut child, input)| {
            let input = BufReader::new(UntilInterrupt(input));
            let done = self.consume(input, child.as_mut(), &mut counts);
            if let Some(child) = &mut child {
                let _ = child.kill();
                let _ = child.wait();
            }
            done
        });
        if done.is_err() {
            counts.errors += 1;
            counts.failed = true;
            eprintln!("[mios-log-streamer] journal_or_batch_failed; cursor retained");
        }
        counts
    }

    fn consume(
        &mut self,
        mut input: impl BufRead,
        mut child: Option<&mut Child>,
        counts: &mut Counts,
    ) -> io::Result<()> {
        let mut batch = Vec::new();
        let mut line = Vec::new();
        let mut flushed = Instant::now();
        loop {
            line.clear();
            let ended = input.read_until(b'\n', &mut line)? == 0;
            if interrupted() {
                // The cursor still points before a partial batch.
                counts.failed = !batch.is_empty() || counts.errors > 0;
                if counts.failed {
                    eprintln!("[mios-log-streamer] interrupted with unconfirmed work");
                }
                return Ok(());
            }
            if ended {
                if let Some(child) = child.take() {
                    ended_well(child)?;
                }
                if batch.is_empty() {
                    return Ok(());
                }
            } else {
                let Some(record) = serde_json::from_slice(&line)
                    .ok()
                    .and_then(|raw| self.record(&raw))
                else {
                    continue;
                };
                if self.live && record.cursor.as_deref().is_none_or(str::is_empty) {
                    return Err(ErrorKind::InvalidData.into());
                }
                batch.push(record);
                counts.records += 1;
                if (batch.len() as i64) < self.batch_size
                    && flushed.elapsed().as_secs_f64() < self.flush_interval
                {
                    continue;
                }
            }
            if self.flush(&batch, counts) {
                batch.clear();
                flushed = Instant::now();
            } else if !interrupted() {
                counts.failed = true;
                return Ok(());
            }
        }
    }

    /// The row for one journal entry, or None when it is not an error worth storing.
    fn record(&self, raw: &Json) -> Option<Record> {
        let priority = match raw.get("PRIORITY") {
            Some(Json::Str(text)) => text.trim().parse().unwrap_or(6),
            Some(Json::Int(level)) => *level,
            _ => 6,
        };
        if priority > self.priority {
            return None;
        }
        let message = match raw.get("MESSAGE")? {
            Json::Str(text) => text.clone(),
            // journalctl prints null for a field over its size limit.
            Json::Null => "None".into(),
            other => match bytes(other) {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => other.dumps(false, false),
            },
        };
        // The separators U+001C..U+001F are white space to Python's strip(), not to trim().
        let blank = |c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c);
        // PostgreSQL takes no NUL in a text, and a batch that cannot be stored would stop the stream.
        let message = message.trim_matches(blank).replace('\0', "\u{fffd}");
        if message.is_empty() {
            return None;
        }
        let unit = ["_SYSTEMD_UNIT", "SYSLOG_IDENTIFIER", "_COMM"]
            .iter()
            .filter_map(|key| raw.get(key))
            .find(|value| {
                **value != Json::Null && value.as_str() != Some("") && **value != Json::List(vec![])
            });
        let unit = match unit {
            None => "kernel".into(),
            Some(Json::Str(text)) => text.clone(),
            Some(other) => bytes(other)?
                .into_iter()
                .filter(|byte| (32..=126).contains(byte))
                .map(char::from)
                .collect(),
        };
        if self.exclude_units.contains(&unit) || self.not_errors.is_match(&message) {
            return None;
        }
        let ts = match raw.get("__REALTIME_TIMESTAMP") {
            Some(Json::Str(text)) => text.trim().parse().ok(),
            Some(Json::Int(micros)) => Some(*micros),
            _ => None,
        }
        .and_then(DateTime::from_timestamp_micros)
        // A year PostgreSQL cannot read would fail the whole batch.
        .filter(|ts| (1..=9999).contains(&ts.year()))
        .unwrap_or_else(Utc::now);
        let metadata = [
            ("pid", "_PID"),
            ("hostname", "_HOSTNAME"),
            ("uid", "_UID"),
            ("gid", "_GID"),
            ("syslog_facility", "SYSLOG_FACILITY"),
            ("exe", "_EXE"),
            ("cmdline", "_CMDLINE"),
        ]
        .iter()
        .filter_map(|(name, field)| {
            let value = match raw.get(field) {
                None if *name == "hostname" => Json::Str("localhost".into()),
                found => found.filter(|value| **value != Json::Null)?.clone(),
            };
            Some((name.to_string(), value))
        });
        Some(Record {
            unit,
            priority,
            message,
            metadata: Json::Dict(metadata.collect()).dumps(false, true),
            ts,
            cursor: raw
                .get("__CURSOR")
                .and_then(Json::as_str)
                .map(str::to_owned),
        })
    }

    /// Stores `batch` and moves the cursor past it. A batch that is stored is never stored again, also when its
    /// cursor cannot be saved. False when this run gives up or is interrupted.
    fn flush(&mut self, batch: &[Record], counts: &mut Counts) -> bool {
        let Some(last) = batch.last() else {
            return true;
        };
        let wait = self.pacing.wait(last.ts, Utc::now(), Instant::now());
        let backlog = !self.mock_db && wait.is_some();
        if let Some(seconds) = wait.filter(|_| backlog) {
            pause(seconds);
            if interrupted() {
                return false;
            }
        }
        let sql = insert(&self.table, batch.len());
        let values = self.values(batch);
        let mut stored = self.mock_db;
        let mut retry = self.flush_interval.clamp(5.0, PATIENCE);
        loop {
            let mut done = Ok(());
            if !stored {
                done = self.writer.insert(&sql, &values, batch.len());
                stored = done.is_ok();
            }
            if stored {
                let saved = self.save_cursor(last.cursor.as_deref());
                done = saved.map_err(|_| "journal_cursor_write_failed".into());
            }
            let Err(reason) = done else {
                if backlog {
                    let level = self.pacing.level();
                    self.pacing.stored(level, Instant::now());
                }
                counts.batches += 1;
                return true;
            };
            counts.errors += 1;
            if !self.follow {
                eprintln!("[mios-log-streamer] {reason}; cursor retained");
                return false;
            }
            eprintln!("[mios-log-streamer] {reason}; retry in {retry}s; batch retained");
            pause(retry);
            if interrupted() {
                return false;
            }
            retry = (retry * 2.0).min(PATIENCE);
        }
    }

    /// What `batch` binds to the statement, its vectors included.
    fn values(&self, batch: &[Record]) -> Vec<Option<String>> {
        // The backfiller embeds "[unit] message" too; both must land in the same vector space.
        // An error flood repeats one line, so each distinct text is embedded once.
        let texts: Vec<String> = batch
            .iter()
            .map(|r| format!("[{}] {}", r.unit, r.message))
            .collect();
        let (mut distinct, mut seen) = (Vec::new(), HashMap::new());
        let slots: Vec<usize> = texts
            .iter()
            .map(|text| {
                *seen.entry(text).or_insert_with(|| {
                    distinct.push(text.as_str());
                    distinct.len() - 1
                })
            })
            .collect();
        let remote = if self.mock_embeddings {
            None
        } else {
            self.embed(&distinct)
        };
        // A NULL emb_version marks a placeholder vector, which the backfiller then replaces.
        let version = match &remote {
            Some(_) if !self.model.is_empty() => Some(self.model.clone()),
            _ => None,
        };
        let vectors = remote.unwrap_or_else(|| {
            distinct
                .iter()
                .map(|text| placeholder(text, self.dim))
                .collect()
        });
        let rows = batch.iter().zip(slots).flat_map(|(r, slot)| {
            [
                Some(r.unit.clone()),
                Some(r.priority.to_string()),
                Some(r.message.clone()),
                Some(r.metadata.clone()),
                Some(vectors[slot].clone()),
                Some(r.ts.to_rfc3339()),
                Some("local".into()),
                version.clone(),
            ]
        });
        rows.collect()
    }

    /// One vector literal per text from the endpoint, or None when any is missing.
    fn embed(&self, texts: &[&str]) -> Option<Vec<String>> {
        let input = texts
            .iter()
            .map(|text| Json::Str(text.to_string()))
            .collect();
        let body = Json::Dict(vec![
            ("input".into(), Json::List(input)),
            ("model".into(), Json::Str(self.model.clone())),
        ]);
        let reply = support::http(
            "POST",
            &format!("{}/embeddings", self.endpoint.trim_end_matches('/')),
            &[("Content-Type", "application/json")],
            Some(body.dumps(false, true).as_bytes()),
            Duration::from_secs(5),
        )
        .ok()
        .filter(|reply| reply.status == 200)?;
        let reply: Json = serde_json::from_slice(&reply.body).ok()?;
        let Some(Json::List(rows)) = reply.get("data") else {
            return None;
        };
        let mut rows: Vec<_> = rows.iter().collect();
        rows.sort_by_key(|row| match row.get("index") {
            Some(Json::Int(index)) => *index,
            _ => 0,
        });
        let vectors = rows.into_iter().map(|row| match row.get("embedding")? {
            Json::List(v) if v.iter().all(|x| matches!(x, Json::Int(_) | Json::Float(_))) => {
                Some(Json::List(v.clone()).compact(false, true))
            }
            _ => None,
        });
        vectors
            .collect::<Option<Vec<_>>>()
            .filter(|vectors| vectors.len() == texts.len())
    }
}

/// Whether journalctl ended by itself and without an error.
fn ended_well(child: &mut Child) -> io::Result<()> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            None if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => return Err(ErrorKind::Other.into()),
        }
    }
}

/// The bytes of a field journalctl printed as a number list because it is not UTF-8.
fn bytes(value: &Json) -> Option<Vec<u8>> {
    let Json::List(rows) = value else {
        return None;
    };
    let byte = |row: &Json| match row {
        Json::Int(value) => u8::try_from(*value).ok(),
        _ => None,
    };
    rows.iter().map(byte).collect()
}

fn scalar(value: &toml::Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// `$NAME` and `${NAME}` from the environment; an unset name stays as written.
fn expand_vars(text: &str) -> String {
    let Ok(names) = regex::Regex::new(r"\$(?:([A-Za-z0-9_]+)|\{([^}]*)\})") else {
        return text.to_owned();
    };
    let value = |found: &regex::Captures| {
        let name = found
            .get(1)
            .or(found.get(2))
            .map_or("", |name| name.as_str());
        env::var(name).unwrap_or_else(|_| found[0].to_owned())
    };
    names.replace_all(text, value).into_owned()
}

/// A unit vector derived from the text's hash. It fills the column but finds nothing.
fn placeholder(text: &str, dim: usize) -> String {
    let values: Vec<f64> = (0..dim.div_ceil(8))
        .flat_map(|round| Sha256::digest(format!("{text}_{round}")).to_vec())
        .collect::<Vec<u8>>()
        .as_chunks::<4>()
        .0
        .iter()
        .take(dim)
        .map(|b| f64::from(i32::from_le_bytes(*b)) / 2147483648.0)
        .collect();
    let norm = values.iter().map(|v| v * v).sum::<f64>().sqrt();
    let rounded = |v: &f64| format!("{:.6}", v / norm).parse().unwrap_or(0.0);
    Json::List(values.iter().map(|v| Json::Float(rounded(v))).collect()).compact(false, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(args: &[&str]) -> Result<Given, String> {
        parse_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    fn streamer(options: &[&str]) -> Streamer {
        let config: toml::Value = toml::from_str(
            r#"
            [logging.pipeline]
            embedding_dim = 10
            not_error_patterns = ['\bLOG:  connection (received|authenticated|authorized)']
            "#,
        )
        .unwrap();
        Streamer::new(&config, &given(options).unwrap()).unwrap()
    }

    #[test]
    fn reads_options_and_turns_records_into_rows() {
        let asked = given(&["--batch=3", "--in", "-", "--priority", "-1", "--mock-e"]).unwrap();
        assert_eq!(
            (&*asked["--batch-size"], &*asked["--input-file"]),
            ("3", "-")
        );
        assert!(asked.contains_key("--mock-embeddings"));
        for bad in [
            &["--mo"][..],
            &["--since", "-1h"],
            &["--priority", "x"],
            &["x"],
            &["--json=1"],
        ] {
            assert!(given(bad).is_err(), "{bad:?}");
        }

        let streamer = streamer(&[]);
        let record = |line: &str| streamer.record(&Json::parse(line).unwrap());
        for line in [
            r#"{"PRIORITY":"4","MESSAGE":"warning"}"#,
            r#"{"MESSAGE":"no priority"}"#,
            r#"{"PRIORITY":"1"}"#,
            r#"{"PRIORITY":"3","MESSAGE":"embed failed","_SYSTEMD_UNIT":"mios-log-streamer.service"}"#,
            r#"{"PRIORITY":"3","MESSAGE":"[8] LOG:  connection authenticated: x"}"#,
        ] {
            assert!(record(line).is_none(), "{line}");
        }
        let batch = [
            r#"{"PRIORITY":"2","_SYSTEMD_UNIT":"mal'icious.service","MESSAGE":" \u001f'); DROP TABLE x; -- é ","__REALTIME_TIMESTAMP":"1724698800000000","_PID":"10442","_HOSTNAME":"n'1","_CMDLINE":"é"}"#,
            r#"{"PRIORITY":3,"MESSAGE":[222,173,190,239,72,0,120],"SYSLOG_IDENTIFIER":"kernel","__REALTIME_TIMESTAMP":"1724698800123456"}"#,
            r#"{"PRIORITY":"1","MESSAGE":null,"_COMM":[105,10,110],"__REALTIME_TIMESTAMP":"1"}"#,
        ]
        .map(|line| record(line).unwrap());
        let seen = batch.each_ref().map(|r| {
            let ts = r.ts.to_rfc3339();
            (&*r.unit, r.priority, &*r.message, r.metadata.clone(), ts)
        });
        let localhost = r#"{"hostname": "localhost"}"#.to_owned();
        assert_eq!(
            seen,
            [
                (
                    "mal'icious.service",
                    2,
                    "'); DROP TABLE x; -- é",
                    r#"{"pid": "10442", "hostname": "n'1", "cmdline": "\u00e9"}"#.to_owned(),
                    "2024-08-26T19:00:00+00:00".to_owned()
                ),
                (
                    "kernel",
                    3,
                    "\u{7ad}\u{fffd}\u{fffd}H\u{fffd}x",
                    localhost.clone(),
                    "2024-08-26T19:00:00.123456+00:00".to_owned()
                ),
                (
                    "in",
                    1,
                    "None",
                    localhost,
                    "1970-01-01T00:00:00.000001+00:00".to_owned()
                ),
            ]
        );
        assert_eq!(
            insert("logs.system\"logs", 2),
            "INSERT INTO \"logs\".\"system\"\"logs\" (unit, priority, message, metadata, emb, ts, origin_node, emb_version) VALUES \
             ($1::text, $2::text::int, $3::text, $4::text::jsonb, $5::text::vector, $6::text::timestamptz, $7::text, $8::text), \
             ($9::text, $10::text::int, $11::text, $12::text::jsonb, $13::text::vector, $14::text::timestamptz, $15::text, $16::text)"
        );
        assert_eq!(
            placeholder("[d] dup", 10),
            "[0.35685,0.150414,-0.173134,-0.390781,-0.111765,-0.537484,0.226568,0.434545,-0.302703,0.18487]"
        );
        let numbers = |text| -> Vec<f64> { serde_json::from_str(&placeholder(text, 768)).unwrap() };
        let vector = numbers("[a.service] failed");
        assert_eq!(vector.len(), 768);
        assert!((vector.iter().map(|v| v * v).sum::<f64>() - 1.0).abs() < 1e-3);
        assert_ne!(vector, numbers("[a.service] started"));
    }

    #[test]
    fn embeds_a_flood_once_and_moves_the_cursor_only_past_stored_rows() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1/", server.server_addr());
        let worker = std::thread::spawn(move || {
            let reply =
                r#"{"data":[{"index":1,"embedding":[2]},{"index":0,"embedding":[1,1e-7]}]}"#;
            let mut request = server.recv().unwrap();
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            request
                .respond(tiny_http::Response::from_string(reply))
                .unwrap();
            body
        });
        let remote = streamer(&["--endpoint", &endpoint, "--model", "m", "--mock-db"]);
        let line = |unit: &str, cursor: &str| {
            format!(r#"{{"PRIORITY":"3","_COMM":"{unit}","MESSAGE":"down","__CURSOR":"{cursor}"}}"#)
        };
        let batch =
            ["d", "e", "d"].map(|unit| remote.record(&Json::parse(&line(unit, "")).unwrap()));
        let values = remote.values(&batch.map(Option::unwrap));
        let vectors: Vec<_> = values
            .chunks(COLUMNS)
            .map(|row| row[4].as_deref())
            .collect();
        assert_eq!(vectors, [Some("[1,1e-07]"), Some("[2]"), Some("[1,1e-07]")]);
        assert!(values
            .chunks(COLUMNS)
            .all(|row| row[7].as_deref() == Some("m")));
        assert_eq!(
            worker.join().unwrap(),
            r#"{"input": ["[d] down", "[e] down"], "model": "m"}"#
        );

        // Nothing listens on port 1. Input of its own never has the live journal's cursor file.
        let dir = tempfile::tempdir().unwrap();
        let cursor = dir.path().join("d/cursor");
        let named = cursor.to_str().unwrap();
        let run = |args: &[&str], journal: String| {
            let given = [args, &["--mock-embeddings", "--db-port=1", "--once"]].concat();
            let mut streamer = streamer(&given);
            let mut counts = Counts::default();
            let ended = streamer.consume(journal.as_bytes(), None, &mut counts);
            (ended.is_ok(), counts)
        };
        let journal = |last: &str| format!("{}\nnot json\n{}\n", line("d", "a"), line("d", last));
        let counts = |records, batches, errors| Counts {
            records,
            batches,
            errors,
            failed: errors > 0,
        };
        for (args, last, ends, want) in [
            (&["--cursor-file", named][..], "c", true, counts(2, 0, 1)),
            // The batch after a failed one is not read.
            (&["--batch-size=1"], "c", true, counts(1, 0, 1)),
            (
                &["--mock-db", "--cursor-file", named],
                "c",
                true,
                counts(2, 1, 0),
            ),
            (&["--mock-db"], "", false, counts(1, 0, 0)),
            (
                &["--mock-db", "--input-file", "x"],
                "",
                true,
                counts(2, 1, 0),
            ),
        ] {
            assert_eq!(run(args, journal(last)), (ends, want), "{args:?}");
            assert!(!cursor.exists(), "{args:?}");
        }

        let keeps = |args: &[&str]| streamer(args).cursor_file;
        assert_eq!(keeps(&[]), Some(CURSOR_FILE.into()));
        assert_eq!(keeps(&["--cursor-file="]), Some(CURSOR_FILE.into()));
        assert_eq!(keeps(&["--input-file=x"]), None);
        assert_eq!(
            keeps(&["--input-file=x", "--cursor-file", CURSOR_FILE]),
            None
        );
        assert_eq!(
            keeps(&["--mock-e", "--cursor-file", named]),
            Some(cursor.clone())
        );
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        // Also where neither the file nor its folder is there yet, and by a path from the current folder.
        let here = std::env::current_dir().unwrap();
        for (given, live) in [
            (link.join("x"), dir.path().join("x")),
            (link.join("none/x"), dir.path().join("none/x")),
            ("none".into(), here.join("none")),
        ] {
            let given = given.display().to_string();
            assert_eq!(private(Some(&given), &live), None, "{given}");
            assert!(private(Some(&given), &cursor).is_some(), "{given}");
        }

        let streamer = streamer(&["--cursor-file", named]);
        assert_eq!(streamer.saved_cursor().unwrap(), None);
        for (text, kept) in [
            ("s=1;i=2", Some("s=1;i=2")),
            ("s=3", Some("s=3")),
            ("", Some("s=3")),
        ] {
            streamer.save_cursor(Some(text)).unwrap();
            assert_eq!(streamer.saved_cursor().unwrap().as_deref(), kept);
        }
        assert_eq!(fs::read_dir(cursor.parent().unwrap()).unwrap().count(), 1);
        for broken in [&b" \n"[..], b"\xff"] {
            fs::write(&cursor, broken).unwrap();
            assert!(streamer.saved_cursor().is_err(), "{broken:?}");
        }
    }

    #[test]
    fn checks_its_limits_and_paces_only_a_backlog() {
        for (args, fine) in [
            (&["--batch-size=8191", "--db-port=65535"][..], true),
            (&["--batch-size=8192"], false),
            (&["--batch-size=0"], false),
            (&["--flush-interval=0"], false),
            (&["--flush-interval=nan"], false),
            (&["--flush-interval=inf"], false),
            (&["--db-port=0"], false),
            (&["--db-port=65536"], false),
        ] {
            let streamer = streamer(args);
            assert_eq!(
                streamer.check(&given(args).unwrap()).is_ok(),
                fine,
                "{args:?}"
            );
        }

        let config = "[psi]\nenable = true\nsample_interval_ms = 2000\nwarning_threshold = 40\n\
            critical_threshold = 70\ncpu_busy_threshold_pct = 90\nclear_margin_pct = 10\n";
        let pacing = |config: &str| Pacing::new(&toml::from_str(config).unwrap(), 5.0);
        let clock = Instant::now();
        let at = |second: i64| DateTime::from_timestamp(second, 0).unwrap();
        for (config, level, seconds) in [
            (config, NORMAL, 2.0),
            (config, WARNING, 5.0),
            (config, CRITICAL, 7.0),
            // No usable settings.
            ("", NORMAL, 5.0),
            (&*config.replace("= 40", "= 80"), NORMAL, 5.0),
        ] {
            let mut pacing = pacing(config);
            assert_eq!(pacing.wait(at(1), at(100), clock), Some(0.0), "the first");
            pacing.stored(level, clock);
            assert_eq!(pacing.wait(at(1), at(100), clock), Some(seconds), "{level}");
            // Idle time counts, and a batch that has caught up starts over.
            let later = clock + Duration::from_secs(1);
            assert_eq!(pacing.wait(at(1), at(100), later), Some(seconds - 1.0));
            assert_eq!(pacing.wait(at(100), at(100), clock), None);
            assert_eq!(pacing.wait(at(1), at(100), clock), Some(0.0));
        }
        let mut slow = pacing(&config.replace("2000", "400000"));
        slow.stored(CRITICAL, clock);
        assert_eq!(slow.wait(at(1), at(100), clock), Some(PATIENCE));
    }
}
