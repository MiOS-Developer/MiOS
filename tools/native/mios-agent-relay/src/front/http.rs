// AI-hint: Streamable HTTP for the MCP server on loopback, with server card, registry, health and signed-in remote agent control.
// AI-related: usr/libexec/mios/mios-mcp-server
//! Each connection has at most one worker, which answers its requests in order. A session keeps no thread: it ends
//! by DELETE or, once idle for IDLE, when the next session request comes.
use super::{
    catalog,
    common::*,
    proto::{self, Ctx, Era, Handler, HttpInfo, Message, Request, Session},
};
use crate::obj;
use mios_runtime::{
    shared::mios_callers::{self as callers, Caller, Seal, WhileAllowed, RECHECK, WITHOUT},
    support::Json,
};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use std::{
    collections::{HashMap, VecDeque},
    io::{Cursor, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{channel, Receiver, RecvTimeoutError, Sender},
        Arc, Condvar, Mutex, OnceLock, PoisonError, Weak,
    },
    time::{Duration, Instant},
};
use tiny_http::{Header, Method, Response, Server, StatusCode};

const BODY_LIMIT: usize = 4 << 20;
/// tiny_http makes a buffer of this size to skip a body nobody reads; a larger claim could end the process.
const SKIP_LIMIT: usize = 1 << 30;
const MAX_WORKERS: usize = 256;
const MAX_SESSIONS: usize = 10_000;
const IDLE: Duration = Duration::from_secs(30 * 60);
const PING: Duration = Duration::from_secs(15);
const NUDGE: Duration = Duration::from_millis(100);
const PORTAL_ANSWER: Duration = Duration::from_secs(10);
const AGENTS: &str = "/mcp/agents";
const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";
const PARAM: &str = "Mcp-Param-";
const LOCAL: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
const HEADER_MISMATCH: i64 = -32020;
const CANCELLED: i64 = -32800;

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}
impl Reply {
    fn new(status: u16, body: impl Into<String>) -> Reply {
        let (headers, body) = (Vec::new(), body.into());
        Reply {
            status,
            headers,
            body,
        }
    }
    fn text(status: u16, body: &str) -> Reply {
        Reply::new(status, body).with("content-type", "text/plain; charset=utf-8")
    }
    fn json(status: u16, body: impl Into<String>) -> Reply {
        Reply::new(status, body).with("content-type", "application/json")
    }
    fn with(mut self, name: &'static str, value: impl Into<String>) -> Reply {
        self.headers.push((name, value.into()));
        self
    }
    /// A refusal by `callers::admit`.
    fn refused(status: u16) -> Reply {
        let reply = Reply::json(status, callers::refusal(status));
        if status == 401 {
            return reply.with("www-authenticate", "Bearer");
        }
        reply
    }
}
fn rpc_refusal(status: u16, id: &Json, code: i64, message: &str) -> Reply {
    let body = proto::reply(id, Err(rpc_error(code, message)));
    Reply::json(status, body.compact(false, false))
}
fn invalid(status: u16, message: &str) -> Reply {
    rpc_refusal(status, &Json::Null, proto::INVALID_REQUEST, message)
}

struct Headers(Vec<(String, String)>);
impl Headers {
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let named = self.0.iter().filter(move |row| row.0 == name);
        named.map(|row| row.1.as_str())
    }
    fn get(&self, name: &str) -> Option<&str> {
        let found = self.0.iter().find(|row| row.0 == name)?;
        Some(&found.1)
    }
    /// Whether nothing is wrong with the length of the body: with another number the next request starts elsewhere.
    fn plain_length(&self) -> bool {
        let first = self.get("content-length").unwrap_or("0");
        let number = !first.is_empty() && first.bytes().all(|digit| digit.is_ascii_digit());
        number && first.len() <= 20 && self.all("content-length").all(|other| other == first)
    }
    /// Whether the client takes JSON, and whether it takes an event stream.
    fn accepts(&self) -> (bool, bool) {
        let given = self.get("accept").unwrap_or_default().to_lowercase();
        let takes = |kinds: [&str; 3]| {
            let mut asked = given.split(',').filter_map(|kind| kind.split(';').next());
            asked.any(|kind| kinds.contains(&kind.trim()))
        };
        (
            takes(["*/*", "application/json", "application/*"]),
            takes(["*/*", "text/event-stream", "text/*"]),
        )
    }
}

/// One admitted request.
struct Call<'a> {
    method: &'a Method,
    headers: Headers,
    http: HttpInfo,
    peer: SocketAddr,
    caller: Caller,
    since: Instant,
}
impl Call<'_> {
    fn still_allowed(&self) -> bool {
        callers::may_use_tools(self.caller) == Some(true)
    }
}

/// The open GET stream of a session.
struct Stream {
    peer: SocketAddr,
    caller: Caller,
    send: Sender<Json>,
}
/// The answer to a request, or None when its session ended first.
type Answer = Option<Json>;
struct Live {
    wire: Arc<Session>,
    stream: Arc<Mutex<Option<Stream>>>,
    waiting: Mutex<Vec<(String, Sender<Answer>)>>,
    idle_since: Mutex<Instant>,
}
impl Live {
    fn new() -> Live {
        let stream = Arc::new(Mutex::new(None::<Stream>));
        let own = Arc::new(OnceLock::<Weak<Session>>::new());
        let (reader, asker) = (stream.clone(), own.clone());
        let out = move |message: &Json| {
            if let Some(stream) = &*lock(&reader) {
                let _ = stream.send.send(message.clone());
                return;
            }
            // Nobody will see this question, so nobody can answer it.
            if let (Some(id), Some(wire)) = (message.get("id"), asker.get().and_then(Weak::upgrade))
            {
                let id = id.clone();
                let outcome = Err(rpc_error(proto::INTERNAL_ERROR, "no event stream is open"));
                wire.notice(Message::Response { id, outcome });
            }
        };
        let wire = Session::new(Era::Handshake, Box::new(out));
        let _ = own.set(Arc::downgrade(&wire));
        Live {
            wire,
            stream,
            waiting: Mutex::default(),
            idle_since: Mutex::new(Instant::now()),
        }
    }
    fn end(&self) {
        for (_, caller) in lock(&self.waiting).drain(..) {
            let _ = caller.send(None);
        }
        *lock(&self.stream) = None;
        self.wire.close();
    }
}
/// "7" and 7 are one id.
fn id_key(id: &Json) -> String {
    match id {
        Json::Str(text) => text.trim().to_owned(),
        id => id.compact(false, false),
    }
}
fn cancelled(id: &Json) -> Json {
    proto::reply(id, Err(rpc_error(CANCELLED, "Request cancelled")))
}
/// A session that lives for one POST and cannot ask its client anything.
fn single(era: Era) -> Arc<Session> {
    Session::new(era, Box::new(|_| {}))
}

/// The connections with a worker, and what each has sent since.
#[derive(Default)]
struct Lines {
    open: HashMap<SocketAddr, Line>,
    /// How many of them count against MAX_WORKERS.
    counted: usize,
    hurry: bool,
}
#[derive(Default)]
struct Line {
    waiting: VecDeque<tiny_http::Request>,
    counted: bool,
}
impl Lines {
    /// Have the line of PEER count, or not. An account that may not use the tools never counts, so it
    /// cannot keep the others out by a body that it does not send or an answer that it does not read.
    fn count(&mut self, peer: &SocketAddr, counted: bool) {
        let Some(line) = self.open.get_mut(peer) else {
            return;
        };
        self.counted = self.counted + usize::from(counted) - usize::from(line.counted);
        line.counted = counted;
    }
}

struct Front {
    handler: Arc<dyn Handler>,
    control: Arc<dyn Handler>,
    /// host:port as the operator named it.
    name: String,
    here: SocketAddr,
    /// On loopback a page of another site must not reach the server by a name of its own.
    guarded: bool,
    /// The file that says which Portal signs people in for this machine.
    settings: String,
    seal: Seal,
    sessions: Mutex<HashMap<String, Arc<Live>>>,
    lines: Mutex<Lines>,
    changed: Condvar,
    stopping: AtomicBool,
}

