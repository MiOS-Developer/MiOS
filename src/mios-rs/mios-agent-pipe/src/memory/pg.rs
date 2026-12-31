// AI-hint: The PostgreSQL and pgvector client of the agent plane: bound parameters only, redacted writes, owner scoping, an optional connection pool and vector recall.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py, src/mios-rs/mios-agent-pipe/src/db.rs, src/mios-rs/mios-agent-pipe/src/redact.rs, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs
//! SQL keeps psycopg's placeholders: `%(name)s` with an object of parameters, `%s` with an array, null for none.
//! A row is an object in column order; dates are the text `str(datetime)` gives, json columns their value, numeric a number.
use crate::{
    app::{App, Part},
    context::grounding::{principal_bind_mode, PrincipalBindMode},
    http,
    kernel::config::{env_set, is_on, toml_section},
    py,
    redact::redact_value,
    routing::jsonsalvage::whole_characters,
};
use futures_util::future::BoxFuture;
use mios_runtime::shared::mios_db_login::{self, Login};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    borrow::Cow,
    collections::{hash_map::Entry, HashMap, HashSet},
    error::Error,
    ops::Deref,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_postgres::{
    types::{private::BytesMut, to_sql_checked, Format, FromSql, IsNull, Kind, ToSql, Type},
    Client, NoTls,
};

const BACKOFF: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT_S: f64 = 5.0;
const EF_SEARCH: u32 = 100;
/// The setting the database's row policies read the principal from.
const OWNER_SETTING: &str = "mios.owner_user";
/// Texts settle after two or three; the bound only makes sure that it ends.
const REDACT_PASSES: usize = 16;
const NOBODY: &str = "__unauthenticated__";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What this client keeps between calls.
struct Postgres {
    /// After the server could not be reached nothing is tried until then.
    down_until: Mutex<Option<Instant>>,
    /// The columns of each table asked for so far.
    columns: Mutex<HashMap<String, Arc<HashSet<String>>>>,
    /// `[security.redact].tables`; empty when redaction is off.
    redacted_tables: Vec<String>,
    warned_unverified: AtomicBool,
    warned_no_login: AtomicBool,
    pool: Option<Arc<Pool>>,
}

impl Part for Postgres {
    fn build(app: &App) -> Self {
        let section = toml_section(app, "security")["redact"].take();
        let tables: Vec<String> = section["tables"]
            .as_array()
            .into_iter()
            .flatten()
            .map(py::str)
            .collect();
        let redacted_tables = if tables.is_empty() {
            // An unreadable configuration must not turn redaction off.
            ["knowledge", "agent_memory", "event", "tool_call"]
                .map(String::from)
                .into()
        } else if section.get("enable").is_none_or(py::truthy) {
            tables
        } else {
            Vec::new()
        };
        Postgres {
            down_until: Mutex::default(),
            columns: Mutex::default(),
            redacted_tables,
            warned_unverified: AtomicBool::new(false),
            warned_no_login: AtomicBool::new(false),
            pool: Pool::of(app),
        }
    }
}

/// PostgreSQL stores no NUL and no half of a surrogate pair. One in a tool's argument or a fetched page would lose the
/// row, with the taint it records: the audit log would miss the call and the firewall would see no taint. A text that
/// holds JSON is written anew when something in it changes.
fn storable(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some(clean) = storable_json(text) {
                *text = clean;
            } else if text.contains('\0') {
                *text = text.replace('\0', "\u{fffd}");
            }
        }
        Value::Array(items) => items.iter_mut().for_each(storable),
        Value::Object(fields) => {
            if fields.keys().any(|name| name.contains('\0')) {
                let named = std::mem::take(fields).into_iter();
                *fields = named
                    .map(|(name, value)| (name.replace('\0', "\u{fffd}"), value))
                    .collect();
            }
            fields.values_mut().for_each(storable);
        }
        _ => {}
    }
}

fn storable_json(text: &str) -> Option<String> {
    let suspect = text.trim_start().starts_with(['{', '['])
        && (text.contains(r"\u0000") || text.to_lowercase().contains(r"\ud"));
    if !suspect {
        return None;
    }
    let whole = whole_characters(text);
    let mut data = py::loads(&whole).ok()?;
    let before = data.clone();
    storable(&mut data);
    (whole != text || data != before).then(|| py::dumps(&data))
}

/// The same for JSON text, where a NUL is escaped: `\u0000`, but not behind a backslash that is itself escaped.
fn json_without_nul(text: &str) -> Cow<'_, str> {
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)\\(?:u0000|.)"));
    if !text.contains(r"\u0000") {
        return text.into();
    }
    ESCAPE.replace_all(text, |found: &regex::Captures| match &found[0] {
        r"\u0000" => r"\ufffd".to_owned(),
        other => other.to_owned(),
    })
}

impl Postgres {
    fn is_down(&self) -> bool {
        held(&self.down_until).is_some_and(|until| Instant::now() < until)
    }

    fn mark_down(&self) {
        *held(&self.down_until) = Some(Instant::now() + BACKOFF);
    }

    fn covers(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        let mut tables = self.redacted_tables.iter();
        tables.any(|table| text.contains(table))
    }

    /// The parameters as they may be stored: only characters it takes, and texts of a statement on a covered table lose their secrets.
    fn clean(&self, sql: &str, params: &Value) -> Value {
        let mut params = params.clone();
        storable(&mut params);
        if self.covers(sql) {
            let clean = |value: &mut Value| {
                if value.is_string() {
                    redact_value(value);
                }
            };
            match &mut params {
                Value::Object(rows) => rows.values_mut().for_each(clean),
                Value::Array(rows) => rows.iter_mut().for_each(clean),
                _ => {}
            }
        }
        params
    }
}

/// A row as its table will hold it, for a caller that signs or chains it: a hash of what is then changed would never match.
pub fn redacted(app: &App, table: &str, fields: &Value) -> Value {
    let mut fields = fields.clone();
    storable(&mut fields);
    let tables = &app.part::<Postgres>().redacted_tables;
    if tables.contains(&table.to_lowercase()) {
        // The write removes secrets once more, and that may still take a character right behind a mark. So go on until
        // it has nothing left to change.
        let _ = (0..REDACT_PASSES).any(|_| !redact_value(&mut fields));
    }
    fields
}

fn switch(app: &App, name: &str) -> bool {
    app.env().get(name).is_some_and(|text| is_on(text))
}

/// The number in a record id such as `event:12`.
pub fn rid_to_pg_id(rid: &Value) -> Option<i64> {
    let text = py::str(rid);
    py::int(&Value::from(text.rsplit(':').next()?.trim()))
}

/// The connection URI of this program's own login. It can hold a password, so never log it.
pub fn dsn(app: &App) -> Result<String, String> {
    if app.test_toml().is_none() {
        let login = mios_db_login::login().map_err(|e| e.to_string())?;
        return Ok(mios_db_login::url(&login));
    }
    // A test's App has an environment of its own.
    let or = |name: &str, default: &str| {
        let set = app.env().get(name).filter(|value| !value.is_empty());
        set.cloned().unwrap_or_else(|| default.into())
    };
    Ok(mios_db_login::url(&Login {
        host: or("MIOS_PGVECTOR_HOST", "localhost"),
        port: or("MIOS_PORTS_PGVECTOR", "")
            .trim()
            .parse()
            .map_err(|_| "MIOS_PORTS_PGVECTOR is not a port number")?,
        user: or("MIOS_PGVECTOR_USER", "mios"),
        password: or("MIOS_PGVECTOR_PASS", ""),
        dbname: or("MIOS_PGVECTOR_DB", "mios"),
    }))
}

/// A connection of the caller's own, in autocommit, for modules that read outside `execute`. The error never holds the URI.
pub fn connect<'a>(
    dsn: &'a str,
    timeout_s: f64,
) -> BoxFuture<'a, Result<tokio_postgres::Client, String>> {
    Box::pin(async move {
        let work = async {
            // The driver's own message may quote the address.
            let config: tokio_postgres::Config = dsn
                .parse()
                .map_err(|_| "the PostgreSQL address cannot be read".to_owned())?;
            let (client, connection) = config.connect(NoTls).await.map_err(|e| reason(&e))?;
            tokio::spawn(connection);
            Ok(client)
        };
        let limit = Duration::try_from_secs_f64(timeout_s).unwrap_or(Duration::MAX);
        tokio::time::timeout(limit, work)
            .await
            .unwrap_or_else(|_| Err(format!("PostgreSQL gave no answer within {timeout_s} s")))
    })
}

/// The error with what caused it, which the driver's own text leaves out.
fn reason(error: &tokio_postgres::Error) -> String {
    match error.source() {
        Some(cause) => format!("{error}: {cause}"),
        None => error.to_string(),
    }
}

/// A parameter as the driver of the Python service sent it: its text, and a type only where the value has one.
/// PostgreSQL works out the type of a text itself.
#[derive(Debug)]
struct Param {
    text: Option<String>,
    kind: Type,
}

