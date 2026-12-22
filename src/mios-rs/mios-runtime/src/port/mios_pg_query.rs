// AI-hint: PostgreSQL client that speaks the wire protocol itself: raw SQL, or statements in JSON whose values are bound apart from the SQL.
// AI-related: usr/libexec/mios/mios-pg-query, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs, usr/libexec/mios/mios-db
//! Every type is left to the server and every value travels as text, which a typed driver does not offer.
use crate::{
    shared::mios_db_login::{self, Login},
    support::{standard_flags, Json, Outcome},
};
use regex::{Captures, Regex};
use std::{
    borrow::Cow,
    fs::File,
    io::{BufReader, ErrorKind, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::mpsc,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-pg-query", main)];

const DOC: &str = r#"
PostgreSQL client of the MiOS agent plane. It needs neither psql nor podman, and never sends a password.

  mios-pg-query [--owner NAME] SQL     run the SQL as it is; without SQL it is read from stdin
  mios-pg-query --exec-json            read statements from stdin and bind their values apart from the SQL:
      {"sql": "... $1 ... $2 ...", "params": [v1, v2]}
      {"statements": [{"sql": "...", "params": [...]}, ...]}      all in one transaction
    A value is sent as text and the server infers its type, so cast where it cannot ($1::jsonb).

Output: one row per line, columns separated by tabs, NULL empty. Exit status 1 when PostgreSQL reports an
error or asks for a password, 2 when the JSON is not one of these shapes.

Environment: MIOS_PGVECTOR_HOST, MIOS_PG_PORT or MIOS_PORTS_PGVECTOR, MIOS_PGVECTOR_USER, MIOS_PGVECTOR_DB,
MIOS_PG_QUERY_TIMEOUT_S (15; at most 3600). With MIOS_PGVECTOR_RLS_ENABLE on, the owner of --owner or
MIOS_PG_RLS_OWNER limits the rows to that owner's."#;

const EXECUTE_AND_SYNC: &[u8] = b"E\0\0\0\x09\0\0\0\0\0S\0\0\0\x04";
const TERMINATE: &[u8] = b"X\0\0\0\x04";

/// Starts the text that stands for an integer `Json` cannot hold. No character has this number.
const EXACT: char = '\u{10ffff}';

/// SQL and its values as text; None is NULL.
type Statement = (String, Vec<Option<String>>);

fn main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-pg-query", DOC, args) {
        return code;
    }
    run(args).unwrap_or_else(|error| {
        eprintln!("mios-pg-query: {error}");
        1
    })
}

fn run(args: &[String]) -> Outcome<i32> {
    let (mut owner, mut rest, mut words) = (None, Vec::new(), args.iter());
    while let Some(word) = words.next() {
        if word == "--owner" {
            owner = owner.or(words.next().map(String::as_str));
        } else if let Some(name) = word.strip_prefix("--owner=") {
            owner = owner.or(Some(name));
        } else {
            rest.push(word.as_str());
        }
    }
    let owner = owner_scope(owner.unwrap_or_default(), |name| std::env::var(name).ok());
    let mut text = String::new();
    if rest.contains(&"--exec-json") {
        let read = std::io::stdin().read_to_string(&mut text);
        return match read.map_err(Into::into).and_then(|_| envelope(&text)) {
            Err(error) => {
                eprintln!("mios-pg-query: bad --exec-json envelope: {error}");
                Ok(2)
            }
            Ok((statements, _)) if statements.is_empty() => Ok(0),
            Ok((statements, atomic)) => query(owner, |session, rows| {
                session.all(&statements, atomic, rows)
            }),
        };
    }
    match rest.iter().find(|word| !word.starts_with('-')) {
        Some(sql) => text.push_str(sql),
        None => drop(std::io::stdin().read_to_string(&mut text)?),
    }
    if text.trim().is_empty() {
        return Ok(0);
    }
    query(owner, |session, rows| session.simple(&text, rows))
}

