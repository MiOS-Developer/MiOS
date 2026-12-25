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
    let login = login()?;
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

/// The login of this program, with the port MIOS_PG_PORT names.
pub(crate) fn login() -> Outcome<Login> {
    let mut login = mios_db_login::login()?;
    let port = std::env::var("MIOS_PG_PORT").ok();
    if let Some(port) = port.filter(|port| !port.is_empty()) {
        login.port = port
            .trim()
            .parse()
            .map_err(|_| format!("MIOS_PG_PORT is not a port number: {port:?}"))?;
    }
    Ok(login)
}

/// Whether `sql` has any row, for a caller that cannot wait for a process to start. `limit` is for each step.
pub(crate) fn any_row(login: &Login, sql: &str, limit: Duration) -> Outcome<bool> {
    let mut session = Session::open(login, limit)?.ok_or("PostgreSQL refused the connection")?;
    let mut rows = Vec::new();
    let good = session.simple(sql, &mut rows)?;
    let _ = session.send(TERMINATE);
    good.then_some(!rows.is_empty())
        .ok_or_else(|| "PostgreSQL refused the query".into())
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
    use std::net::TcpListener;

    // HELLO, TWO and the bytes of its transaction are what the Python tool and a real server exchanged.
    const READY: &[u8] = b"R\0\0\0\x08\0\0\0\0S\0\0\0\x17in_hot_standby\0off\0Z\0\0\0\x05I";
    const HELLO: &[u8] = b"\0\0\0!\0\x03\0\0user\0mios\0database\0mios\0\0";
    const TWO: &str = r#"{"statements": [
        {"sql": "INSERT INTO t VALUES($1,$2::jsonb,$3) RETURNING k,n", "params": ["a", {"z": 1}, 3]},
        {"sql": "SELECT count(*) FROM t"}]}"#;

    fn login_at(host: &str, port: u16) -> Login {
        Login {
            host: host.into(),
            port,
            user: "mios".into(),
            password: "s3cret".into(),
            dbname: "mios".into(),
        }
    }

    /// What `work` makes of a server that says `answer` and ends its side, and what that server heard.
    fn talk<T>(answer: &[&[u8]], work: impl FnOnce(Option<Session>) -> T) -> (T, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let login = login_at("127.0.0.1", listener.local_addr().unwrap().port());
        let answer = answer.concat();
        let heard = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(&answer).unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut heard = Vec::new();
            stream.read_to_end(&mut heard).unwrap();
            heard
        });
        let done = work(Session::open(&login, Duration::from_secs(5)).unwrap());
        (done, heard.join().unwrap())
    }

    #[test]
    fn sessions_exchange_what_the_python_did() {
        let begun: &[u8] = b"C\0\0\0\nBEGIN\0Z\0\0\0\x05T";
        let row: &[u8] = b"D\0\0\0\x0b\0\x01\0\0\0\x017Z\0\0\0\x05T";
        let error: &[u8] = b"E\0\0\0\x10SERROR\0Mno\0\0Z\0\0\0\x05E";
        let end: &[u8] = b"Z\0\0\0\x05I";
        let done: &[u8] = b"1\0\0\0\x042\0\0\0\x04D\0\0\0\x10\0\x02\0\0\0\x01a\0\0\0\x013C\0\0\0\x0fINSERT 0 1\0Z\0\0\0\x05T1\0\0\0\x042\0\0\0\x04D\0\0\0\x0b\0\x01\0\0\0\x012C\0\0\0\rSELECT 1\0Z\0\0\0\x05TC\0\0\0\x0bCOMMIT\0Z\0\0\0\x05I";
        let first: &[u8] = b"Q\0\0\0\nBEGIN\0P\0\0\0;\0INSERT INTO t VALUES($1,$2::jsonb,$3) RETURNING k,n\0\0\0B\0\0\0$\0\0\0\x01\0\0\0\x03\0\0\0\x01a\0\0\0\x08{\"z\": 1}\0\0\0\x013\0\0E\0\0\0\t\0\0\0\0\0S\0\0\0\x04";
        let second: &[u8] = b"P\0\0\0\x1e\0SELECT count(*) FROM t\0\0\0B\0\0\0\x0e\0\0\0\x01\0\0\0\0\0\0E\0\0\0\t\0\0\0\0\0S\0\0\0\x04";
        let commit: &[u8] = b"Q\0\0\0\x0bCOMMIT\0";
        let rollback: &[u8] = b"Q\0\0\0\rROLLBACK\0";
        let closed = "pg: connection closed by server";
        let (statements, atomic) = envelope(TWO).unwrap();
        for (label, answer, result, lines, sent) in [
            (
                "committed",
                [begun, done].concat(),
                "true",
                "a\t3\n2\n",
                [first, second, commit].concat(),
            ),
            (
                "failed statement",
                [begun, row, error, end].concat(),
                "false",
                "",
                [first, second, rollback].concat(),
            ),
            (
                "failed commit",
                [begun, row, row, error].concat(),
                "false",
                "",
                [first, second, commit].concat(),
            ),
            ("closed early", begun.to_vec(), closed, "", first.to_vec()),
        ] {
            let mut rows = Vec::new();
            let (done, heard) = talk(&[READY, answer.as_slice()], |session| {
                session.unwrap().all(&statements, atomic, &mut rows)
            });
            let done = done.map_or_else(|error| error.to_string(), |good| good.to_string());
            assert_eq!(done, result, "{label}");
            assert_eq!(String::from_utf8(rows).unwrap(), lines, "{label}");
            assert_eq!(
                heard.escape_ascii().to_string(),
                [HELLO, sent.as_slice()].concat().escape_ascii().to_string(),
                "{label}"
            );
        }

        // A server that asks for a password hears nothing more.
        let (refused, heard) = talk(&[b"R\0\0\0\x08\0\0\0\x03"], |session| session.is_none());
        assert!(refused);
        assert_eq!(heard, HELLO);

        // The owner is a bound value, and a server that refuses it does not stop the query.
        let refused: &[u8] = b"E\0\0\0\x10SERROR\0Mno\0\0Z\0\0\0\x05I";
        let ((), heard) = talk(&[READY, refused], |session| {
            let mut session = session.unwrap();
            session.limit_to(None).unwrap();
            session.limit_to(Some("a'; --".into())).unwrap();
            assert!(session.limit_to(Some("b".into())).is_err());
        });
        let sent: &[u8] = b"P\0\0\0(\0SELECT set_config($1, $2, false)\0\0\0B\0\0\0+\0\0\0\x01\0\0\0\x02\0\0\0\x0fmios.owner_user\0\0\0\x06a'; --\0\0E";
        assert!(
            heard.starts_with(&[HELLO, sent].concat()),
            "{}",
            heard.escape_ascii()
        );

        // A socket that nobody accepts on runs into the time limit.
        let folder = tempfile::tempdir().unwrap();
        let _held = std::os::unix::net::UnixListener::bind(folder.path().join(".s.PGSQL.8600"));
        let login = login_at(folder.path().to_str().unwrap(), 8600);
        let error = Session::open(&login, Duration::from_millis(50)).err();
        assert_eq!(error.unwrap().to_string(), "timed out");
    }

    #[test]
    fn envelopes_rows_and_owners_are_read_exactly() {
        let cases: [(&str, &str, &[Option<&str>]); 2] = [
            (
                r#"{"sql": "S", "params": [null, true, 5, 1.5, 1e20, "x'; --", [1, 2.5, "é"]]}"#,
                "S",
                &[
                    None,
                    Some("true"),
                    Some("5"),
                    Some("1.5"),
                    Some("1e+20"),
                    Some("x'; --"),
                    Some(r#"[1, 2.5, "\u00e9"]"#),
                ],
            ),
            // Integers beyond 64 bits keep their digits.
            (
                r#"{"sql": "S 99999999999999999999", "params": [18446744073709551615, -9223372036854775809,
                -9223372036854775808, -0, "\" 99999999999999999999", {"99999999999999999999": [99999999999999999999, 1e30]}]}"#,
                "S 99999999999999999999",
                &[
                    Some("18446744073709551615"),
                    Some("-9223372036854775809"),
                    Some("-9223372036854775808"),
                    Some("0"),
                    Some("\" 99999999999999999999"),
                    Some(r#"{"99999999999999999999": [99999999999999999999, 1e+30]}"#),
                ],
            ),
        ];
        for (text, sql, params) in cases {
            let (statements, atomic) = envelope(text).unwrap();
            let sent: Vec<_> = statements[0].1.iter().map(Option::as_deref).collect();
            assert_eq!(statements[0].0, sql, "{text}");
            assert_eq!(sent, params, "{text}");
            assert!(!atomic, "{text}");
        }
        for bad in [
            "[]",
            "{}",
            "nope",
            r#"{"statements": [{"params": []}]}"#,
            r#"{"sql": "S", "params": 1}"#,
            r#"{"sql": "S", "params": [099999999999999999999]}"#,
            r#"{"sql": "S", "params": [99999999999999999999.]}"#,
            r#"{"sql": "S", "params": ["99999999999999999999]}"#,
        ] {
            assert!(envelope(bad).is_err(), "{bad}");
        }
        assert!(length(1 << 31).is_err());

        let mut rows = Vec::new();
        let row = b"\0\x03\0\0\0\x02\xff7\xff\xff\xff\xff\0\0\0\x01x";
        add_row(row, &mut rows).unwrap();
        add_row(b"\0\0", &mut rows).unwrap();
        assert_eq!(String::from_utf8(rows).unwrap(), "\u{fffd}7\t\tx\n\n");
        assert!(add_row(b"\0\x01\0\0\0\x09x", &mut Vec::new()).is_none());

        for (named, on, owner, scope) in [
            ("anna", "0", "bob", None),
            ("anna", " Yes ", "bob", Some("anna")),
            ("", "1", " bob ", Some("bob")),
            (" ", "1", "bob", None),
        ] {
            let env = |name: &str| {
                let value = if name == "MIOS_PG_RLS_OWNER" {
                    owner
                } else {
                    on
                };
                Some(value.to_owned())
            };
            let seen = owner_scope(named, env);
            assert_eq!(seen.as_deref(), scope, "{named:?} {on:?} {owner:?}");
        }
    }
}
