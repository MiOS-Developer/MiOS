// AI-hint: Asks the login database that all MiOS machines share. An answer counts only when the server could still save after reading it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs, usr/share/mios/mios.toml [shared_login]
//! A server that was cut off or replaced still has its old copy, and there a login that ended meanwhile looks fine. So every
//! answer ends with a save, and counts only when PostgreSQL finished it. A copy cannot save. With three machines or more a
//! save also needs a second machine (synchronous_standby_names), so a server that is cut off cannot finish one. With two it
//! can: until it sees that the other one took over, it still knows its own logins (login-db.sh).
use crate::{
    app::{App, Part},
    ctx,
    kernel::config::{self, TierDirs},
    memory::pg,
    py,
};
use futures_util::future::BoxFuture;
use mios_runtime::shared::mios_db_login;
use rustls::{
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        WebPkiServerVerifier,
    },
    crypto::CryptoProvider,
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Read,
    os::fd::BorrowedFd,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{timeout_at, Instant},
};
#[cfg(test)]
use tokio_postgres::NoTls;
use tokio_postgres::{config::SslMode, error::Severity, AsyncMessage, Client, Connection, Socket};
use tokio_postgres_rustls::MakeRustlsConnect;

/// For one question, over all servers.
const TIMEOUT: Duration = Duration::from_secs(2);
/// A save that changes no table.
const SAVE: &str = "SELECT pg_logical_emit_message(true, 'mios', 'shared login')";
/// Exists while this machine shares its logins.
const USED: &str = "/var/lib/mios/agent-pipe/shared-login";
/// No PostgreSQL connection text, so no server answers.
const UNKNOWN: &str = "unknown";

pub struct SharedLogin {
    /// Connection texts, the server that can save first. Empty when the machines share nothing.
    pub servers: Mutex<Vec<String>>,
}

impl Part for SharedLogin {
    fn build(app: &App) -> Self {
        let servers = match app.test_toml() {
            Some(view) => connections(view).unwrap_or_else(|_| vec![UNKNOWN.into()]),
            None => configured(&TierDirs::of(app), Path::new(USED)),
        };
        SharedLogin {
            servers: Mutex::new(servers),
        }
    }
}

/// `[shared_login].machines` from the files that only root writes: the Portal's own settings page could name another
/// database there, and with it another owner. While one of the files is broken, nobody knows whether it names them. Then a
/// machine that shared its logins refuses them all: its own database still has the ones from before.
fn configured(tiers: &TierDirs, used: &Path) -> Vec<String> {
    let refuse = |why: String| {
        crate::error!(
            "shared login: nobody can sign in through the tailnet until this is repaired: {why}"
        );
        vec![UNKNOWN.into()]
    };
    let servers = match root_view(tiers, true) {
        Ok(view) => match connections(&view) {
            Ok(servers) => servers,
            Err(why) => return refuse(why),
        },
        Err(why) if used.exists() => return refuse(why),
        Err(_) => {
            return root_view(tiers, false)
                .and_then(|view| connections(&view))
                .unwrap_or_else(refuse)
        }
    };
    let _ = if servers.is_empty() {
        std::fs::remove_file(used)
    } else {
        std::fs::write(used, "")
    };
    servers
}

/// The shipped and the machine's own settings. `strict` makes a file that exists but cannot be read or parsed an error;
/// otherwise it is left out.
fn root_view(tiers: &TierDirs, strict: bool) -> Result<Value, String> {
    let mut paths = tiers.layer_paths();
    paths.truncate(paths.len().saturating_sub(tiers.own().len()));
    let mut view = json!({});
    for path in paths {
        match config::read_layer(&path) {
            Ok(Some(layer)) => config::deep_merge(&mut view, layer),
            Ok(None) if !strict || std::fs::symlink_metadata(&path).is_err() => {}
            Ok(None) => return Err(format!("{}: not a regular file", path.display())),
            Err(_) if !strict => {}
            Err(_) => {
                return Err(format!(
                    "{}: unreadable or does not parse as TOML",
                    path.display()
                ))
            }
        }
    }
    if strict && view == json!({}) {
        return Err("no vendor or host mios.toml could be read".into());
    }
    Ok(view)
}

/// The connection text of every machine in `view`, in their order.
fn connections(view: &Value) -> Result<Vec<String>, String> {
    let mut wanted = json!({ "ports": {} });
    if let Some(login) = view.get("shared_login") {
        wanted["shared_login"] = login.clone();
    }
    if let Some(port) = login_port(&view["ports"]) {
        wanted["ports"]["login_db"] = port.into();
    }
    let wanted = toml::Value::try_from(wanted).map_err(|e| e.to_string())?;
    let machines = mios_db_login::shared(&wanted, mios_db_login::SHARED);
    let machines = machines.map_err(|e| e.to_string())?;
    Ok(machines.into_iter().map(|(_, text)| text).collect())
}