/// Serve HANDLER at /mcp and CONTROL at /mcp/agents until SIGTERM.
pub fn serve_http(
    handler: Arc<dyn Handler>,
    control: Arc<dyn Handler>,
    host: &str,
    port: u16,
) -> Res<()> {
    eprintln!(
        "[mios-mcp] SDK Streamable HTTP on {host}:{port}/mcp (verb relay -> {})",
        catalog::agent_pipe_url()?
    );
    let settings = need(&*config()?, "mcp.gateway")?.s("settings").to_owned();
    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    let closer = signals.handle();
    let server = Arc::new(Server::http((host, port))?);
    let front = Arc::new(Front {
        handler,
        control,
        name: format!("{host}:{port}"),
        here: server.server_addr().to_ip().ok_or("no TCP address")?,
        guarded: ["127.0.0.1", "localhost", "::1"].contains(&host),
        settings,
        seal: Seal::new()?,
        sessions: Mutex::default(),
        lines: Mutex::default(),
        changed: Condvar::new(),
        stopping: AtomicBool::new(false),
    });
    let (waker, stopped) = (server.clone(), front.clone());
    std::thread::Builder::new().spawn(move || {
        for signal in signals.forever() {
            // A second Ctrl-C does not wait for running calls.
            let again = stopped.stopping.swap(true, SeqCst);
            lock(&stopped.lines).hurry |= again && signal == SIGINT;
            stopped.changed.notify_all();
            waker.unblock();
        }
    })?;
    let served = front.accept(&server);
    front.stopping.store(true, SeqCst);
    for live in lock(&front.sessions).values() {
        *lock(&live.stream) = None;
    }
    // Leaving with the signal thread's handle on the server closes the listener.
    closer.close();
    drop(server);
    let open = |lines: &mut Lines| !lines.open.is_empty() && !lines.hurry;
    drop(front.changed.wait_while(lock(&front.lines), open));
    served
}

impl Front {
    fn accept(self: &Arc<Self>, server: &Server) -> Res<()> {
        loop {
            let request = match server.recv() {
                Ok(request) => request,
                Err(_) if self.stopping.load(SeqCst) => return Ok(()),
                Err(error) => return Err(error.into()),
            };
            let Some(peer) = request.remote_addr().copied() else {
                continue;
            };
            let full =
                |lines: &mut Lines| lines.counted >= MAX_WORKERS && !lines.open.contains_key(&peer);
            let mut lines = self
                .changed
                .wait_while(lock(&self.lines), full)
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(line) = lines.open.get_mut(&peer) {
                line.waiting.push_back(request);
                continue;
            }
            lines.open.insert(peer, Line::default());
            lines.count(&peer, true);
            drop(lines);
            let front = self.clone();
            let work = move || front.work(peer, request);
            if std::thread::Builder::new().spawn(work).is_err() {
                let mut lines = lock(&self.lines);
                lines.count(&peer, false);
                lines.open.remove(&peer);
            }
        }
    }

    /// Answer the requests of one connection until it has no more waiting.
    fn work(&self, peer: SocketAddr, mut request: tiny_http::Request) {
        loop {
            self.nudge();
            let _ = catch_unwind(AssertUnwindSafe(|| self.serve(peer, request)));
            let mut lines = lock(&self.lines);
            let line = lines.open.get_mut(&peer);
            let Some(next) = line.and_then(|line| line.waiting.pop_front()) else {
                lines.count(&peer, false);
                lines.open.remove(&peer);
                return self.changed.notify_all();
            };
            request = next;
        }
    }

    /// tiny_http gives a new connection to a thread that it takes for idle, and when several come at once some of them
    /// wait there until another connection ends. One that ends at once sets one of those free.
    fn nudge(&self) {
        let mut here = self.here;
        if here.ip().is_unspecified() {
            here.set_ip(match here {
                SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
                SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
            });
        }
        let _ = TcpStream::connect_timeout(&here, NUDGE);
    }

    /// Whether PEER's line counts against MAX_WORKERS from now on; it waits for a place when there is none.
    fn count(&self, peer: &SocketAddr, counted: bool) {
        let mut lines = lock(&self.lines);
        while counted
            && lines.counted >= MAX_WORKERS
            && lines.open.get(peer).is_some_and(|line| !line.counted)
        {
            let woken = self.changed.wait(lines);
            lines = woken.unwrap_or_else(PoisonError::into_inner);
        }
        lines.count(peer, counted);
        self.changed.notify_all();
    }

