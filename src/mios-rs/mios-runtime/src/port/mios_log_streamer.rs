// AI-hint: Follows journald's error-level records, embeds each distinct line and batch-inserts them into the pgvector log table, resuming from a saved cursor.
// AI-related: usr/lib/systemd/system/mios-log-streamer.service, usr/share/mios/postgres/schema-init.sql, usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py
use crate::support::{self, at, Json, Outcome};
use chrono::Datelike;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-log-streamer", main)];

const CURSOR_FILE: &str = "/var/lib/mios/log-streamer/cursor.state";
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
  --cursor-file TEXT    Cursor state file
  --input-file TEXT     Read JSON lines from a file, or '-' for stdin, not journalctl
  --since TEXT          Where to start when no cursor is saved (e.g. '1 hour ago')
  --once                Process the available records and exit
  --mock-embeddings     Use hash-derived vectors, not the endpoint
  --mock-db             Format batches without running the insert
  --dry-run             Same as --mock-db
  --db-host TEXT        PostgreSQL host
  --db-port N           PostgreSQL port
  --db-name TEXT        PostgreSQL database name
  --db-user TEXT        PostgreSQL user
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
    ts: String,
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
    cursor_file: String,
    mock_embeddings: bool,
    mock_db: bool,
    psql: &'static str,
    database: [String; 4],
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
        Err(problem) => {
            eprintln!(
                "usage: mios-log-streamer [-h] [options]\nmios-log-streamer: error: {problem}"
            );
            return 2;
        }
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
    let streamer = Streamer::new(&config(), given)?;
    let (mut child, input) = streamer.open(given)?;
    let counts = streamer.consume(BufReader::new(UntilInterrupt(input)));
    if let Some(child) = &mut child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let (records, batches, errors) = counts?;
    let text = if given.contains_key("--json") {
        let status = if errors == 0 { "success" } else { "degraded" };
        let mock = streamer.mock_db || streamer.mock_embeddings;
        format!("{{\n  \"status\": \"{status}\",\n  \"records_processed\": {records},\n  \"batches_flushed\": {batches},\n  \"errors\": {errors},\n  \"mock_mode\": {mock}\n}}")
    } else {
        format!("[mios-log-streamer] Finished. Processed {records} records into {batches} batches (errors={errors}).")
    };
    let _ = writeln!(io::stdout(), "{text}");
    Ok(i32::from(errors != 0))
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
        Ok(Streamer {
            priority: number("--priority", "min_priority", 3.0)? as i64,
            batch_size: number("--batch-size", "batch_size", 50.0)? as i64,
            flush_interval: number("--flush-interval", "flush_interval_s", 5.0)?,
            endpoint: text("--endpoint", endpoint),
            model: text("--model", model),
            dim: number("", "embedding_dim", 768.0)? as usize,
            table: pipe("target_table").map_or("system_logs".into(), scalar),
            exclude_units,
            not_errors: regex::RegexSet::new(list("not_error_patterns"))?,
            cursor_file: text("--cursor-file", CURSOR_FILE.into()),
            mock_embeddings: given.contains_key("--mock-embeddings"),
            mock_db: given.contains_key("--mock-db") || given.contains_key("--dry-run"),
            psql: "psql",
            database: [
                text("--db-host", "127.0.0.1".into()),
                text("--db-port", "5432".into()).trim().into(),
                text("--db-user", "postgres".into()),
                text("--db-name", "mios".into()),
            ],
        })
    }

    /// The record source; a missing input file or journalctl reads as empty.
    fn open(&self, given: &Given) -> Outcome<(Option<Child>, Box<dyn Read>)> {
        let input = given.get("--input-file").map(String::as_str);
        if let Some(path) = input.filter(|path| !path.is_empty()) {
            let source: Box<dyn Read> = match fs::File::open(path) {
                _ if path == "-" => Box::new(io::stdin()),
                Ok(file) => Box::new(file),
                Err(e) if e.kind() == ErrorKind::NotFound => Box::new(io::empty()),
                Err(e) => return Err(format!("{path}: {e}").into()),
            };
            return Ok((None, source));
        }
        let mut journal = Command::new("journalctl");
        journal.args(["-o", "json", "-p"]);
        journal.arg(format!("0..{}", self.priority));
        journal.arg("--no-pager");
        if !given.contains_key("--once") && input.is_none() {
            journal.arg("-f");
        }
        if let Some(cursor) = self.saved_cursor() {
            journal.args(["--after-cursor", &cursor]);
        } else if let Some(since) = given.get("--since").filter(|since| !since.is_empty()) {
            journal.args(["--since", since]);
        }
        let mut child = journal
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        let output = child.as_mut().and_then(|child| child.stdout.take());
        Ok((
            child,
            output.map_or(Box::new(io::empty()), |pipe| Box::new(pipe)),
        ))
    }

    fn saved_cursor(&self) -> Option<String> {
        let path = Path::new(&self.cursor_file);
        let text = path.is_file().then(|| fs::read_to_string(path).ok())??;
        Some(text.trim().to_owned()).filter(|cursor| !cursor.is_empty())
    }

    fn save_cursor(&self, cursor: &str) -> io::Result<()> {
        if let Some(dir) = Path::new(&self.cursor_file).parent() {
            fs::create_dir_all(dir)?;
        }
        let temp = format!("{}.tmp", self.cursor_file);
        fs::write(&temp, cursor)?;
        fs::rename(&temp, &self.cursor_file)
    }

    fn consume(&self, mut input: impl BufRead) -> Outcome<(i64, i64, i64)> {
        let (mut records, mut batches, mut errors) = (0, 0, 0);
        let mut batch = Vec::new();
        let mut line = Vec::new();
        let mut flushed = Instant::now();
        loop {
            line.clear();
            let ended = input.read_until(b'\n', &mut line)? == 0;
            // An interrupted run drops its partial batch: the cursor still points before it.
            if interrupted() || (ended && batch.is_empty()) {
                return Ok((records, batches, errors));
            }
            if !ended {
                let Some(record) = serde_json::from_slice(&line)
                    .ok()
                    .and_then(|raw| self.record(&raw))
                else {
                    continue;
                };
                batch.push(record);
                records += 1;
                if (batch.len() as i64) < self.batch_size
                    && flushed.elapsed().as_secs_f64() < self.flush_interval
                {
                    continue;
                }
            }
            if self.flush(&batch)? {
                batches += 1;
            } else if !interrupted() {
                errors += 1;
            }
            batch.clear();
            flushed = Instant::now();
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
        let message = message.trim_matches(blank);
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
        if self.exclude_units.contains(&unit) || self.not_errors.is_match(message) {
            return None;
        }
        let ts = match raw.get("__REALTIME_TIMESTAMP") {
            Some(Json::Str(text)) => text.trim().parse().ok(),
            Some(Json::Int(micros)) => Some(*micros),
            _ => None,
        }
        .and_then(chrono::DateTime::from_timestamp_micros)
        // A year PostgreSQL cannot read would fail the whole batch.
        .filter(|ts| (1..=9999).contains(&ts.year()))
        .unwrap_or_else(chrono::Utc::now);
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
            message: message.to_owned(),
            metadata: Json::Dict(metadata.collect()).dumps(false, true),
            ts: ts
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
                .replace(".000000", ""),
            cursor: raw
                .get("__CURSOR")
                .and_then(Json::as_str)
                .map(str::to_owned),
        })
    }

    /// Embed and insert `batch`, then move the cursor past it. False means the insert failed.
    fn flush(&self, batch: &[Record]) -> Outcome<bool> {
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
            Some(_) if !self.model.is_empty() => literal(&self.model),
            _ => "NULL".into(),
        };
        let vectors = remote.unwrap_or_else(|| {
            distinct
                .iter()
                .map(|text| placeholder(text, self.dim))
                .collect()
        });
        let stored = self.mock_db || self.insert(&self.sql(batch, &slots, &vectors, &version));
        let cursor = batch.last().and_then(|record| record.cursor.as_deref());
        if let Some(cursor) =
            cursor.filter(|c| stored && !c.is_empty() && !self.cursor_file.is_empty())
        {
            self.save_cursor(cursor)
                .map_err(|e| format!("{}: {e}", self.cursor_file))?;
        }
        Ok(stored)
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

    fn sql(&self, batch: &[Record], slots: &[usize], vectors: &[String], version: &str) -> String {
        let rows = batch.iter().zip(slots).map(|(r, slot)| {
            format!(
                "({}, {}, {}, {}::jsonb, '{}'::vector, '{}', 'local', {version})",
                literal(&r.unit),
                r.priority,
                literal(&r.message),
                literal(&r.metadata),
                vectors[*slot],
                r.ts
            )
        });
        format!(
            "INSERT INTO {} (unit, priority, message, metadata, emb, ts, origin_node, emb_version)\nVALUES\n  {};\n",
            self.table,
            rows.collect::<Vec<_>>().join(",\n  ")
        )
    }

    /// A host without psql counts as stored: the stream carries on and nothing is kept.
    fn insert(&self, sql: &str) -> bool {
        let [host, port, user, name] = &self.database;
        let target = [self.psql, "-h", host, "-p", port, "-U", user, "-d", name];
        let argv = [&target[..], &["-v", "ON_ERROR_STOP=1", "-q"]].concat();
        match support::run(&argv, Some(sql.as_bytes()), None) {
            Ok(done) => done.code == 0,
            Err(_) => !on_path(self.psql),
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

/// Whether PATH has an executable `name`: one that is there but cannot start is a failure.
fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|dir| {
        fs::metadata(dir.join(name))
            .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
    })
}

fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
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

    fn streamer(dir: &Path, options: &[&str]) -> Streamer {
        let config: toml::Value = toml::from_str(
            r#"
            [logging.pipeline]
            embedding_dim = 10
            not_error_patterns = ['\bLOG:  connection (received|authenticated|authorized)']
            "#,
        )
        .unwrap();
        let cursor = dir.join("d/cursor").display().to_string();
        let mut args = vec!["--cursor-file".to_owned(), cursor];
        args.extend(options.iter().map(|option| option.to_string()));
        Streamer::new(&config, &parse_args(&args).unwrap()).unwrap()
    }

    fn parse(streamer: &Streamer, line: &str) -> Option<Record> {
        streamer.record(&Json::parse(line).unwrap())
    }

    #[test]
    fn rows_match_the_python_statement() {
        let dir = tempfile::tempdir().unwrap();
        let streamer = streamer(dir.path(), &[]);
        let batch: Vec<_> = [
            r#"{"PRIORITY":"2","_SYSTEMD_UNIT":"mal'icious.service","MESSAGE":" \u001f'); DROP TABLE x; -- é ","__REALTIME_TIMESTAMP":"1724698800000000","_PID":"10442","_HOSTNAME":"n'1","_CMDLINE":"é"}"#,
            r#"{"PRIORITY":3,"MESSAGE":[222,173,190,239,72],"SYSLOG_IDENTIFIER":"kernel","__REALTIME_TIMESTAMP":"1724698800123456"}"#,
            r#"{"PRIORITY":"1","MESSAGE":null,"_COMM":[105,10,110],"__REALTIME_TIMESTAMP":"1"}"#,
        ]
        .iter()
        .map(|line| parse(&streamer, line).unwrap())
        .collect();
        let vectors = ["[0.5]".to_owned(), "[1]".to_owned()];
        assert_eq!(
            streamer.sql(&batch, &[0, 1, 0], &vectors, "NULL"),
            r#"INSERT INTO system_logs (unit, priority, message, metadata, emb, ts, origin_node, emb_version)
VALUES
  ('mal''icious.service', 2, '''); DROP TABLE x; -- é', '{"pid": "10442", "hostname": "n''1", "cmdline": "\u00e9"}'::jsonb, '[0.5]'::vector, '2024-08-26T19:00:00+00:00', 'local', NULL),
  ('kernel', 3, 'ޭ��H', '{"hostname": "localhost"}'::jsonb, '[1]'::vector, '2024-08-26T19:00:00.123456+00:00', 'local', NULL),
  ('in', 1, 'None', '{"hostname": "localhost"}'::jsonb, '[0.5]'::vector, '1970-01-01T00:00:00.000001+00:00', 'local', NULL);
"#
        );
    }

    #[test]
    fn records_that_are_not_errors_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let streamer = streamer(dir.path(), &[]);
        for line in [
            r#"{"PRIORITY":"4","MESSAGE":"warning"}"#,
            r#"{"MESSAGE":"no priority"}"#,
            r#"{"PRIORITY":"1"}"#,
            r#"{"PRIORITY":"3","MESSAGE":"embed failed","_SYSTEMD_UNIT":"mios-log-streamer.service"}"#,
            r#"{"PRIORITY":"3","MESSAGE":"[8] LOG:  connection authenticated: x"}"#,
        ] {
            assert!(parse(&streamer, line).is_none(), "{line}");
        }
    }

    #[test]
    fn placeholder_vectors_match_python() {
        assert_eq!(
            placeholder("[d] dup", 10),
            "[0.35685,0.150414,-0.173134,-0.390781,-0.111765,-0.537484,0.226568,0.434545,-0.302703,0.18487]"
        );
    }

    #[test]
    fn placeholder_vectors_have_full_length_and_unit_norm() {
        let numbers = |text| -> Vec<f64> { serde_json::from_str(&placeholder(text, 768)).unwrap() };
        let vector = numbers("[a.service] failed");
        assert_eq!(vector.len(), 768);
        assert!((vector.iter().map(|v| v * v).sum::<f64>() - 1.0).abs() < 1e-3);
        assert_ne!(vector, numbers("[a.service] started"));
    }

    #[test]
    fn a_flood_is_embedded_once_and_a_failed_insert_keeps_the_cursor() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1/", server.server_addr());
        let worker = std::thread::spawn(move || {
            let reply =
                r#"{"data":[{"index":1,"embedding":[2]},{"index":0,"embedding":[1,1e-7]}]}"#;
            [(); 2].map(|()| {
                let mut request = server.recv().unwrap();
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                request
                    .respond(tiny_http::Response::from_string(reply))
                    .unwrap();
                body
            })
        });
        let dir = tempfile::tempdir().unwrap();
        let options = [
            "--endpoint",
            &endpoint,
            "--model",
            "m",
            "--db-port",
            "1",
            "--mock-db",
        ];
        let mut streamer = streamer(dir.path(), &options);
        assert_eq!(streamer.embed(&["a", "b"]).unwrap(), ["[1,1e-07]", "[2]"]);

        let journal = |cursor: &str| {
            let line = r#"{"PRIORITY":"3","_COMM":"d","MESSAGE":"down","__CURSOR":"#;
            format!("{line}\"a\"}}\nnot json\n{line}\"{cursor}\"}}\n")
        };
        let counts = streamer.consume(journal("c1").as_bytes()).unwrap();
        assert_eq!(counts, (2, 1, 0));
        assert_eq!(streamer.saved_cursor().as_deref(), Some("c1"));

        assert_eq!(
            worker.join().unwrap(),
            [
                r#"{"input": ["a", "b"], "model": "m"}"#,
                r#"{"input": ["[d] down"], "model": "m"}"#
            ]
        );

        streamer.mock_embeddings = true;
        streamer.mock_db = false;
        streamer.psql = "false";
        let counts = streamer.consume(journal("c2").as_bytes()).unwrap();
        assert_eq!(counts, (2, 0, 1));
        assert_eq!(streamer.saved_cursor().as_deref(), Some("c1"));

        // A host without psql counts as stored.
        streamer.psql = "no-such-psql";
        let counts = streamer.consume(journal("c3").as_bytes()).unwrap();
        assert_eq!(counts, (2, 1, 0));
        assert_eq!(streamer.saved_cursor().as_deref(), Some("c3"));
    }

    #[test]
    fn options_follow_argparse() {
        let parse =
            |args: &[&str]| parse_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        let given = parse(&["--batch=3", "--in", "-", "--priority", "-1", "--mock-e"]).unwrap();
        assert_eq!(
            (&*given["--batch-size"], &*given["--input-file"]),
            ("3", "-")
        );
        assert!(given.contains_key("--mock-embeddings"));
        for bad in [
            &["--mock"][..],
            &["--since", "-1h"],
            &["--priority", "x"],
            &["x"],
            &["--json=1"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
