// AI-hint: Resumable Portal web terminals ([portal.terminal]): a dropped browser connection parks its ttyd session, and the same signed-in page attaches to it again.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_term.py, src/mios-rs/mios-agent-pipe/src/routing/portal.rs, src/mios-rs/mios-agent-pipe/src/routing/portal_proxy.rs
//! ttyd starts one process per websocket and ends it with that websocket. A signed-in page's ttyd connection therefore
//! stays open for `park_s` after the browser left, and its output is kept for the page's return. A reattach needs the
//! identity that opened the session and its token; a connection without an identity never gets a token.
//!
//! A frame that starts with "9" is MiOS's own and never reaches ttyd: alone it is a heartbeat, with JSON a message to
//! the page: `{"session", "resumed", "overflow"}` once per connection, `{"ended": true}` when the process is gone.
use crate::{
    app::{App, Part},
    auth, ctx, py,
    routing::{portal, portal_person, portal_proxy},
};
use axum::{
    body::Bytes,
    extract::ws::{CloseFrame, Message, WebSocket},
    http::{header::COOKIE, request::Parts},
};
use base64::{prelude::BASE64_URL_SAFE_NO_PAD, Engine};
use futures_util::{
    future::BoxFuture,
    stream::{SplitSink, SplitStream},
    SinkExt, Stream, StreamExt,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    net::UnixStream,
    sync::watch,
    time::{sleep, timeout, Instant},
};
use tokio_tungstenite::{tungstenite, WebSocketStream};

/// Never a ttyd command byte, in either direction.
const MIOS_FRAME: u8 = b'9';
/// ttyd starts its process on this frame; a resumed process already runs.
const TTYD_INIT: u8 = b'{';
/// Close code of a connection that another reattach took over.
const REPLACED: u16 = 4000;
/// How often ttyd is pinged, and how long it has to answer.
const TTYD_PING: (Duration, Duration) = (Duration::from_secs(20), Duration::from_secs(20));

/// [portal.terminal], validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub heartbeat_s: u64,
    pub dead_after_s: u64,
    pub park_s: u64,
    pub replay_bytes: usize,
    pub max_parked: usize,
    pub reconnect_min_ms: u64,
    pub reconnect_max_ms: u64,
    pub redraw_ms: u64,
    pub ws_ping_interval_s: u64,
    pub ws_ping_timeout_s: u64,
}

/// The open websocket to a ttyd on its private socket.
pub type Upstream = WebSocketStream<UnixStream>;

/// The timers must nest: heartbeats below every idle timer, and a dead connection noticed before the park ends.
fn settings(merged: &Value) -> Result<Settings, String> {
    let table = &merged["portal"]["terminal"];
    if !table.is_object() {
        return Err("[portal.terminal] is missing".into());
    }
    let read = |key: &str| {
        table[key]
            .as_i64()
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| format!("[portal.terminal].{key} must be a positive integer"))
    };
    let size = |key: &str| read(key).map(|value| usize::try_from(value).unwrap_or(usize::MAX));
    let s = Settings {
        heartbeat_s: read("heartbeat_s")?,
        dead_after_s: read("dead_after_s")?,
        park_s: read("park_s")?,
        replay_bytes: size("replay_bytes")?,
        max_parked: size("max_parked")?,
        reconnect_min_ms: read("reconnect_min_ms")?,
        reconnect_max_ms: read("reconnect_max_ms")?,
        redraw_ms: read("redraw_ms")?,
        ws_ping_interval_s: read("ws_ping_interval_s")?,
        ws_ping_timeout_s: read("ws_ping_timeout_s")?,
    };
    let noticed = s
        .dead_after_s
        .saturating_add(s.ws_ping_interval_s)
        .saturating_add(s.ws_ping_timeout_s);
    let why = if s.dead_after_s <= s.heartbeat_s.saturating_mul(2) {
        "dead_after_s must exceed two heartbeats"
    } else if s.heartbeat_s >= s.ws_ping_interval_s {
        "heartbeat_s must be below ws_ping_interval_s"
    } else if s.park_s <= noticed {
        "park_s must outlast the time either side needs to notice a dead connection"
    } else if s.reconnect_max_ms < s.reconnect_min_ms
        || s.reconnect_max_ms > s.park_s.saturating_mul(1000)
    {
        "reconnect_max_ms must be within reconnect_min_ms and park_s"
    } else {
        return Ok(s);
    };
    Err(format!("[portal.terminal].{why}"))
}