    fn serve(&self, peer: SocketAddr, mut request: tiny_http::Request) {
        let row = |h: &Header| {
            let name = h.field.as_str().as_str().to_ascii_lowercase();
            (name, h.value.as_str().trim().to_owned())
        };
        let headers = Headers(request.headers().iter().map(row).collect());
        let hosts = headers.all("host").count();
        if !headers.plain_length() || hosts > 1 || hosts == 0 && *request.http_version() > (1, 0) {
            let reply = Reply::text(400, "Invalid HTTP request received.");
            return send(request, reply);
        }
        let caller = self.owner(peer);
        let mut admitted = callers::admit(&self.seal, caller, headers.get(SESSION));
        let foreign = |(uid, _): Caller| {
            let mut more = headers.all(SESSION).skip(1);
            more.any(|id| self.seal.open(id, &[&uid.to_string()]).is_none())
        };
        if admitted.is_ok() && caller.is_some_and(foreign) {
            admitted = Err(404);
        }
        let (caller, session) = match (caller, admitted) {
            (Some(caller), Ok(session)) => {
                self.count(&peer, true);
                (caller, session)
            }
            (_, refused) => {
                self.count(&peer, false);
                send(request, Reply::refused(refused.err().unwrap_or(401)));
                if caller.is_none() {
                    // The client is gone, and whatever it still had waiting would only be looked up in vain.
                    let mut lines = lock(&self.lines);
                    let line = lines.open.get_mut(&peer);
                    let left = line.map(|line| std::mem::take(&mut line.waiting));
                    drop(lines);
                    drop(left);
                }
                return;
            }
        };
        let http = HttpInfo {
            without: headers.all(WITHOUT).last().unwrap_or_default().to_owned(),
            control_user: None,
        };
        let method = request.method().clone();
        let mut call = Call {
            method: &method,
            headers,
            http,
            peer,
            caller,
            since: Instant::now(),
        };
        let url = request.url().to_owned();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));
        if path.trim_end_matches('/') == AGENTS {
            match self.signed_in(&call.headers) {
                Ok(user) => call.http.control_user = Some(user),
                Err(refused) => return send(request, refused),
            }
        }
        if path != "/mcp" && path != AGENTS {
            let reply = self.page(&call, path, query);
            return send(request, reply);
        }
        let body = match read_body(&mut request) {
            Ok(body) => body,
            Err(refused) => return send(request, refused),
        };
        if call.since.elapsed() >= RECHECK && !call.still_allowed() {
            return send(request, Reply::refused(401));
        }
        let modern = |version: &str| !proto::HANDSHAKE.contains(&version);
        let version = call.headers.get(VERSION);
        let reply = if version.is_some_and(modern) {
            let handler = [&self.handler, &self.control][usize::from(path == AGENTS)];
            self.modern(&call, handler, &body)
        } else if path == AGENTS {
            self.guard(&call).unwrap_or_else(|| match method {
                Method::Post => {
                    self.post(&call, &self.control, &single(Era::Stateless), None, &body)
                }
                _ => invalid(405, "Method Not Allowed").with("allow", "POST"),
            })
        } else {
            match self.session(&call, session, &body) {
                Ok(reply) => reply,
                Err((id, live)) => {
                    self.stream(&call, request, &id, &live);
                    *lock(&live.idle_since) = Instant::now();
                    return;
                }
            }
        };
        send(request, reply);
    }

    /// Everything that is not an MCP endpoint.
    fn page(&self, call: &Call, path: &str, query: &str) -> Reply {
        const PAGES: [&str; 4] = [
            "/health",
            "/healthz",
            "/.well-known/mcp/server-card.json",
            "/.well-known/mcp/registry.json",
        ];
        let Some(page) = PAGES.iter().position(|page| *page == path) else {
            let plain = path.trim_end_matches('/');
            if plain != path && (["/mcp", AGENTS].contains(&plain) || PAGES.contains(&plain)) {
                let host = call.headers.get("host").unwrap_or(&self.name);
                let mark = if query.is_empty() { "" } else { "?" };
                let target = format!("http://{host}{plain}{mark}{query}");
                return Reply::new(307, "").with("location", target);
            }
            return Reply::text(404, "Not Found");
        };
        if !matches!(call.method, Method::Get | Method::Head) {
            return Reply::text(405, "Method Not Allowed").with("allow", "GET, HEAD");
        }
        let body = if page < 2 {
            obj! {
                "status" => "ok",
                "server" => obj! { "name" => catalog::SERVER_NAME, "version" => catalog::SERVER_VERSION },
                "protocolVersion" => catalog::protocol_version(),
            }
        } else {
            let tools = catalog::tools_cache_load().map_or_else(Vec::new, |tools| tools.to_vec());
            let tools = catalog::with_output_schema(tools);
            let card = catalog::server_card(&format!("http://{}", self.name), &tools);
            if page == 2 {
                card
            } else {
                catalog::registry(&[card])
            }
        };
        Reply::json(200, body.compact(false, false))
    }

    /// The person the Portal signed in for remote control. Nothing a header says about them is believed.
    fn signed_in(&self, headers: &Headers) -> Result<String, Reply> {
        let refuse = |status| {
            let body = r#"{"error":"remote control authorization required"}"#;
            let reply = Reply::json(status, body).with("cache-control", "no-store");
            if status == 401 {
                return Err(reply.with("www-authenticate", "Bearer"));
            }
            Err(reply)
        };
        let given: Vec<&str> = headers.all("authorization").collect();
        let bearer = |given: &str| given.to_lowercase().starts_with("bearer ");
        let [authorization] = given[..] else {
            return refuse(401);
        };
        if !bearer(authorization) {
            return refuse(401);
        }
        let person = match ask_portal(&self.settings, authorization) {
            Some(Some(person)) => person,
            Some(None) => return refuse(401),
            None => return refuse(503),
        };
        let user = person.s("user");
        let allowed = config().is_ok_and(|config| {
            config.at("mcp.agents.remote").is_some_and(|remote| {
                let named = |name: &Json| !user.is_empty() && name.as_str() == Some(user);
                remote.is_true("enabled") && remote.list("users").iter().any(named)
            })
        });
        if !(person.is_true("admin") && allowed) {
            return refuse(403);
        }
        Ok(user.to_owned())
    }

    /// The checks before every MCP request: a page in a browser must not reach this server.
    fn guard(&self, call: &Call) -> Option<Reply> {
        let headers = &call.headers;
        let kind = headers.get("content-type").unwrap_or_default();
        if *call.method == Method::Post && !kind.to_lowercase().starts_with("application/json") {
            return Some(Reply::new(400, "Invalid Content-Type header"));
        }
        if !self.guarded {
            return None;
        }
        let local = |value: &str, scheme: &str| {
            let value = value.to_lowercase();
            let parts = value.strip_prefix(scheme).and_then(|v| v.rsplit_once(':'));
            parts.is_some_and(|(name, port)| {
                let digits = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
                digits && LOCAL.contains(&name)
            })
        };
        let host = headers.get("host").unwrap_or_default();
        if !local(host, "") {
            return Some(Reply::new(421, "Invalid Host header"));
        }
        let origins: Vec<&str> = headers.all("origin").collect();
        let good = match origins[..] {
            [] | [""] => true,
            [origin] => local(origin, "http://"),
            _ => false,
        };
        (!good).then(|| Reply::new(403, "Invalid Origin header"))
    }

    /// A request of the initialize era at /mcp. Err hands back the session whose stream the client opens.
    fn session(
        &self,
        call: &Call,
        id: Option<String>,
        body: &[u8],
    ) -> Result<Reply, (String, Arc<Live>)> {
        let mut sessions = lock(&self.sessions);
        // Whoever serves a request of a session holds it too.
        sessions.retain(|_, live| {
            Arc::strong_count(live) > 1 || lock(&live.idle_since).elapsed() < IDLE
        });
        let known = id.is_some();
        let (id, live) = match id {
            Some(id) => match sessions.get(&id) {
                Some(live) => (id, live.clone()),
                None => return Ok(invalid(404, "Session not found")),
            },
            None if sessions.len() >= MAX_SESSIONS => {
                let (code, message) = (proto::INTERNAL_ERROR, "Too many open sessions");
                return Ok(rpc_refusal(503, &Json::Null, code, message));
            }
            None => match token_hex(16) {
                Ok(id) => (id, Arc::new(Live::new())),
                Err(_) => return Ok(Reply::text(500, "Internal Server Error")),
            },
        };
        drop(sessions);
        if let Some(refused) = self.guard(call) {
            return Ok(refused);
        }
        let missing = || invalid(400, "Bad Request: Missing session ID");
        let reply = match call.method {
            Method::Post => self.post(call, &self.handler, &live.wire, Some((&live, known)), body),
            Method::Get if !call.headers.accepts().1 => {
                invalid(406, "Not Acceptable: Client must accept text/event-stream")
            }
            Method::Get | Method::Delete if !known => missing(),
            Method::Get => {
                // No event has an id, so nothing can be sent again.
                if call
                    .headers
                    .get("last-event-id")
                    .is_some_and(|id| !id.is_empty())
                {
                    return Ok(Reply::text(500, "Internal Server Error"));
                }
                let open = |stream: &Stream| self.owner(stream.peer) == Some(stream.caller);
                if !lock(&live.stream).as_ref().is_some_and(open) {
                    return Err((id, live));
                }
                invalid(409, "Conflict: Only one SSE stream is allowed per session")
            }
            Method::Delete => {
                lock(&self.sessions).remove(&id);
                live.end();
                Reply::json(200, "")
            }
            _ => invalid(405, "Method Not Allowed").with("allow", "GET, POST, DELETE"),
        };
        *lock(&live.idle_since) = Instant::now();
        if reply.status == 401 {
            return Ok(reply); // the account lost its right meanwhile
        }
        if !known && reply.status < 400 {
            lock(&self.sessions).insert(id.clone(), live);
        }
        Ok(reply.with(SESSION, self.sealed(call, &id)))
    }
    fn sealed(&self, call: &Call, id: &str) -> String {
        self.seal.close(id, &[&call.caller.0.to_string()])
    }
    /// The account that holds the client's end, or None once the client has closed it.
    fn owner(&self, peer: SocketAddr) -> Option<Caller> {
        let mut here = self.here;
        if here.ip().is_unspecified() {
            here.set_ip(peer.ip()); // a local client calls such a server at the address it calls from
        }
        callers::owner(peer, here)
    }

    /// One message of the initialize era. LIVE is its session and whether the client named it.
    fn post(
        &self,
        call: &Call,
        handler: &Arc<dyn Handler>,
        wire: &Arc<Session>,
        live: Option<(&Live, bool)>,
        body: &[u8],
    ) -> Reply {
        if !call.headers.accepts().0 {
            return invalid(406, "Not Acceptable: Client must accept application/json");
        }
        let kind = call.headers.get("content-type").unwrap_or_default();
        let mut kinds = kind.split(';').next().unwrap_or_default().split(',');
        if !kinds.any(|kind| kind.trim() == "application/json") {
            return invalid(
                415,
                "Unsupported Media Type: Content-Type must be application/json",
            );
        }
        let message = match std::str::from_utf8(body).map(proto::decode) {
            Ok(Ok(message)) => message,
            Ok(Err(bad)) if bad.error.code == proto::INVALID_REQUEST => {
                let message = "Body must be a single JSON-RPC message";
                return rpc_refusal(400, &bad.id, proto::INVALID_REQUEST, message);
            }
            bad => {
                let id = bad.ok().and_then(Result::err).map(|bad| bad.id);
                let id = id.unwrap_or(Json::Null);
                return rpc_refusal(400, &id, proto::PARSE_ERROR, "Parse error");
            }
        };
        let first = matches!(&message, Message::Request(asked) if asked.method == "initialize");
        if !first && live.is_some_and(|(_, known)| !known) {
            return invalid(400, "Bad Request: Missing session ID");
        }
        let request = match message {
            Message::Request(request) => request,
            message => {
                if let (Some((live, _)), Message::Notification { method, params }) =
                    (live, &message)
                {
                    let id = params.get("requestId");
                    if let Some(id) = id.filter(|_| method == "notifications/cancelled") {
                        let key = id_key(id);
                        for (_, caller) in lock(&live.waiting).iter().filter(|row| row.0 == key) {
                            let _ = caller.send(Some(cancelled(id)));
                        }
                    }
                }
                wire.notice(message);
                return Reply::json(202, "");
            }
        };
        let (send, receive) = channel();
        let key = id_key(&request.id);
        if let Some((live, _)) = live {
            lock(&live.waiting).push((key.clone(), send.clone()));
        }
        let answer = self.run(call, handler, wire, request, send, &receive);
        if let Some((live, _)) = live {
            let mut waiting = lock(&live.waiting);
            if let Some(at) = waiting.iter().position(|row| row.0 == key) {
                waiting.swap_remove(at);
            }
        }
        match answer {
            Ok(Some(answer)) => Reply::json(200, answer.compact(false, false)),
            Err(RecvTimeoutError::Timeout) => {
                if live.is_none() {
                    wire.close();
                }
                Reply::refused(401)
            }
            _ => {
                let message = "Session terminated before the request completed";
                rpc_refusal(500, &Json::Null, proto::INTERNAL_ERROR, message)
            }
        }
    }

    /// Answer REQUEST on a thread of its own: the caller stops waiting when it loses its right or cancels, while a
    /// command that a tool has started runs to its end.
    fn run(
        &self,
        call: &Call,
        handler: &Arc<dyn Handler>,
        wire: &Arc<Session>,
        request: Request,
        send: Sender<Answer>,
        receive: &Receiver<Answer>,
    ) -> Result<Answer, RecvTimeoutError> {
        let (handler, wire, http) = (handler.clone(), wire.clone(), call.http.clone());
        let work = move || {
            let answer = wire.answer(&*handler, &request, Some(http));
            let _ = send.send(Some(answer.unwrap_or_else(|| cancelled(&request.id))));
        };
        let started = std::thread::Builder::new().spawn(work);
        started.map_err(|_| RecvTimeoutError::Disconnected)?;
        WhileAllowed::new(|| call.still_allowed()).next(receive)
    }

    /// Send a session's own messages to its client until either ends.
    fn stream(&self, call: &Call, request: tiny_http::Request, id: &str, live: &Live) {
        let (send, messages) = channel();
        *lock(&live.stream) = Some(Stream {
            peer: call.peer,
            caller: call.caller,
            send,
        });
        let mut out = request.into_writer();
        let head = format!(
            "HTTP/1.1 200 OK\r\ncache-control: no-cache, no-transform\r\nconnection: keep-alive\r\n\
             content-type: text/event-stream\r\n{SESSION}: {}\r\nx-accel-buffering: no\r\n\
             transfer-encoding: chunked\r\n\r\n",
            self.sealed(call, id)
        );
        let mut write = |text: &str| out.write_all(text.as_bytes()).and_then(|()| out.flush());
        let chunk = |event: &str| format!("{:x}\r\n{event}\r\n", event.len());
        let (mut good, mut pinged) = (write(&head).is_ok(), Instant::now());
        while good && !self.stopping.load(SeqCst) {
            good = match messages.recv_timeout(RECHECK) {
                Ok(message) => {
                    let data = message.compact(false, false);
                    write(&chunk(&format!("event: message\r\ndata: {data}\r\n\r\n"))).is_ok()
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    let due = pinged.elapsed() >= PING;
                    if due {
                        pinged = Instant::now();
                    }
                    self.owner(call.peer) == Some(call.caller)
                        && call.still_allowed()
                        && (!due || write(&chunk(": ping\r\n\r\n")).is_ok())
                }
            };
        }
        let _ = write("0\r\n\r\n");
        let mut stream = lock(&live.stream);
        if stream.as_ref().is_some_and(|open| open.peer == call.peer) {
            *stream = None;
        }
    }

    /// A request that brings its whole context: no session, and the headers must repeat what the body says.
    fn modern(&self, call: &Call, handler: &Arc<dyn Handler>, body: &[u8]) -> Reply {
        if let Some(refused) = self.guard(call) {
            return refused;
        }
        if *call.method != Method::Post {
            return Reply::new(405, "").with("allow", "POST");
        }
        let (json, stream) = call.headers.accepts();
        if !json {
            return Reply::new(406, "");
        }
        let refuse = |id: &Json, error: RpcError| {
            let status = match error.code {
                proto::METHOD_NOT_FOUND => 404,
                _ => 400,
            };
            let body = proto::reply(id, Err(error));
            Reply::json(status, body.compact(false, true))
        };
        let unread = |id: &Json| {
            let message = "Body must be a single JSON-RPC request or notification object";
            refuse(id, rpc_error(proto::INVALID_REQUEST, message))
        };
        let text = std::str::from_utf8(body).unwrap_or_default();
        let version = call.headers.get(VERSION).unwrap_or_default();
        let request = match proto::decode(text) {
            Ok(Message::Request(request)) => request,
            Ok(Message::Notification { .. }) => {
                if Json::parse(text).is_ok_and(|row| row.has("id")) {
                    return unread(&Json::Null);
                }
                return match proto::served(version) {
                    Ok(()) => Reply::new(202, ""),
                    Err(error) => refuse(&Json::Null, error),
                };
            }
            Ok(Message::Response { .. }) => return unread(&Json::Null),
            Err(bad) if bad.error.code == proto::PARSE_ERROR => {
                return refuse(&Json::Null, bad.error);
            }
            Err(bad) => return unread(&bad.id),
        };
        if request.method == "subscriptions/listen" && !stream {
            return Reply::new(406, "");
        }
        let checked = routing(&call.headers, &request)
            .and_then(|()| self.parameter_headers(call, handler, &request));
        if let Err(error) = checked {
            return refuse(&request.id, error);
        }
        if request.method == "initialize" {
            // Every other session answers that it has another era; here this is just no method.
            let mut error = rpc_error(proto::METHOD_NOT_FOUND, "Method not found");
            error.data = Some(Json::Str("initialize".into()));
            return refuse(&request.id, error);
        }
        let own = proto::valid_envelope(&request.params);
        let (send, receive) = channel();
        let wire = single(Era::Modern);
        match self.run(call, handler, &wire, request, send, &receive) {
            Ok(Some(answer)) => {
                let status = match answer.at("error.code") {
                    Some(Json::Int(proto::METHOD_NOT_FOUND)) => 404,
                    Some(Json::Int(proto::UNSUPPORTED_VERSION)) => 400,
                    // A handler's own complaint is an answer; one about the envelope is not.
                    Some(Json::Int(
                        proto::PARSE_ERROR | proto::INVALID_REQUEST | proto::INVALID_PARAMS,
                    )) if !own => 400,
                    _ => 200,
                };
                Reply::json(status, answer.compact(false, true))
            }
            Err(RecvTimeoutError::Timeout) => {
                wire.close();
                Reply::refused(401)
            }
            _ => Reply::text(500, "Internal Server Error"),
        }
    }

    /// Compare the Mcp-Param-* headers of a call with the arguments that the tool's schema mirrors in them.
    fn parameter_headers(
        &self,
        call: &Call,
        handler: &Arc<dyn Handler>,
        request: &Request,
    ) -> Result<(), RpcError> {
        let empty = obj! {};
        let arguments = match request.params.get("arguments") {
            None | Some(Json::Null) => &empty,
            Some(given @ Json::Dict(_)) => given,
            Some(_) => return Ok(()),
        };
        let named = |row: &(String, String)| row.0.starts_with("mcp-param-");
        let nothing = arguments.rows().is_empty() && !call.headers.0.iter().any(named);
        if request.method != "tools/call" || nothing || !proto::valid_envelope(&request.params) {
            return Ok(());
        }
        let ctx = Ctx {
            http: Some(call.http.clone()),
            elicit: None,
            cancelled: Arc::default(),
        };
        let listed = handler.list_tools(&ctx).unwrap_or_else(|error| {
            eprintln!(
                "[mios-mcp] Mcp-Param header validation skipped: {}",
                error.message
            );
            obj! {}
        });
        let name = request.params.s("name");
        let tool = listed
            .list("tools")
            .iter()
            .find(|tool| tool.s("name") == name);
        match tool.and_then(|tool| tool.get("inputSchema")) {
            Some(schema) => mirrored(schema, arguments, &call.headers),
            None => Ok(()),
        }
    }
}