/// `[ports].login_db`, derived from `[ports.categories]` where a category has it; the last category by name wins.
fn login_port(ports: &Value) -> Option<i64> {
    const NAME: &str = "login_db";
    let mut port = ports[NAME].as_i64();
    let categories = ports["categories"].as_object().into_iter().flatten();
    let mut categories: Vec<_> = categories.collect();
    categories.sort_by_key(|(name, _)| *name);
    for (_, category) in categories {
        let number = |key: &str, default| category.get(key).map_or(Some(default), py::int);
        let (Some(base), Some(stride)) = (number("base", 0), number("stride", 1)) else {
            continue;
        };
        let members = category["members"].as_array().into_iter().flatten();
        for (place, _) in (0i64..).zip(members).filter(|(_, member)| **member == NAME) {
            port = Some(base.saturating_add(place.saturating_mul(stride)));
        }
        port = category["pinned"].get(NAME).and_then(py::int).or(port);
    }
    port
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the machines share a login database. Without one, this machine's own PostgreSQL answers.
pub fn enabled(app: &Arc<App>) -> bool {
    !held(&app.part::<SharedLogin>().servers).is_empty()
}

/// Connections nobody is using, by server, and this machine's key once systemd handed it over.
#[derive(Default)]
struct Links {
    free: Mutex<HashMap<String, Vec<Link>>>,
    key: Mutex<Option<Vec<u8>>>,
}

impl Part for Links {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// Keep this machine's key, which systemd opened for this service only (OpenFile=). Every other program of the same Linux
/// account is kept out of this process as well, or it could take the key from here. The caller still closes `fd`.
pub fn take_key(app: &Arc<App>, fd: BorrowedFd<'_>) -> Result<(), String> {
    // SAFETY: PR_SET_DUMPABLE takes plain numbers and touches no memory of ours.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        let why = std::io::Error::last_os_error();
        return Err(format!(
            "other programs cannot be kept out of this one: {why}"
        ));
    }
    let mut key = Vec::new();
    let file = fd.try_clone_to_owned().map(std::fs::File::from);
    file.and_then(|file| file.take(65536).read_to_end(&mut key))
        .map_err(|e| format!("the key of this machine cannot be read: {e}"))?;
    *held(&app.part::<Links>().key) = Some(key);
    Ok(())
}

/// An open connection. Dropping it closes the socket at once, whatever is still running on it.
struct Link {
    client: Client,
    /// PostgreSQL sent a warning since this was last cleared.
    warned: Arc<AtomicBool>,
    _driver: ctx::Owned<()>,
}

/// A new connection. The certificate files are read each time, so a renewed one counts from the next connection on.
async fn connect(app: &Arc<App>, server: &str) -> Result<Link, &'static str> {
    const NO_TEXT: &str = "no connection text";
    // The driver knows no other sslmode than its own, and no files.
    let (tls, rest): (Vec<_>, Vec<_>) = server
        .split_whitespace()
        .partition(|word| word.starts_with("ssl"));
    let mut config: tokio_postgres::Config = rest.join(" ").parse().map_err(|_| NO_TEXT)?;
    let setting = |name| {
        let mut values = tls.iter().rev().filter_map(|word| word.split_once('='));
        values.find(|(key, _)| *key == name).map(|(_, value)| value)
    };
    match setting("sslmode") {
        Some("verify-full") => {}
        #[cfg(test)]
        None => {
            return Ok(link(
                config.connect(NoTls).await.map_err(|_| "unreachable")?,
            ))
        }
        _ => return Err("a login never travels without TLS that checks the server"),
    }
    let key = held(&app.part::<Links>().key).clone();
    let key = key.ok_or("this machine's key was not handed over")?;
    let own = tokio::fs::read(setting("sslcert").ok_or(NO_TEXT)?).await;
    let own = own.map_err(|_| "this machine's certificate cannot be read")?;
    let known = tokio::fs::read(setting("sslrootcert").ok_or(NO_TEXT)?).await;
    let known = known.map_err(|_| "the machines' certificates cannot be read")?;
    let tls = MakeRustlsConnect::new(client_tls(&own, &known, &key)?);
    let opened = config.ssl_mode(SslMode::Require).connect(tls).await;
    opened
        .map(link)
        .map_err(|_| "no connection that both sides accept")
}

/// Marked deprecated only because it has no key exchange against quantum computers. The provider that has one needs a C
/// library.
#[allow(deprecated)]
fn cryptography() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// TLS that shows this machine's certificate and accepts only a server from `known` (all PEM).
fn client_tls(own: &[u8], known: &[u8], key: &[u8]) -> Result<ClientConfig, &'static str> {
    let certificates = |pem| CertificateDer::pem_slice_iter(pem).collect::<Result<Vec<_>, _>>();
    let own = certificates(own).map_err(|_| "this machine's certificate is broken")?;
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| "this machine's key is broken")?;
    let known = certificates(known).map_err(|_| "the machines' certificates are broken")?;
    let provider = cryptography();
    let machines = Machines::new(known, provider.clone())?;
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| "no usable TLS version")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(machines))
        .with_client_auth_cert(own, key)
        .map_err(|_| "this machine's key does not fit its certificate")
}

/// Accepts the certificates of the machines and no others. Each one is self-signed and may not sign, but the usual check
/// takes everything it is given for an authority: with that alone, one machine could make a certificate in another's name.
#[derive(Debug)]
struct Machines {
    known: Vec<CertificateDer<'static>>,
    /// Checks the name, the dates and the signatures.
    usual: Arc<WebPkiServerVerifier>,
}

impl Machines {
    fn new(
        known: Vec<CertificateDer<'static>>,
        provider: Arc<CryptoProvider>,
    ) -> Result<Self, &'static str> {
        let mut roots = RootCertStore::empty();
        for one in &known {
            let added = roots.add(one.clone());
            added.map_err(|_| "the machines' certificates are broken")?;
        }
        let usual = WebPkiServerVerifier::builder_with_provider(roots.into(), provider).build();
        let usual = usual.map_err(|_| "no machine's certificate is known")?;
        Ok(Self { known, usual })
    }
}

