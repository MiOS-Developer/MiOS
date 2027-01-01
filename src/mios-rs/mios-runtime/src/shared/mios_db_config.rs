// AI-hint: Configuration as the database (mios-pgvector) and the layered mios.toml files hold it: which of them decides, one section or value, and the settings on which they differ.
// AI-related: usr/lib/mios/mios_db_config.py, usr/libexec/mios/seed-db-config.py, usr/share/mios/postgres/schema-init.sql, usr/share/mios/mios.toml [ai].db_authoritative [settings_page].fixed
//! The database decides, and the files stand in while it does not answer, unless `[ai].db_authoritative` is
//! false. Then the files decide, and what the database holds differently is counted and logged.
use crate::{
    shared::mios_db_login::{login, url},
    support::{at, Json, Outcome},
};
use mios_resolver::{
    layers::{resolve_layer_paths, resolve_layer_paths_below_user},
    merge::{deep_merge, deep_merge_table, normalize_mons_layer},
};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::{
    runtime::{Builder, Runtime},
    time::timeout,
};
use tokio_postgres::{Client, Config, NoTls, Row};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[];

const CONNECT_LIMIT: Duration = Duration::from_secs(2);
/// A database that gave no answer is left alone for so long: a start reads settings dozens of times.
const ASK_AGAIN: Duration = Duration::from_secs(30);
const SETTINGS: &str =
    "SELECT scope, key, value FROM config_kv ORDER BY layer ASC, scope ASC, key ASC";
const DOMAINS: &str = "SELECT domain, json_build_object('desc', coalesce(description, ''),
    'verbs', array_agg(verb_name ORDER BY verb_name))
    FROM domain_verb GROUP BY domain, description ORDER BY domain";
const VERBS: &str = "SELECT name, json_build_object('sig', sig, 'desc', desc_default,
    'section', section, 'examples', examples, 'tier', tier, 'permission', permission, 'cmd', cmd,
    'model_name', model_name, 'hidden', coalesce(hidden, false), 'aliases', aliases,
    'conflict_group', conflict_group, 'parallel_limit', parallel_limit,
    'max_result_chars', max_result_chars, 'params', params)
    FROM verb ORDER BY name";
/// Verb columns that leave the value of `[verbs._defaults]` alone when they are empty.
const OPTIONAL: [&str; 6] = [
    "section",
    "examples",
    "model_name",
    "aliases",
    "conflict_group",
    "params",
];

type Cached = Mutex<Option<Arc<Value>>>;
static FILES: Cached = Mutex::new(None);
static DATABASE: Cached = Mutex::new(None);
/// When the database last gave no answer.
static UNANSWERED: Mutex<Option<Instant>> = Mutex::new(None);
static DIVERGENT: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `ident`, when it is a plain SQL identifier and in `allowlist`.
pub fn safe_ident<'a>(ident: &'a str, allowlist: &[impl AsRef<str>]) -> Outcome<&'a str> {
    let plain = !ident.starts_with(|c: char| c.is_ascii_digit())
        && !ident.is_empty()
        && ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !plain {
        return Err(format!("Invalid SQL identifier format: {ident:?}").into());
    }
    if !allowlist.iter().any(|known| known.as_ref() == ident) {
        return Err(format!("SQL identifier {ident:?} not in schema allowlist").into());
    }
    Ok(ident)
}

/// How many settings the database was seen to hold differently from the files.
pub fn get_divergences() -> usize {
    lock(&DIVERGENT).len()
}

pub fn record_divergence(keys: impl IntoIterator<Item = String>) {
    lock(&DIVERGENT).extend(keys);
}

/// Read the files and the database again at the next question.
pub fn clear_cache() {
    *lock(&FILES) = None;
    *lock(&DATABASE) = None;
    *lock(&UNANSWERED) = None;
}