/// Send REPLY. tiny_http then reads what is left of the body.
fn send(request: tiny_http::Request, reply: Reply) {
    let length = reply.body.len();
    let header = |(name, value): &(&str, String)| Header::from_bytes(*name, value.as_str()).ok();
    let response = Response::new(
        StatusCode(reply.status),
        reply.headers.iter().filter_map(header).collect(),
        Cursor::new(reply.body),
        Some(length),
        None,
    )
    .with_chunked_threshold(usize::MAX);
    if request.body_length().is_some_and(|size| size > SKIP_LIMIT) {
        // Only this way does the answer go out before the body is dropped, and it must never be.
        return std::mem::forget(request.upgrade("close", response));
    }
    let _ = request.respond(response);
}

fn read_body(request: &mut tiny_http::Request) -> Result<Vec<u8>, Reply> {
    let too_large = || Err(Reply::new(413, "Request body too large"));
    let declared = request.body_length();
    let has = |name| request.headers().iter().any(|h| h.field.equiv(name));
    let unread = declared.is_none() && has("Content-Length") && !has("Transfer-Encoding");
    if unread || declared.is_some_and(|size| size > BODY_LIMIT) {
        return too_large();
    }
    // After "Connection: upgrade" the reader goes on past the body, to the end of the connection.
    let upgrade = request.headers().iter().any(|h| {
        h.field.equiv("Connection") && h.value.as_str().to_ascii_lowercase().contains("upgrade")
    });
    let limit = match declared {
        Some(size) => size as u64,
        None if upgrade && has("Transfer-Encoding") => {
            return Err(Reply::text(411, "Invalid HTTP request received."));
        }
        None if upgrade => return Ok(Vec::new()),
        None => BODY_LIMIT as u64 + 1,
    };
    let mut body = Vec::new();
    let read = request.as_reader().take(limit).read_to_end(&mut body);
    if body.len() > BODY_LIMIT {
        return too_large();
    }
    match read {
        Ok(size) if declared.is_none_or(|declared| declared == size) => Ok(body),
        _ => Err(Reply::new(400, "")), // the client is gone
    }
}