impl ServerCertVerifier for Machines {
    fn verify_server_cert(
        &self,
        server: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if !self.known.contains(server) {
            return Err(CertificateError::UnknownIssuer.into());
        }
        self.usual
            .verify_server_cert(server, others, name, ocsp, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        server: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.usual.verify_tls12_signature(message, server, signed)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        server: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.usual.verify_tls13_signature(message, server, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.usual.supported_verify_schemes()
    }
}

fn link<T>((client, mut connection): (Client, Connection<Socket, T>)) -> Link
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let warned = Arc::new(AtomicBool::new(false));
    let seen = warned.clone();
    let driver = ctx::spawn_owned(async move {
        while let Some(Ok(message)) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
            // The driver hears of a warning before the statement it belongs to ends.
            if let AsyncMessage::Notice(notice) = message {
                if notice.parsed_severity() == Some(Severity::Warning) {
                    seen.store(true, Ordering::SeqCst);
                }
            }
        }
    });
    Link {
        client,
        warned,
        _driver: driver,
    }
}

/// Whether this only asks, so it may run twice. PostgreSQL refuses it when it changes data after all, for example through
/// a function.
fn is_question(sql: &str) -> bool {
    sql.trim_start().to_uppercase().starts_with("SELECT ")
}

enum Failed {
    /// The server failed before it was told to save, so another one may do the same.
    NothingSaved(&'static str),
    /// Nobody knows whether it saved.
    Unknown(&'static str),
}

async fn answer(link: &Link, sql: &str, params: &Value) -> Result<Vec<Value>, Failed> {
    let nothing = Failed::NothingSaved;
    link.warned.store(false, Ordering::SeqCst);
    let begin = if is_question(sql) {
        "BEGIN READ ONLY"
    } else {
        "BEGIN"
    };
    let run = |sql| link.client.batch_execute(sql);
    run(begin)
        .await
        .map_err(|_| nothing("the connection ended"))?;
    let rows = pg::query(&link.client, sql, params).await;
    let rows = rows.map_err(|_| nothing("the statement failed"))?;
    run(SAVE).await.map_err(|_| nothing("it cannot save"))?;
    run("COMMIT")
        .await
        .map_err(|_| Failed::Unknown("the answer to the save was lost"))?;
    // A save whose wait for the other machine was interrupted ends with a warning only, and can still be lost.
    if link.warned.load(Ordering::SeqCst) {
        return Err(Failed::Unknown("the save was not confirmed"));
    }
    Ok(rows)
}

/// The rows of one statement (empty when it has none), or None when no machine can say yes; then nobody knows whether a
/// change was saved. `params` is an object that fills the `%(name)s` places. Only a question (a SELECT) is ever asked
/// twice, and it cannot change anything. Dropping the future does not interrupt the save.
pub fn ask<'a>(
    app: &'a Arc<App>,
    sql: &'a str,
    params: Option<&'a Value>,
) -> BoxFuture<'a, Option<Vec<Value>>> {
    let (app, sql) = (app.clone(), sql.to_owned());
    let params = params.cloned().unwrap_or(Value::Null);
    Box::pin(async move {
        let question = ctx::spawn(async move { ask_servers(&app, &sql, &params).await });
        question.await.ok().flatten()
    })
}

async fn ask_servers(app: &Arc<App>, sql: &str, params: &Value) -> Option<Vec<Value>> {
    let end = Instant::now() + TIMEOUT;
    let (part, links) = (app.part::<SharedLogin>(), app.part::<Links>());
    let servers = held(&part.servers).clone();
    for server in &servers {
        // A free connection may have ended meanwhile, so a new one follows it.
        for reuse in [true, false] {
            let free = if reuse {
                let link = held(&links.free).get_mut(server).and_then(Vec::pop);
                if link.is_none() {
                    continue;
                }
                link
            } else {
                None
            };
            let outcome = async {
                let link = match free {
                    Some(link) => link,
                    None => timeout_at(end, connect(app, server))
                        .await
                        .unwrap_or(Err("cannot be reached in time"))
                        .map_err(Failed::NothingSaved)?,
                };
                let rows = timeout_at(end, answer(&link, sql, params))
                    .await
                    .unwrap_or(Err(Failed::Unknown("no answer in time")))?;
                Ok((link, rows))
            }
            .await;
            let (why, repeat) = match outcome {
                Ok((link, rows)) => {
                    let mut free = held(&links.free);
                    free.entry(server.clone()).or_default().push(link);
                    drop(free);
                    // The one that can save comes first.
                    held(&part.servers).sort_by_key(|one| one != server);
                    return Some(rows);
                }
                Err(Failed::NothingSaved(why)) => (why, true),
                Err(Failed::Unknown(why)) => (why, is_question(sql)),
            };
            crate::warning!("shared login: a server gave no answer ({why})");
            if !repeat || Instant::now() >= end {
                // The next question starts with another one.
                held(&part.servers).sort_by_key(|one| one == server);
                return None;
            }
        }
    }
    None
}