/// The owner to limit rows to. None, while that is off or nobody is named, leaves every row visible.
fn owner_scope(named: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let on = env("MIOS_PGVECTOR_RLS_ENABLE")?.trim().to_lowercase();
    if !["1", "true", "yes", "on"].contains(&on.as_str()) {
        return None;
    }
    let owner = match named {
        "" => env("MIOS_PG_RLS_OWNER")?,
        named => named.to_owned(),
    };
    Some(owner.trim().to_owned()).filter(|owner| !owner.is_empty())
}

/// The statements, and whether they belong in one transaction.
fn envelope(text: &str) -> Outcome<(Vec<Statement>, bool)> {
    let whole = Json::parse(&keep_integers(text)?)?;
    if !matches!(whole, Json::Dict(_)) {
        return Err("envelope must be a JSON object".into());
    }
    match whole.get("statements") {
        Some(Json::Null) => Ok((Vec::new(), true)),
        Some(Json::List(rows)) => Ok((rows.iter().map(statement).collect::<Outcome<_>>()?, true)),
        None if whole.get("sql").is_some() => Ok((vec![statement(&whole)?], false)),
        _ => Err(r#"envelope must be {"sql","params"} or {"statements":[...]}"#.into()),
    }
}

fn statement(row: &Json) -> Outcome<Statement> {
    let sql = row.get("sql").and_then(Json::as_str);
    let sql = sql.ok_or("each statement needs an 'sql' field with text")?;
    let params = match row.get("params") {
        None | Some(Json::Null) => Vec::new(),
        Some(Json::List(values)) => values.iter().map(as_text).collect::<Outcome<_>>()?,
        Some(_) => return Err("'params' must be a list".into()),
    };
    Ok((sql.to_owned(), params))
}

/// `text` with each integer beyond 64 bits as a string that begins with EXACT, because `Json` would round it.
fn keep_integers(text: &str) -> Outcome<Cow<'_, str>> {
    let token = r#""(?s:[^"\\]|\\.)*"|-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?"#;
    Ok(Regex::new(token)?.replace_all(text, |found: &Captures| {
        let token = &found[0];
        if token == "-0" {
            "0".into()
        } else if token.contains(['"', '.', 'e', 'E']) || token.parse::<i64>().is_ok() {
            token.to_owned()
        } else {
            format!("\"{EXACT}{token}\"")
        }
    }))
}