/// Who the Portal says holds this token, for the address of remote control on this machine: Some(None) when it
/// refuses, None when it gives no usable answer.
fn ask_portal(settings: &str, authorization: &str) -> Option<Option<Json>> {
    let settings = Json::parse(&std::fs::read_to_string(settings).ok()?).ok()?;
    if !settings.get("hosted")?.truthy() {
        return None;
    }
    let (portal, host) = (settings.get("portal")?, settings.get("host")?);
    let url = format!(
        "{}/portal/session?host={}{AGENTS}",
        portal.as_str()?,
        host.as_str()?
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(PORTAL_ANSWER))
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None) // a proxy from the environment must not see the token
        .build()
        .into();
    let asked = agent.get(url).header("authorization", authorization);
    let mut answer = asked.call().ok()?;
    let status = answer.status().as_u16();
    let body = Json::parse(&answer.body_mut().read_to_string().ok()?).ok()?;
    match status {
        200 if body.is_true("signed_in") && body.get("user").is_some_and(Json::truthy) => {
            Some(Some(body))
        }
        401 => Some(None),
        _ => None,
    }
}

fn mismatch<T>(message: String) -> Result<T, RpcError> {
    Err(rpc_error(HEADER_MISMATCH, message))
}

/// The routing headers appear once and say what the body says, for whoever reads only the headers.
fn routing(headers: &Headers, request: &Request) -> Result<(), RpcError> {
    let routes = [VERSION, "mcp-method", "mcp-name"];
    let mut seen = Vec::new();
    for (name, _) in headers.0.iter().filter(|row| routes.contains(&&*row.0)) {
        if seen.contains(&name) {
            return mismatch(format!("{name} header appears more than once"));
        }
        seen.push(name);
    }
    proto::envelope(&request.params, |version| {
        if headers.get(VERSION) != version.as_str() {
            return mismatch(format!(
                "{VERSION} header does not match the request envelope's protocol version"
            ));
        }
        if headers.get("mcp-method") != Some(&request.method) {
            return mismatch("mcp-method header does not match the request body's method".into());
        }
        let key = match request.method.as_str() {
            "tools/call" | "prompts/get" => "name",
            "resources/read" => "uri",
            _ => return Ok(()),
        };
        let given = headers.get("mcp-name").and_then(unwrapped);
        match request.params.get(key) {
            None | Some(Json::Null) => Ok(()),
            Some(Json::Str(name)) if given.as_ref() == Some(name) => Ok(()),
            _ => mismatch(format!(
                "mcp-name header does not match the request body's '{key}' parameter"
            )),
        }
    })
}

/// A header value, decoded when it is `=?base64?…?=`; None when that is malformed.
fn unwrapped(value: &str) -> Option<String> {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let packed = |value: &str| {
        let inner = value.strip_prefix("=?base64?")?.strip_suffix("?=")?;
        Some(inner.to_owned())
    };
    let Some(packed) = packed(value) else {
        return Some(value.to_owned());
    };
    let digits = packed.trim_end_matches('=');
    if packed.len() % 4 != 0 || packed.len() - digits.len() > 2 {
        return None;
    }
    let (mut bytes, mut held, mut bits) = (Vec::new(), 0u32, 0);
    for digit in digits.bytes() {
        let value = DIGITS.iter().position(|known| *known == digit)?;
        held = held << 6 | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    if held != 0 {
        return None; // two spellings of one value
    }
    String::from_utf8(bytes).ok()
}

/// The header's token and the property's type, by the path to the property.
type Mirrors<'a> = Vec<(Vec<&'a str>, &'a str, &'a str)>;
/// The properties a schema mirrors in headers; None when it says so wrongly anywhere, and then nothing is compared.
fn mirrors(schema: &Json) -> Option<Mirrors<'_>> {
    const ONE: [&str; 11] = [
        "items",
        "contains",
        "unevaluatedItems",
        "additionalProperties",
        "propertyNames",
        "unevaluatedProperties",
        "not",
        "if",
        "then",
        "else",
        "contentSchema",
    ];
    const LISTS: [&str; 4] = ["allOf", "anyOf", "oneOf", "prefixItems"];
    const MAPS: [&str; 4] = [
        "patternProperties",
        "dependentSchemas",
        "$defs",
        "definitions",
    ];
    let token = |text: &&str| {
        let good = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        !text.is_empty() && text.bytes().all(good)
    };
    let mut found: Mirrors = Vec::new();
    let mut left = vec![(Some(Vec::new()), schema)];
    while let Some((path, schema)) = left.pop() {
        if let Some(name) = schema.get("x-mcp-header") {
            let path = path.clone().filter(|path| !path.is_empty())?;
            let name = name.as_str().filter(token)?;
            let kind = schema.s("type");
            let known = |row: &(_, &str, _)| row.1.eq_ignore_ascii_case(name);
            if !["string", "integer", "boolean"].contains(&kind) || found.iter().any(known) {
                return None;
            }
            found.push((path, name, kind));
        }
        for (key, value) in schema.rows() {
            match value {
                Json::Dict(rows) if key == "properties" => {
                    for (name, below) in rows {
                        let path = path.as_ref().map(|path| [&path[..], &[name]].concat());
                        left.push((path, below));
                    }
                }
                Json::Dict(rows) if MAPS.contains(&&**key) => {
                    left.extend(rows.iter().map(|row| (None, &row.1)));
                }
                Json::List(rows) if LISTS.contains(&&**key) => {
                    left.extend(rows.iter().map(|row| (None, row)));
                }
                value if ONE.contains(&&**key) => left.push((None, value)),
                _ => {}
            }
        }
    }
    Some(found)
}