/// [portal.terminal] of the merged configuration, or None with a warning when it is missing or its timers do not nest.
pub fn settings_or_none(merged: &Value) -> Option<Settings> {
    settings(merged)
        .inspect_err(|why| {
            crate::warning!("portal terminal: resumable sessions off -- {why}");
        })
        .ok()
}

/// Who the Portal signed this connection in as, or None: "tailnet:" and the username when `auth::Scope` says the gate
/// signed it in, else the user of a valid `portal::PORTAL_COOKIE`.
pub fn identity(app: &Arc<App>, request: &Parts) -> Option<String> {
    let scope = auth::scope(request);
    if scope.signed_in {
        return Some(format!(
            "tailnet:{}",
            scope.username.as_deref().unwrap_or_default()
        ));
    }
    let token = cookie(request, portal::PORTAL_COOKIE)?;
    if !portal::portal_token_ok(app, Some(&token)) {
        return None;
    }
    cookie_user(&token).map(|user| format!("cookie:{user}"))
}

/// The user named in a token that `portal_token_ok` accepted.
fn cookie_user(token: &str) -> Option<String> {
    let body = token.split('.').next()?.trim_end_matches('=');
    let text = String::from_utf8(BASE64_URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
    text.split('|').next().map(str::to_owned)
}

/// The last cookie of this name.
pub(super) fn cookie(request: &Parts, name: &str) -> Option<String> {
    let lines = request.headers.get_all(COOKIE).iter();
    let lines: Vec<_> = lines.map(portal_person::latin1).collect();
    let mut pairs = lines
        .iter()
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.split_once('='));
    let (_, value) = pairs.rfind(|(key, _)| key.trim() == name)?;
    Some(value.trim().trim_matches('"').to_owned())
}

/// The `resume` value of the websocket's query string ("" asks for a new resumable terminal), None when absent.
pub fn resume_of(query: &str) -> Option<String> {
    let url = reqwest::Url::parse(&format!("ws://localhost/?{query}")).ok()?;
    let found = url.query_pairs().find(|(key, _)| key == "resume")?;
    Some(found.1.into_owned())
}