fn as_text(value: &Json) -> Outcome<Option<String>> {
    Ok(match value {
        Json::Null => None,
        Json::Str(text) => {
            let digits = text.strip_prefix(EXACT).filter(|rest| {
                let rest = rest.strip_prefix('-').unwrap_or(rest);
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
            });
            Some(digits.unwrap_or(text).to_owned())
        }
        other => {
            let text = other.dumps(false, true);
            if !text.contains(r"\udbff\udfff") {
                return Ok(Some(text));
            }
            let marked = Regex::new(r#""\\udbff\\udfff(-?[0-9]+)""#)?;
            Some(marked.replace_all(&text, "$1").into_owned())
        }
    })
}

/// Connect, limit the rows to `owner`, do `work` and print the rows it leaves.
fn query(
    owner: Option<String>,
    work: impl FnOnce(&mut Session, &mut Vec<u8>) -> Outcome<bool>,
) -> Outcome<i32> {
    let set = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let limit = set("MIOS_PG_QUERY_TIMEOUT_S").unwrap_or_else(|| "15".into());
    let limit: f64 = limit.trim().parse().unwrap_or(f64::NAN);
    if !(limit > 0.0 && limit <= 3600.0) {
        return Err("MIOS_PG_QUERY_TIMEOUT_S must be positive and at most 3600 seconds".into());
    }
    let mut login = mios_db_login::login()?;
    if let Some(port) = set("MIOS_PG_PORT") {
        login.port = port
            .trim()
            .parse()
            .map_err(|_| format!("MIOS_PG_PORT is not a port number: {port:?}"))?;
    }
    let Some(mut session) = Session::open(&login, Duration::from_secs_f64(limit))? else {
        return Ok(1);
    };
    let mut rows = Vec::new();
    let done = session
        .limit_to(owner)
        .and_then(|()| work(&mut session, &mut rows));
    let _ = session.send(TERMINATE);
    let good = done?;
    std::io::stdout().write_all(&rows)?;
    Ok(i32::from(!good))
}

/// A length on the wire. One that does not fit is refused: cut short, it would let a value pass for messages.
fn length(size: usize) -> Outcome<[u8; 4]> {
    Ok(i32::try_from(size)?.to_be_bytes())
}

fn frame(kind: u8, body: &[u8]) -> Outcome<Vec<u8>> {
    Ok([&[kind], &length(body.len() + 4)?[..], body].concat())
}

/// Parse, Bind, Execute and Sync of one statement, with the types left to the server and text both ways.
fn bound((sql, params): &Statement) -> Outcome<Vec<u8>> {
    let mut messages = frame(b'P', &[b"\0", sql.as_bytes(), b"\0\0\0"].concat())?;
    let mut body = b"\0\0\0\x01\0\0".to_vec();
    body.extend(i16::try_from(params.len())?.to_be_bytes());
    for param in params {
        match param {
            None => body.extend((-1i32).to_be_bytes()),
            Some(text) => {
                body.extend(length(text.len())?);
                body.extend(text.as_bytes());
            }
        }
    }
    body.extend([0, 0]);
    messages.extend(frame(b'B', &body)?);
    messages.extend(EXECUTE_AND_SYNC);
    Ok(messages)
}

/// The connection as a plain file, whose reads and writes keep the socket's time limit.
fn dial(login: &Login, limit: Duration) -> Outcome<File> {
    if login.host.starts_with('/') {
        let path = format!("{}/.s.PGSQL.{}", login.host, login.port);
        // A connect to a socket with a full queue waits without limit, so a thread does it.
        let (done, wait) = mpsc::channel();
        std::thread::spawn(move || done.send(UnixStream::connect(path)));
        let stream = wait.recv_timeout(limit).map_err(|_| "timed out")??;
        stream.set_read_timeout(Some(limit))?;
        stream.set_write_timeout(Some(limit))?;
        return Ok(OwnedFd::from(stream).into());
    }
    let mut failed = format!("{} has no address", login.host).into();
    for address in (login.host.as_str(), login.port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, limit) {
            Ok(stream) => {
                stream.set_read_timeout(Some(limit))?;
                stream.set_write_timeout(Some(limit))?;
                return Ok(OwnedFd::from(stream).into());
            }
            Err(error) => failed = error.into(),
        }
    }
    Err(failed)
}

struct Session(BufReader<File>);