impl ToSql for Param {
    fn to_sql(
        &self,
        kind: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        let Some(text) = &self.text else {
            return Ok(IsNull::Yes);
        };
        if *kind == Type::JSONB {
            out.extend_from_slice(whole_characters(&json_without_nul(text)).as_bytes());
        } else {
            out.extend_from_slice(text.as_bytes());
        }
        Ok(IsNull::No)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }
    to_sql_checked!();
}

impl Param {
    fn of(value: &Value) -> Result<Param, String> {
        let kind = kind_of(value)?;
        let text = match value {
            Value::Null => None,
            Value::Array(rows) => Some(array_text(rows)),
            Value::Bool(yes) => Some(yes.to_string()),
            other => Some(py::str(other)),
        };
        Ok(Param { text, kind })
    }
}

fn kind_of(value: &Value) -> Result<Type, String> {
    Ok(match value {
        Value::Null | Value::String(_) => Type::UNKNOWN,
        Value::Bool(_) => Type::BOOL,
        Value::Number(n) if n.is_f64() => Type::FLOAT8,
        Value::Number(n) => match n.as_i64() {
            Some(n) if i16::try_from(n).is_ok() => Type::INT2,
            Some(n) if i32::try_from(n).is_ok() => Type::INT4,
            Some(_) => Type::INT8,
            None => Type::NUMERIC,
        },
        Value::Array(rows) => list_kind(rows)?,
        Value::Object(_) => return Err("an object cannot be a parameter of a statement".into()),
    })
}

/// The array type that holds every element; without any typed element PostgreSQL chooses.
fn list_kind(rows: &[Value]) -> Result<Type, String> {
    let arrays = [
        (Type::INT2, Type::INT2_ARRAY),
        (Type::INT4, Type::INT4_ARRAY),
        (Type::INT8, Type::INT8_ARRAY),
        (Type::NUMERIC, Type::NUMERIC_ARRAY),
        (Type::FLOAT8, Type::FLOAT8_ARRAY),
        (Type::BOOL, Type::BOOL_ARRAY),
        (Type::UNKNOWN, Type::UNKNOWN),
    ];
    let mut found: Option<usize> = None;
    for value in rows.iter().filter(|value| !value.is_null()) {
        let kind = match value {
            Value::Array(inner) if inner.is_empty() => continue,
            other => kind_of(other)?,
        };
        let at = arrays
            .iter()
            .position(|(one, many)| *one == kind || *many == kind)
            .ok_or("a list parameter holds a value that is not plain")?;
        found = match found {
            Some(had) if had == at => found,
            // The first four are the widths of a whole number.
            Some(had) if had < 4 && at < 4 => Some(had.max(at)),
            Some(_) => return Err("a list parameter holds values of different types".into()),
            None => Some(at),
        };
    }
    Ok(found.map_or(Type::UNKNOWN, |at| arrays[at].1.clone()))
}

fn array_text(rows: &[Value]) -> String {
    let items = rows.iter().map(|value| match value {
        Value::Null => "NULL".into(),
        Value::Array(inner) => array_text(inner),
        Value::String(text) => {
            format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
        }
        other => py::str(other).to_lowercase(),
    });
    format!("{{{}}}", items.collect::<Vec<_>>().join(","))
}

/// The statement with `$1` placeholders, and the values for them in that order.
fn bind(sql: &str, params: &Value) -> Result<(String, Vec<Param>), String> {
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| regex(r"%(?:\(([^)]+)\).|.)"));
    let mut out = String::with_capacity(sql.len());
    let mut names: Vec<&str> = Vec::new();
    let mut values = Vec::new();
    let mut unnamed = 0;
    let mut end = 0;
    for found in PLACEHOLDER.captures_iter(sql) {
        let whole = found.get_match();
        out.push_str(&sql[end..whole.start()]);
        end = whole.end();
        if whole.as_str() == "%%" {
            out.push('%');
            continue;
        }
        if !whole.as_str().ends_with(['s', 'b', 't']) {
            return Err(format!("{:?} is not a placeholder", whole.as_str()));
        }
        let at = match found.get(1).map(|name| name.as_str()) {
            Some(name) => match names.iter().position(|have| *have == name) {
                Some(at) => at,
                None => {
                    let value = params
                        .get(name)
                        .ok_or_else(|| format!("no value for the parameter {name}"))?;
                    names.push(name);
                    values.push(Param::of(value)?);
                    names.len() - 1
                }
            },
            None => {
                let value = params
                    .get(unnamed)
                    .ok_or("the statement has more placeholders than values")?;
                values.push(Param::of(value)?);
                unnamed += 1;
                unnamed - 1
            }
        };
        out.push_str(&format!("${}", at + 1));
    }
    if unnamed > 0 && !names.is_empty() {
        return Err("named and unnamed placeholders cannot be mixed".into());
    }
    if params.as_array().is_some_and(|list| list.len() != unnamed) {
        return Err("the statement has fewer placeholders than values".into());
    }
    out.push_str(&sql[end..]);
    Ok((out, values))
}

/// A column's value as JSON.
struct Cell(Value);

impl<'a> FromSql<'a> for Cell {
    fn from_sql(kind: &Type, raw: &'a [u8]) -> Result<Cell, Box<dyn Error + Sync + Send>> {
        let value = match *kind {
            Type::BOOL => bool::from_sql(kind, raw)?.into(),
            Type::INT2 => i16::from_sql(kind, raw)?.into(),
            Type::INT4 => i32::from_sql(kind, raw)?.into(),
            Type::INT8 => i64::from_sql(kind, raw)?.into(),
            Type::OID => u32::from_sql(kind, raw)?.into(),
            // By way of its text: 0.1 stays 0.1.
            Type::FLOAT4 => f32::from_sql(kind, raw)?.to_string().parse::<f64>()?.into(),
            Type::FLOAT8 => f64::from_sql(kind, raw)?.into(),
            Type::NUMERIC => numeric(raw).ok_or("a numeric that cannot be read")?,
            Type::JSON | Type::JSONB => {
                Value::from_sql(kind, raw).or_else(|_| odd_json(kind, raw))?
            }
            Type::UUID => uuid(raw).into(),
            Type::DATE => chrono::NaiveDate::from_sql(kind, raw)?.to_string().into(),
            Type::TIME => chrono::NaiveTime::from_sql(kind, raw)?
                .format("%H:%M:%S%.6f")
                .to_string()
                .trim_end_matches(".000000")
                .into(),
            Type::TIMESTAMP => stamp(chrono::NaiveDateTime::from_sql(kind, raw)?).into(),
            Type::TIMESTAMPTZ => {
                let at = chrono::DateTime::<chrono::Utc>::from_sql(kind, raw)?;
                (stamp(at.naive_utc()) + "+00:00").into()
            }
            Type::TEXT
            | Type::VARCHAR
            | Type::BPCHAR
            | Type::NAME
            | Type::CHAR
            | Type::XML
            | Type::UNKNOWN => std::str::from_utf8(raw)?.into(),
            _ => match kind.kind() {
                Kind::Enum(_) => std::str::from_utf8(raw)?.into(),
                Kind::Domain(inner) => Cell::from_sql(inner, raw)?.0,
                Kind::Array(_) => Vec::<Cell>::from_sql(kind, raw)?
                    .into_iter()
                    .map(|cell| cell.0)
                    .collect(),
                _ if kind.name() == "vector" => {
                    let numbers = raw.get(4..).ok_or("a vector that cannot be read")?;
                    let numbers = numbers.as_chunks().0.iter().map(|four| {
                        // The shortest text of the 32-bit number, whole ones without a point.
                        let number = f32::from_be_bytes(*four);
                        let number = number.to_string().parse::<f64>().unwrap_or(f64::NAN);
                        let text = py::str(&Value::from(number));
                        text.strip_suffix(".0").unwrap_or(&text).to_owned()
                    });
                    format!("[{}]", numbers.collect::<Vec<_>>().join(",")).into()
                }
                _ => return Err(format!("a {kind} column cannot be read").into()),
            },
        };
        Ok(Cell(value))
    }
    fn from_sql_null(_: &Type) -> Result<Cell, Box<dyn Error + Sync + Send>> {
        Ok(Cell(Value::Null))
    }
    fn accepts(_: &Type) -> bool {
        true
    }
}

/// JSON that serde_json refuses: nested deeply, or a number beyond a double. As `py::loads_ids` reads it, else its text.
fn odd_json(kind: &Type, raw: &[u8]) -> Result<Value, std::str::Utf8Error> {
    // jsonb has a version in front.
    let text = std::str::from_utf8(&raw[usize::from(*kind == Type::JSONB).min(raw.len())..])?;
    Ok(py::loads_ids(text).unwrap_or_else(|_| text.into()))
}

/// `str(datetime)`
fn stamp(at: chrono::NaiveDateTime) -> String {
    let text = at.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    text.trim_end_matches(".000000").to_owned()
}

fn uuid(raw: &[u8]) -> String {
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut text = hex;
    for at in [20, 16, 12, 8] {
        if text.is_char_boundary(at) && at < text.len() {
            text.insert(at, '-');
        }
    }
    text
}