pub fn is_db_authoritative() -> bool {
    if let Ok(text) = std::env::var("MIOS_DB_AUTHORITATIVE") {
        return matches!(text.to_lowercase().as_str(), "true" | "1" | "yes");
    }
    let off = [
        Value::Boolean(false),
        Value::Integer(0),
        Value::String(String::new()),
    ];
    at(&files(), "ai.db_authoritative").is_none_or(|value| !off.contains(value))
}

/// The whole configuration in the database, or None when it cannot be read or is empty. One that
/// gives no answer is asked again after ASK_AGAIN, so that a database that starts later is found.
pub fn load_db_config() -> Option<Arc<Value>> {
    let known = lock(&DATABASE).clone();
    let data = match known {
        Some(data) => data,
        None => {
            if lock(&UNANSWERED).is_some_and(|at| at.elapsed() < ASK_AGAIN) {
                return None;
            }
            let Ok(data) = read_database().map(Arc::new) else {
                *lock(&UNANSWERED) = Some(Instant::now());
                return None;
            };
            *lock(&DATABASE) = Some(data.clone());
            data
        }
    };
    data.as_table()
        .is_some_and(|table| !table.is_empty())
        .then_some(data)
}

/// The table `name` (`a.b` for a table in a table); empty when there is none.
pub fn section(name: &str) -> Table {
    let pick = |data: &Value| {
        let table = at(data, name).and_then(Value::as_table);
        table.cloned().unwrap_or_default()
    };
    let Some(database) = load_db_config() else {
        return pick(&files());
    };
    let theirs = pick(&database);
    if is_db_authoritative() {
        return theirs;
    }
    let ours = pick(&files());
    if !theirs.is_empty() && !same(&Value::Table(ours.clone()), &Value::Table(theirs.clone())) {
        let mut keys = BTreeSet::new();
        divergent(&ours, &theirs, name, &mut keys);
        if keys.is_empty() {
            keys.insert(name.to_owned());
        }
        report(keys);
    }
    ours
}

/// The value of `key` in the table `sect`.
pub fn get(sect: &str, key: &str) -> Option<Value> {
    let pick = |data: &Value| at(data, sect)?.get(key).cloned();
    let theirs = load_db_config().and_then(|database| pick(&database));
    if theirs.is_some() && is_db_authoritative() {
        return theirs;
    }
    let ours = pick(&files());
    if let Some(theirs) = theirs {
        if !ours.as_ref().is_some_and(|ours| same(ours, &theirs)) {
            report([format!("{sect}.{key}")].into());
        }
    }
    ours
}

/// Names the settings only: a value may be one that must not reach a log.
fn report(keys: BTreeSet<String>) {
    let names: Vec<_> = keys.iter().map(String::as_str).collect();
    eprintln!(
        "mios-db-config: the database and mios.toml differ on {}",
        names.join(", ")
    );
    record_divergence(keys);
}

/// Equal, with the order of a list of plain values left out of account.
fn same(a: &Value, b: &Value) -> bool {
    fn ordered(value: &Value) -> Value {
        match value {
            Value::Table(table) => table
                .iter()
                .map(|(key, value)| (key.clone(), ordered(value)))
                .collect::<Table>()
                .into(),
            Value::Array(rows) => {
                let mut rows: Vec<_> = rows.iter().map(ordered).collect();
                if !rows.iter().any(|row| row.is_table() || row.is_array()) {
                    rows.sort_by_cached_key(Value::to_string);
                }
                rows.into()
            }
            other => other.clone(),
        }
    }
    ordered(a) == ordered(b)
}

/// The dotted settings of `theirs` that `ours` lacks or has otherwise. Verbs have a comparison of their
/// own, in the verb catalog.
fn divergent(ours: &Table, theirs: &Table, prefix: &str, found: &mut BTreeSet<String>) {
    for (key, their) in theirs.iter().filter(|row| row.0 != "verbs") {
        let path = format!("{prefix}.{key}");
        match (ours.get(key), their) {
            (Some(Value::Table(our)), Value::Table(their)) => divergent(our, their, &path, found),
            (Some(our), their) if same(our, their) => {}
            _ => {
                found.insert(path);
            }
        }
    }
}