/// What the terminal page needs, in milliseconds; None: the page does not reconnect.
pub fn page_config(settings: Option<&Settings>) -> Option<Value> {
    settings.map(|s| {
        json!({"heartbeat_ms": s.heartbeat_s.saturating_mul(1000), "dead_ms": s.dead_after_s.saturating_mul(1000),
               "retry_min_ms": s.reconnect_min_ms, "retry_max_ms": s.reconnect_max_ms, "redraw_ms": s.redraw_ms})
    })
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

type Browser = SplitSink<WebSocket, Message>;

/// One ttyd connection, attached to at most one browser at a time.
struct Session {
    /// "" without an identity: such a session cannot be resumed.
    token: String,
    identity: Option<String>,
    port: u16,
    settings: Settings,
    upstream: tokio::sync::Mutex<SplitSink<Upstream, tungstenite::Message>>,
    screen: tokio::sync::Mutex<Screen>,
    /// Since when no browser is attached. It changes only while `screen` is locked.
    parked_at: Mutex<Option<Instant>>,
    ended: watch::Sender<bool>,
    reaper: Mutex<Option<ctx::Owned<()>>>,
}

/// The browser a session is attached to, and the output kept while there is none.
#[derive(Default)]
struct Screen {
    client: Option<(u64, Browser)>,
    clients: u64,
    buffer: VecDeque<Bytes>,
    buffered: usize,
    overflow: bool,
}

impl Screen {
    fn keep(&mut self, data: Bytes, limit: usize) {
        self.buffered += data.len();
        self.buffer.push_back(data);
        while self.buffered > limit {
            let Some(oldest) = self.buffer.pop_front() else {
                return;
            };
            self.buffered -= oldest.len();
            self.overflow = true;
        }
    }
}

impl Session {
    fn heartbeat(&self) -> Duration {
        Duration::from_secs(self.settings.heartbeat_s)
    }

    fn has_ended(&self) -> bool {
        *self.ended.borrow()
    }

    /// Bounded: a half-open browser whose buffers are full must not hold the session.
    async fn deliver(&self, browser: &mut Browser, message: Message) -> bool {
        matches!(
            timeout(self.heartbeat(), browser.send(message)).await,
            Ok(Ok(()))
        )
    }

    /// Send to browser `id`; false when it is gone or replaced.
    async fn send_to(&self, id: u64, message: Message) -> bool {
        match &mut self.screen.lock().await.client {
            Some((have, browser)) if *have == id => self.deliver(browser, message).await,
            _ => false,
        }
    }

    /// Make this the session's browser, after the hello and the output it missed. Returns its number and the
    /// connection it replaced.
    async fn attach(&self, mut browser: Browser, resumed: bool) -> (u64, Option<Browser>) {
        let mut screen = self.screen.lock().await;
        let replaced = screen.client.take().map(|(_, old)| old);
        *held(&self.parked_at) = None;
        screen.clients += 1;
        let id = screen.clients;
        let hello = py::dumps(
            &json!({"overflow": resumed && screen.overflow, "resumed": resumed, "session": self.token}),
        );
        let mut sent = self.deliver(&mut browser, mios_frame(&hello)).await;
        while sent {
            let Some(data) = screen.buffer.pop_front() else {
                break;
            };
            screen.buffered -= data.len();
            sent = self.deliver(&mut browser, Message::Binary(data)).await;
        }
        screen.overflow = false;
        if sent {
            screen.client = Some((id, browser));
        }
        (id, replaced)
    }

    async fn show(&self, data: Bytes) {
        let mut screen = self.screen.lock().await;
        if let Some((_, browser)) = &mut screen.client {
            if self.deliver(browser, Message::Binary(data.clone())).await {
                return;
            }
            screen.client = None;
            *held(&self.parked_at) = Some(Instant::now());
        }
        screen.keep(data, self.settings.replay_bytes);
    }

    async fn to_upstream(&self, message: tungstenite::Message) -> bool {
        self.upstream.lock().await.send(message).await.is_ok()
    }
}

fn mios_frame(json: &str) -> Message {
    Message::Binary(format!("{}{json}", char::from(MIOS_FRAME)).into())
}

/// The parked and attached sessions, by token.
#[derive(Default)]
struct Terminals(Mutex<HashMap<String, Arc<Session>>>);

impl Part for Terminals {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl Terminals {
    fn claim(&self, token: &str, identity: Option<&str>, port: u16) -> Option<Arc<Session>> {
        let identity = identity?;
        let session = held(&self.0).get(token)?.clone();
        let theirs = session.identity.as_deref()?;
        (!session.has_ended() && session.port == port && portal::cteq(theirs, identity))
            .then_some(session)
    }

    /// A new session, whose output is read from now on.
    fn open(
        self: &Arc<Self>,
        identity: Option<String>,
        port: u16,
        upstream: Upstream,
        settings: Settings,
    ) -> Arc<Session> {
        let (to, from) = upstream.split();
        let token = match identity {
            Some(_) => BASE64_URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()),
            None => String::new(),
        };
        let session = Arc::new(Session {
            token,
            identity,
            port,
            settings,
            upstream: tokio::sync::Mutex::new(to),
            screen: tokio::sync::Mutex::default(),
            parked_at: Mutex::default(),
            ended: watch::Sender::new(false),
            reaper: Mutex::default(),
        });
        if !session.token.is_empty() {
            held(&self.0).insert(session.token.clone(), session.clone());
        }
        ctx::spawn(pump(session.clone(), from, self.clone()));
        session
    }

    async fn end(&self, session: &Session) {
        held(&self.0).remove(&session.token);
        // ttyd answers by closing, which ends `pump`; one that does not answer in time is dropped.
        let mut ended = session.ended.subscribe();
        let close = async {
            let normal = tungstenite::protocol::CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::Normal,
                reason: "".into(),
            };
            let bye = tungstenite::Message::Close(Some(normal));
            session.to_upstream(bye).await;
            let _ = ended.wait_for(|ended| *ended).await;
        };
        let _ = timeout(session.heartbeat(), close).await;
        session.ended.send_replace(true);
    }

    /// End the session unless a browser attaches within `park_s`.
    fn park(self: &Arc<Self>, session: &Arc<Session>, since: Instant) {
        let (registry, weak) = (self.clone(), Arc::downgrade(session));
        let limit = Duration::from_secs(session.settings.park_s);
        let reaper = ctx::spawn_owned(async move {
            sleep(limit).await;
            let Some(session) = weak.upgrade() else {
                return;
            };
            let unused = {
                let screen = session.screen.lock().await;
                screen.client.is_none() && *held(&session.parked_at) == Some(since)
            };
            if unused {
                crate::info!(
                    "portal terminal :{} parked past [portal.terminal].park_s; ending it",
                    session.port
                );
                registry.end(&session).await;
            }
        });
        *held(&session.reaper) = Some(reaper);
    }

    /// At most `max_parked` parked sessions per identity and port: the oldest end first.
    async fn trim(&self, session: &Session) {
        let mut waiting: Vec<_> = held(&self.0)
            .values()
            .filter(|s| s.identity == session.identity && s.port == session.port && !s.has_ended())
            .filter_map(|s| Some(((*held(&s.parked_at))?, s.clone())))
            .collect();
        waiting.sort_by_key(|(since, _)| *since);
        let extra = waiting.len().saturating_sub(session.settings.max_parked);
        for (_, oldest) in &waiting[..extra] {
            self.end(oldest).await;
        }
    }
}