/// A server that speaks just enough of PostgreSQL's protocol to answer, refuse or go away at a chosen moment.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::sync::Arc;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Does {
        SayYes,
        /// A copy.
        CannotSave,
        WarnAboutTheSave,
        NeverAnswerTheSave,
        HaveEnded,
        LoseTheAnswer,
        NotGreet,
    }

    pub struct Server {
        pub url: String,
        /// Every statement, over all connections.
        pub asked: Arc<Mutex<Vec<String>>>,
        /// The statements whose COMMIT arrived.
        pub saved: Arc<Mutex<Vec<String>>>,
    }

    type Rows = Arc<dyn Fn(&str) -> Vec<Value> + Send + Sync>;

    /// Its first connection behaves like the first of `does`, and so on; the last one counts for all others.
    pub async fn server(
        does: &[Does],
        rows: impl Fn(&str) -> Vec<Value> + Send + Sync + 'static,
    ) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = Server {
            url: format!("host=127.0.0.1 port={port} user=x dbname=x"),
            asked: Arc::default(),
            saved: Arc::default(),
        };
        let (asked, saved, rows) = (server.asked.clone(), server.saved.clone(), Arc::new(rows));
        let does = does.to_vec();
        tokio::spawn(async move {
            let mut turn = 0;
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let does = does[turn.min(does.len() - 1)];
                turn += 1;
                tokio::spawn(serve(
                    socket,
                    does,
                    asked.clone(),
                    saved.clone(),
                    rows.clone(),
                ));
            }
        });
        server
    }

    fn message(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![kind];
        out.extend((body.len() as u32 + 4).to_be_bytes());
        out.extend(body);
        out
    }

    /// The description of the rows, and the rows.
    fn table(rows: &[Value]) -> (Vec<u8>, Vec<u8>) {
        let Some(first) = rows.first().and_then(Value::as_object) else {
            return (message(b'n', b""), Vec::new());
        };
        let count = (first.len() as u16).to_be_bytes();
        let mut head = count.to_vec();
        for (name, value) in first {
            head.extend(name.as_bytes());
            head.extend([0; 7]);
            head.extend(if value.is_number() { 20u32 } else { 25 }.to_be_bytes());
            head.extend([255, 255, 255, 255, 255, 255, 0, 1]);
        }
        let head = message(b'T', &head);
        let mut out = Vec::new();
        for row in rows {
            let mut cells = count.to_vec();
            for value in row.as_object().unwrap().values() {
                let bytes = match value {
                    Value::Null => {
                        cells.extend((-1i32).to_be_bytes());
                        continue;
                    }
                    Value::Number(n) => n.as_i64().unwrap().to_be_bytes().to_vec(),
                    text => text.as_str().unwrap().as_bytes().to_vec(),
                };
                cells.extend((bytes.len() as u32).to_be_bytes());
                cells.extend(bytes);
            }
            out.extend(message(b'D', &cells));
        }
        (head, out)
    }

    async fn serve(
        mut socket: TcpStream,
        does: Does,
        asked: Arc<Mutex<Vec<String>>>,
        saved: Arc<Mutex<Vec<String>>>,
        rows: Rows,
    ) -> Option<()> {
        let size = socket.read_u32().await.ok()?;
        let mut greeting = vec![0; size as usize - 4];
        socket.read_exact(&mut greeting).await.ok()?;
        if does == Does::NotGreet {
            std::future::pending::<()>().await;
        }
        let ready = message(b'Z', b"I");
        let hello = [message(b'R', &[0; 4]), ready.clone()].concat();
        socket.write_all(&hello).await.ok()?;
        let mut last = String::new();
        let mut kinds = Vec::new();
        loop {
            let kind = socket.read_u8().await.ok()?;
            let size = socket.read_u32().await.ok()?;
            let mut body = vec![0; size as usize - 4];
            socket.read_exact(&mut body).await.ok()?;
            let sql = match kind {
                b'Q' => body.split(|b| *b == 0).next(),
                b'P' => body.split(|b| *b == 0).nth(1),
                b'S' => {
                    socket.write_all(&ready).await.ok()?;
                    continue;
                }
                step => {
                    let (head, all) = table(&rows(&last));
                    let answer = match step {
                        // A statement also tells the types of its parameters; a portal does not.
                        b'D' if body[0] == b'S' => [message(b't', &kinds), head].concat(),
                        b'D' => head,
                        b'B' => message(b'2', b""),
                        b'C' => message(b'3', b""),
                        b'E' => [all, message(b'C', b"OK\0")].concat(),
                        _ => continue,
                    };
                    socket.write_all(&answer).await.ok()?;
                    continue;
                }
            };
            let sql = String::from_utf8(sql?.to_vec()).ok()?;
            held(&asked).push(sql.clone());
            if does == Does::HaveEnded {
                return None;
            }
            if kind == b'P' {
                let types = body.iter().enumerate().filter(|(_, b)| **b == 0).nth(1)?.0;
                kinds = body[types + 1..].to_vec();
                last = sql;
                socket.write_all(&message(b'1', b"")).await.ok()?;
                continue;
            }
            let mut answer = Vec::new();
            if sql == SAVE && does == Does::CannotSave {
                let refusal = b"SERROR\0VERROR\0C25006\0Mread-only\0\0";
                let refusal = [message(b'E', refusal), ready.clone()].concat();
                socket.write_all(&refusal).await.ok()?;
                continue;
            } else if sql == "COMMIT" {
                if does == Does::NeverAnswerTheSave {
                    let _ = socket.read_u8().await;
                    return None;
                }
                held(&saved).push(last.clone());
                if does == Does::LoseTheAnswer {
                    return None;
                }
                if does == Does::WarnAboutTheSave {
                    let warning = b"SWARNUNG\0VWARNING\0C01000\0Mcanceling wait\0\0";
                    answer = message(b'N', warning);
                }
            }
            answer.extend(message(b'C', b"OK\0"));
            answer.extend(&ready);
            socket.write_all(&answer).await.ok()?;
        }
    }

    /// An App whose shared login database is these servers.
    pub fn app(servers: &[&Server]) -> Arc<App> {
        let app = App::for_test("", &[]);
        let servers = servers.iter().map(|server| server.url.clone()).collect();
        assert!(app.preset(SharedLogin {
            servers: Mutex::new(servers)
        }));
        app
    }
}