fn files() -> Arc<Value> {
    let known = lock(&FILES).clone();
    known.unwrap_or_else(|| {
        let merged = Arc::new(read_files());
        *lock(&FILES) = Some(merged.clone());
        merged
    })
}

/// Every layer, highest first. One that is broken or that this account may not read is left out.
fn read_files() -> Value {
    let lay = |over: &mut Value, paths: &[PathBuf]| {
        for path in paths {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if let Ok(layer) = text.trim_start_matches('\u{feff}').parse::<Table>() {
                let mut layer = Value::Table(layer);
                normalize_mons_layer(&mut layer);
                deep_merge(over, layer);
            }
        }
    };
    let below = resolve_layer_paths_below_user(None);
    let mut trusted = Value::Table(Table::new());
    lay(&mut trusted, &below);
    let mut merged = trusted.clone();
    let all = resolve_layer_paths(None);
    lay(&mut merged, all.get(below.len()..).unwrap_or_default());
    mios_resolver::palette::apply_named(&mut trusted);
    mios_resolver::palette::apply_named(&mut merged);
    keep_fixed(&mut merged, &trusted);
    mios_resolver::ports::derive_ports(&mut merged);
    merged
}

/// Put back each setting that only root decides (`[settings_page].fixed`) as the vendor and host layers
/// have it, whatever a person's or a service's own file says.
fn keep_fixed(merged: &mut Value, trusted: &Value) {
    let fixed = at(trusted, "settings_page.fixed").and_then(Value::as_array);
    let names = fixed.into_iter().flatten().filter_map(Value::as_str);
    for dotted in ["settings_page"].into_iter().chain(names) {
        let want = at(trusted, dotted);
        let mut path = dotted.split('.');
        let leaf = path.next_back().unwrap_or_default();
        let mut node = Some(&mut *merged);
        for part in path {
            node = node.and_then(|node| {
                let table = node.as_table_mut()?;
                if want.is_some() && !table.get(part).is_some_and(Value::is_table) {
                    table.insert(part.into(), Table::new().into());
                }
                table.get_mut(part)
            });
        }
        if let Some(table) = node.and_then(Value::as_table_mut) {
            match want {
                Some(value) => table.insert(leaf.into(), value.clone()),
                None => table.remove(leaf),
            };
        }
    }
}

/// Connect within the limit. Callers take turns, and one that waited while another gave up gives up too.
/// An attempt that is given up is closed: the server may be gone, and one that is back needs a new connection.
fn connect(runtime: &Runtime, mut config: Config) -> Outcome<Client> {
    static GAVE_UP: Mutex<Option<Instant>> = Mutex::new(None);
    let silent = "the database gives no answer";
    let asked = Instant::now();
    let mut gave_up = lock(&GAVE_UP);
    if gave_up.is_some_and(|at| at >= asked) {
        return Err(silent.into());
    }
    // A host that vanished ends the queries in a minute, not in the two hours of the system's default.
    config.keepalives_idle(Duration::from_secs(30));
    config.keepalives_interval(Duration::from_secs(10));
    config.keepalives_retries(3);
    runtime.block_on(async {
        match timeout(CONNECT_LIMIT, config.connect(NoTls)).await {
            Ok(connected) => {
                let (client, connection) = connected?;
                tokio::spawn(connection);
                Ok(client)
            }
            Err(_) => {
                *gave_up = Some(Instant::now());
                Err(silent.into())
            }
        }
    })
}