/// PostgreSQL's numeric: groups of four decimal digits, the place of the first group, the sign and the digits shown
/// after the point. A whole number that fits becomes an integer.
fn numeric(raw: &[u8]) -> Option<Value> {
    let words: Vec<u16> = raw
        .as_chunks()
        .0
        .iter()
        .map(|two| u16::from_be_bytes(*two))
        .collect();
    let [_, weight, sign, shown, groups @ ..] = &words[..] else {
        return None;
    };
    let (weight, sign) = (i32::from(*weight as i16), *sign);
    if sign != 0 && sign != 0x4000 {
        return Some(Value::Null); // not a number, or infinite: JSON has neither
    }
    let mut text = String::from(if sign == 0 { "" } else { "-" });
    let group = |place: i32| -> u16 {
        usize::try_from(weight - place)
            .ok()
            .and_then(|at| groups.get(at))
            .copied()
            .unwrap_or(0)
    };
    for place in (0..=weight.max(0)).rev() {
        text += &format!("{:04}", group(place));
    }
    if *shown == 0 {
        if let Ok(whole) = text.parse::<i64>() {
            return Some(whole.into());
        }
    }
    text.push('.');
    for place in 1..=i32::from(shown.div_ceil(4)) {
        text += &format!("{:04}", group(-place));
    }
    text.parse::<f64>().ok().map(Value::from)
}

async fn run(client: &Client, sql: &str, params: &[Param]) -> Result<Vec<Value>, String> {
    // Prepared first: `query_typed` looks up a type it does not know, such as vector, while the rows are already
    // arriving, and with more than a few rows neither side can go on.
    let kinds: Vec<_> = params.iter().map(|param| param.kind.clone()).collect();
    let statement = client
        .prepare_typed(sql, &kinds)
        .await
        .map_err(|e| reason(&e))?;
    let values: Vec<_> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
    let rows = client
        .query(&statement, &values)
        .await
        .map_err(|e| reason(&e))?;
    let row = |row: &tokio_postgres::Row| {
        let cells = row.columns().iter().enumerate().map(|(at, column)| {
            // The database did its part: one odd value must not hide the rest, or count as its failure.
            let cell = row.try_get(at).unwrap_or_else(|e| {
                crate::warning!("a value from the database is left out: {}", reason(&e));
                Cell(Value::Null)
            });
            (column.name().to_owned(), cell.0)
        });
        Value::Object(cells.collect())
    };
    Ok(rows.iter().map(row).collect())
}

/// One statement on a connection the caller holds: its rows, empty when it returns none.
pub fn query<'a>(
    client: &'a tokio_postgres::Client,
    sql: &'a str,
    params: &'a Value,
) -> BoxFuture<'a, Result<Vec<Value>, String>> {
    Box::pin(async move {
        let (sql, params) = bind(sql, params)?;
        run(client, &sql, &params).await
    })
}

/// One `SELECT` without parameters on a connection of its own, for the loaders that run in a `Part::build` (the verb
/// catalog and the routing domains). It waits up to 2 seconds for the connection and may block, but works on any thread:
/// the query runs on a runtime of its own in a separate thread.
pub fn query_blocking(app: &App, sql: &str) -> Result<Vec<Value>, String> {
    let dsn = dsn(app)?;
    std::thread::scope(|threads| {
        let work = threads.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?
                .block_on(async { run(&connect(&dsn, 2.0).await?, sql, &[]).await })
        });
        work.join()
            .unwrap_or_else(|_| Err("the database query stopped early".into()))
    })
}

/// The connections kept open for reuse. Off by default: then every call opens and closes its own.
struct Pool {
    min: usize,
    max: usize,
    /// One permit for each pooled connection, idle or in use.
    size: Arc<Semaphore>,
    free: Mutex<Vec<(Arc<Client>, OwnedSemaphorePermit)>>,
    warm: AtomicBool,
}

impl Pool {
    fn of(app: &App) -> Option<Arc<Pool>> {
        let number = |name: &str| py::int(&Value::from(app.env().get(name)?.as_str()));
        let min = number("MIOS_PGVECTOR_POOL_MIN").unwrap_or(0).max(0) as usize;
        let max = number("MIOS_PGVECTOR_POOL_MAX")
            .filter(|max| *max != 0)
            .unwrap_or(8)
            .max(1) as usize;
        let max = max.min(Semaphore::MAX_PERMITS);
        switch(app, "MIOS_PGVECTOR_POOL_ENABLE").then(|| {
            Arc::new(Pool {
                min: min.min(max),
                max,
                size: Arc::new(Semaphore::new(max)),
                free: Mutex::default(),
                warm: AtomicBool::new(false),
            })
        })
    }

    /// Open the first `min` connections, once. The pool also grows without them, so a failure only ends this.
    async fn warm(&self, app: &Arc<App>) {
        if self.warm.swap(true, Ordering::SeqCst) {
            return;
        }
        while self.max - self.size.available_permits() < self.min {
            let Ok(permit) = self.size.clone().try_acquire_owned() else {
                return;
            };
            let Ok(client) = open(app).await else {
                return;
            };
            held(&self.free).push((Arc::new(client), permit));
        }
    }

    /// An idle connection, else a new one, which is not kept when the pool is full. Never waits for another caller.
    async fn take(self: &Arc<Self>, app: &Arc<App>) -> Result<Conn, String> {
        self.warm(app).await;
        let idle = {
            let mut free = held(&self.free);
            free.retain(|(client, _)| !client.is_closed());
            free.pop()
        };
        let (client, permit) = match idle {
            Some((client, permit)) => (client, Some(permit)),
            None => {
                let permit = self.size.clone().try_acquire_owned().ok();
                (Arc::new(open(app).await?), permit)
            }
        };
        Ok(Conn {
            client,
            home: permit.map(|permit| (self.clone(), permit)),
            left: Left::Unknown,
        })
    }

    fn give_back(&self, client: Arc<Client>, permit: OwnedSemaphorePermit) {
        if !client.is_closed() {
            held(&self.free).push((client, permit));
        }
    }
}

/// How a connection is when it is dropped.
#[derive(Clone, Copy, PartialEq)]
enum Left {
    /// Its last statement succeeded and no transaction is open.
    Clean,
    Failed,
    /// Dropped while a statement ran: the caller was cancelled.
    Running,
    /// Used by another module.
    Unknown,
}

/// A checked-out connection; dropping it returns it to the pool or closes it.
pub struct Conn {
    client: Arc<Client>,
    home: Option<(Arc<Pool>, OwnedSemaphorePermit)>,
    left: Left,
}

impl Drop for Conn {
    fn drop(&mut self) {
        let home = self.home.take();
        let client = self.client.clone();
        let limit = Duration::from_secs_f64(CONNECT_TIMEOUT_S);
        match (self.left, home) {
            (Left::Clean, Some((pool, permit))) => pool.give_back(client, permit),
            (Left::Unknown, Some((pool, permit))) => {
                let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                    return;
                };
                // A transaction left open would show its owner's rows to the next caller. BEGIN first, because
                // PostgreSQL logs a warning for a ROLLBACK outside a transaction.
                runtime.spawn(async move {
                    let reset = async {
                        let _ = client.batch_execute("BEGIN").await;
                        client.batch_execute("ROLLBACK").await
                    };
                    if let Ok(Ok(())) = tokio::time::timeout(limit, reset).await {
                        pool.give_back(client, permit);
                    }
                });
            }
            (Left::Running, _) => {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let cancel = client.cancel_token();
                    runtime.spawn(tokio::time::timeout(limit, async move {
                        let _ = cancel.cancel_query(NoTls).await;
                    }));
                }
            }
            _ => {}
        }
    }
}

async fn open(app: &Arc<App>) -> Result<Client, String> {
    let warned = &app.part::<Postgres>().warned_no_login;
    let app = app.clone();
    // Reads files, and on an installed system asks for the name of this account.
    let dsn = tokio::task::spawn_blocking(move || dsn(&app))
        .await
        .map_err(|e| e.to_string())?
        .inspect_err(|why| {
            if !warned.swap(true, Ordering::Relaxed) {
                crate::warning!("no login to PostgreSQL, so nothing is stored: {why}");
            }
        })?;
    connect(&dsn, CONNECT_TIMEOUT_S).await
}