#[cfg(test)]
mod tests {
    use super::{fake::Does, *};
    use std::{fs, os::fd::AsFd, os::unix::process::CommandExt, path::PathBuf, process::Command};

    const QUESTION: &str = "SELECT 1";
    const USE_A_CODE: &str = "DELETE FROM portal_code WHERE code_hash = 'x' RETURNING login";
    const CHANGES: [&str; 3] = [
        USE_A_CODE,
        "INSERT INTO portal_session VALUES ('x')",
        "DELETE FROM portal_session WHERE id = 'x'",
    ];

    /// Servers a, b, ... that behave like this and answer with their name.
    async fn servers(all: &[&[Does]]) -> (Arc<App>, Vec<fake::Server>) {
        let mut made = Vec::new();
        for (name, does) in ["a", "b", "c"].iter().zip(all) {
            made.push(fake::server(does, move |_| vec![json!({ "from": name })]).await);
        }
        (fake::app(&made.iter().collect::<Vec<_>>()), made)
    }

    /// Who answers, or "-".
    async fn asked(app: &Arc<App>, sql: &str) -> String {
        let rows = ask(app, sql, None).await;
        rows.map_or("-".into(), |rows| rows[0]["from"].as_str().unwrap().into())
    }

    /// Who answers this change, who saved it (named once for each time) and who was asked anything.
    async fn changed(all: &[&[Does]], sql: &str, free: bool) -> String {
        let (app, made) = servers(all).await;
        if free {
            let link = connect(&app, &made[0].url).await.ok().unwrap();
            held(&app.part::<Links>().free).insert(made[0].url.clone(), vec![link]);
        }
        let answer = asked(&app, sql).await;
        for one in &made {
            assert!(held(&one.saved).iter().all(|saved| saved == sql), "{sql}");
        }
        let who = |times: fn(&fake::Server) -> usize| {
            let names = ["a", "b"].iter().zip(&made);
            let names: String = names.map(|(name, one)| name.repeat(times(one))).collect();
            Some(names)
                .filter(|names| !names.is_empty())
                .unwrap_or("-".into())
        };
        let saved = who(|one| held(&one.saved).len());
        let told = who(|one| usize::from(!held(&one.asked).is_empty()));
        format!("{answer} {saved} {told}")
    }