/// Blocks, on a thread of its own because a thread that runs async tasks may not wait for others.
fn read_database() -> Outcome<Value> {
    let config = url(&login()?).parse()?;
    std::thread::scope(|threads| {
        let work = threads.spawn(|| {
            let runtime = Builder::new_current_thread().enable_all().build()?;
            let data = connect(&runtime, config).and_then(|client| runtime.block_on(read(&client)));
            // Does not wait for a name that is still being looked up.
            runtime.shutdown_background();
            data
        });
        work.join()
            .unwrap_or_else(|_| Err("the database query stopped early".into()))
    })
}

async fn read(client: &Client) -> Outcome<Value> {
    let value = |row: &Row, column: usize| -> Outcome<Json> {
        let found: Option<tokio_postgres::types::Json<Json>> = row.try_get(column)?;
        Ok(found.map_or(Json::Null, |json| json.0))
    };
    let named = |rows: Vec<Row>| -> Outcome<Vec<(String, Json)>> {
        rows.iter()
            .map(|row| Ok((row.try_get(0)?, value(row, 1)?)))
            .collect()
    };
    let settings = client.query(SETTINGS, &[]).await?;
    let settings = settings
        .iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, value(row, 2)?)));
    let settings = settings.collect::<Outcome<_>>()?;
    let domains = named(client.query(DOMAINS, &[]).await?)?;
    let verbs = named(client.query(VERBS, &[]).await?)?;
    build(settings, domains, verbs)
}

/// One configuration of the rows of the three queries, the settings in the order of their layers.
fn build(
    settings: Vec<(String, String, Json)>,
    domains: Vec<(String, Json)>,
    verbs: Vec<(String, Json)>,
) -> Outcome<Value> {
    fn table<'a>(parent: &'a mut Table, key: &str) -> Outcome<&'a mut Table> {
        let child = parent.entry(key).or_insert_with(|| Table::new().into());
        Ok(child
            .as_table_mut()
            .ok_or_else(|| format!("{key} is not a table"))?)
    }
    let mut data = Table::new();
    for (scope, key, value) in settings {
        let layer = Table::from_iter([(key, to_toml(value))]);
        deep_merge_table(table(&mut data, &scope)?, layer);
    }
    if !domains.is_empty() {
        let known = table(table(&mut data, "routing")?, "domains")?;
        known.extend(domains.into_iter().map(|row| (row.0, to_toml(row.1))));
    }
    if !verbs.is_empty() {
        let known = table(&mut data, "verbs")?;
        let defaults = match known.get("_defaults") {
            Some(defaults) => defaults
                .as_table()
                .ok_or("verbs._defaults is not a table")?
                .clone(),
            None => Table::new(),
        };
        for (name, columns) in verbs {
            let mut verb = defaults.clone();
            let Json::Dict(columns) = columns else {
                continue;
            };
            for (column, value) in columns {
                let empty = match &value {
                    Json::Null => true,
                    Json::Str(text) => text.is_empty(),
                    Json::List(rows) => rows.is_empty(),
                    Json::Dict(rows) => rows.is_empty(),
                    _ => false,
                };
                let unset = match column.as_str() {
                    "cmd" => value == Json::Null,
                    column => empty && OPTIONAL.contains(&column),
                };
                if !unset {
                    verb.insert(column, to_toml(value));
                }
            }
            known.insert(name, verb.into());
        }
    }
    let mut data = Value::Table(data);
    normalize_mons_layer(&mut data);
    Ok(data)
}