impl Deref for Conn {
    type Target = tokio_postgres::Client;
    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

/// `_conn()`: unlike `execute` it also tries while the server counts as down, and reports the failure.
pub fn conn<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<Conn, String>> {
    Box::pin(async move {
        if let Some(pool) = &app.part::<Postgres>().pool {
            if let Ok(conn) = pool.take(app).await {
                return Ok(conn);
            }
        }
        Ok(Conn {
            client: Arc::new(open(app).await?),
            home: None,
            left: Left::Unknown,
        })
    })
}

/// The principal the row policies are to see, or None to leave them as they are.
fn owner_scope(app: &Arc<App>, rls_owner: Option<&str>) -> Option<String> {
    if !switch(app, "MIOS_PGVECTOR_RLS_ENABLE") {
        return None;
    }
    let nobody = switch(app, "MIOS_PGVECTOR_RLS_FAIL_CLOSED").then(|| NOBODY.to_owned());
    let owner = rls_owner.unwrap_or_default().trim();
    if owner.is_empty() {
        return nobody;
    }
    if principal_bind_mode(app) == PrincipalBindMode::Enforce {
        return Some(owner.to_owned());
    }
    let warned = &app.part::<Postgres>().warned_unverified;
    if nobody.is_none() && !warned.swap(true, Ordering::Relaxed) {
        crate::warning!(
            "[pgvector].rls_enable is on but [security].principal_bind_mode is not enforce: the owner is not \
             verified, so row policies are NOT applied"
        );
    }
    nobody
}

/// Run these statements on one connection and give the rows of the last. With an owner they are one transaction,
/// which is as long as the database remembers the owner.
///
/// Only a lost or refused connection counts as a server that is down. A refused statement says
/// nothing about the next one.
async fn run_as(
    app: &Arc<App>,
    owner: Option<&str>,
    statements: &[(&str, &Value)],
) -> Result<Vec<Value>, String> {
    let state = app.part::<Postgres>();
    let mut conn = conn(app).await.inspect_err(|_| state.mark_down())?;
    conn.left = Left::Running;
    let work = async {
        if let Some(owner) = owner {
            conn.batch_execute("BEGIN").await.map_err(|e| reason(&e))?;
            let scope = json!([OWNER_SETTING, owner]);
            query(&conn, "SELECT set_config(%s, %s, true)", &scope).await?;
        }
        let mut rows = Vec::new();
        for (sql, params) in statements {
            rows = query(&conn, sql, params).await?;
        }
        if owner.is_some() {
            conn.batch_execute("COMMIT").await.map_err(|e| reason(&e))?;
        }
        Ok(rows)
    };
    let result = work.await;
    conn.left = if result.is_ok() {
        Left::Clean
    } else {
        if conn.is_closed() {
            state.mark_down();
        }
        Left::Failed
    };
    result
}

async fn execute_as(
    app: &Arc<App>,
    sql: &str,
    params: &Value,
    rls_owner: Option<&str>,
) -> Option<Vec<Value>> {
    let state = app.part::<Postgres>();
    if state.is_down() {
        return None;
    }
    let params = state.clean(sql, params);
    let owner = owner_scope(app, rls_owner);
    run_as(app, owner.as_deref(), &[(sql, &params)]).await.ok()
}

/// None when the statement failed or the server counts as down; otherwise its rows, empty when it returns none
/// (Python's `fetch=False` gave True there: test `is_some()`).
pub fn execute<'a>(
    app: &'a Arc<App>,
    sql: &'a str,
    params: &'a Value,
) -> BoxFuture<'a, Option<Vec<Value>>> {
    Box::pin(async move { execute_as(app, sql, params, None).await })
}

/// The columns of a table, empty when the database does not say. A field without a column is then left out of a
/// write, instead of failing it.
async fn table_columns(app: &Arc<App>, table: &str) -> Arc<HashSet<String>> {
    let state = app.part::<Postgres>();
    if let Some(known) = held(&state.columns).get(table) {
        return known.clone();
    }
    let sql = "SELECT column_name FROM information_schema.columns \
               WHERE table_schema = 'public' AND table_name = %(t)s";
    let rows = execute(app, sql, &json!({ "t": table })).await;
    let columns: HashSet<String> = rows
        .iter()
        .flatten()
        .map(|row| py::str_or_empty(&row["column_name"]))
        .filter(|name| !name.is_empty())
        .collect();
    let columns = Arc::new(columns);
    if !columns.is_empty() {
        held(&state.columns).insert(table.to_owned(), columns.clone());
    }
    columns
}

/// Names are the only text spliced into a statement: a plain identifier, with or without a schema.
fn ident(name: &str) -> Result<&str, String> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)?$"));
    if NAME.is_match(name) {
        Ok(name)
    } else {
        Err(format!("unsafe SQL identifier: {name:?}"))
    }
}

/// The text form of a `vector`.
fn vector_literal(numbers: impl IntoIterator<Item = f64>) -> String {
    let numbers = numbers.into_iter().map(|n| py::str(&Value::from(n)));
    format!("[{}]", numbers.collect::<Vec<_>>().join(","))
}

fn build_insert(table: &str, fields: &Map<String, Value>) -> Result<(String, Value), String> {
    ident(table)?;
    let (mut names, mut places) = (Vec::new(), Vec::new());
    let mut params = Map::new();
    for (name, value) in fields {
        names.push(ident(name)?);
        let (value, cast) = match value {
            Value::Array(numbers) if name == "emb" => {
                let numbers: Option<Vec<f64>> = numbers.iter().map(py::float).collect();
                let numbers = numbers.ok_or("an embedding holds something that is not a number")?;
                (vector_literal(numbers).into(), "::vector")
            }
            Value::Array(_) | Value::Object(_) => (py::dumps(value).into(), "::jsonb"),
            plain => (plain.clone(), ""),
        };
        places.push(format!("%({name})s{cast}"));
        params.insert(name.clone(), value);
    }
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({}) RETURNING id;",
        names.join(", "),
        places.join(", ")
    );
    Ok((sql, params.into()))
}

/// Whether the row was written. Fields the live table has no column for are left out.
pub fn insert<'a>(
    app: &'a Arc<App>,
    table: &'a str,
    fields: &'a Value,
    rls_owner: Option<&'a str>,
) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let columns = table_columns(app, table).await;
        let mut fields = fields.clone();
        storable(&mut fields); // before `build_insert` turns lists and objects into text
        let Value::Object(mut fields) = fields else {
            return false;
        };
        if !columns.is_empty() {
            fields.retain(|name, _| columns.contains(name));
        }
        if fields.is_empty() {
            return false;
        }
        let Ok((sql, params)) = build_insert(table, &fields) else {
            return false;
        };
        execute_as(app, &sql, &params, rls_owner).await.is_some()
    })
}

/// The keyword arguments of `recall`.
#[derive(Clone, Copy, Debug)]
pub struct Recall<'a> {
    pub table: &'a str,
    pub k: usize,
    /// Filters in the statement itself: this owner's rows and those without an owner.
    pub owner: Option<&'a str>,
    /// The principal the database's own row policies see.
    pub rls_owner: Option<&'a str>,
    pub emb_version: Option<&'a str>,
    pub query_text: Option<&'a str>,
    pub hybrid: bool,
    pub rerank: bool,
}

impl Default for Recall<'_> {
    fn default() -> Self {
        Recall {
            table: "knowledge",
            k: 3,
            owner: None,
            rls_owner: None,
            emb_version: None,
            query_text: None,
            hybrid: false,
            rerank: false,
        }
    }
}

/// What a table's rows give, and the text its full-text search reads.
fn projection(table: &str) -> (&'static str, &'static str) {
    match table {
        "agent_memory" => (
            "mem_key AS id, fact, scope, source, ts",
            "to_tsvector('simple', coalesce(fact, '') || ' ' || coalesce(scope, ''))",
        ),
        "mios_rag" => (
            "id, source, content",
            "to_tsvector('simple', coalesce(content, ''))",
        ),
        _ => (
            "id, q, answer, tier, satisfied, access_count, ts, last_access",
            "fts",
        ),
    }
}

/// `WHERE` conditions for the owner and the embedding version, with their parameters. Rows without either count.
fn filters(options: &Recall<'_>, params: &mut Map<String, Value>) -> String {
    let mut found = String::new();
    if let Some(owner) = options.owner {
        found += " AND (owner_user = %(owner)s OR owner_user IS NULL)";
        params.insert("owner".into(), owner.into());
    }
    if let Some(version) = options.emb_version.filter(|version| !version.is_empty()) {
        if matches!(options.table, "knowledge" | "agent_memory") {
            found += " AND (emb_version = %(emb_version)s OR emb_version IS NULL)";
            params.insert("emb_version".into(), version.into());
        }
    }
    found
}

/// The nearest `k` rows by embedding.
fn build_recall(options: &Recall<'_>, k: usize, qvec: &[f64]) -> Result<(String, Value), String> {
    let table = ident(options.table)?;
    let (columns, _) = projection(table);
    let mut params = Map::new();
    params.insert("qvec".into(), vector_literal(qvec.iter().copied()).into());
    params.insert("k".into(), k.into());
    let filters = filters(options, &mut params);
    let sql = format!(
        "SELECT {columns}, 1 - (emb <=> %(qvec)s::vector) AS score FROM {table} WHERE emb IS NOT NULL{filters} \
         ORDER BY emb <=> %(qvec)s::vector LIMIT %(k)s;"
    );
    Ok((sql, params.into()))
}

/// The best `k` rows by the words they share with `text`.
fn build_fts(options: &Recall<'_>, k: usize, text: &str) -> Result<(String, Value), String> {
    let table = ident(options.table)?;
    let (columns, words) = projection(table);
    let mut params = Map::new();
    params.insert("query_text".into(), text.into());
    params.insert("k".into(), k.into());
    let filters = filters(options, &mut params);
    let sql = format!(
        "SELECT {columns}, ts_rank({words}, plainto_tsquery('simple', %(query_text)s)) AS score FROM {table} \
         WHERE {words} @@ plainto_tsquery('simple', %(query_text)s){filters} ORDER BY score DESC LIMIT %(k)s;"
    );
    Ok((sql, params.into()))
}