impl Session {
    /// A session that is ready for a query, or None once the server's refusal is on stderr.
    fn open(login: &Login, limit: Duration) -> Outcome<Option<Session>> {
        let mut session = Session(BufReader::new(dial(login, limit)?));
        let (user, base) = (&login.user, &login.dbname);
        let hello = format!("\0\x03\0\0user\0{user}\0database\0{base}\0\0");
        session.send(&[&length(hello.len() + 4)?, hello.as_bytes()].concat())?;
        loop {
            match session.message()? {
                (b'R', body) if !body.starts_with(&[0; 4]) => {
                    eprintln!("pg: PostgreSQL asks for a password, and no MiOS program has one");
                    return Ok(None);
                }
                (b'E', body) => {
                    eprintln!("pg startup error: {}", reason(&body));
                    return Ok(None);
                }
                (b'Z', _) => return Ok(Some(session)),
                _ => {}
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) -> Outcome<()> {
        self.0.get_mut().write_all(bytes).map_err(broken)
    }

    fn message(&mut self) -> Outcome<(u8, Vec<u8>)> {
        let mut head = [0; 5];
        self.0.read_exact(&mut head).map_err(broken)?;
        let [kind, size @ ..] = head;
        let size = u32::from_be_bytes(size).saturating_sub(4);
        let mut body = Vec::new();
        let got = (&mut self.0).take(size.into()).read_to_end(&mut body);
        if got.map_err(broken)? < size as usize {
            return Err(broken(ErrorKind::UnexpectedEof.into()));
        }
        Ok((kind, body))
    }

    /// Add the rows up to the end of this query; false when the server reported an error.
    fn answer(&mut self, rows: &mut Vec<u8>) -> Outcome<bool> {
        let mut good = true;
        loop {
            match self.message()? {
                (b'D', body) => add_row(&body, rows).ok_or("pg: a row that cannot be read")?,
                (b'E', body) => {
                    eprintln!("pg error: {}", reason(&body));
                    good = false;
                }
                (b'Z', _) => return Ok(good),
                _ => {}
            }
        }
    }

    fn simple(&mut self, sql: &str, rows: &mut Vec<u8>) -> Outcome<bool> {
        self.send(&frame(b'Q', &[sql.as_bytes(), b"\0"].concat())?)?;
        self.answer(rows)
    }

    /// A server that does not take the owner is reported and the query still runs: the policy lets an unset one see all.
    fn limit_to(&mut self, owner: Option<String>) -> Outcome<()> {
        let Some(owner) = owner else {
            return Ok(());
        };
        let set = "SELECT set_config($1, $2, false)".to_owned();
        self.send(&bound(&(
            set,
            vec![Some("mios.owner_user".into()), Some(owner)],
        ))?)?;
        if !self.answer(&mut Vec::new())? {
            eprintln!("mios-pg-query: RLS owner scope set failed (continuing unscoped)");
        }
        Ok(())
    }

    /// Run the statements, all or none when `atomic`. No row is left of a run that failed.
    fn all(&mut self, statements: &[Statement], atomic: bool, rows: &mut Vec<u8>) -> Outcome<bool> {
        let mut good = !atomic || self.simple("BEGIN", rows)?;
        for statement in statements {
            if !good {
                break;
            }
            self.send(&bound(statement)?)?;
            good = self.answer(rows)?;
            if !good && atomic {
                self.simple("ROLLBACK", rows)?;
            }
        }
        good = good && (!atomic || self.simple("COMMIT", rows)?);
        if !good {
            rows.clear();
        }
        Ok(good)
    }
}

fn broken(error: std::io::Error) -> Box<dyn std::error::Error + Send + Sync> {
    match error.kind() {
        ErrorKind::UnexpectedEof => "pg: connection closed by server".into(),
        ErrorKind::WouldBlock => "timed out".into(),
        _ => error.into(),
    }
}

/// The message field of an ErrorResponse.
fn reason(body: &[u8]) -> String {
    let field = body.split(|b| *b == 0).find_map(|f| f.strip_prefix(b"M"));
    String::from_utf8_lossy(field.unwrap_or(&body[..body.len().min(200)])).into_owned()
}

/// Add one DataRow as a line; None when it is malformed.
fn add_row(body: &[u8], rows: &mut Vec<u8>) -> Option<()> {
    let (count, mut rest) = body.split_first_chunk()?;
    for index in 0..u16::from_be_bytes(*count) {
        if index > 0 {
            rows.push(b'\t');
        }
        let (size, after) = rest.split_first_chunk()?;
        rest = after;
        // Only NULL has a negative size.
        if let Ok(size) = usize::try_from(i32::from_be_bytes(*size)) {
            let (value, after) = rest.split_at_checked(size)?;
            rows.extend(String::from_utf8_lossy(value).as_bytes());
            rest = after;
        }
    }
    rows.push(b'\n');
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread::JoinHandle};

    // HELLO, TWO and the bytes of its transaction are what the Python tool and a real server exchanged.
    const READY: &[u8] = b"R\0\0\0\x08\0\0\0\0S\0\0\0\x17in_hot_standby\0off\0Z\0\0\0\x05I";
    const HELLO: &[u8] = b"\0\0\0!\0\x03\0\0user\0mios\0database\0mios\0\0";
    const TWO: &str = r#"{"statements": [
        {"sql": "INSERT INTO t VALUES($1,$2::jsonb,$3) RETURNING k,n", "params": ["a", {"z": 1}, 3]},
        {"sql": "SELECT count(*) FROM t"}]}"#;

    /// A server that says `answer` and ends its side, and what the client sent it.
    fn server(answer: Vec<u8>) -> (Login, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let login = Login {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            user: "mios".into(),
            password: "s3cret".into(),
            dbname: "mios".into(),
        };
        let heard = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(&answer).unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut heard = Vec::new();
            stream.read_to_end(&mut heard).unwrap();
            heard
        });
        (login, heard)
    }

    fn all(text: &str, answer: &[u8]) -> (Outcome<bool>, Vec<u8>, Vec<u8>) {
        let (login, heard) = server([READY, answer].concat());
        let (statements, atomic) = envelope(text).unwrap();
        let mut session = Session::open(&login, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let mut rows = Vec::new();
        let done = session.all(&statements, atomic, &mut rows);
        drop(session);
        (done, rows, heard.join().unwrap())
    }

    #[test]
    fn a_transaction_sends_and_prints_what_python_did() {
        let (done, rows, heard) = all(
            TWO,
            b"C\0\0\0\nBEGIN\0Z\0\0\0\x05T1\0\0\0\x042\0\0\0\x04D\0\0\0\x10\0\x02\0\0\0\x01a\0\0\0\x013C\0\0\0\x0fINSERT 0 1\0Z\0\0\0\x05T1\0\0\0\x042\0\0\0\x04D\0\0\0\x0b\0\x01\0\0\0\x012C\0\0\0\rSELECT 1\0Z\0\0\0\x05TC\0\0\0\x0bCOMMIT\0Z\0\0\0\x05I",
        );
        assert!(done.unwrap());
        assert_eq!(String::from_utf8(rows).unwrap(), "a\t3\n2\n");
        let sent = b"Q\0\0\0\nBEGIN\0P\0\0\0;\0INSERT INTO t VALUES($1,$2::jsonb,$3) RETURNING k,n\0\0\0B\0\0\0$\0\0\0\x01\0\0\0\x03\0\0\0\x01a\0\0\0\x08{\"z\": 1}\0\0\0\x013\0\0E\0\0\0\t\0\0\0\0\0S\0\0\0\x04P\0\0\0\x1e\0SELECT count(*) FROM t\0\0\0B\0\0\0\x0e\0\0\0\x01\0\0\0\0\0\0E\0\0\0\t\0\0\0\0\0S\0\0\0\x04Q\0\0\0\x0bCOMMIT\0";
        assert_eq!(
            heard.escape_ascii().to_string(),
            [HELLO, sent].concat().escape_ascii().to_string()
        );
    }

    #[test]
    fn a_failed_statement_or_commit_leaves_no_rows() {
        let begun = b"C\0\0\0\nBEGIN\0Z\0\0\0\x05T";
        let row = b"D\0\0\0\x0b\0\x01\0\0\0\x017Z\0\0\0\x05T";
        let error = b"E\0\0\0\x10SERROR\0Mno\0\0Z\0\0\0\x05E";
        let end = b"Z\0\0\0\x05I";
        for (answer, last) in [
            ([begun, &row[..], error, end].concat(), &b"ROLLBACK\0"[..]),
            ([begun, &row[..], row, error].concat(), b"COMMIT\0"),
        ] {
            let (done, rows, heard) = all(TWO, &answer);
            assert_eq!((done.unwrap(), rows), (false, Vec::new()));
            assert!(heard.ends_with(last), "{}", heard.escape_ascii());
        }
        let (done, ..) = all(TWO, begun);
        assert!(done.unwrap_err().to_string().contains("connection closed"));
    }

    #[test]
    fn a_password_is_never_sent() {
        let (login, heard) = server(b"R\0\0\0\x08\0\0\0\x03".to_vec());
        assert!(Session::open(&login, Duration::from_secs(5))
            .unwrap()
            .is_none());
        assert_eq!(heard.join().unwrap(), HELLO);
    }

    #[test]
    fn a_silent_server_runs_into_the_time_limit() {
        let folder = tempfile::tempdir().unwrap();
        let _held = std::os::unix::net::UnixListener::bind(folder.path().join(".s.PGSQL.8600"));
        let login = Login {
            host: folder.path().to_str().unwrap().into(),
            port: 8600,
            user: "mios".into(),
            password: String::new(),
            dbname: "mios".into(),
        };
        let error = Session::open(&login, Duration::from_millis(50)).err();
        assert_eq!(error.unwrap().to_string(), "timed out");
    }

    #[test]
    fn rows_are_lines_with_null_empty() {
        let mut rows = Vec::new();
        add_row(
            b"\0\x03\0\0\0\x02\xff7\xff\xff\xff\xff\0\0\0\x01x",
            &mut rows,
        )
        .unwrap();
        add_row(b"\0\0", &mut rows).unwrap();
        assert_eq!(String::from_utf8(rows).unwrap(), "\u{fffd}7\t\tx\n\n");
        assert!(add_row(b"\0\x01\0\0\0\x09x", &mut Vec::new()).is_none());
    }

    #[test]
    fn values_become_the_text_python_sends() {
        let text = r#"{"sql": "S", "params": [null, true, 5, 1.5, 1e20, "x'; --", [1, 2.5, "é"]]}"#;
        let (statements, atomic) = envelope(text).unwrap();
        let sent: Vec<_> = statements[0].1.iter().map(Option::as_deref).collect();
        let list = r#"[1, 2.5, "\u00e9"]"#;
        assert_eq!(
            sent,
            [None]
                .into_iter()
                .chain(["true", "5", "1.5", "1e+20", "x'; --", list].map(Some))
                .collect::<Vec<_>>()
        );
        assert!(!atomic);
        for bad in [
            "[]",
            "{}",
            "nope",
            r#"{"statements": [{"params": []}]}"#,
            r#"{"sql": "S", "params": 1}"#,
        ] {
            assert!(envelope(bad).is_err(), "{bad}");
        }
        assert!(length(1 << 31).is_err());
    }

    #[test]
    fn integers_beyond_64_bits_keep_their_digits() {
        let text = r#"{"sql": "S 99999999999999999999", "params": [18446744073709551615, -9223372036854775809,
            -9223372036854775808, -0, "\" 99999999999999999999", {"99999999999999999999": [99999999999999999999, 1e30]}]}"#;
        let (statements, _) = envelope(text).unwrap();
        let (sql, params) = &statements[0];
        assert_eq!(sql, "S 99999999999999999999");
        let sent: Vec<_> = params.iter().flatten().map(String::as_str).collect();
        assert_eq!(
            sent,
            [
                "18446744073709551615",
                "-9223372036854775809",
                "-9223372036854775808",
                "0",
                "\" 99999999999999999999",
                r#"{"99999999999999999999": [99999999999999999999, 1e+30]}"#,
            ]
        );
        for bad in [
            "099999999999999999999",
            "99999999999999999999.",
            "\"99999999999999999999",
        ] {
            let text = format!(r#"{{"sql": "S", "params": [{bad}]}}"#);
            assert!(envelope(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_owner_is_bound_and_a_refusal_does_not_stop_the_query() {
        let refused = b"E\0\0\0\x10SERROR\0Mno\0\0Z\0\0\0\x05I";
        let (login, heard) = server([READY, refused].concat());
        let mut session = Session::open(&login, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        session.limit_to(None).unwrap();
        session.limit_to(Some("a'; --".into())).unwrap();
        assert!(session.limit_to(Some("b".into())).is_err());
        drop(session);
        let heard = heard.join().unwrap();
        let sent = b"P\0\0\0(\0SELECT set_config($1, $2, false)\0\0\0B\0\0\0+\0\0\0\x01\0\0\0\x02\0\0\0\x0fmios.owner_user\0\0\0\x06a'; --\0\0E";
        assert!(
            heard.starts_with(&[HELLO, sent].concat()),
            "{}",
            heard.escape_ascii()
        );
    }

    #[test]
    fn an_owner_counts_only_while_the_limit_is_on() {
        let env = |on: &'static str, owner: &'static str| {
            move |name: &str| {
                Some(
                    if name == "MIOS_PG_RLS_OWNER" {
                        owner
                    } else {
                        on
                    }
                    .to_owned(),
                )
            }
        };
        assert_eq!(owner_scope("anna", env("0", "bob")), None);
        assert_eq!(
            owner_scope("anna", env(" Yes ", "bob")).as_deref(),
            Some("anna")
        );
        assert_eq!(owner_scope("", env("1", " bob ")).as_deref(), Some("bob"));
        assert_eq!(owner_scope(" ", env("1", "bob")), None);
    }
}