    #[tokio::test]
    async fn only_a_saved_answer_counts_and_a_change_is_never_repeated() {
        use Does::*;
        // Server a does this. A question to it alone; to it and b, twice; a change to both; a change over a's free
        // connection when a new one to it works.
        let table = [
            (SayYes, "a", "a a", "a a a", "a a a"),
            (CannotSave, "-", "b b", "b b ab", "a a a"),
            (HaveEnded, "-", "b b", "b b ab", "a a a"),
            (WarnAboutTheSave, "-", "b b", "- a a", "- a a"),
            (LoseTheAnswer, "-", "b b", "- a a", "- a a"),
            (NeverAnswerTheSave, "-", "- b", "- - a", "- - a"),
            (NotGreet, "-", "- b", "- - -", ""),
        ];
        let rows = table.map(|(does, alone, both, change, free)| async move {
            let (app, _made) = servers(&[&[does]]).await;
            assert_eq!(asked(&app, QUESTION).await, alone, "{does:?}");
            let (app, _made) = servers(&[&[does], &[SayYes]]).await;
            let twice = [asked(&app, QUESTION).await, asked(&app, QUESTION).await];
            assert_eq!(twice.join(" "), both, "{does:?}, then b");
            let changes = CHANGES.map(|sql| async move {
                let got = changed(&[&[does, SayYes], &[SayYes]], sql, false).await;
                assert_eq!(got, change, "{does:?}: {sql}");
                if !free.is_empty() {
                    let got = changed(&[&[does, SayYes]], sql, true).await;
                    assert_eq!(got, free, "{does:?} on a free connection: {sql}");
                }
            });
            futures_util::future::join_all(changes).await;
        });
        futures_util::future::join_all(rows).await;

        for does in [NeverAnswerTheSave, NotGreet] {
            let (app, _made) = servers(&[&[does], &[does], &[does]]).await;
            let began = Instant::now();
            assert_eq!(asked(&app, QUESTION).await, "-");
            let took = began.elapsed();
            let limit = TIMEOUT + Duration::from_millis(500);
            assert!(took < limit, "one for all servers: {does:?}, {took:?}");
        }

        // Read first, saved after, and always over the one free connection.
        let (app, made) = servers(&[&[SayYes]]).await;
        let read = (QUESTION, "BEGIN READ ONLY");
        for (sql, begin) in [read, read, (USE_A_CODE, "BEGIN")] {
            assert_eq!(asked(&app, sql).await, "a");
            let said = std::mem::take(&mut *held(&made[0].asked));
            assert_eq!(said, [begin, sql, SAVE, "COMMIT"]);
        }
        assert_eq!(held(&app.part::<Links>().free)[&made[0].url].len(), 1);

        // A caller that stops waiting does not interrupt the save.
        let (app, made) = servers(&[&[SayYes]]).await;
        assert!(futures_util::FutureExt::now_or_never(ask(&app, USE_A_CODE, None)).is_none());
        let saved = async {
            while held(&made[0].saved).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(TIMEOUT, saved).await.unwrap();
    }

    fn run(command: &mut Command) -> String {
        let done = command.output().unwrap();
        assert!(done.status.success(), "{command:?}: {done:?}");
        String::from_utf8(done.stdout).unwrap()
    }

    fn openssl(folder: &Path, line: &str) {
        run(Command::new("openssl")
            .args(line.split_whitespace())
            .current_dir(folder));
    }

    /// `<name>.key` and `<name>.crt`, made as `mios-login-db.py certificate` makes them.
    fn certificate(folder: &Path, name: &str) {
        openssl(folder, &format!(
            "req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 -subj /CN={name} \
             -addext subjectAltName=DNS:{name} -addext basicConstraints=critical,CA:FALSE \
             -keyout {name}.key -out {name}.crt"
        ));
    }

    /// Certificates in the name of `two`, for its own key: `expired.crt`, and `forged.crt`, which `one` signed.
    fn bad_certificates(folder: &Path) {
        let extensions = "subjectAltName=DNS:two\nbasicConstraints=critical,CA:FALSE\n";
        fs::write(folder.join("extensions"), extensions).unwrap();
        openssl(folder, "req -new -key two.key -subj /CN=two -out request");
        let sign = "x509 -req -in request -extfile extensions";
        openssl(
            folder,
            &format!("{sign} -signkey two.key -days -1 -out expired.crt"),
        );
        openssl(
            folder,
            &format!("{sign} -CA one.crt -CAkey one.key -set_serial 7 -days 9 -out forged.crt"),
        );
    }

    fn join(folder: &Path, from: &[&str], to: &str) {
        let all = from
            .iter()
            .map(|name| fs::read_to_string(folder.join(name)).unwrap());
        fs::write(folder.join(to), all.collect::<String>()).unwrap();
    }

    fn hand_over(app: &Arc<App>, key: &Path) {
        take_key(app, fs::File::open(key).unwrap().as_fd()).unwrap();
    }

    /// A PostgreSQL server of the machine `name`, with the settings a machine's login database has.
    struct Postgres {
        folder: PathBuf,
        name: &'static str,
        address: &'static str,
        port: u16,
    }

    impl Postgres {
        /// PostgreSQL refuses to run as root.
        fn command(&self, program: &str) -> Command {
            let bin = std::env::var("MIOS_TEST_PG_BIN").unwrap();
            let mut command = Command::new(Path::new(&bin).join(program));
            command.current_dir(&self.folder);
            // SAFETY: geteuid has no arguments and cannot fail.
            if unsafe { libc::geteuid() } == 0 {
                let id = |which| {
                    run(Command::new("id").args([which, "postgres"]))
                        .trim()
                        .parse()
                };
                command.uid(id("-u").unwrap()).gid(id("-g").unwrap());
            }
            command
        }

        fn stop(&self) {
            let data = format!("{}.data", self.name);
            let _ = self
                .command("pg_ctl")
                .args(["-D", &data, "-m", "fast", "-w", "stop"])
                .output();
        }

        /// Starts it (again) with the certificate `crt`, or without TLS and open to everyone.
        fn start(&self, crt: Option<&str>) {
            self.stop();
            let (folder, name) = (self.folder.display(), self.name);
            let tls = match crt {
                Some(crt) => format!(
                    "ssl = on\nssl_min_protocol_version = 'TLSv1.3'\nssl_cert_file = '{folder}/{crt}'\n\
                     ssl_key_file = '{folder}/{name}.key'\nssl_ca_file = '{folder}/clients'\n"
                ),
                None => "ssl = off\n".into(),
            };
            let conf = format!(
                "listen_addresses = '{}'\nport = {}\nunix_socket_directories = '{folder}/{name}.data'\n\
                 shared_buffers = '16MB'\nfsync = off\n{tls}",
                self.address, self.port
            );
            let data = self.folder.join(format!("{name}.data"));
            fs::write(data.join("postgresql.conf"), conf).unwrap();
            let who = match crt {
                Some(_) => "hostssl login +portal all cert",
                None => "host all all all trust",
            };
            let hba = format!("local all postgres trust\n{who}\n");
            fs::write(data.join("pg_hba.conf"), hba).unwrap();
            // PostgreSQL wants its key to itself.
            run(Command::new("chown")
                .arg("--reference")
                .args([&data, &self.folder.join(format!("{name}.key"))]));
            let (data, log) = (format!("{name}.data"), format!("{name}.data/log"));
            run(self
                .command("pg_ctl")
                .args(["-D", &data, "-l", &log, "-w", "start"]));
        }

        fn psql(&self, db: &str, sql: &str) {
            let (port, socket) = (self.port.to_string(), format!("{}.data", self.name));
            let socket = self.folder.join(socket);
            run(self
                .command("psql")
                .arg("-h")
                .arg(socket)
                .args(["-p", &port, "-U", "postgres", "-d", db])
                .args(["-Xqv", "ON_ERROR_STOP=1", "-c", sql]));
        }
    }

    impl Drop for Postgres {
        fn drop(&mut self) {
            self.stop();
        }
    }

    #[tokio::test]
    #[ignore = "needs the folder of PostgreSQL's programs in MIOS_TEST_PG_BIN"]
    async fn real_servers_are_asked_over_tls_and_a_wrong_one_never() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path();
        for name in ["one", "two", "three", "stranger"] {
            certificate(folder, name);
        }
        bad_certificates(folder);
        let all = ["one.crt", "two.crt", "three.crt"];
        join(folder, &all, "machines");
        join(folder, &all, "clients");
        fs::copy(folder.join("one.crt"), folder.join("crt")).unwrap();

        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let [one, two] =
            [("one", "127.0.0.1"), ("two", "127.0.0.2")].map(|(name, address)| Postgres {
                folder: folder.into(),
                name,
                address,
                port,
            });
        for server in [&one, &two] {
            let data = folder.join(format!("{}.data", server.name));
            fs::create_dir(&data).unwrap();
            // SAFETY: geteuid has no arguments and cannot fail.
            if unsafe { libc::geteuid() } == 0 {
                run(Command::new("chown").arg("postgres:").args([folder, &data]));
            }
            run(server
                .command("initdb")
                .args(["-U", "postgres", "-A", "trust", "-N", "-D"])
                .arg(&data));
            server.start(Some(&format!("{}.crt", server.name)));
            server.psql("postgres", "CREATE DATABASE login");
            server.psql(
                "login",
                "CREATE ROLE portal; CREATE ROLE one LOGIN IN ROLE portal; \
                 CREATE TABLE code (id text); GRANT ALL ON code TO portal",
            );
        }

        let view = format!(
            "[ports]\nlogin_db = {port}\n[shared_login]\nmachine = 'one'\nmachines = {{ one = '192.0.2.1', two = '127.0.0.2' }}"
        );
        let view = toml::from_str(&view).unwrap();
        let texts = mios_db_login::shared(&view, folder.to_str().unwrap()).unwrap();
        let texts: Vec<_> = texts.into_iter().map(|(_, text)| text).collect();
        let to_two = texts[1].clone();
        let app = App::for_test("", &[]);
        app.preset(SharedLogin {
            servers: texts.into(),
        });
        hand_over(&app, &folder.join("one.key"));

        const WHO: &str =
            "SELECT host(inet_server_addr()) AS server, pg_backend_pid()::text AS link, version, \
                           client_dn FROM pg_stat_ssl WHERE pid = pg_backend_pid()";
        let who = || async { ask(&app, WHO, None).await.map(|rows| rows[0].clone()) };
        let first = who().await.unwrap();
        let link = &first["link"];
        let want = json!({ "server": "127.0.0.1", "link": link, "version": "TLSv1.3", "client_dn": "/CN=one" });
        assert_eq!(first, want);
        assert_eq!(
            who().await.unwrap(),
            first,
            "the free connection is used again"
        );
        one.start(Some("one.crt"));
        let next = who().await.unwrap();
        assert_eq!(next["server"], "127.0.0.1");
        assert_ne!(next["link"], first["link"]);

        // A copy cannot save, so the other one is asked, also for a change.
        one.stop();
        fs::write(folder.join("one.data/standby.signal"), "").unwrap();
        one.start(Some("one.crt"));
        let insert =
            "INSERT INTO code VALUES (%(id)s) RETURNING host(inet_server_addr()) AS server";
        let rows = ask(&app, insert, Some(&json!({ "id": "x" })))
            .await
            .unwrap();
        assert_eq!(rows, [json!({ "server": "127.0.0.2" })]);
        assert_eq!(held(&app.part::<SharedLogin>().servers)[0], to_two);

        // A renewed certificate counts once this machine knows it.
        certificate(folder, "two");
        two.start(Some("two.crt"));
        assert_eq!(who().await, None);
        join(folder, &all, "machines");
        assert_eq!(who().await.unwrap()["server"], "127.0.0.2");

        // A wrong authority, a wrong name, and a machine that the server does not know.
        join(folder, &["one.crt", "three.crt"], "others");
        let good = || async { connect(&app, &to_two).await.is_ok() };
        for (key, right, wrong) in [
            ("one.key", "/machines", "/others"),
            ("one.key", "host=two", "host=three"),
            ("stranger.key", "/crt", "/stranger.crt"),
        ] {
            assert!(good().await, "before {wrong}");
            hand_over(&app, &folder.join(key));
            let text = to_two.replace(right, wrong);
            assert!(connect(&app, &text).await.is_err(), "{wrong}");
            hand_over(&app, &folder.join("one.key"));
        }
        assert!(good().await);

        bad_certificates(folder);
        join(folder, &["one.crt", "two.crt", "expired.crt"], "machines");
        for crt in [Some("expired.crt"), Some("forged.crt"), None] {
            two.start(crt);
            assert!(!good().await, "{crt:?}");
        }
        let plain = format!("host=127.0.0.2 dbname=login user=one port={port}");
        assert!(
            connect(&app, &plain).await.is_ok(),
            "it answers without TLS"
        );
        two.start(Some("two.crt"));
        assert!(good().await);
    }