/// Both rankings as one: each row gets 1 / (60 + rank) from each list it is in. A row in the result counts as at
/// least a 0.65 match.
fn fuse(dense: Vec<Value>, sparse: Vec<Value>) -> Vec<Value> {
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut fused: Vec<(f64, Value)> = Vec::new();
    let ranked = |list: Vec<Value>| (1_u32..).zip(list);
    let dense = ranked(dense).map(|(rank, row)| (rank, row, true));
    let sparse = ranked(sparse).map(|(rank, row)| (rank, row, false));
    for (rank, row, is_dense) in dense.chain(sparse) {
        let points = 1.0 / f64::from(60 + rank);
        match at.entry(row["id"].to_string()) {
            Entry::Vacant(place) => {
                place.insert(fused.len());
                fused.push((points, row));
            }
            Entry::Occupied(place) => {
                let known = &mut fused[*place.get()];
                known.0 += points;
                if is_dense {
                    known.1 = row;
                }
            }
        }
    }
    fused.sort_by(|a, b| b.0.total_cmp(&a.0));
    fused
        .into_iter()
        .map(|(_, mut row)| {
            row["score"] = py::float(&row["score"]).unwrap_or(0.0).max(0.65).into();
            row
        })
        .collect()
}

/// The rows in the order a cross-encoder model gives them; None when it gave no answer that can be used.
async fn rerank(
    app: &App,
    text: &str,
    rows: &[Value],
    table: &str,
) -> Result<Option<Vec<Value>>, String> {
    let documents: Vec<String> = rows
        .iter()
        .map(|row| match table {
            "knowledge" => format!("Q: {} A: {}", py::str(&row["q"]), py::str(&row["answer"])),
            "mios_rag" => py::str_or_empty(&row["content"]),
            _ => {
                let fact = py::str_or_empty(&row["fact"]);
                if fact.is_empty() {
                    py::str_or_empty(&row["answer"])
                } else {
                    fact
                }
            }
        })
        .collect();
    let port = env_set(app, "MIOS_PORTS_LLM_LIGHT").unwrap_or_else(|| "8500".into());
    let url = env_set(app, "MIOS_RERANK_URL")
        .unwrap_or_else(|| format!("http://localhost:{port}/v1/rerank"));
    let body = json!({
        "model": env_set(app, "MIOS_RERANK_MODEL").unwrap_or_else(|| "bge-reranker-v2-m3".into()),
        "query": text,
        "documents": documents,
        "top_n": rows.len(),
    });
    let ask = |url: String| async {
        http::post(url, &body)
            .send()
            .await
            .map_err(|e| e.to_string())
    };
    let mut answer = ask(url).await?;
    if answer.status != 200 {
        answer = ask(format!("http://localhost:{port}/rerank")).await?;
    }
    if answer.status != 200 {
        return Ok(None);
    }
    let answer = answer.json().await.map_err(|e| e.to_string())?;
    if !answer.is_object() {
        return Err("the answer is not an object".into());
    }
    let mut ranked = Vec::new();
    for result in answer["results"].as_array().into_iter().flatten() {
        if !result.is_object() {
            return Err("a result is not an object".into());
        }
        let index = &result["index"];
        if index.is_null() {
            continue;
        }
        let index = index.as_i64().ok_or("an index is not a whole number")?;
        if let Some(row) = usize::try_from(index).ok().and_then(|at| rows.get(at)) {
            let mut row = row.clone();
            row["score"] = result["relevance_score"].clone();
            ranked.push(row);
        }
    }
    Ok((!ranked.is_empty()).then_some(ranked))
}

async fn find(app: &Arc<App>, qvec: &[f64], options: &Recall<'_>) -> Result<Vec<Value>, String> {
    let owner = owner_scope(app, options.rls_owner);
    let owner = owner.as_deref();
    let k = if options.hybrid || options.rerank {
        options.k.saturating_mul(4).max(60)
    } else {
        options.k
    };
    let (sql, params) = build_recall(options, k, qvec)?;
    let tuning = format!("SET hnsw.ef_search = {EF_SEARCH};");
    let mut rows = run_as(app, owner, &[(&tuning, &Value::Null), (&sql, &params)]).await?;
    let Some(text) = options.query_text.filter(|text| !text.is_empty()) else {
        rows.truncate(options.k);
        return Ok(rows);
    };
    if options.hybrid {
        let (sql, params) = build_fts(options, k, text)?;
        let sparse = run_as(app, owner, &[(&sql, &params)])
            .await
            .unwrap_or_else(|why| {
                crate::warning!("full-text recall failed, using the embeddings alone: {why}");
                Vec::new()
            });
        rows = fuse(rows, sparse);
    }
    if options.rerank && !rows.is_empty() {
        match rerank(app, text, &rows, options.table).await {
            Ok(Some(ranked)) => rows = ranked,
            Ok(None) => {}
            Err(why) => crate::warning!("reranking failed, keeping the order: {why}"),
        }
    }
    rows.truncate(options.k);
    Ok(rows)
}

/// The nearest rows, each with its `score`; empty on any failure.
pub fn recall<'a>(
    app: &'a Arc<App>,
    qvec: &'a [f64],
    options: Recall<'a>,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        if app.part::<Postgres>().is_down() {
            return Vec::new();
        }
        find(app, qvec, &options).await.unwrap_or_default()
    })
}

/// The epoch second of an ISO date and time, UTC unless it names an offset.
fn iso_epoch(text: &str) -> Option<f64> {
    static STAMP: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"(?x)^([0-9]{4})-?([0-9]{2})-?([0-9]{2})
              (?:.([0-9]{2})(?::?([0-9]{2})(?::?([0-9]{2})(?:[.,]([0-9]+))?)?)?
                 (?:Z|([+-])([0-9]{2})(?::?([0-9]{2})(?::?([0-9]{2}))?)?)?)?$",
        )
    });
    let parts = STAMP.captures(text)?;
    let number = |at: usize| -> u32 {
        parts
            .get(at)
            .and_then(|part| part.as_str().parse().ok())
            .unwrap_or(0)
    };
    let fraction: f64 = parts
        .get(7)
        .and_then(|part| format!("0.{}", part.as_str()).parse().ok())
        .unwrap_or(0.0);
    let at = chrono::NaiveDate::from_ymd_opt(number(1) as i32, number(2), number(3))?
        .and_hms_opt(number(4), number(5), number(6))?
        .and_utc()
        .timestamp();
    let offset = i64::from(number(9) * 3600 + number(10) * 60 + number(11));
    let offset = match parts.get(8).map(|sign| sign.as_str()) {
        Some("-") => -offset,
        _ => offset,
    };
    (offset < 86400 && offset > -86400).then(|| (at - offset) as f64 + fraction)
}

/// Seconds since a row's timestamp (epoch number or PostgreSQL/ISO text), or None when it cannot be read.
pub fn row_age_seconds(ts: &Value) -> Option<f64> {
    let then = match ts {
        Value::Number(n) => n
            .as_f64()
            // the years a date can have
            .filter(|at| (-62_135_596_800.0..253_402_300_800.0).contains(at))?,
        Value::String(text) => iso_epoch(text.trim())?,
        _ => return None,
    };
    Some((py::now() - then).max(0.0))
}

/// "5m ago"; None gives "time unknown".
pub fn humanize_age(seconds: Option<f64>) -> String {
    let Some(seconds) = seconds else {
        return "time unknown".into();
    };
    let s = seconds.max(0.0);
    let (count, unit) = match s {
        s if s < 90.0 => (s, "s"),
        s if s < 5400.0 => (s / 60.0, "m"),
        s if s < 129_600.0 => (s / 3600.0, "h"),
        s => (s / 86400.0, "d"),
    };
    format!("{}{unit} ago", count as i64)
}