/// The next frame, or why it is none. None when the connection ended, or stayed silent for the ping interval and then
/// for the ping's own time limit.
async fn next_frame<S, M, E>(
    from: &mut S,
    (every, limit): (Duration, Duration),
    ping: impl Future<Output = bool>,
) -> Option<Result<M, E>>
where
    S: Stream<Item = Result<M, E>> + Unpin,
{
    if let Ok(got) = timeout(every, from.next()).await {
        return got;
    }
    let answer = async {
        if !ping.await {
            return None;
        }
        from.next().await
    };
    timeout(limit, answer).await.ok().flatten()
}

async fn pump(session: Arc<Session>, mut from: SplitStream<Upstream>, registry: Arc<Terminals>) {
    use tungstenite::Message as Frame;
    let mut ended = session.ended.subscribe();
    loop {
        let ping = session.to_upstream(Frame::Ping(Bytes::new()));
        let frame = tokio::select! {
            frame = next_frame(&mut from, TTYD_PING, ping) => frame,
            _ = ended.wait_for(|ended| *ended) => None,
        };
        match frame {
            Some(Ok(Frame::Binary(data))) => session.show(data).await,
            Some(Ok(Frame::Text(text))) => session.show(text.into()).await,
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break,
        }
    }
    session.ended.send_replace(true);
    held(&registry.0).remove(&session.token);
    held(&session.reaper).take();
}

/// Passes the browser's frames on until it leaves. Some: it broke the protocol or a limit, and is told so with this code.
async fn from_browser(
    from: &mut SplitStream<WebSocket>,
    session: &Session,
    id: u64,
    resumed: bool,
) -> Option<u16> {
    let s = &session.settings;
    let beat = (
        Duration::from_secs(s.ws_ping_interval_s),
        Duration::from_secs(s.ws_ping_timeout_s),
    );
    loop {
        let ping = session.send_to(id, Message::Ping(Bytes::new()));
        let data = match next_frame(from, beat, ping).await? {
            Ok(Message::Binary(data)) => data,
            Ok(Message::Text(text)) => text.into(),
            // After a close frame the next read answers it and then finds the end.
            Ok(_) => continue,
            Err(why) => return portal_proxy::browser_fault(&why),
        };
        match data.first() {
            None | Some(&MIOS_FRAME) => continue,
            Some(&TTYD_INIT) if resumed => continue,
            _ => {}
        }
        if !session
            .to_upstream(tungstenite::Message::Binary(data))
            .await
        {
            return None;
        }
    }
}

async fn beat(session: &Session, id: u64) {
    let frame = Message::Binary(Bytes::from_static(&[MIOS_FRAME]));
    loop {
        sleep(session.heartbeat()).await;
        if !session.send_to(id, frame.clone()).await {
            return;
        }
    }
}

fn close(code: u16) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: "".into(),
    }))
}

/// Send these last frames and give the browser a moment to close its side.
async fn say_goodbye(
    mut to: Browser,
    mut from: SplitStream<WebSocket>,
    last: Vec<Message>,
    limit: Duration,
) {
    let goodbye = async {
        for message in last {
            if to.send(message).await.is_err() {
                return;
            }
        }
        while let Some(Ok(_)) = from.next().await {}
    };
    let _ = timeout(limit, goodbye).await;
}