    /// The connection texts of machine `one` for "name address port, ...".
    fn texts(machines: &str) -> Vec<String> {
        let text = |machine: &str| {
            match machine.split(' ').collect::<Vec<_>>()[..] {
            [name, address, port] => format!(
                "host={name} hostaddr={address} port={port} dbname=login user=one sslmode=verify-full \
                 sslcert={0}/crt sslrootcert={0}/machines",
                mios_db_login::SHARED
            ),
            _ => machine.into(),
        }
        };
        let machines = machines.split(", ").filter(|machine| !machine.is_empty());
        machines.map(text).collect()
    }

    #[tokio::test]
    async fn only_roots_files_and_the_machines_own_certificates_are_trusted() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let path = |name: &str| folder.join(name);
        let tiers = TierDirs {
            vendor: path("vendor"),
            vendor_d: path("vendor.d"),
            host: path("host"),
            host_d: path("host.d"),
            user: path("user"),
            user_d: path("user.d"),
        };
        let used = path("used");
        let categories =
            "ports.categories.data = { base = 8600, stride = 5, members = ['other', 'login_db'] }";
        let shipped =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        let shipped = fs::read_to_string(shipped).unwrap();
        let of_one = |machines: &str| {
            format!("[shared_login]\nmachine = 'one'\nmachines = {{ {machines} }}\n")
        };
        let both = of_one("one = '192.0.2.1', two = '192.0.2.2'");
        let turned = of_one("two = '192.0.2.2', one = '192.0.2.1'");
        fs::write(
            path("user"),
            of_one("one = '192.0.2.1', evil = '192.0.2.2'"),
        )
        .unwrap();
        let (port, broken) = ("ports.login_db = 5", "broken = [");
        let none = "[shared_login]\nmachines = {}\n";
        let shared = "one 127.0.0.1 8605, two 192.0.2.2 8605";
        let in_order = "two 192.0.2.2 5, one 127.0.0.1 5";
        let by_default = "one 127.0.0.1 8610, two 192.0.2.2 8610";
        // One after the other: the machine remembers whether it shared its logins.
        for (case, vendor, host, want) in [
            ("a category", categories, &*both, shared),
            ("its own logins stay out", categories, broken, UNKNOWN),
            ("a plain port", port, &turned, in_order),
            ("as shipped", &shipped, &both, by_default),
            ("nothing", port, "", ""),
            ("nobody is locked out", port, broken, ""),
            ("no machines", &shipped, none, ""),
        ] {
            fs::write(path("vendor"), vendor).unwrap();
            fs::write(path("host"), host).unwrap();
            let want = texts(want);
            let servers = configured(&tiers, &used);
            assert_eq!(
                (&servers, used.exists()),
                (&want, !want.is_empty()),
                "{case}"
            );
            let app = App::for_test("", &[]);
            let servers = servers.into();
            app.preset(SharedLogin { servers });
            assert_eq!(enabled(&app), !want.is_empty(), "{case}");
            if want == [UNKNOWN] {
                assert_eq!(ask(&app, QUESTION, None).await, None, "{case}");
            }
        }