fn mirrored(schema: &Json, arguments: &Json, headers: &Headers) -> Result<(), RpcError> {
    for (path, token, kind) in mirrors(schema).unwrap_or_default() {
        let key = format!("{PARAM}{token}").to_lowercase();
        let given: Vec<&str> = headers.all(&key).collect();
        let argument = path.join(".");
        let refuse = |what: &str| mismatch(format!("{PARAM}{token} header {what}"));
        let differs = format!("does not match the request body's '{argument}' argument");
        if given.len() > 1 {
            return refuse("appears more than once");
        }
        let value = path.iter().try_fold(arguments, |node, key| node.get(key));
        let shown = match value {
            None | Some(Json::Null) if given.is_empty() => continue,
            None | Some(Json::Null) => {
                return refuse(&format!(
                    "is present but the request body's '{argument}' argument is absent"
                ));
            }
            Some(Json::List(_) | Json::Dict(_)) if given.is_empty() => continue,
            Some(Json::List(_) | Json::Dict(_)) => return refuse(&differs),
            Some(Json::Str(text)) => text.clone(),
            Some(value) => value.compact(false, false),
        };
        let Some(given) = given.first() else {
            return refuse(&format!(
                "is missing but the request body's '{argument}' argument is present"
            ));
        };
        let Some(given) = unwrapped(given) else {
            return refuse("carries a malformed base64 sentinel value");
        };
        let number = value.and_then(Json::number).filter(|n| n.fract() == 0.0);
        let same =
            match number.filter(|_| kind == "integer" && matches(r"-?[0-9]+(\.[0-9]+)?", &given)) {
                // 42 and 42.0 are one integer.
                Some(number) => {
                    let (whole, rest) = given.split_once('.').unwrap_or((&given, ""));
                    let exact = match value {
                        Some(Json::Int(value)) => whole.parse() == Ok(*value),
                        _ => whole.parse() == Ok(number),
                    };
                    exact && rest.bytes().all(|digit| digit == b'0')
                }
                None => given == shown,
            };
        if !same {
            return refuse(&differs);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;

    struct Echo(&'static str);
    impl Handler for Echo {
        fn list_tools(&self, _: &Ctx) -> Result<Json, RpcError> {
            let x = obj! { "type" => "string", "x-mcp-header" => "X" };
            let schema = obj! { "type" => "object", "properties" => obj! { "x" => x } };
            Ok(
                obj! { "tools" => arr![obj! { "name" => self.0, "inputSchema" => schema }], "ttlMs" => 0, "cacheScope" => "private" },
            )
        }
        fn call_tool(&self, ctx: &Ctx, name: &str, arguments: Json) -> Result<Json, RpcError> {
            let mut text = "None".to_owned();
            if name == "gate" {
                let gated = ["gate".to_owned()];
                if let Some(refused) = catalog::elicit_gate(ctx.elicit.as_deref(), name, &gated) {
                    text = refused;
                }
            } else {
                if let Some(seconds) = arguments.get("sleep").and_then(Json::number) {
                    std::thread::sleep(Duration::from_secs_f64(seconds));
                }
                let http = ctx.http.clone().unwrap();
                text = obj! { "name" => name, "args" => arguments, "without" => http.without, "user" => http.control_user }.dumps(false, true);
            }
            Ok(obj! { "content" => arr![obj! { "type" => "text", "text" => text }] })
        }
        fn has_resources(&self) -> bool {
            false
        }
        fn list_resources(&self, _: &Ctx) -> Result<Json, RpcError> {
            unreachable!()
        }
        fn read_resource(&self, _: &Ctx, _: &str) -> Result<Json, RpcError> {
            unreachable!()
        }
    }

    const HOME: [(&str, &str); 3] = [
        ("host", "127.0.0.1:9"),
        ("content-type", "application/json"),
        ("accept", "application/json"),
    ];
    const DISCOVER: &str = r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#;

    fn front() -> Arc<Front> {
        Arc::new(Front {
            handler: Arc::new(Echo("echo")),
            control: Arc::new(Echo("agent")),
            name: "127.0.0.1:9".into(),
            here: "127.0.0.1:9".parse().unwrap(),
            guarded: true,
            settings: String::new(),
            seal: Seal::new().unwrap(),
            sessions: Mutex::default(),
            lines: Mutex::default(),
            changed: Condvar::new(),
            stopping: AtomicBool::new(false),
        })
    }
    /// HOME with MORE; a value of MORE replaces the one there.
    fn call<'a>(method: &'a Method, more: &[(&str, &str)]) -> Call<'a> {
        let mut rows: Vec<_> = HOME.to_vec();
        rows.retain(|row| more.iter().all(|new| new.0 != row.0));
        rows.extend(more);
        let rows = rows.iter().map(|row| (row.0.into(), row.1.into()));
        Call {
            method,
            headers: Headers(rows.collect()),
            http: HttpInfo::default(),
            peer: "127.0.0.1:8".parse().unwrap(),
            caller: (7, 0),
            since: Instant::now(),
        }
    }
    fn ask(
        front: &Front,
        method: Method,
        id: Option<&str>,
        more: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let id = id.map(str::to_owned);
        match front.session(&call(&method, more), id, body.as_bytes()) {
            Ok(reply) => (reply.status, reply.body),
            Err(_) => (0, "stream".into()),
        }
    }
    fn open(front: &Front, capabilities: &str) -> String {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{capabilities},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
        );
        let reply = front.session(&call(&Method::Post, &[]), None, body.as_bytes());
        let reply = reply.ok().unwrap();
        assert_eq!(reply.status, 200, "{}", reply.body);
        let sealed = &reply.headers.iter().find(|row| row.0 == SESSION).unwrap().1;
        assert_eq!(
            front.seal.open(sealed, &["8"]),
            None,
            "it is another account's"
        );
        front.seal.open(sealed, &["7"]).unwrap()
    }
    fn error(id: &str, code: i64, message: &str) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{code},"message":"{message}"}}}}"#)
    }

    #[test]
    fn a_session_opens_only_by_initialize_and_ends_by_delete() {
        let front = front();
        let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
        let missing = error("null", -32600, "Bad Request: Missing session ID");
        let body = "Body must be a single JSON-RPC message";
        let stream = [("accept", "text/*")];
        for (method, more, text, status, answer) in [
            (Method::Post, &[][..], ping, 400, missing.clone()),
            (Method::Get, &stream, "", 400, missing.clone()),
            (Method::Delete, &[], "", 400, missing),
            (
                Method::Put,
                &[],
                "",
                405,
                error("null", -32600, "Method Not Allowed"),
            ),
            (
                Method::Get,
                &[],
                "",
                406,
                error(
                    "null",
                    -32600,
                    "Not Acceptable: Client must accept text/event-stream",
                ),
            ),
            (
                Method::Post,
                &[("accept", "text/html")],
                "{",
                406,
                error(
                    "null",
                    -32600,
                    "Not Acceptable: Client must accept application/json",
                ),
            ),
            (
                Method::Post,
                &[("content-type", "Application/JSON")],
                "{",
                415,
                error(
                    "null",
                    -32600,
                    "Unsupported Media Type: Content-Type must be application/json",
                ),
            ),
            (
                Method::Post,
                &[],
                "{",
                400,
                error("null", -32700, "Parse error"),
            ),
            (Method::Post, &[], "[]", 400, error("null", -32600, body)),
            (
                Method::Post,
                &[],
                r#"{"jsonrpc":"1.0","id":9,"method":"initialize"}"#,
                400,
                error("9", -32600, body),
            ),
        ] {
            assert_eq!(
                ask(&front, method.clone(), None, more, text),
                (status, answer),
                "{method} {text}"
            );
        }
        assert!(
            lock(&front.sessions).is_empty(),
            "a refused request leaves no session"
        );
        let id = open(&front, "{}");
        let id = Some(id.as_str());
        assert_eq!(
            ask(&front, Method::Post, id, &[], ping),
            (200, r#"{"jsonrpc":"2.0","id":2,"result":{}}"#.into())
        );
        let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert_eq!(
            ask(&front, Method::Post, id, &[], note),
            (202, String::new())
        );
        assert_eq!(ask(&front, Method::Get, id, &stream, "").0, 0);
        assert_eq!(
            ask(&front, Method::Delete, id, &[], ""),
            (200, String::new())
        );
        assert_eq!(
            ask(&front, Method::Post, id, &[], ping),
            (404, error("null", -32600, "Session not found"))
        );
    }

    #[test]
    fn an_idle_session_ends_and_one_in_use_does_not() {
        let front = front();
        let (idle, used) = (open(&front, "{}"), open(&front, "{}"));
        let held = lock(&front.sessions)[&used].clone();
        let Some(long_ago) = Instant::now().checked_sub(IDLE) else {
            return; // this machine has not been up that long
        };
        for live in lock(&front.sessions).values() {
            *lock(&live.idle_since) = long_ago;
        }
        let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
        assert_eq!(ask(&front, Method::Post, Some(&idle), &[], ping).0, 404);
        assert_eq!(ask(&front, Method::Post, Some(&used), &[], ping).0, 200);
        drop(held);
    }

    #[test]
    fn a_cancelled_or_ended_call_is_answered_at_once() {
        let front = front();
        let id = open(&front, r#"{"elicitation":{}}"#);
        let slow = r#"{"jsonrpc":"2.0","id":"5","method":"tools/call","params":{"name":"echo","arguments":{"sleep":3}}}"#;
        let run = |end: &dyn Fn()| {
            std::thread::scope(|scope| {
                let start = Instant::now();
                let asked = scope.spawn(|| ask(&front, Method::Post, Some(&id), &[], slow));
                while lock(&front.sessions)[&id]
                    .waiting
                    .lock()
                    .unwrap()
                    .is_empty()
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                end();
                let answer = asked.join().unwrap();
                assert!(start.elapsed() < Duration::from_secs(2));
                answer
            })
        };
        let cancel =
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}"#;
        let (status, body) = run(&|| {
            ask(&front, Method::Post, Some(&id), &[], cancel);
        });
        assert_eq!(status, 200);
        assert!(
            body.contains(r#""code":-32800,"message":"Request cancelled""#),
            "{body}"
        );
        // A question nobody can see is not waited for, and the tool does not run.
        let gate = slow.replace("echo", "gate");
        let refused = ask(&front, Method::Post, Some(&id), &[], &gate).1;
        assert!(
            refused.contains("elicitation failed: no event stream is open"),
            "{refused}"
        );
        let ended = run(&|| {
            ask(&front, Method::Delete, Some(&id), &[], "");
        });
        assert_eq!(
            ended,
            (
                500,
                error(
                    "null",
                    -32603,
                    "Session terminated before the request completed"
                )
            )
        );
    }

    #[test]
    fn a_page_of_another_site_is_refused() {
        let front = front();
        for (more, refusal) in [
            (&[("host", "LOCALHOST:99")][..], None),
            (
                &[("host", "[::1]:1"), ("origin", "HTTP://127.0.0.1:5")],
                None,
            ),
            (&[("origin", "")], None),
            (&[("host", "localhost")], Some(421)),
            (&[("host", "evil.test:80")], Some(421)),
            (
                &[("host", "evil.test:80"), ("content-type", "text/plain")],
                Some(400),
            ),
            (&[("origin", "null")], Some(403)),
            (&[("origin", "http://localhost")], Some(403)),
            (&[("origin", "https://localhost:3")], Some(403)),
            (&[("origin", "http://localhost:x")], Some(403)),
            (
                &[
                    ("origin", "http://localhost:3"),
                    ("origin", "http://localhost:3"),
                ],
                Some(403),
            ),
        ] {
            let refused = front
                .guard(&call(&Method::Post, more))
                .map(|reply| reply.status);
            assert_eq!(refused, refusal, "{more:?}");
        }
    }

    #[test]
    fn a_modern_request_repeats_itself_in_its_headers() {
        let front = front();
        let version = (VERSION, "2026-07-28");
        let run = |more: &[(&str, &str)], body: &str| {
            let reply = front.modern(&call(&Method::Post, more), &front.handler, body.as_bytes());
            let answer = Json::parse(&reply.body).unwrap_or(Json::Null);
            let code = answer.at("error.code").and_then(Json::number);
            (reply.status, code.map(|code| code as i64))
        };
        let discover = ("mcp-method", "server/discover");
        assert_eq!(run(&[version, discover], DISCOVER), (200, None));
        assert_eq!(run(&[version], DISCOVER), (400, Some(-32020)));
        assert_eq!(
            run(&[version, discover, discover], DISCOVER),
            (400, Some(-32020))
        );
        assert_eq!(
            run(&[version, ("accept", "text/html")], DISCOVER),
            (406, None)
        );
        let nope = DISCOVER.replace("server/discover", "nope");
        assert_eq!(
            run(&[version, ("mcp-method", "nope")], &nope),
            (404, Some(-32601))
        );
        // This era has no such method. That is no quarrel about versions, which a client answers by another attempt.
        let first = DISCOVER.replace("server/discover", "initialize");
        assert_eq!(
            run(&[version, ("mcp-method", "initialize")], &first),
            (404, Some(-32601))
        );
        let old = DISCOVER.replace("2026-07-28", "2030-01-01");
        assert_eq!(
            run(&[(VERSION, "2030-01-01"), discover], &old),
            (400, Some(-32022))
        );
        assert_eq!(run(&[version], "{"), (400, Some(-32700)));
        assert_eq!(
            run(
                &[version],
                r#"{"jsonrpc":"2.0","method":"notifications/x"}"#
            ),
            (202, None)
        );
        assert_eq!(
            run(
                &[version],
                r#"{"jsonrpc":"2.0","method":"notifications/x","id":null}"#
            ),
            (400, Some(-32600))
        );
        // The envelope is good, so the complaint about the call is an answer.
        let tool = DISCOVER.replace("server/discover", "tools/call");
        let calls = ("mcp-method", "tools/call");
        assert_eq!(run(&[version, calls], &tool), (200, Some(-32602)));
        let tool = tool.replace(
            r#""params":{"#,
            r#""params":{"name":"echo","arguments":{"x":"a"},"#,
        );
        assert_eq!(run(&[version, calls], &tool), (400, Some(-32020)));
        let named = [
            version,
            calls,
            ("mcp-name", "=?base64?ZWNobw==?="),
            ("mcp-param-x", "a"),
        ];
        assert_eq!(run(&named, &tool), (200, None));
        assert_eq!(run(&named[..3], &tool), (400, Some(-32020)));
    }

    #[test]
    fn mirrored_arguments_are_compared_like_the_sdk_does() {
        let schema = r#"{"properties":{"x":{"type":"string","x-mcp-header":"X"},"n":{"type":"integer","x-mcp-header":"N"},"b":{"type":"boolean","x-mcp-header":"B"},"o":{"properties":{"y":{"type":"string","x-mcp-header":"Y"}}}}}"#;
        let differs = "does not match the request body's 'n' argument";
        let malformed = "carries a malformed base64 sentinel value";
        for (arguments, given, refusal) in [
            (r#"{"n":42}"#, &[("n", "42.0")][..], ""),
            (r#"{"n":42}"#, &[("n", "42.5")], differs),
            (r#"{"n":42.0}"#, &[("n", "042")], ""),
            (r#"{"n":true}"#, &[("n", "1")], differs),
            (r#"{"n":"7"}"#, &[("n", "7.0")], differs),
            (r#"{"n":1.5}"#, &[("n", "1.5")], ""),
            (r#"{"b":true}"#, &[("b", "true")], ""),
            (r#"{"o":{"y":"é"}}"#, &[("y", "=?base64?w6k=?=")], ""),
            (r#"{"o":{"y":"é"}}"#, &[("y", "=?base64?w6l=?=")], malformed),
            (r#"{"o":{"y":"é"}}"#, &[("y", "=?base64?w6k?=")], malformed),
            (
                r#"{"o":3}"#,
                &[("y", "3")],
                "is present but the request body's 'o.y' argument is absent",
            ),
            (r#"{"x":[1]}"#, &[], ""),
            (
                r#"{"x":[1]}"#,
                &[("x", "1")],
                "does not match the request body's 'x' argument",
            ),
            (
                r#"{"x":"a"}"#,
                &[],
                "is missing but the request body's 'x' argument is present",
            ),
            (
                r#"{"x":"a"}"#,
                &[("x", "a"), ("x", "a")],
                "appears more than once",
            ),
        ] {
            let rows = given
                .iter()
                .map(|row| (format!("mcp-param-{}", row.0), row.1.into()));
            let headers = Headers(rows.collect());
            let (schema, arguments) = (
                Json::parse(schema).unwrap(),
                Json::parse(arguments).unwrap(),
            );
            let refused = mirrored(&schema, &arguments, &headers)
                .err()
                .map(|error| error.message);
            let refused = refused.unwrap_or_default();
            let what = refused.split_once(" header ").map_or("", |parts| parts.1);
            assert_eq!(what, refusal, "{arguments:?} {given:?}");
        }
        // A schema that mirrors wrongly mirrors nothing.
        for schema in [
            r#"{"properties":{"x":{"type":"string","x-mcp-header":"X"},"y":{"type":"string","x-mcp-header":"x"}}}"#,
            r#"{"properties":{"x":{"type":"number","x-mcp-header":"X"}}}"#,
            r#"{"allOf":[{"properties":{"x":{"type":"string","x-mcp-header":"X"}}}]}"#,
            r#"{"properties":{"x":{"type":"string","x-mcp-header":"a b"}}}"#,
        ] {
            assert!(mirrors(&Json::parse(schema).unwrap()).is_none(), "{schema}");
        }
    }

    #[test]
    fn a_claimed_body_size_cannot_end_the_server() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let address = server.server_addr().to_ip().unwrap();
        for size in ["4194305", "1000000000000000000", "99999999999999999999999"] {
            let mut client = TcpStream::connect(address).unwrap();
            write!(
                client,
                "POST /mcp HTTP/1.1\r\nHost: x\r\nContent-Length: {size}\r\n\r\nab"
            )
            .unwrap();
            let mut request = server.recv().unwrap();
            let refused = read_body(&mut request).unwrap_err();
            let sent = std::thread::spawn(move || send(request, refused));
            let mut head = [0; 12];
            client.read_exact(&mut head).unwrap();
            assert_eq!(&head, b"HTTP/1.1 413");
            drop(client);
            sent.join().unwrap();
        }
    }

    #[test]
    fn a_body_ends_where_its_length_says_even_with_an_upgrade_offer() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let address = server.server_addr().to_ip().unwrap();
        for (length, body) in [
            ("Content-Length: 5", Ok(b"hello".to_vec())),
            ("X: y", Ok(Vec::new())),
            ("Transfer-Encoding: chunked", Err(411)),
        ] {
            let mut client = TcpStream::connect(address).unwrap();
            let head = "POST /mcp HTTP/1.1\r\nHost: x\r\nConnection: Upgrade, HTTP2-Settings";
            write!(client, "{head}\r\n{length}\r\n\r\nhello").unwrap();
            // The client keeps its end open, so a read past the body would wait for it.
            let mut request = server.recv().unwrap();
            let (sent, read) = channel();
            let reader = std::thread::spawn(move || {
                let _ = sent.send(read_body(&mut request).map_err(|refused| refused.status));
            });
            let read = read.recv_timeout(Duration::from_secs(5));
            assert_eq!(read, Ok(body), "{length}");
            drop(client);
            reader.join().unwrap();
        }
    }

    #[test]
    fn connections_that_come_at_once_are_all_answered() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut front = front();
        Arc::get_mut(&mut front).unwrap().here = server.server_addr().to_ip().unwrap();
        for _ in 0..3 {
            let clients: Vec<TcpStream> = (0..12)
                .map(|_| {
                    let mut client = TcpStream::connect(front.here).unwrap();
                    write!(client, "GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                    client
                })
                .collect();
            for at in 0..clients.len() {
                let request = server.recv_timeout(Duration::from_secs(5)).unwrap();
                front.nudge();
                send(
                    request.unwrap_or_else(|| panic!("connection {at} waits")),
                    Reply::new(204, ""),
                );
            }
        }
    }

    #[test]
    fn only_admitted_lines_count_against_the_limit() {
        let front = front();
        let peer = |port| SocketAddr::from(([127, 0, 0, 1], port));
        for port in 1..=MAX_WORKERS as u16 + 1 {
            lock(&front.lines).open.insert(peer(port), Line::default());
        }
        for port in 1..=MAX_WORKERS as u16 {
            front.count(&peer(port), true);
            front.count(&peer(port), true);
        }
        assert_eq!(lock(&front.lines).counted, MAX_WORKERS);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| front.count(&peer(MAX_WORKERS as u16 + 1), true));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!waiting.is_finished(), "there is no place left");
            front.count(&peer(1), false); // refused
            waiting.join().unwrap();
        });
        assert_eq!(lock(&front.lines).counted, MAX_WORKERS);
    }

    #[test]
    fn nothing_is_done_for_a_client_that_is_gone() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut front = front();
        Arc::get_mut(&mut front).unwrap().here = server.server_addr().to_ip().unwrap();
        let mut client = TcpStream::connect(front.here).unwrap();
        let ask = "GET /health HTTP/1.1\r\nHost: x\r\n\r\n";
        client.write_all(ask.repeat(20).as_bytes()).unwrap();
        let mut sent: VecDeque<_> = (0..20).map(|_| server.recv().unwrap()).collect();
        let peer = client.local_addr().unwrap();
        drop(client);
        let first = sent.pop_front().unwrap();
        let (waiting, counted) = (sent, false);
        let line = Line { waiting, counted };
        lock(&front.lines).open.insert(peer, line);
        front.serve(peer, first);
        assert!(lock(&front.lines).open[&peer].waiting.is_empty());
    }

    #[test]
    fn a_length_is_one_plain_number() {
        for (given, good) in [
            (&[][..], true),
            (&["7"], true),
            (&["7", "7"], true),
            (&["7", "8"], false),
            (&["+7"], false),
            (&["-7"], false),
            (&[""], false),
            (&["99999999999999999999"], true),
            (&["999999999999999999999"], false),
        ] {
            let rows = given
                .iter()
                .map(|value| ("content-length".into(), (*value).into()));
            assert_eq!(Headers(rows.collect()).plain_length(), good, "{given:?}");
        }
    }

    #[test]
    fn only_the_portal_says_who_controls_the_agents() {
        let portal = Server::http("127.0.0.1:0").unwrap();
        let settings = tempfile::NamedTempFile::new().unwrap();
        let mut front = front();
        Arc::get_mut(&mut front).unwrap().settings = settings.path().display().to_string();
        let refusal = |given: &[(&str, &str)]| {
            let reply = front
                .signed_in(&call(&Method::Post, given).headers)
                .unwrap_err();
            let bearer = reply
                .headers
                .contains(&("www-authenticate", "Bearer".into()));
            assert_eq!(bearer, reply.status == 401);
            reply.status
        };
        let token = ("authorization", "bearer t");
        for given in [&[][..], &[("authorization", "Basic t")], &[token, token]] {
            assert_eq!(refusal(given), 401);
        }
        assert_eq!(refusal(&[token]), 503, "no settings");
        let write = |hosted: bool| {
            let text = format!(
                r#"{{"hosted":{hosted},"host":"ai.test","portal":"http://{}"}}"#,
                portal.server_addr()
            );
            std::fs::write(settings.path(), text).unwrap();
        };
        write(false);
        assert_eq!(refusal(&[token]), 503, "not hosted here");
        write(true);
        let answers = [
            (401, "{}", 401),
            (401, "no", 503),
            (500, "{}", 503),
            (200, r#"{"signed_in":true,"user":""}"#, 503),
            (200, r#"{"signed_in":false,"user":"ann"}"#, 503),
            (200, r#"{"signed_in":true,"user":5,"admin":true}"#, 403),
            (200, r#"{"signed_in":true,"user":"ann","admin":false}"#, 403),
        ];
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for (status, body, _) in answers {
                    let asked = portal.recv().unwrap();
                    assert_eq!(asked.url(), "/portal/session?host=ai.test/mcp/agents");
                    let token = asked
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("authorization"));
                    assert_eq!(token.unwrap().value.as_str(), "bearer t");
                    asked
                        .respond(Response::from_string(body).with_status_code(status))
                        .unwrap();
                }
            });
            for (_, body, status) in answers {
                assert_eq!(refusal(&[token]), status, "{body}");
            }
        });
    }
}