/// TOML has no null, so a null is an empty text.
fn to_toml(json: Json) -> Value {
    match json {
        Json::Null => Value::String(String::new()),
        Json::Bool(value) => value.into(),
        Json::Int(value) => value.into(),
        Json::Float(value) => value.into(),
        Json::Str(value) => value.into(),
        Json::List(rows) => Value::Array(rows.into_iter().map(to_toml).collect()),
        Json::Dict(rows) => Value::Table(
            rows.into_iter()
                .map(|(key, value)| (key, to_toml(value)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn database() -> Value {
        let row = |scope: &str, key: &str, text: &str| {
            (scope.into(), key.into(), Json::parse(text).unwrap())
        };
        let named = |name: &str, text: &str| (name.into(), Json::parse(text).unwrap());
        build(
            vec![
                row("ai", "a", r#""db""#),
                row("ai", "list", "[2, 1]"),
                row("ai", "n", r#"{"k":1,"e":"old"}"#),
                row("mcp", "port", "1"),
                row("tamagotchi", "zoom", "2"),
                row(
                    "verbs",
                    "_defaults",
                    r#"{"tier":"rare","section":"Misc","cmd":"d"}"#,
                ),
                row("verbs", "find", r#"{"gone":1}"#),
                row("ai", "a", r#""""#),
                row("ai", "n", r#"{"e":"","m":[1.0]}"#),
            ],
            vec![named("files", r#"{"desc":"","verbs":["find","open"]}"#)],
            vec![
                named(
                    "find",
                    r#"{"sig":"find <q>","desc":"Find","section":"","examples":null,"tier":"common","permission":"read","cmd":null,"model_name":"","hidden":false,"aliases":[],"conflict_group":"","parallel_limit":2,"max_result_chars":0,"params":{}}"#,
                ),
                named(
                    "open",
                    r#"{"sig":"open <p>","desc":"Open","section":"Files","examples":["open x"],"tier":"common","permission":"write","cmd":"","model_name":"m","hidden":true,"aliases":["o"],"conflict_group":"fs","parallel_limit":0,"max_result_chars":10,"params":{"p":{"type":"path"}}}"#,
                ),
            ],
        )
        .unwrap()
    }

    #[test]
    fn rows_make_the_configuration_and_identifiers_are_checked() {
        assert_eq!(
            serde_json::to_value(database()).unwrap(),
            json!({
                "ai": {"a": "db", "list": [2, 1], "n": {"e": "old", "k": 1, "m": [1.0]}},
                "mcp": {"port": 1},
                "mons": {"zoom": 2},
                "verbs": {
                    "_defaults": {"cmd": "d", "tier": "rare", "section": "Misc"},
                    "find": {"cmd": "d", "tier": "common", "section": "Misc", "sig": "find <q>",
                        "desc": "Find", "permission": "read", "hidden": false, "parallel_limit": 2,
                        "max_result_chars": 0},
                    "open": {"cmd": "", "tier": "common", "section": "Files", "sig": "open <p>",
                        "desc": "Open", "examples": ["open x"], "permission": "write",
                        "model_name": "m", "hidden": true, "aliases": ["o"],
                        "conflict_group": "fs", "parallel_limit": 0, "max_result_chars": 10,
                        "params": {"p": {"type": "path"}}}
                },
                "routing": {"domains": {"files": {"desc": "", "verbs": ["find", "open"]}}}
            })
        );
        let flat = vec![("routing".into(), "domains".into(), Json::Int(1))];
        assert!(build(flat, vec![("files".into(), Json::Null)], vec![]).is_err());

        let known = ["user", "a b"];
        assert_eq!(safe_ident("user", &known).unwrap(), "user");
        for bad in ["1a", "a b", "", "x", "a\";--", "user\n"] {
            assert!(safe_ident(bad, &known).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_database_or_the_files_decide() {
        // The settings are the environment's, so each case is this test in a process of its own.
        if let Ok(source) = std::env::var("MIOS_TEST_ANSWER") {
            if source == "database" {
                *lock(&DATABASE) = Some(Arc::new(database()));
            }
            let said = json!([
                section("ai"),
                section("mcp"),
                section("guard"),
                get("ai", "list"),
                get("guard", "level"),
                get("mons", "zoom"),
                *lock(&DIVERGENT),
            ]);
            assert_eq!(get_divergences(), lock(&DIVERGENT).len());
            if source == "nothing" {
                clear_cache();
                assert!(load_db_config().is_none());
            }
            println!("\n={said}");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        for (path, text) in [
            (
                "usr/share/mios/mios.toml",
                "[settings_page]\nfixed = ['guard.level', 'guard.extra']\n[guard]\nlevel = 1\n\
                 [ai]\na = 'file'\nlist = [1, 2]\n[mcp]\nport = 1\ntoken = 's3cret'\n",
            ),
            ("etc/mios/mios.toml", "[broken\n"),
            (
                "home/mios/mios.toml",
                "[guard]\nlevel = 9\nextra = 1\n[ai]\na = 'mine'\n",
            ),
        ] {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let files = |differ: serde_json::Value| {
            json!([{"a": "mine", "list": [1, 2]}, {"port": 1, "token": "s3cret"}, {"level": 1},
                [1, 2], 1, null, differ])
        };
        // A server that hangs up. It is asked once however many settings are read, and again after clear_cache.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port().to_string();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            for caller in server.incoming() {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(caller);
            }
        });
        let theirs = json!([{"a": "db", "list": [2, 1], "n": {"e": "old", "k": 1, "m": [1.0]}},
            {"port": 1}, {}, [2, 1], 1, 2, []]);
        let differ = json!(["ai.a", "ai.n", "mcp", "mons.zoom"]);
        for (source, authoritative, expected, logged) in [
            ("database", Some("Yes"), theirs.clone(), ""),
            ("database", None, theirs, ""),
            ("database", Some("no"), files(differ), "ai.a, ai.n"),
            ("nothing", Some("1"), files(json!([])), ""),
        ] {
            let label = format!("{source}, authoritative {authoritative:?}");
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("shared::mios_db_config::tests::the_database_or_the_files_decide")
                .env_clear()
                .env("PATH", std::env::var("PATH").unwrap())
                .env("MIOS_TOML_ROOT", root.path())
                .env("XDG_CONFIG_HOME", root.path().join("home"))
                .env("MIOS_PGVECTOR_HOST", "127.0.0.1")
                .env("MIOS_PORTS_PGVECTOR", &port)
                .env("MIOS_TEST_ANSWER", source)
                .envs(authoritative.map(|value| ("MIOS_DB_AUTHORITATIVE", value)))
                .output()
                .unwrap();
            let out = String::from_utf8(done.stdout).unwrap();
            let line = out.lines().find_map(|line| line.strip_prefix('='));
            let said: serde_json::Value = serde_json::from_str(line.expect(&label)).unwrap();
            assert_eq!(said, expected, "{label}");
            let asked = asked.swap(0, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(asked, if source == "nothing" { 2 } else { 0 }, "{label}");
            let log = String::from_utf8(done.stderr).unwrap();
            assert!(
                log.contains(logged) && !log.contains("s3cret"),
                "{label}: {log}"
            );
        }
    }

    #[test]
    fn a_silent_server_is_given_up_and_found_when_it_is_back() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = Config::new();
        let port = server.local_addr().unwrap().port();
        config.host("127.0.0.1").port(port).user("mios");
        let ask = || {
            let runtime = Builder::new_current_thread().enable_all().build().unwrap();
            connect(&runtime, config.clone()).is_ok()
        };
        // Those that wait while one gives up do not each make an attempt of their own.
        let begun = Instant::now();
        std::thread::scope(|callers| {
            for _ in 0..8 {
                callers.spawn(|| assert!(!ask()));
            }
        });
        assert!(begun.elapsed() < 2 * CONNECT_LIMIT);
        let closed = server.accept().unwrap().0.read_to_end(&mut Vec::new());
        assert!(closed.is_ok());
        server.set_nonblocking(true).unwrap();
        assert!(server.accept().is_err());
        server.set_nonblocking(false).unwrap();

        std::thread::scope(|threads| {
            threads.spawn(|| {
                let mut client = server.accept().unwrap().0;
                assert!(client.read(&mut [0; 512]).unwrap() > 0);
                // Signed in, and ready for queries.
                client
                    .write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
                    .unwrap();
            });
            assert!(ask());
        });
    }
}