/// Databases for the tests that are ignored without a server: MIOS_TEST_POSTGRES names a throwaway one as HOST:PORT,
/// whose superuser `mios` needs no password.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub(crate) struct Database {
        /// How the test itself looks at the database.
        pub client: Client,
        env: [(&'static str, String); 4],
    }

    impl Database {
        /// A new, empty database; one a test of this name left behind is dropped.
        pub(crate) async fn empty(test: &str) -> Database {
            let server = std::env::var("MIOS_TEST_POSTGRES").expect("MIOS_TEST_POSTGRES");
            let (host, port) = server.rsplit_once(':').unwrap();
            let name = format!("mios_test_{test}");
            let url = |name: &str| format!("postgresql://mios@{server}/{name}");
            let admin = connect(&url("postgres"), 10.0).await.unwrap();
            for sql in ["DROP DATABASE IF EXISTS", "CREATE DATABASE"] {
                let end = if sql.starts_with("DROP") {
                    " WITH (FORCE)"
                } else {
                    ""
                };
                let sql = format!("{sql} {name}{end}");
                admin.batch_execute(&sql).await.unwrap();
            }
            Database {
                client: connect(&url(&name), 10.0).await.unwrap(),
                env: [
                    ("MIOS_PGVECTOR_HOST", host.into()),
                    ("MIOS_PORTS_PGVECTOR", port.into()),
                    ("MIOS_PGVECTOR_USER", "mios".into()),
                    ("MIOS_PGVECTOR_DB", name),
                ],
            }
        }

        /// A new database with the tables a machine has.
        pub(crate) async fn with_schema(test: &str) -> Database {
            let database = Database::empty(test).await;
            let schema = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../usr/share/mios/postgres/schema-init.sql"
            );
            let schema = std::fs::read_to_string(schema).unwrap();
            database.client.batch_execute(&schema).await.unwrap();
            database
        }

        pub(crate) fn app(&self, toml: &str, more: &[(&str, &str)]) -> Arc<App> {
            let mut env: Vec<_> = self.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            env.extend(more);
            App::for_test(toml, &env)
        }

        pub(crate) async fn rows(&self, sql: &str) -> Vec<Value> {
            run(&self.client, sql, &[]).await.expect(sql)
        }

        /// Wait for writes made in the background: until the first column of the first row is `want`.
        pub(crate) async fn until(&self, sql: &str, want: i64) {
            let mut seen = Value::Null;
            for _ in 0..400 {
                let rows = self.rows(sql).await;
                seen = rows[0]
                    .as_object()
                    .unwrap()
                    .values()
                    .next()
                    .unwrap()
                    .clone();
                if seen == want {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("{sql}: {seen}, not {want}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{testing::Database, *};

    fn app(address: &str, more: &[(&str, &str)]) -> Arc<App> {
        let (host, port) = address.rsplit_once(':').unwrap();
        let mut env = vec![("MIOS_PGVECTOR_HOST", host), ("MIOS_PORTS_PGVECTOR", port)];
        env.extend(more);
        App::for_test("", &env)
    }

    #[test]
    fn dates_and_ages_read_as_in_python() {
        for (text, second) in [
            ("2026-01-02 03:04:05.678901+00", Some(1767323045.678901)),
            ("2026-01-02 03:04:05+05:30", Some(1767303245.0)),
            ("2026-01-02 03:04:05-0330", Some(1767335645.0)),
            ("2026-01-02T03:04:05Z", Some(1767323045.0)),
            ("20260102T030405", Some(1767323045.0)),
            ("2026-01-02 03", Some(1767322800.0)),
            ("2026-01-02", Some(1767312000.0)),
            ("2026-13-01", None),
            ("2026-01-02 03:04:60", None),
            ("1767323045", None),
            ("x", None),
        ] {
            assert_eq!(iso_epoch(text), second, "{text}");
        }
        for none in [json!(null), json!(true), json!(1e18), json!(""), json!([1])] {
            assert_eq!(row_age_seconds(&none), None);
        }
        assert_eq!(row_age_seconds(&json!("9999-12-31 00:00:00")), Some(0.0));
        let age = row_age_seconds(&json!(py::now() - 100.0)).unwrap();
        assert!((100.0..101.0).contains(&age));
        for (seconds, text) in [
            (None, "time unknown"),
            (Some(-3.0), "0s ago"),
            (Some(89.9), "89s ago"),
            (Some(90.0), "1m ago"),
            (Some(5400.0), "1h ago"),
            (Some(129_600.0), "1d ago"),
        ] {
            assert_eq!(humanize_age(seconds), text);
        }
        for (id, number) in [
            (json!("knowledge:12"), Some(12)),
            (json!(789), Some(789)),
            (json!("knowledge:abc"), None),
            (json!(null), None),
        ] {
            assert_eq!(rid_to_pg_id(&id), number);
        }
    }

    #[test]
    fn values_never_enter_the_statement() {
        let fields =
            json!({"q": "hi", "emb": [1, 0.5], "payload": {"a": [2, "é"]}, "sources": ["u"]});
        let (sql, params) = build_insert("knowledge", fields.as_object().unwrap()).unwrap();
        assert_eq!(
            sql,
            "INSERT INTO knowledge (q, emb, payload, sources) VALUES (%(q)s, %(emb)s::vector, \
             %(payload)s::jsonb, %(sources)s::jsonb) RETURNING id;"
        );
        assert_eq!(
            params,
            json!({"q": "hi", "emb": "[1.0,0.5]", "payload": r#"{"a": [2, "\u00e9"]}"#, "sources": "[\"u\"]"})
        );
        let bad = json!({"q) --": 1});
        assert!(build_insert("knowledge", bad.as_object().unwrap()).is_err());
        assert!(build_insert("a; DROP TABLE b", fields.as_object().unwrap()).is_err());

        let mut options = Recall {
            owner: Some("o'"),
            emb_version: Some("v2"),
            ..Recall::default()
        };
        let (sql, params) = build_recall(&options, 5, &[0.1]).unwrap();
        assert_eq!(
            sql,
            "SELECT id, q, answer, tier, satisfied, access_count, ts, last_access, \
             1 - (emb <=> %(qvec)s::vector) AS score FROM knowledge WHERE emb IS NOT NULL \
             AND (owner_user = %(owner)s OR owner_user IS NULL) \
             AND (emb_version = %(emb_version)s OR emb_version IS NULL) \
             ORDER BY emb <=> %(qvec)s::vector LIMIT %(k)s;"
        );
        assert_eq!(
            params,
            json!({"qvec": "[0.1]", "k": 5, "owner": "o'", "emb_version": "v2"})
        );
        options.table = "mios_rag"; // it has no emb_version column
        assert!(!build_fts(&options, 5, "x")
            .unwrap()
            .0
            .contains("emb_version"));
        options.table = "a b";
        assert!(build_recall(&options, 5, &[]).is_err());
    }

    #[test]
    fn json_text_loses_its_nuls() {
        for (text, stored) in [
            (
                r#"{"a\u0000": "\u0000b\u0000"}"#,
                r#"{"a\ufffd": "\ufffdb\ufffd"}"#,
            ),
            // An escaped backslash and plain characters.
            (
                r#"["\\u0000", "\\\u0000", "\n\u00001"]"#,
                r#"["\\u0000", "\\\ufffd", "\n\ufffd1"]"#,
            ),
            (r#"["\u0001"]"#, r#"["\u0001"]"#),
        ] {
            assert_eq!(json_without_nul(text), stored);
        }
    }

    #[test]
    fn placeholders_and_values_must_fit() {
        let (sql, values) = bind(
            "%(b)s 5 %% 3 %(a)s %(b)s",
            &json!({"a": 1, "b": "x", "c": {}}),
        )
        .unwrap();
        assert_eq!((sql.as_str(), values.len()), ("$1 5 % 3 $2 $1", 2));
        for (sql, params) in [
            ("%(a)s", json!({})),
            ("%s", json!({"a": 1})),
            ("%s", json!([])),
            ("5 % 3", json!(null)),
            ("1", json!([1])),
            ("%s %(a)s", json!([1])),
            ("%(a)s", json!({"a": {"b": 1}})),
            ("%(a)s", json!({"a": [1, "x"]})),
        ] {
            assert!(bind(sql, &params).is_err(), "{sql} {params}");
        }
    }

    #[test]
    fn a_character_postgresql_refuses_never_reaches_it() {
        for (sent, stored) in [
            (
                json!({"a\0": ["x\0y", {"b\0": "\0"}, 1, null], "c": "plain"}),
                json!({"a\u{fffd}": ["x\u{fffd}y", {"b\u{fffd}": "\u{fffd}"}, 1, null], "c": "plain"}),
            ),
            (json!("v\0{}"), json!("v\u{fffd}{}")),
            // Inside a text that holds JSON; a whole pair stays.
            (
                json!(r#"{"n": "a\u0000b", "e": "\ud83d\ude00"}"#),
                json!(r#"{"n": "a\ufffdb", "e": "\ud83d\ude00"}"#),
            ),
            (json!(r#" ["\uD800x"]"#), json!(r#"["\ufffdx"]"#)),
            (
                json!(r#"{"k": "[\"\\u0000\"]"}"#),
                json!(r#"{"k": "[\"\\ufffd\"]"}"#),
            ),
            // Nothing to change, so not written anew; and no JSON.
            (
                json!(r#"{"e":"\ud83d\ude00"}"#),
                json!(r#"{"e":"\ud83d\ude00"}"#),
            ),
            (json!(r#"["\\u0000"]"#), json!(r#"["\\u0000"]"#)),
            (json!(r"{\u0000"), json!(r"{\u0000")),
            (json!(r"say \u0000"), json!(r"say \u0000")),
        ] {
            let state = App::for_test("", &[]).part::<Postgres>();
            assert_eq!(
                state.clean("SELECT %s", &json!([sent])),
                json!([stored]),
                "{sent}"
            );
        }
    }

    #[test]
    fn secrets_are_removed_for_the_covered_tables() {
        let clean = |toml: &str, sql: &str| {
            let state = App::for_test(toml, &[]).part::<Postgres>();
            state.clean(sql, &json!({"a": "pass=x", "n": 1}))["a"].clone()
        };
        let marked = json!("pass=[REDACTED_SECRET]");
        assert_eq!(clean("", "INSERT INTO Event"), marked);
        assert_eq!(clean("", "INSERT INTO verb"), json!("pass=x"));
        let on = "[security.redact]\ntables = ['verb']";
        assert_eq!(clean(on, "INSERT INTO verb"), marked);
        assert_eq!(clean(on, "INSERT INTO event"), json!("pass=x"));
        let off = "[security.redact]\nenable = false\ntables = ['verb']";
        assert_eq!(clean(off, "INSERT INTO verb"), json!("pass=x"));
        // A statement gets JSON as text, and it is JSON afterwards.
        let state = App::for_test("", &[]).part::<Postgres>();
        assert_eq!(
            state.clean("event", &json!([r#"{"a": "é pass=x"}"#])),
            json!([r#"{"a": "\u00e9 pass=[REDACTED_SECRET]"}"#])
        );
        // The row a caller signs is the one of exactly that table, without anything the write would still change.
        let row = |table: &str, text: &str| {
            let app = App::for_test("", &[]);
            redacted(&app, table, &json!({ "a": [text] }))["a"][0].clone()
        };
        assert_eq!(row("Event", "pass=x\0"), "pass=[REDACTED_SECRET]");
        assert_eq!(row("event_kind", "pass=x\0"), "pass=x\u{fffd}");
        // Switched off without a list counts as unreadable.
        assert_eq!(clean("[security.redact]\nenable = false", "event"), marked);
    }

    #[test]
    fn an_owner_applies_only_with_row_policies_on() {
        let scope = |env: &[(&str, &str)]| owner_scope(&App::for_test("", env), Some(" "));
        assert_eq!(scope(&[("MIOS_PGVECTOR_RLS_FAIL_CLOSED", "1")]), None);
        assert_eq!(scope(&[("MIOS_PGVECTOR_RLS_ENABLE", "on")]), None);
        let closed = [
            ("MIOS_PGVECTOR_RLS_ENABLE", " TRUE "),
            ("MIOS_PGVECTOR_RLS_FAIL_CLOSED", "yes"),
        ];
        assert_eq!(scope(&closed).as_deref(), Some(NOBODY));
    }

    #[test]
    fn two_rankings_become_one() {
        let row = |id: i64, score: Value| json!({"id": id, "score": score});
        let dense = vec![row(1, json!(0.9)), row(2, json!(0.2))];
        let sparse = vec![row(2, json!(0.01)), row(3, json!(null))];
        assert_eq!(
            fuse(dense, sparse),
            [row(2, json!(0.65)), row(1, json!(0.9)), row(3, json!(0.65))]
        );
    }

    #[tokio::test]
    async fn a_reranker_orders_the_rows_or_leaves_them() {
        use axum::{routing::post, Json, Router};
        let seen = Arc::new(Mutex::new(Value::Null));
        let kept = seen.clone();
        let server = Router::new()
            .route(
                "/none",
                post(|| async { axum::http::StatusCode::NOT_FOUND }),
            )
            .route(
                "/rerank",
                post(move |Json(body): Json<Value>| async move {
                    *held(&kept) = body;
                    Json(json!({"results": [
                        {"index": 1, "relevance_score": 0.7}, {"index": 9}, {"index": null}
                    ]}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let first = format!("http://127.0.0.1:{port}/none");
        let app = App::for_test(
            "",
            &[("MIOS_PORTS_LLM_LIGHT", &port), ("MIOS_RERANK_URL", &first)],
        );
        let rows = [
            json!({"id": 1, "q": "a", "answer": null}),
            json!({"id": 2, "q": "b", "answer": "c"}),
        ];
        let ranked = rerank(&app, "t", &rows, "knowledge").await.unwrap();
        assert_eq!(
            ranked,
            Some(vec![
                json!({"id": 2, "q": "b", "answer": "c", "score": 0.7})
            ])
        );
        assert_eq!(
            *held(&seen),
            json!({"model": "bge-reranker-v2-m3", "query": "t", "top_n": 2,
                   "documents": ["Q: a A: None", "Q: b A: c"]})
        );
        let gone = App::for_test("", &[("MIOS_RERANK_URL", "http://127.0.0.1:1/")]);
        assert!(rerank(&gone, "t", &rows, "knowledge").await.is_err());
    }

    #[tokio::test]
    async fn a_dead_server_is_left_alone_for_a_while() {
        // It accepts connections and says nothing.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let silent = format!("postgresql://u:hush@{address}/d");
        let why = connect(&silent, 0.1).await.err().unwrap();
        assert!(why.contains("0.1 s") && !why.contains("hush"), "{why}");
        let why = connect("postgresql://u:hush@h:x/d", 1.0)
            .await
            .err()
            .unwrap();
        assert!(!why.contains("hush"), "{why}");

        drop(listener);
        let app = app(&address, &[]);
        assert_eq!(execute(&app, "SELECT 1", &Value::Null).await, None);
        assert!(app.part::<Postgres>().is_down());
        assert!(conn(&app).await.is_err());
        assert!(query_blocking(&app, "SELECT 1").is_err());
        assert!(recall(&app, &[0.1], Recall::default()).await.is_empty());
        assert!(!insert(&app, "event", &json!({"kind": "x"}), None).await);
    }

    #[test]
    fn json_beyond_serde_is_read_all_the_same() {
        let jsonb = |text: &str| {
            let raw = [b"\x01", text.as_bytes()].concat();
            Cell::from_sql(&Type::JSONB, &raw).unwrap().0
        };
        let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
        assert_eq!(py::dumps(&jsonb(&deep)), deep);
        let huge = format!(r#"{{"a": 1{}, "b": 2}}"#, "0".repeat(400));
        let digits = format!("1{}", "0".repeat(400));
        assert_eq!(jsonb(&huge), json!({"a": digits, "b": 2}));
        let deeper = "[".repeat(400) + &"]".repeat(400);
        assert_eq!(jsonb(&deeper), json!(deeper));
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn values_come_back_as_the_python_driver_gave_them() {
        let database = Database::empty("values").await;
        let app = database.app("", &[]);
        execute(&app, "CREATE EXTENSION IF NOT EXISTS vector", &Value::Null).await;
        for (sql, params, row) in [
            (
                "SELECT 1::int2 a, 3::int8 c, 0.1::float4 d, 1e20::float8 e, true f, null h, 'n'::name i, '\"'::\"char\" j",
                json!(null),
                json!({"a": 1, "c": 3, "d": 0.1, "e": 1e20, "f": true, "h": null, "i": "n", "j": "\""}),
            ),
            (
                "SELECT '{\"b\":1,\"a\":[1.50,null]}'::json a, ARRAY[1,null,3] c, ARRAY['a','b'] d, ARRAY[]::text[] e",
                json!({}),
                json!({"a": {"b": 1, "a": [1.5, null]}, "c": [1, null, 3], "d": ["a", "b"], "e": []}),
            ),
            (
                "SELECT 12.50 a, 100000::numeric b, -0.0001 c, 0::numeric d, 0.00 e, 12345678901234567890 f, \
                 10000.00010 g, 1e-9::numeric h, 120000000::numeric i",
                json!({}),
                json!({"a": 12.5, "b": 100000, "c": -0.0001, "d": 0, "e": 0.0, "f": 12345678901234567890.0,
                       "g": 10000.0001, "h": 1e-9, "i": 120000000}),
            ),
            (
                "SELECT '2026-01-02 03:04:05.5+02'::timestamptz a, '2026-01-02 03:04:05'::timestamp b, \
                 '2026-01-02'::date c, '03:04:05.000120'::time d, '6d1f1b34-0000-4000-8000-00000000000a'::uuid g",
                json!({}),
                json!({"a": "2026-01-02 01:04:05.500000+00:00", "b": "2026-01-02 03:04:05", "c": "2026-01-02",
                       "d": "03:04:05.000120", "g": "6d1f1b34-0000-4000-8000-00000000000a"}),
            ),
            (
                "SELECT 5 %% 3 a, %(x)s::text b, %(y)s + 1 c, %(x)s::text d, pg_typeof(%(y)s)::text e, \
                 pg_typeof(%(z)s)::text f, pg_typeof(%(w)s)::text g, pg_typeof(%(f)s)::text h, %(f)s i, \
                 pg_typeof(%(t)s)::text j, %(n)s::text k",
                json!({"x": "é'\"", "y": 7, "z": 70000, "w": 5000000000_i64, "f": 0.1, "t": true, "n": null}),
                json!({"a": 2, "b": "é'\"", "c": 8, "d": "é'\"", "e": "smallint", "f": "integer", "g": "bigint",
                       "h": "double precision", "i": 0.1, "j": "boolean", "k": null}),
            ),
            (
                "SELECT %(a)s::vector v, 3 = ANY(%(i)s) i, 'b' = ANY(%(s)s) s, pg_typeof(%(i)s)::text ti, \
                 pg_typeof(%(a)s)::text ta, %(s)s::text[] q, %(e)s::int[] e, %(b)s b",
                json!({"a": [0.1, 2.0, 1e-7], "i": [1, 3, 40000], "s": ["a\\\"", "b", "NULL", null, "c,d {}"],
                       "e": [], "b": [true, false]}),
                json!({"v": "[0.1,2,1e-07]", "i": true, "s": true, "ti": "integer[]", "ta": "double precision[]",
                       "q": ["a\\\"", "b", "NULL", null, "c,d {}"], "e": [], "b": [true, false]}),
            ),
            ("SELECT %s::int + %s::int a", json!([2, 3]), json!({"a": 5})),
        ] {
            assert_eq!(execute(&app, sql, &params).await, Some(vec![row]), "{sql}");
        }
        // On a connection that has not met the vector type yet, more rows than its buffers hold.
        let fresh = database.app("", &[]);
        let many = "SELECT (SELECT array_agg(n + m) FROM generate_series(1, 768) m)::vector v FROM generate_series(1, 2000) n";
        let rows = execute(&fresh, many, &Value::Null);
        let rows = tokio::time::timeout(Duration::from_secs(20), rows)
            .await
            .unwrap();
        assert_eq!(rows.unwrap().len(), 2000);
        let nothing = execute(&app, "SET hnsw.ef_search = 90", &Value::Null).await;
        assert_eq!(nothing, Some(vec![]));
        let rows = query_blocking(&app, "SELECT 'a%' a").unwrap();
        assert_eq!(rows, [json!({"a": "a%"})]);
        assert_eq!(execute(&app, "SELECT no_such", &Value::Null).await, None);
        // The server refused that one and still answers, so the next statement is tried.
        assert_eq!(
            execute(&app, "SELECT 1", &Value::Null)
                .await
                .map(|rows| rows.len()),
            Some(1)
        );
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn rows_are_written_without_unknown_fields_and_recalled() {
        let database = Database::empty("recall").await;
        let app = database.app("", &[]);
        for sql in [
            "CREATE EXTENSION IF NOT EXISTS vector",
            "CREATE TABLE knowledge (id bigserial PRIMARY KEY, q text, answer text, tier text, satisfied boolean, \
             access_count int, ts timestamptz DEFAULT now(), last_access timestamptz, owner_user text, \
             emb_version text, emb vector(2), \
             fts tsvector GENERATED ALWAYS AS (to_tsvector('simple', q || ' ' || answer)) STORED)",
        ] {
            assert!(execute(&app, sql, &Value::Null).await.is_some());
        }
        for (q, answer, emb, owner) in [
            ("near", "pass=x", [1.0, 0.0], None),
            ("other", "word", [0.0, 1.0], Some("a")),
            ("hers", "word word", [0.9, 0.1], Some("b")),
        ] {
            let row =
                json!({"q": q, "answer": answer, "emb": emb, "owner_user": owner, "no_column": 1});
            assert!(insert(&app, "knowledge", &row, None).await);
        }
        let names =
            |rows: &[Value]| -> Vec<String> { rows.iter().map(|row| py::str(&row["q"])).collect() };
        let all = Recall {
            query_text: Some("word"),
            ..Recall::default()
        };
        let rows = recall(&app, &[1.0, 0.0], all).await;
        assert_eq!(names(&rows), ["near", "hers", "other"]);
        assert_eq!(rows[0]["answer"], "pass=[REDACTED_SECRET]");
        assert_eq!(
            (&rows[0]["id"], &rows[0]["score"]),
            (&json!(1), &json!(1.0))
        );
        assert!(row_age_seconds(&rows[0]["ts"]).unwrap() < 60.0);
        let hers = Recall {
            owner: Some("b"),
            k: 9,
            ..all
        };
        let hybrid = Recall {
            hybrid: true,
            ..hers
        };
        assert_eq!(
            names(&recall(&app, &[1.0, 0.0], hers).await),
            ["near", "hers"]
        );
        assert_eq!(
            names(&recall(&app, &[1.0, 0.0], hybrid).await),
            ["hers", "near"]
        );
        assert!(recall(&app, &[1.0], all).await.is_empty()); // the wrong length is an error
        assert!(!app.part::<Postgres>().is_down());
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn the_database_itself_hides_the_rows_of_others() {
        let database = Database::with_schema("owners").await;
        // Row policies do not bind a superuser.
        let role = "DROP ROLE IF EXISTS mios_test_owners; CREATE ROLE mios_test_owners LOGIN;
            GRANT SELECT, INSERT ON knowledge TO mios_test_owners;
            INSERT INTO knowledge (q, answer, emb, owner_user) SELECT q, '', array_fill(1, ARRAY[768])::vector, o
            FROM (VALUES ('hers', 'a'), ('his', 'b'), ('ours', NULL)) v (q, o)";
        database.client.batch_execute(role).await.unwrap();
        let vector = [1.0; 768];
        let sees = async |mode: &str, closed: &str, owner: Option<&str>| {
            let env = [
                ("MIOS_PGVECTOR_USER", "mios_test_owners"),
                ("MIOS_PGVECTOR_RLS_ENABLE", "1"),
                ("MIOS_PGVECTOR_RLS_FAIL_CLOSED", closed),
            ];
            let app = database.app(&format!("[security]\nprincipal_bind_mode = '{mode}'"), &env);
            let options = Recall {
                rls_owner: owner,
                k: 9,
                ..Recall::default()
            };
            let rows = recall(&app, &vector, options).await;
            let mut names: Vec<_> = rows.iter().map(|row| py::str(&row["q"])).collect();
            names.sort();
            let row = json!({"q": "new", "answer": "", "owner_user": "b"});
            (
                names.join(" "),
                insert(&app, "knowledge", &row, owner).await,
            )
        };
        let seen = |names: &str, written: bool| (names.to_owned(), written);
        assert_eq!(
            sees("enforce", "", Some("a")).await,
            seen("hers ours", false)
        );
        assert_eq!(sees("enforce", "1", None).await, seen("ours", false));
        assert_eq!(sees("verify", "1", Some("a")).await, seen("ours", false));
        // Without a principal that was checked, nothing is hidden.
        assert_eq!(
            sees("verify", "", Some("a")).await,
            seen("hers his ours", true)
        );
        let all = seen("hers his ours", true);
        assert_eq!(
            sees("enforce", "", None).await,
            all,
            "the new rows have no embedding"
        );
        assert_eq!(sees("enforce", "", Some("b")).await, seen("his ours", true));
    }

    async fn pid(conn: &Conn) -> Value {
        query(conn, "SELECT pg_backend_pid() pid", &Value::Null)
            .await
            .unwrap()[0]["pid"]
            .take()
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn the_pool_reuses_only_clean_connections() {
        let on = ("MIOS_PGVECTOR_POOL_ENABLE", "1");
        let limits = [
            on,
            ("MIOS_PGVECTOR_POOL_MIN", "2"),
            ("MIOS_PGVECTOR_POOL_MAX", "2"),
        ];
        let database = Database::empty("pool").await;
        let app = database.app("", &limits);
        let idle = || held(&app.part::<Postgres>().pool.as_ref().unwrap().free).len();
        let wait = |count: usize| async move {
            while idle() != count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let one = conn(&app).await.unwrap();
        assert_eq!(idle(), 1);
        let two = conn(&app).await.unwrap();
        let extra = conn(&app).await.unwrap();
        assert!(two.home.is_some() && extra.home.is_none());
        drop((two, extra));
        wait(1).await;

        // An open transaction, here a failed one, does not reach the next caller.
        one.batch_execute("BEGIN; SELECT set_config('mios.owner_user', 'a', true)")
            .await
            .unwrap();
        assert!(one.batch_execute("SELECT no_such").await.is_err());
        let first = pid(&conn(&app).await.unwrap()).await;
        wait(1).await;
        drop(one);
        wait(2).await;
        let one = conn(&app).await.unwrap();
        assert_ne!(pid(&one).await, first);
        let seen = query(
            &one,
            "SELECT current_setting('mios.owner_user', true) o",
            &Value::Null,
        )
        .await;
        assert_eq!(seen.unwrap(), [json!({"o": ""})]);
        drop(one);
        wait(2).await;

        // An owner lasts for one transaction; a failed or cancelled call loses its connection.
        let ask = "SELECT current_setting('mios.owner_user', true) o";
        let rows = run_as(&app, Some("b"), &[(ask, &Value::Null)]).await;
        assert_eq!(rows.unwrap(), [json!({"o": "b"})]);
        assert_eq!(idle(), 2);
        let rows = run_as(&app, None, &[(ask, &Value::Null)]).await;
        assert_eq!(rows.unwrap(), [json!({"o": ""})]);
        assert!(run_as(&app, Some("b"), &[("SELECT no_such", &Value::Null)])
            .await
            .is_err());
        assert_eq!(idle(), 1);
        let long = [("SELECT pg_sleep(60)", &Value::Null)];
        let cut = tokio::time::timeout(Duration::from_millis(200), run_as(&app, None, &long)).await;
        assert!(cut.is_err() && idle() == 0);
        let sleeping = "SELECT 1 FROM pg_stat_activity WHERE query = 'SELECT pg_sleep(60)' AND state = 'active'";
        while !run_as(&app, None, &[(sleeping, &Value::Null)])
            .await
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}