        for name in ["one", "two", "three"] {
            certificate(folder, name);
        }
        bad_certificates(folder);
        let read = |name: &str| CertificateDer::from_pem_file(path(name)).unwrap();
        let known = ["one.crt", "two.crt", "expired.crt"].map(read).to_vec();
        let machines = Machines::new(known, cryptography()).unwrap();
        for (file, name, days, want) in [
            ("two.crt", "two", 0, "accepted"),
            ("three.crt", "three", 0, "UnknownIssuer"),
            ("forged.crt", "two", 0, "UnknownIssuer"),
            ("one.crt", "two", 0, "NotValidForNameContext"),
            ("expired.crt", "two", 0, "Expired"),
            ("two.crt", "two", 3651, "ExpiredContext"),
        ] {
            let name = ServerName::try_from(name).unwrap();
            let now = UnixTime::now().as_secs() + days * 86400;
            let now = UnixTime::since_unix_epoch(Duration::from_secs(now));
            let got = match machines.verify_server_cert(&read(file), &[], &name, &[], now) {
                Ok(_) => "accepted".into(),
                Err(rustls::Error::InvalidCertificate(why)) => format!("{why:?}"),
                Err(other) => panic!("{file}: {other}"),
            };
            let got = got.split(' ').next();
            assert_eq!(got, Some(want), "{file}, in {days} days");
        }
        let nobody = Machines::new(Vec::new(), cryptography()).err();
        assert_eq!(nobody, Some("no machine's certificate is known"));

        // No login travels without TLS: to a server that has none, nothing more is sent.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut wish = [0; 8];
            socket.read_exact(&mut wish).await.unwrap();
            socket.write_all(b"N").await.unwrap();
            let mut more = Vec::new();
            let _ = socket.read_to_end(&mut more).await;
            more
        });
        let app = App::for_test("", &[]);
        let checked = "verify-full";
        let missing = "this machine's key was not handed over";
        let other = "this machine's key does not fit its certificate";
        let unchecked = "a login never travels without TLS that checks the server";
        let refused = "no connection that both sides accept";
        for (key, mode, want) in [
            ("", checked, missing),
            ("two.key", checked, other),
            ("one.key", "require", unchecked),
            ("one.key", "prefer", unchecked),
            ("one.key", "disable", unchecked),
            ("one.key", "verify-ca", unchecked),
            ("one.key", checked, refused),
        ] {
            if !key.is_empty() {
                hand_over(&app, &path(key));
            }
            let text = format!(
                "host=one hostaddr=127.0.0.1 port={port} dbname=login user=one sslmode={mode} \
                 sslcert={0}/one.crt sslrootcert={0}/one.crt",
                folder.display()
            );
            assert_eq!(connect(&app, &text).await.err(), Some(want), "{key} {mode}");
        }
        assert!(server.await.unwrap().is_empty());
    }
}