/// Serve one browser connection that asked for a resumable terminal. The caller has accepted `ws` with the
/// subprotocol "tty"; `connect` is awaited only when no parked session is taken over. A sign-out reaches this as a failed
/// read or write of `ws` (`auth::Scope::cut`).
pub fn serve<'a>(
    app: &'a Arc<App>,
    ws: WebSocket,
    port: u16,
    identity: Option<String>,
    resume: String,
    connect: BoxFuture<'a, Result<Upstream, String>>,
    settings: Settings,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let registry = app.part::<Terminals>();
        let (to, mut from) = ws.split();
        let claimed = registry.claim(&resume, identity.as_deref(), port);
        let resumed = claimed.is_some();
        let session = match claimed {
            Some(session) => session,
            None => match connect.await {
                Ok(upstream) => registry.open(identity, port, upstream, settings),
                Err(why) => {
                    crate::warning!("portal term proxy: terminal :{port} connect failed -- {why}");
                    let limit = Duration::from_secs(settings.heartbeat_s);
                    return say_goodbye(to, from, vec![close(1011)], limit).await;
                }
            },
        };
        let (id, replaced) = session.attach(to, resumed).await;
        if let Some(mut old) = replaced {
            session.deliver(&mut old, close(REPLACED)).await;
        }
        let mut ended = session.ended.subscribe();
        let refused = tokio::select! {
            refused = from_browser(&mut from, &session, id, resumed) => refused,
            _ = beat(&session, id) => None,
            _ = ended.wait_for(|ended| *ended) => None,
        };
        let mut screen = session.screen.lock().await;
        let mine = screen.client.as_ref().is_none_or(|(have, _)| *have == id);
        let browser = if mine { screen.client.take() } else { None };
        if session.has_ended() {
            drop(screen);
            if let Some((_, to)) = browser {
                let last = vec![mios_frame(r#"{"ended": true}"#), close(1000)];
                say_goodbye(to, from, last, session.heartbeat()).await;
            }
            return;
        }
        if !mine {
            return; // another connection took this session over
        }
        let since = Instant::now();
        *held(&session.parked_at) = Some(since);
        let resumable = !session.token.is_empty();
        if resumable {
            // Still under the lock, so that the reaper of the last one to leave is the one that stays.
            registry.park(&session, since);
        }
        drop(screen);
        let tell = async {
            if let (Some(code), Some((_, to))) = (refused, browser) {
                say_goodbye(to, from, vec![close(code)], session.heartbeat()).await;
            }
        };
        let leave = async {
            match resumable {
                true => registry.trim(&session).await,
                false => registry.end(&session).await,
            }
        };
        tokio::join!(tell, leave);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Query, WebSocketUpgrade},
        routing::get,
        Router,
    };
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use tokio::{net::TcpStream, sync::mpsc};
    use tungstenite::{protocol::Role, Message as Frame};

    const INIT: &[u8] = br#"{"AuthToken":"","columns":80,"rows":20}"#;

    fn vendor() -> Value {
        json!({"portal": {"terminal": {
            "heartbeat_s": 11, "dead_after_s": 35, "park_s": 1800, "replay_bytes": 262144, "max_parked": 3,
            "reconnect_min_ms": 400, "reconnect_max_ms": 16000, "redraw_ms": 350,
            "ws_ping_interval_s": 20, "ws_ping_timeout_s": 20}}})
    }

    #[test]
    fn timers_must_nest() {
        let s = settings(&vendor()).unwrap();
        assert_eq!(
            page_config(Some(&s)).unwrap(),
            json!({"heartbeat_ms": 11000, "dead_ms": 35000, "retry_min_ms": 400, "retry_max_ms": 16000, "redraw_ms": 350})
        );
        assert_eq!(page_config(None), None);
        for (key, value) in [
            ("ws_ping_interval_s", json!(11)),
            ("dead_after_s", json!(22)),
            ("park_s", json!(35)),
            ("reconnect_max_ms", json!(399)),
            ("heartbeat_s", json!("11")),
            ("heartbeat_s", json!(11.0)),
            ("heartbeat_s", json!(null)),
            ("park_s", json!(0)),
            ("park_s", json!(-5)),
            ("max_parked", json!(true)),
        ] {
            let mut merged = vendor();
            merged["portal"]["terminal"][key] = value.clone();
            assert_eq!(settings_or_none(&merged), None, "{key} = {value}");
        }
        assert_eq!(settings_or_none(&json!({})), None);
    }

    #[test]
    fn what_the_page_asks_for() {
        assert_eq!(resume_of("a=1"), None);
        assert_eq!(resume_of("resume="), Some(String::new()));
        assert_eq!(
            resume_of("a=1&resume=x%2Dy+z&resume=2").as_deref(),
            Some("x-y z")
        );
    }

    fn request(cookies: &str, scope: Option<auth::Scope>) -> Parts {
        let mut request = axum::http::Request::get("/").header("cookie", cookies);
        if let Some(scope) = scope {
            request = request.extension(scope);
        }
        request.body(()).unwrap().into_parts().0
    }

    #[test]
    fn identity_comes_only_from_a_valid_sign_in() {
        let gate = auth::Scope {
            signed_in: true,
            username: Some("kim".into()),
            ..auth::Scope::default()
        };
        let app = App::for_test("", &[]);
        let signed_in = request("", Some(gate));
        assert_eq!(identity(&app, &signed_in).as_deref(), Some("tailnet:kim"));
        assert_eq!(identity(&app, &request("a=1", None)), None);
        let line = request("mios_portal=old; a=\"1\"; mios_portal = new", None);
        assert_eq!(cookie(&line, "mios_portal").as_deref(), Some("new"));
        // base64url("ann|1700000000")
        assert_eq!(
            cookie_user("YW5ufDE3MDAwMDAwMDA.sig").as_deref(),
            Some("ann")
        );
        assert_eq!(cookie_user("***.sig"), None);
    }

    #[test]
    fn a_portal_cookie_names_its_user_until_it_expires() {
        let app = App::for_test("", &[]);
        let ask = |token: String| identity(&app, &request(&format!("mios_portal={token}"), None));
        let token = portal::portal_make_token(&app, "ann", Some(60));
        assert_eq!(ask(token.clone()).as_deref(), Some("cookie:ann"));
        assert_eq!(ask(token + "x"), None);
        assert_eq!(ask(portal::portal_make_token(&app, "ann", Some(-5))), None);
    }

    #[test]
    fn kept_output_drops_the_oldest_past_the_limit() {
        let mut screen = Screen::default();
        for text in ["0aa", "0bb", "0cc"] {
            screen.keep(Bytes::from_static(text.as_bytes()), 6);
        }
        assert_eq!(screen.buffer, ["0bb", "0cc"]);
        assert_eq!((screen.buffered, screen.overflow), (6, true));
        screen.keep(Bytes::from_static(b"0123456"), 6);
        assert_eq!((screen.buffer.len(), screen.buffered), (0, 0));
    }

    /// ttyd's end of one connection.
    struct Ttyd {
        seen: Arc<Mutex<Vec<Vec<u8>>>>,
        say: mpsc::UnboundedSender<Frame>,
        closed: Arc<AtomicBool>,
    }

    fn ttyd(socket: UnixStream) -> Ttyd {
        let (say, mut out) = mpsc::unbounded_channel::<Frame>();
        let (seen, closed) = (
            Arc::<Mutex<Vec<Vec<u8>>>>::default(),
            Arc::<AtomicBool>::default(),
        );
        let (saw, gone) = (seen.clone(), closed.clone());
        tokio::spawn(async move {
            let mut ws = WebSocketStream::from_raw_socket(socket, Role::Server, None).await;
            loop {
                tokio::select! {
                    frame = out.recv() => match frame {
                        Some(frame) => ws.send(frame).await.unwrap(),
                        None => break,
                    },
                    got = ws.next() => match got {
                        Some(Ok(Frame::Binary(data))) => held(&saw).push(data.to_vec()),
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
            gone.store(true, SeqCst);
        });
        Ttyd { seen, say, closed }
    }

    /// A Portal on loopback whose terminal is a `Ttyd`; `?id=` is the signed-in identity.
    struct Portal {
        at: std::net::SocketAddr,
        ttyds: Arc<Mutex<Vec<Ttyd>>>,
    }

    type Page = WebSocketStream<TcpStream>;

    impl Portal {
        async fn start(change: impl Fn(&mut Settings)) -> Portal {
            let mut settings = settings(&vendor()).unwrap();
            change(&mut settings);
            let app = App::for_test("", &[]);
            let ttyds = Arc::<Mutex<Vec<Ttyd>>>::default();
            let opened = ttyds.clone();
            let page = move |Query(ask): Query<HashMap<String, String>>, up: WebSocketUpgrade| async move {
                up.on_upgrade(move |ws| async move {
                    let (id, resume) = (ask.get("id").cloned(), ask["resume"].clone());
                    let connect = Box::pin(async move {
                        if ask.contains_key("down") {
                            return Err("no ttyd".into());
                        }
                        let (near, far) = UnixStream::pair().unwrap();
                        held(&opened).push(ttyd(far));
                        Ok(WebSocketStream::from_raw_socket(near, Role::Client, None).await)
                    });
                    serve(&app, ws, 8310, id, resume, connect, settings).await;
                })
            };
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            let router = Router::new().route("/ws", get(page));
            tokio::spawn(async move { axum::serve(listener, router).await });
            Portal { at, ttyds }
        }

        async fn open(&self, query: &str) -> Page {
            let socket = TcpStream::connect(self.at).await.unwrap();
            let url = format!("ws://localhost/ws?{query}");
            tokio_tungstenite::client_async(url, socket)
                .await
                .unwrap()
                .0
        }

        /// A page and the hello it got.
        async fn page(&self, id: &str, resume: &str) -> (Page, Value) {
            let mut page = self.open(&format!("id={id}&resume={resume}")).await;
            let hello = data(&mut page).await;
            assert_eq!(hello[0], MIOS_FRAME);
            (page, serde_json::from_slice(&hello[1..]).unwrap())
        }

        fn count(&self) -> usize {
            held(&self.ttyds).len()
        }

        fn say(&self, n: usize, text: &'static str) {
            let frame = Frame::Binary(Bytes::from_static(text.as_bytes()));
            held(&self.ttyds)[n].say.send(frame).unwrap();
        }

        fn closed(&self, n: usize) -> bool {
            held(&self.ttyds)[n].closed.load(SeqCst)
        }
    }

    async fn next(page: &mut Page) -> Frame {
        let got = timeout(Duration::from_secs(10), page.next()).await;
        got.unwrap().unwrap().unwrap()
    }

    async fn data(page: &mut Page) -> Bytes {
        match next(page).await {
            Frame::Binary(data) => data,
            other => panic!("{other:?}"),
        }
    }

    async fn until(what: impl Fn() -> bool) {
        for _ in 0..500 {
            if what() {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("it did not happen in time");
    }

    async fn pause(ms: u64) {
        sleep(Duration::from_millis(ms)).await;
    }

    #[tokio::test]
    async fn a_dropped_page_returns_to_the_same_terminal() {
        let portal = Portal::start(|_| {}).await;
        let (mut first, hello) = portal.page("owner", "").await;
        assert_eq!(
            (&hello["resumed"], &hello["overflow"]),
            (&json!(false), &json!(false))
        );
        let token = hello["session"].as_str().unwrap().to_owned();
        assert_eq!(token.len(), 43);
        first.send(Frame::Binary(INIT.into())).await.unwrap();
        until(|| !held(&held(&portal.ttyds)[0].seen).is_empty()).await;
        drop(first);
        pause(100).await;
        portal.say(0, "0while-away");
        pause(100).await;

        let (mut again, hello) = portal.page("owner", &token).await;
        assert_eq!(
            hello,
            json!({"session": token, "resumed": true, "overflow": false})
        );
        assert_eq!(data(&mut again).await, "0while-away");
        assert_eq!(portal.count(), 1);
        for frame in [INIT, b"9", b"", b"0ls\r"] {
            again.send(Frame::Binary(frame.into())).await.unwrap();
        }
        again.send(Frame::Text("0text".into())).await.unwrap();
        until(|| held(&held(&portal.ttyds)[0].seen).len() == 3).await;
        assert_eq!(
            *held(&held(&portal.ttyds)[0].seen),
            [INIT, b"0ls\r", b"0text"]
        );
        portal.say(0, "0live");
        assert_eq!(data(&mut again).await, "0live");
    }

    #[tokio::test]
    async fn a_reattach_replaces_a_connection_that_did_not_notice_it_died() {
        let portal = Portal::start(|_| {}).await;
        let (mut stale, hello) = portal.page("owner", "").await;
        let (mut fresh, _) = portal
            .page("owner", hello["session"].as_str().unwrap())
            .await;
        match next(&mut stale).await {
            Frame::Close(Some(why)) => assert_eq!(u16::from(why.code), REPLACED),
            other => panic!("{other:?}"),
        }
        drop(stale);
        pause(100).await;
        portal.say(0, "0still-here");
        assert_eq!(data(&mut fresh).await, "0still-here");
        assert_eq!(portal.count(), 1);
    }

    #[tokio::test]
    async fn nobody_else_gets_the_terminal() {
        let portal = Portal::start(|_| {}).await;
        let (first, hello) = portal.page("owner", "").await;
        let token = hello["session"].as_str().unwrap();
        drop(first);
        let (_other, hello) = portal.page("intruder", token).await;
        assert_eq!(hello["resumed"], false);
        assert_ne!(hello["session"], token);
        let mut unnamed = portal.open(&format!("resume={token}")).await;
        let hello = data(&mut unnamed).await;
        assert_eq!(
            hello,
            r#"9{"overflow": false, "resumed": false, "session": ""}"#
        );
        assert_eq!(portal.count(), 3);
        drop(unnamed);
        until(|| portal.closed(2)).await;
        assert!(!portal.closed(0));
        let (_again, hello) = portal.page("owner", token).await;
        assert_eq!(hello["resumed"], true);
    }

    #[tokio::test]
    async fn a_token_is_bound_to_its_terminal() {
        let registry = Arc::<Terminals>::default();
        let (near, _far) = UnixStream::pair().unwrap();
        let upstream = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
        let s = settings(&vendor()).unwrap();
        let session = registry.open(Some("a".into()), 8310, upstream, s);
        let claim = |who, port| registry.claim(&session.token, who, port).is_some();
        assert!(claim(Some("a"), 8310));
        assert!(!claim(Some("a"), 8320) && !claim(Some("b"), 8310) && !claim(None, 8310));
        assert!(registry.claim("", Some("a"), 8310).is_none());
        session.ended.send_replace(true);
        assert!(!claim(Some("a"), 8310));
    }

    #[tokio::test]
    async fn a_terminal_that_ignores_the_close_is_dropped() {
        use tokio::io::AsyncWriteExt;
        let registry = Arc::<Terminals>::default();
        let (near, mut far) = UnixStream::pair().unwrap();
        let upstream = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
        let mut s = settings(&vendor()).unwrap();
        s.heartbeat_s = 1;
        let session = registry.open(Some("a".into()), 8310, upstream, s);
        // It writes for as long as anyone holds the connection, and reads nothing.
        let writing = tokio::spawn(async move {
            while far.write_all(b"\x82\x020x").await.is_ok() {
                tokio::task::yield_now().await;
            }
        });
        registry.end(&session).await;
        drop(session);
        timeout(Duration::from_secs(5), writing)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn the_park_ends_and_the_token_dies() {
        let portal = Portal::start(|s| s.park_s = 1).await;
        let (page, hello) = portal.page("owner", "").await;
        drop(page);
        pause(300).await;
        assert!(!portal.closed(0));
        until(|| portal.closed(0)).await;
        let (_page, hello) = portal
            .page("owner", hello["session"].as_str().unwrap())
            .await;
        assert_eq!(hello["resumed"], false);
    }

    #[tokio::test]
    async fn the_oldest_parked_terminal_makes_room_and_others_are_spared() {
        let portal = Portal::start(|s| s.max_parked = 2).await;
        for id in ["other", "owner", "owner", "owner"] {
            drop(portal.page(id, "").await);
            pause(100).await;
        }
        until(|| portal.closed(1)).await;
        assert_eq!([0, 2, 3].map(|n| portal.closed(n)), [false; 3]);
    }

    #[tokio::test]
    async fn heartbeats_reach_the_page_and_never_ttyd() {
        let portal = Portal::start(|s| s.heartbeat_s = 1).await;
        let (mut page, _) = portal.page("owner", "").await;
        assert_eq!(data(&mut page).await, "9");
        assert!(held(&held(&portal.ttyds)[0].seen).is_empty());
    }

    #[tokio::test]
    async fn a_silent_browser_is_noticed_and_its_terminal_parked() {
        let portal = Portal::start(|s| {
            s.ws_ping_interval_s = 1;
            s.ws_ping_timeout_s = 1;
            s.max_parked = 1;
        })
        .await;
        // Never read again, so its pings stay unanswered.
        let (_silent, _) = portal.page("owner", "").await;
        pause(2500).await;
        // Had it not been parked, the second one would not push it out.
        drop(portal.page("owner", "").await);
        until(|| portal.closed(0)).await;
        assert!(!portal.closed(1));
    }

    /// The terminal itself is parked, or ended when nobody can come back to it.
    #[tokio::test]
    async fn a_page_that_breaks_the_protocol_is_told_so() {
        use tokio::io::AsyncWriteExt;
        let portal = Portal::start(|_| {}).await;
        // Not masked; a text that is not UTF-8.
        for (bytes, code) in [
            (&b"\x82\x010"[..], 1002),
            (&b"\x81\x82\0\0\0\0\xff\xfe"[..], 1007),
        ] {
            let (mut page, hello) = portal.page("owner", "").await;
            page.get_mut().write_all(bytes).await.unwrap();
            match next(&mut page).await {
                Frame::Close(Some(why)) => assert_eq!(u16::from(why.code), code),
                other => panic!("{other:?}"),
            }
            let token = hello["session"].as_str().unwrap();
            assert_eq!(portal.page("owner", token).await.1["resumed"], true);
        }
        let mut page = portal.open("resume=").await;
        data(&mut page).await;
        page.get_mut().write_all(b"\x82\x010").await.unwrap();
        until(|| portal.closed(2)).await;
    }

    #[tokio::test]
    async fn the_page_hears_that_the_process_ended_or_never_started() {
        let portal = Portal::start(|_| {}).await;
        let (mut page, _) = portal.page("owner", "").await;
        let close = |frame: Frame| match frame {
            Frame::Close(Some(why)) => u16::from(why.code),
            other => panic!("{other:?}"),
        };
        let ended = held(&portal.ttyds).remove(0);
        ended.say.send(Frame::Close(None)).unwrap();
        assert_eq!(data(&mut page).await, r#"9{"ended": true}"#);
        assert_eq!(close(next(&mut page).await), 1000);
        let mut page = portal.open("id=owner&resume=&down=1").await;
        assert_eq!(close(next(&mut page).await), 1011);
    }
}
