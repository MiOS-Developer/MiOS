// AI-hint: Weekly PostgreSQL upkeep: VACUUM ANALYZE of the vector tables, then REINDEX CONCURRENTLY of every HNSW and IVFFlat index.
// AI-related: usr/lib/systemd/system/mios-pgvector-optimize.service, usr/lib/systemd/system/mios-pgvector-optimize.timer, usr/libexec/mios/mios-pg-query
use crate::support::{at, config, run, Json, Outcome};
use std::{
    env,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-pgvector-optimize.py", main)];

/// Below `MIOS_ROOT`, or below / without it.
const TRANSPORT: &str = "usr/libexec/mios/mios-pg-query";
const QUERY_SECONDS: u64 = 60;
const EXEC_SECONDS: u64 = 600;
const USAGE: &str = "usage: mios-pgvector-optimize.py [-h] [--db DB] [--host HOST] [--port PORT] [--user USER]
                                 [--parallel PARALLEL] [--tables [TABLES ...]] [--dry-run] [--json] [--mock]";
const HELP: &str = "
MiOS pgvector VACUUM ANALYZE and Concurrent HNSW Reindexing Engine

options:
  -h, --help            show this help message and exit
  --db DB               Database name (default: layered SSOT)
  --host HOST           PostgreSQL host (default: layered SSOT)
  --port PORT           PostgreSQL port
  --user USER           PostgreSQL user (default: layered SSOT)
  --parallel PARALLEL   Parallel workers for VACUUM
  --tables [TABLES ...]
                        Explicit tables to vacuum (default: all vector tables)
  --dry-run             Print operations without executing SQL
  --json                Output summary in JSON format
  --mock                Mock execution mode for CI / test verification";

const VECTOR_TABLES: [&str; 11] = [
    "knowledge",
    "agent_memory",
    "event",
    "tool_call",
    "skill",
    "verb",
    "directory_entry",
    "config_kv",
    "embeddings",
    "mios_rag",
    "person_pref",
];

const DEAD_TUPLES: &str = "
SELECT schemaname, relname, n_live_tup, n_dead_tup,
    ROUND(CASE WHEN (n_live_tup + n_dead_tup) > 0
          THEN (n_dead_tup::float / (n_live_tup + n_dead_tup)::float * 100)::numeric
          ELSE 0 END, 2)
FROM pg_stat_user_tables
ORDER BY n_dead_tup DESC;
";
const MOCK_DEAD_TUPLES: [(&str, i64, i64, f64); 3] = [
    ("knowledge", 50000, 4500, 8.26),
    ("agent_memory", 12000, 1500, 11.11),
    ("event", 100000, 800, 0.79),
];

const VECTOR_INDEXES: &str = "
SELECT c.relname, t.relname, am.amname
FROM pg_class c
JOIN pg_index i ON c.oid = i.indexrelid
JOIN pg_class t ON i.indrelid = t.oid
JOIN pg_am am ON c.relam = am.oid
WHERE am.amname IN ('hnsw', 'ivfflat')
ORDER BY t.relname, c.relname;
";
const MOCK_INDEXES: &str = "knowledge_emb_hnsw\tknowledge\thnsw
agent_memory_emb_hnsw\tagent_memory\thnsw
mios_rag_emb_hnsw\tmios_rag\thnsw
config_kv_emb_hnsw\tconfig_kv\thnsw";

#[derive(Default)]
struct Options {
    db: Option<String>,
    host: Option<String>,
    user: Option<String>,
    port: Option<i64>,
    parallel: Option<i64>,
    tables: Vec<String>,
    dry_run: bool,
    json: bool,
    mock: bool,
    help: bool,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut found = Options::default();
    // As argparse reads it: "-", a negative number or a dashed text with a space is a value, not an option.
    let is_value = |arg: &&String| {
        arg.strip_prefix('-').is_none_or(|text| {
            text.contains(' ') || text.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
    };
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| rest.next_if(is_value).cloned())
                .ok_or(format!("argument {flag}: expected one argument"))
        };
        let number = |text: String| {
            let parsed = text.trim().parse::<i64>();
            parsed.map_err(|_| format!("argument {flag}: invalid int value: '{text}'"))
        };
        match flag {
            "--db" => found.db = Some(value()?),
            "--host" => found.host = Some(value()?),
            "--user" => found.user = Some(value()?),
            "--port" => found.port = Some(number(value()?)?),
            "--parallel" => found.parallel = Some(number(value()?)?),
            "--tables" => {
                found.tables = match inline {
                    Some(table) => vec![table],
                    None => std::iter::from_fn(|| rest.next_if(is_value).cloned()).collect(),
                }
            }
            _ if inline.is_some() => return Err(format!("unrecognized arguments: {arg}")),
            "--dry-run" => found.dry_run = true,
            "--json" => found.json = true,
            "--mock" => found.mock = true,
            "-h" | "--help" => {
                found.help = true;
                return Ok(found);
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    Ok(found)
}

struct Optimizer<'a> {
    db: String,
    host: String,
    user: String,
    port: i64,
    parallel: i64,
    dry_run: bool,
    mock: bool,
    transport: &'a str,
}

/// One statement that ran, and what its report row says about it.
struct Step {
    about: Vec<(&'static str, String)>,
    ms: f64,
    status: &'static str,
    error: Option<String>,
}

fn ms_since(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 1e5).round() / 100.0
}

impl<'a> Optimizer<'a> {
    fn new(
        asked: &Options,
        ssot: &toml::Value,
        env: impl Fn(&str) -> Option<String>,
        transport: &'a str,
    ) -> Outcome<Self> {
        let env = |name: &str| env(name).filter(|value| !value.is_empty());
        let ports = at(ssot, "ports");
        if ports.is_some_and(|table| !table.is_table()) {
            return Err("SSOT [ports] must be a table".into());
        }
        let ports = ports.and_then(toml::Value::as_table);
        let malformed = ports
            .into_iter()
            .flatten()
            .find(|(key, value)| !match key.as_str() {
                "stack_id" => value.as_integer().is_some_and(|n| n >= 0),
                "categories" | "internal_pairs" => value.is_table(),
                "stale_fallbacks" | "unbound" => value.is_array(),
                _ => value.as_integer().is_some_and(|n| (0..=65535).contains(&n)),
            });
        if let Some((key, value)) = malformed {
            return Err(format!("SSOT [ports].{key} is not valid: {value}").into());
        }
        if ports.is_some_and(|ports| !ports.is_empty() && !ports.contains_key("stack_id")) {
            return Err("SSOT [ports].stack_id is missing".into());
        }
        let upkeep = at(ssot, "database.pgvector_maintenance");
        if upkeep.is_some_and(|table| !table.is_table()) {
            return Err("SSOT [database.pgvector_maintenance] must be a table".into());
        }
        let parallel = match upkeep.and_then(|table| table.get("vacuum_parallel_workers")) {
            None => Some(0),
            Some(toml::Value::String(text)) if text.is_empty() => Some(0),
            Some(toml::Value::String(text)) => text.trim().parse().ok(),
            Some(workers) => workers.as_integer(),
        }
        .ok_or("SSOT [database.pgvector_maintenance].vacuum_parallel_workers must be an integer")?;
        let parallel = if parallel == 0 { 4 } else { parallel };
        let port = match asked.port {
            Some(port) => Some(port),
            None => match env("MIOS_PORTS_PGVECTOR").or_else(|| env("MIOS_PG_PORT")) {
                Some(text) => text.trim().parse().ok(),
                None => at(ssot, "ports.pgvector").and_then(toml::Value::as_integer),
            },
        }
        .ok_or("SSOT [ports].pgvector must resolve to a host listener")?;
        let missing = "SSOT PostgreSQL identity/host/port is missing or invalid";
        let named = |given: &Option<String>, variable: &str, key: &str| {
            let given = given.clone().filter(|value| !value.is_empty());
            let set = || Some(at(ssot, key)?.as_str()?.to_owned());
            let value = given.or_else(|| env(variable)).or_else(set);
            value.filter(|value| !value.trim().is_empty())
        };
        if !(1..=65535).contains(&port) {
            return Err(missing.into());
        }
        Ok(Self {
            db: named(&asked.db, "MIOS_PGVECTOR_DB", "pgvector.db").ok_or(missing)?,
            host: named(&asked.host, "MIOS_PGVECTOR_HOST", "pgvector.host").ok_or(missing)?,
            user: named(&asked.user, "MIOS_PGVECTOR_USER", "pgvector.user").ok_or(missing)?,
            port,
            parallel: asked.parallel.unwrap_or(parallel).max(1),
            dry_run: asked.dry_run,
            mock: asked.mock,
            transport,
        })
    }

    /// The shared client signs in for us; a refusal is reported, never retried another way.
    fn send(&self, sql: &str, seconds: u64) -> Outcome<String> {
        if !Path::new(self.transport).is_file() {
            let path = self.transport;
            return Err(format!("canonical mios-pg-query transport is missing: {path}").into());
        }
        let argv = [
            "env",
            &format!("MIOS_PGVECTOR_HOST={}", self.host),
            &format!("MIOS_PG_PORT={}", self.port),
            &format!("MIOS_PORTS_PGVECTOR={}", self.port),
            &format!("MIOS_PGVECTOR_USER={}", self.user),
            &format!("MIOS_PGVECTOR_DB={}", self.db),
            &format!("MIOS_PG_QUERY_TIMEOUT_S={seconds}"),
            self.transport,
        ];
        let limit = Duration::from_secs(seconds);
        let done = run(&argv, Some(sql.as_bytes()), Some(limit))
            .map_err(|_| "PostgreSQL transport could not be started")?;
        if done.timed_out {
            return Err(format!("PostgreSQL transport timed out after {seconds}s").into());
        }
        if done.code != 0 {
            return Err(format!("PostgreSQL transport failed (exit {})", done.code).into());
        }
        Ok(String::from_utf8(done.stdout)?.trim().to_owned())
    }

    fn dead_tuples(&self) -> Outcome<Vec<Json>> {
        let row = |schema: Option<&str>, table: &str, live: i64, dead: i64, percent: f64| {
            let schema = schema.map(|name| ("schemaname".to_owned(), Json::Str(name.into())));
            let rest = [
                ("table_name", Json::Str(table.into())),
                ("live_tuples", Json::Int(live)),
                ("dead_tuples", Json::Int(dead)),
                ("dead_tuple_pct", Json::Float(percent)),
            ];
            let rest = rest.map(|(key, value)| (key.to_owned(), value));
            Json::Dict(schema.into_iter().chain(rest).collect())
        };
        if self.mock {
            return Ok(MOCK_DEAD_TUPLES
                .map(|(table, live, dead, percent)| row(None, table, live, dead, percent))
                .into());
        }
        let rows = self.send(DEAD_TUPLES, QUERY_SECONDS)?;
        // Only unsigned digits count, so a NaN or a sign never reaches the report.
        let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
        let count = |text: &str| text.parse().ok().filter(|_| digits(text)).unwrap_or(0);
        let share = |text: &str| {
            let plain = digits(&text.replacen('.', "", 1));
            text.parse().ok().filter(|_| plain).unwrap_or(0.0)
        };
        Ok(rows
            .lines()
            .filter_map(|line| match line.split('\t').collect::<Vec<_>>()[..] {
                [schema, table, live, dead, percent, ..] => Some(row(
                    Some(schema),
                    table,
                    count(live),
                    count(dead),
                    share(percent),
                )),
                _ => None,
            })
            .collect())
    }

    fn step(&self, mut about: Vec<(&'static str, String)>, sql: String) -> Step {
        let start = Instant::now();
        let mut error = None;
        if self.dry_run {
            let _ = writeln!(std::io::stderr(), "[DRY-RUN] {sql}");
        } else if !self.mock {
            error = self.send(&sql, EXEC_SECONDS).err().map(|e| e.to_string());
        }
        about.push(("command", sql));
        Step {
            about,
            ms: ms_since(start),
            status: match (self.dry_run, &error) {
                (true, _) => "dry_run",
                (_, Some(_)) => "error",
                _ => "success",
            },
            error,
        }
    }

    fn vacuum(&self, tables: &[String]) -> Vec<Step> {
        let known = VECTOR_TABLES.map(String::from);
        let tables = if tables.is_empty() { &known } else { tables };
        let sql = |table| format!("VACUUM (ANALYZE, PARALLEL {}) {table};", self.parallel);
        tables
            .iter()
            .map(|table| self.step(vec![("table", table.clone())], sql(table)))
            .collect()
    }

    fn reindex(&self) -> Outcome<Vec<Step>> {
        let rows = if self.mock {
            MOCK_INDEXES.to_owned()
        } else {
            self.send(VECTOR_INDEXES, QUERY_SECONDS)?
        };
        Ok(rows
            .lines()
            .filter_map(|line| match line.split('\t').collect::<Vec<_>>()[..] {
                [index, table, kind] => Some(self.step(
                    vec![
                        ("index_name", index.into()),
                        ("table_name", table.into()),
                        ("index_type", kind.into()),
                    ],
                    // CONCURRENTLY keeps the index readable while it is rebuilt.
                    format!("REINDEX INDEX CONCURRENTLY {index};"),
                )),
                _ => None,
            })
            .collect())
    }

    /// The report text, and whether every statement succeeded.
    fn optimize(&self, tables: &[String], json: bool) -> Outcome<(String, bool)> {
        let start = Instant::now();
        let dead = self.dead_tuples()?;
        let vacuumed = self.vacuum(tables);
        let reindexed = self.reindex()?;
        let total = ms_since(start);
        let clean = vacuumed.iter().chain(&reindexed).all(|s| s.error.is_none());
        let status = if clean {
            "completed"
        } else {
            "completed_with_errors"
        };
        if json {
            let text = |value: &str| Json::Str(value.into());
            let details = |steps: &[Step]| {
                let row = |step: &Step| {
                    let about = step.about.iter().map(|(key, value)| (*key, text(value)));
                    dict(about.chain([
                        ("elapsed_ms", Json::Float(step.ms)),
                        ("status", text(step.status)),
                        ("error", step.error.as_deref().map_or(Json::Null, text)),
                    ]))
                };
                Json::List(steps.iter().map(row).collect())
            };
            let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
            let report = dict([
                ("timestamp", Json::Str(now)),
                ("database", text(&self.db)),
                ("host", text(&self.host)),
                ("port", Json::Int(self.port)),
                ("dry_run", Json::Bool(self.dry_run)),
                ("mock", Json::Bool(self.mock)),
                ("parallel_workers", Json::Int(self.parallel)),
                ("dead_tuple_stats", Json::List(dead)),
                ("tables_vacuumed", Json::Int(vacuumed.len() as i64)),
                ("vacuum_details", details(&vacuumed)),
                ("indexes_reindexed", Json::Int(reindexed.len() as i64)),
                ("reindex_details", details(&reindexed)),
                ("total_elapsed_ms", Json::Float(total)),
                ("status", text(status)),
            ]);
            return Ok((report.pretty(2, false, true) + "\n", clean));
        }
        let mode = match (self.mock, self.dry_run) {
            (true, _) => "MOCK",
            (_, true) => "DRY-RUN",
            _ => "LIVE",
        };
        let sum = |steps: &[Step]| steps.iter().fold(0.0, |all, step| all + step.ms);
        let tag = "[mios-pgvector-optimize]";
        let mut lines = vec![
            format!(
                "{tag} Starting optimization for DB '{}' on {}:{}",
                self.db, self.host, self.port
            ),
            format!("{tag} Mode: {mode}"),
            format!(
                "{tag} Vacuumed {} tables in {:.1}ms",
                vacuumed.len(),
                sum(&vacuumed)
            ),
        ];
        lines.extend(vacuumed.iter().map(|step| {
            let (table, status) = (&step.about[0].1, step.status);
            format!("  - Table '{table}': {status} ({:?}ms)", step.ms)
        }));
        lines.push(format!(
            "{tag} Reindexed {} vector indexes concurrently in {:.1}ms",
            reindexed.len(),
            sum(&reindexed)
        ));
        lines.extend(reindexed.iter().map(|step| {
            let (index, table, kind) = (&step.about[0].1, &step.about[1].1, &step.about[2].1);
            let status = step.status;
            format!(
                "  - Index '{index}' ({kind}) on '{table}': {status} ({:?}ms)",
                step.ms
            )
        }));
        lines.push(format!(
            "{tag} Total execution time: {total:?}ms (Status: {status})\n"
        ));
        Ok((lines.join("\n"), clean))
    }
}

fn dict<'k>(rows: impl IntoIterator<Item = (&'k str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn main(args: &[String]) -> i32 {
    let mut stderr = std::io::stderr();
    let asked = match parse(args) {
        Ok(asked) => asked,
        Err(why) => {
            let _ = writeln!(stderr, "{USAGE}\nmios-pgvector-optimize.py: error: {why}");
            return 2;
        }
    };
    let work = || -> Outcome<bool> {
        let (text, clean) = if asked.help {
            (format!("{USAGE}\n{HELP}\n"), true)
        } else {
            let ssot = config()
                .map_err(|_| "layered SSOT could not be resolved for PostgreSQL maintenance")?;
            let env = |name: &str| env::var(name).ok();
            let root = env("MIOS_ROOT").filter(|root| !root.is_empty());
            let transport = Path::new(root.as_deref().unwrap_or("/")).join(TRANSPORT);
            Optimizer::new(&asked, &ssot, env, &transport.to_string_lossy())?
                .optimize(&asked.tables, asked.json)?
        };
        let mut stdout = std::io::stdout();
        stdout.write_all(text.as_bytes())?;
        stdout.flush()?;
        Ok(clean)
    };
    match work() {
        Ok(clean) => i32::from(!clean),
        Err(why) => {
            let _ = writeln!(stderr, "[mios-pgvector-optimize] FATAL ERROR: {why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    const SSOT: &str = "[ports]\nstack_id = 0\npgvector = 32109\n[ports.categories]\n[pgvector]\nhost = '127.0.0.7'\ndb = 'd'\nuser = 'u'\n[database.pgvector_maintenance]\nvacuum_parallel_workers = 3";

    fn ssot() -> toml::Value {
        toml::from_str(SSOT).unwrap()
    }

    /// Runs against a stub client that logs its settings, SQL and any argument, then does what `body` says.
    fn with_stub(line: &str, body: &str) -> (Outcome<(String, bool)>, String) {
        let asked = parse(&args(line)).unwrap();
        stubbed(&asked, body, |tool| {
            tool.optimize(&asked.tables, asked.json)
        })
    }

    fn stubbed<T>(asked: &Options, body: &str, work: impl FnOnce(&Optimizer) -> T) -> (T, String) {
        let dir = tempfile::tempdir().unwrap();
        let (stub, log) = (dir.path().join("query"), dir.path().join("log"));
        let script = format!(
            "#!/bin/sh\nsql=$(cat)\necho \"$MIOS_PGVECTOR_USER@$MIOS_PGVECTOR_HOST:$MIOS_PG_PORT:$MIOS_PORTS_PGVECTOR/$MIOS_PGVECTOR_DB $MIOS_PG_QUERY_TIMEOUT_S $sql$*\" >> {}\n{body}\n",
            log.display()
        );
        // Written by a child: a parallel test's fork cannot then hold it open and make exec fail as busy.
        let write = ["sh", "-c", "cat > \"$0\"", stub.to_str().unwrap()];
        run(&write, Some(script.as_bytes()), None).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool = Optimizer::new(asked, &ssot(), |_| None, stub.to_str().unwrap()).unwrap();
        let done = work(&tool);
        (done, std::fs::read_to_string(log).unwrap_or_default())
    }

    #[test]
    fn mock_text_matches_python() {
        let asked = parse(&args("--mock --db x --tables a b --parallel -5")).unwrap();
        let tool = Optimizer::new(&asked, &ssot(), |_| None, "/nonexistent").unwrap();
        assert_eq!(tool.parallel, 1);
        let (text, clean) = tool.optimize(&asked.tables, false).unwrap();
        let times = regex::Regex::new(r"\d+\.\d+ms").unwrap();
        assert!(clean);
        assert_eq!(
            times.replace_all(&text, "Tms"),
            "[mios-pgvector-optimize] Starting optimization for DB 'x' on 127.0.0.7:32109
[mios-pgvector-optimize] Mode: MOCK
[mios-pgvector-optimize] Vacuumed 2 tables in Tms
  - Table 'a': success (Tms)
  - Table 'b': success (Tms)
[mios-pgvector-optimize] Reindexed 4 vector indexes concurrently in Tms
  - Index 'knowledge_emb_hnsw' (hnsw) on 'knowledge': success (Tms)
  - Index 'agent_memory_emb_hnsw' (hnsw) on 'agent_memory': success (Tms)
  - Index 'mios_rag_emb_hnsw' (hnsw) on 'mios_rag': success (Tms)
  - Index 'config_kv_emb_hnsw' (hnsw) on 'config_kv': success (Tms)
[mios-pgvector-optimize] Total execution time: Tms (Status: completed)
"
        );
    }

    #[test]
    fn a_failed_statement_is_reported_and_the_rest_still_run() {
        let (done, log) = with_stub(
            "--json --tables bad good",
            r#"case "$sql" in
*pg_stat*) printf 'public\tgood\t10\t5\t33.33\npublic\todd\t-1\t\tNaN\n';;
*pg_index*) printf 'i1\tgood\tivfflat\n';;
*bad*) echo secret >&2; exit 1;; esac"#,
        );
        let (text, clean) = done.unwrap();
        let report = Json::parse(&text).unwrap();
        assert!(!clean && !text.contains("secret"));
        assert_eq!(
            report.get("status").unwrap().as_str(),
            Some("completed_with_errors")
        );
        assert_eq!(
            report
                .get("dead_tuple_stats")
                .unwrap()
                .compact(false, false),
            r#"[{"schemaname":"public","table_name":"good","live_tuples":10,"dead_tuples":5,"dead_tuple_pct":33.33},{"schemaname":"public","table_name":"odd","live_tuples":0,"dead_tuples":0,"dead_tuple_pct":0.0}]"#
        );
        let details = report.get("vacuum_details").unwrap().compact(false, false);
        assert!(details
            .contains(r#""status":"error","error":"PostgreSQL transport failed (exit 1)"},{"table":"good","command":"VACUUM (ANALYZE, PARALLEL 3) good;""#));
        assert!(log.contains("u@127.0.0.7:32109:32109/d 60 "));
        assert!(log.ends_with("u@127.0.0.7:32109:32109/d 600 REINDEX INDEX CONCURRENTLY i1;\n"));
    }

    #[test]
    fn a_dry_run_only_reads_and_a_failed_read_is_fatal() {
        let (done, log) = with_stub("--dry-run --tables a", "");
        assert!(done.unwrap().0.contains("Table 'a': dry_run"));
        assert_eq!(log.matches("SELECT schemaname").count(), 1);
        assert!(!log.contains("VACUUM"));
        let (done, log) = with_stub("--tables a", "exit 7");
        assert_eq!(
            done.unwrap_err().to_string(),
            "PostgreSQL transport failed (exit 7)"
        );
        assert!(!log.contains("VACUUM"));
    }

    /// MiOS ships no psql: every statement goes to the shared client, as its input, with the login of mios.toml.
    #[test]
    fn every_statement_goes_through_the_shared_client() {
        let rows = r#"case "$sql" in *pg_index*) printf 'i1\ta\thnsw\n';; esac"#;
        let (done, log) = with_stub("--tables a", rows);
        assert!(done.unwrap().1);
        let login = "u@127.0.0.7:32109:32109/d";
        assert_eq!(
            log,
            format!(
                "{login} 60 {DEAD_TUPLES}{login} 600 VACUUM (ANALYZE, PARALLEL 3) a;\n{login} 60 {VECTOR_INDEXES}{login} 600 REINDEX INDEX CONCURRENTLY i1;\n"
            )
        );
    }

    #[test]
    fn a_refusal_or_a_silent_client_is_an_error_and_asked_once() {
        for (body, why) in [
            (
                "echo unsupported authentication fixture-secret >&2; exit 1",
                "PostgreSQL transport failed (exit 1)",
            ),
            ("exec sleep 30", "PostgreSQL transport timed out after 1s"),
        ] {
            let asked = Options::default();
            let (done, log) = stubbed(&asked, body, |tool| tool.send("SELECT 1", 1));
            assert_eq!(done.unwrap_err().to_string(), why);
            assert_eq!(log, "u@127.0.0.7:32109:32109/d 1 SELECT 1\n");
        }
    }

    #[test]
    fn arguments_win_over_the_environment_and_that_over_mios_toml() {
        let env = |name: &str| {
            let set = match name {
                "MIOS_PGVECTOR_DB" => "env-db",
                "MIOS_PGVECTOR_HOST" => "127.0.0.8",
                "MIOS_PGVECTOR_USER" => "env-user",
                "MIOS_PORTS_PGVECTOR" => "32110",
                "MIOS_PG_PORT" => "5432",
                _ => return None,
            };
            Some(set.to_owned())
        };
        let found = |line: &str| {
            let tool = Optimizer::new(&parse(&args(line)).unwrap(), &ssot(), env, "").unwrap();
            format!("{}@{}:{}/{}", tool.user, tool.host, tool.port, tool.db)
        };
        assert_eq!(found(""), "env-user@127.0.0.8:32110/env-db");
        assert_eq!(
            found("--db explicit-db --host 127.0.0.9 --user explicit-user --port 32111"),
            "explicit-user@127.0.0.9:32111/explicit-db"
        );
    }

    #[test]
    fn invalid_settings_are_refused() {
        let refusal = |line: &str, ssot: &toml::Value, port: &str| {
            let env = |name: &str| (name == "MIOS_PG_PORT").then(|| port.to_owned());
            Optimizer::new(&parse(&args(line)).unwrap(), ssot, env, "")
                .err()
                .map(|e| e.to_string())
        };
        let (good, listener) = (
            ssot(),
            "SSOT [ports].pgvector must resolve to a host listener",
        );
        let identity = "SSOT PostgreSQL identity/host/port is missing or invalid";
        assert_eq!(refusal("", &good, "5"), None);
        assert_eq!(refusal("", &good, "zz").as_deref(), Some(listener));
        assert_eq!(
            refusal("--port 99999", &good, "").as_deref(),
            Some(identity)
        );
        let empty = toml::from_str("").unwrap();
        assert_eq!(refusal("", &empty, "").as_deref(), Some(listener));
        assert_eq!(refusal("", &empty, "5").as_deref(), Some(identity));
        let quoted = toml::from_str("[ports]\nother = '86'").unwrap();
        assert!(refusal("--port 5", &quoted, "").is_some_and(|e| e.contains("[ports].other")));
        let scalar = toml::from_str("ports = 5").unwrap();
        assert!(refusal("--port 5", &scalar, "").is_some_and(|e| e.contains("must be a table")));
        for (from, to, why) in [
            ("stack_id = 0", "", "stack_id is missing"),
            ("stack_id = 0", "stack_id = -1", "stack_id is not valid"),
            ("workers = 3", "workers = 'x'", "must be an integer"),
        ] {
            let bad = toml::from_str(&SSOT.replace(from, to)).unwrap();
            assert!(refusal("", &bad, "").unwrap().contains(why));
        }
        let text = toml::from_str(&SSOT.replace("workers = 3", "workers = ''")).unwrap();
        let tool = Optimizer::new(&Options::default(), &text, |_| None, "").unwrap();
        assert_eq!(tool.parallel, 4);
        for (line, why) in [
            (
                "--parallel x",
                "argument --parallel: invalid int value: 'x'",
            ),
            ("--db --mock", "argument --db: expected one argument"),
            ("--db -inf", "argument --db: expected one argument"),
            ("foo", "unrecognized arguments: foo"),
        ] {
            assert_eq!(parse(&args(line)).err().as_deref(), Some(why));
        }
    }
}
