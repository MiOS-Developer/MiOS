// AI-hint: MCP over HTTP: posts messages, reads replies and event streams, and follows a redirect only within the server's origin.
// AI-related: src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs
use super::*;
use crate::{dispatch::on_behalf, http};
use futures_util::StreamExt;

const MAX_EVENT_BYTES: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 20;
const RECONNECTS: usize = 2;
const RECONNECT_DELAY_MS: u64 = 1000;

/// An MCP server reached over HTTP: where to post, and the headers every request carries.
pub(super) struct Http {
    peer: Arc<Peer>,
    url: String,
    /// As configured, with secrets expanded: never log them.
    headers: Vec<(String, String)>,
    timeout: http::Timeout,
    /// Streamable HTTP; false for the message side of legacy SSE.
    streamable: bool,
    /// A credential too: never log it.
    pub(super) session_id: Mutex<Option<String>>,
}

/// `over` replaces what `base` has under the same names.
fn layered(base: &[(String, String)], over: &[(String, String)]) -> Vec<(String, String)> {
    base.iter()
        .filter(|(name, _)| !over.iter().any(|(new, _)| new.eq_ignore_ascii_case(name)))
        .chain(over)
        .cloned()
        .collect()
}

fn named(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// Where a redirect points, or None when `reply` is not one.
fn redirect(reply: &http::Response) -> Option<(reqwest::Url, reqwest::Url)> {
    if !matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let from = reqwest::Url::parse(&reply.url).ok()?;
    let to = from.join(reply.header("location")?).ok()?;
    Some((from, to))
}

/// Sends a request. A redirect is followed only when it keeps the method and stays on the server
/// the headers were configured for (or moves to its https); any other is returned as the reply.
async fn send_within_origin(mut request: http::Request) -> Result<http::Response, http::Error> {
    for _ in 0..MAX_REDIRECTS {
        let reply = signed(request.clone()).send().await?;
        let Some((from, to)) = redirect(&reply) else {
            return Ok(reply);
        };
        let place = |url: &reqwest::Url| {
            let host = url.host_str().unwrap_or("").to_owned();
            (url.scheme().to_owned(), host, url.port())
        };
        let user = |url: &reqwest::Url| {
            let password = url.password().map(str::to_owned);
            (url.username().to_owned(), password)
        };
        let upgraded = from.scheme() == "http"
            && to.scheme() == "https"
            && from.host_str() == to.host_str()
            && from.port().is_none()
            && to.port().is_none();
        let keeps_method = request.method == "GET" || matches!(reply.status, 307 | 308);
        let own_user = user(&to) != (String::new(), None) && user(&to) != user(&from);
        if !keeps_method || own_user || !(place(&from) == place(&to) || upgraded) {
            return Ok(reply);
        }
        request.url = to.into();
    }
    signed(request).send().await
}

/// A user in the URL is sent as Basic authorization, in place of a configured one.
fn signed(mut request: http::Request) -> http::Request {
    let named = |url: reqwest::Url| !url.username().is_empty() || url.password().is_some();
    if reqwest::Url::parse(&request.url).is_ok_and(named) {
        request
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    }
    request
}

/// Why a redirect was not followed, without what a URL can carry in secret.
fn unfollowed(reply: &http::Response) -> Option<String> {
    let (from, mut to) = redirect(reply)?;
    let _ = to.set_username("");
    let _ = to.set_password(None);
    to.set_query(None);
    to.set_fragment(None);
    Some(if from.scheme() == "https" && to.scheme() == "http" {
        format!(
            "Redirect to {to} not followed: it would downgrade this HTTPS endpoint to plain HTTP"
        )
    } else {
        format!(
            "Redirect to {to} not followed; use that URL as the endpoint if it is the intended server"
        )
    })
}

fn content_type(reply: &http::Response) -> String {
    reply.header("content-type").unwrap_or("").to_lowercase()
}

fn is_event_stream(reply: &http::Response) -> bool {
    let kind = content_type(reply);
    kind.split(';').next().unwrap_or("").trim() == "text/event-stream"
}

impl Http {
    /// The headers of one request: the configured ones under the protocol's.
    fn dressed(&self, extra: &[(String, String)]) -> Vec<(String, String)> {
        if !self.streamable {
            let kind = named(&[("content-type", "application/json")]);
            return layered(&self.headers, &kind);
        }
        let mut own = named(&[
            ("accept", "application/json, text/event-stream"),
            ("content-type", "application/json"),
        ]);
        if let Some(id) = &*locked(&self.session_id) {
            own.push(("mcp-session-id".into(), id.clone()));
        }
        if let Some(version) = self.peer.version.get() {
            own.push(("mcp-protocol-version".into(), version.clone()));
        }
        layered(&layered(&self.headers, &own), extra)
    }

    async fn post(
        &self,
        message: &Value,
        extra: &[(String, String)],
    ) -> Result<http::Response, http::Error> {
        let request = http::Request::new("POST", &self.url)
            .headers(self.dressed(extra))
            .body(message.to_string())
            .timeout(self.timeout);
        send_within_origin(on_behalf(request)).await
    }

    /// Sends a message that is not a request.
    pub(super) async fn tell(&self, message: Value) {
        match self.post(&message, &[]).await {
            // A server does not answer one, whatever this reply holds.
            Ok(_) => {}
            Err(_) => crate::warning!("mcp: a notification or answer could not be sent"),
        }
    }

    /// Hands a request to a legacy SSE server, which replies on its stream.
    pub(super) async fn deliver(&self, message: &Value) -> Result<(), RpcError> {
        let reply = self.post(message, &[]).await.map_err(RpcError::network)?;
        if !reply.ok() {
            let why = format!("the server refused a message with HTTP {}", reply.status);
            return Err(RpcError::fatal(why));
        }
        let _ = reply.bytes().await;
        Ok(())
    }

    /// Posts a request and reads its reply from the response.
    pub(super) async fn exchange(
        self: &Arc<Self>,
        id: i64,
        message: &Value,
        extra: &[(String, String)],
    ) -> Outcome {
        let reply = self.post(message, extra).await.map_err(RpcError::network)?;
        let kind = content_type(&reply);
        if reply.status == 202 {
            return Err(RpcError::new(
                INVALID_REQUEST,
                "server answered a request with 202 Accepted",
            ));
        }
        if let Some(why) = unfollowed(&reply) {
            return Err(RpcError::new(INVALID_REQUEST, why));
        }
        if reply.status >= 400 {
            let status = reply.status;
            if kind.starts_with("application/json") {
                let said = reply.bytes().await.ok();
                if let Some(Message::Reply {
                    outcome: Err(why), ..
                }) = said.and_then(|body| Message::parse(&body))
                {
                    return Err(why);
                }
            }
            return Err(match status {
                404 if locked(&self.session_id).is_none() => {
                    RpcError::new(METHOD_NOT_FOUND, "Not Found")
                }
                404 => RpcError::new(INVALID_REQUEST, "Session terminated"),
                _ => RpcError::new(INTERNAL_ERROR, "Server returned an error response"),
            });
        }
        if message["method"] == "initialize" {
            if let Some(given) = reply.header("mcp-session-id").filter(|id| !id.is_empty()) {
                *locked(&self.session_id) = Some(given.to_owned());
            }
        }
        if kind.starts_with("application/json") {
            let body = reply.bytes().await.map_err(RpcError::network)?;
            return match Message::parse(&body) {
                Some(Message::Reply {
                    outcome: Err(why), ..
                }) => Err(why),
                Some(Message::Reply {
                    id: Some(answered),
                    outcome,
                }) if answered == id => outcome,
                // Not the answer: this request waits on until its time is over, and the server is told so.
                Some(other) => {
                    self.take(other);
                    std::future::pending().await
                }
                None => Err(RpcError::new(PARSE_ERROR, "Failed to parse JSON response")),
            };
        }
        if kind.starts_with("text/event-stream") {
            return self.follow(reply).await;
        }
        let why = format!("Unexpected content type: {kind}");
        Err(RpcError::new(INVALID_REQUEST, why))
    }

    /// Reads a request's event stream up to its reply, and takes a stream that broke off up again.
    async fn follow(self: &Arc<Self>, reply: http::Response) -> Outcome {
        let mut open = Some(reply);
        let (mut last_id, mut delay) = (String::new(), RECONNECT_DELAY_MS);
        let (mut failed, mut resumed) = (0, false);
        loop {
            if let Some(reply) = open.take() {
                let mut events = Events::new(reply);
                loop {
                    match events.next().await {
                        Ok(Some(event)) => {
                            if !event.id.is_empty() {
                                last_id = event.id.clone();
                            }
                            delay = event.retry_ms.unwrap_or(delay);
                            if let Some(outcome) = self.event(&event, true) {
                                return outcome;
                            }
                        }
                        Ok(None) => {
                            failed = 0;
                            break;
                        }
                        Err(Broken::TooBig) => {
                            let why = format!(
                                "SSE stream failed: Server-sent event exceeded the {MAX_EVENT_BYTES} byte limit."
                            );
                            return Err(RpcError::new(CONNECTION_CLOSED, why));
                        }
                        Err(Broken::Network) => {
                            failed += usize::from(resumed);
                            break;
                        }
                    }
                }
            }
            if last_id.is_empty() {
                let why = "SSE stream ended without a response";
                return Err(RpcError::new(CONNECTION_CLOSED, why));
            }
            if failed >= RECONNECTS {
                let why = "SSE stream ended and reconnection attempts were exhausted";
                return Err(RpcError::new(CONNECTION_CLOSED, why));
            }
            sleep(Duration::from_millis(delay)).await;
            match self.open_stream(&last_id).await {
                Ok(reply) if reply.ok() && is_event_stream(&reply) => {
                    resumed = true;
                    open = Some(reply);
                }
                _ => failed += 1,
            }
        }
    }

    /// One event of a stream. `own` streams belong to a request, whose outcome is returned.
    fn event(self: &Arc<Self>, event: &Event, own: bool) -> Option<Outcome> {
        if event.name != "message" || event.data.is_empty() {
            return None;
        }
        let data = event.data.as_bytes();
        if own {
            match Message::parse(data) {
                Some(Message::Reply { outcome, .. }) => return Some(outcome),
                Some(message) => self.take(message),
                None => {
                    let why = "Failed to parse SSE message";
                    return Some(Err(RpcError::new(PARSE_ERROR, why)));
                }
            }
        } else if let Some(message) = Message::parse_shared(data) {
            self.take(message);
        }
        None
    }

    /// Takes in a message that answers no request of this side, and replies if it asks for that.
    fn take(self: &Arc<Self>, message: Message) {
        if let Some(answer) = self.peer.heard(message) {
            let http = self.clone();
            ctx::spawn(async move { http.tell(answer).await });
        }
    }

    async fn open_stream(&self, last_id: &str) -> Result<http::Response, http::Error> {
        let mut extra = named(&[("cache-control", "no-store")]);
        if !last_id.is_empty() {
            extra.push(("last-event-id".into(), last_id.into()));
        }
        let request = http::Request::new("GET", &self.url)
            .headers(self.dressed(&extra))
            .timeout(self.timeout);
        send_within_origin(request).await
    }

    /// Reads what the server sends outside any request, until it offers no such stream.
    pub(super) async fn listen(self: Arc<Self>) {
        let (mut last_id, mut delay, mut failed) = (String::new(), RECONNECT_DELAY_MS, 0);
        loop {
            let ended = match self.open_stream(&last_id).await {
                Ok(reply) if reply.status == 405 => return,
                Ok(reply) if unfollowed(&reply).is_some() => {
                    crate::warning!("mcp: the server's stream was redirected and is not read");
                    return;
                }
                Ok(reply) if reply.ok() && is_event_stream(&reply) => {
                    let mut events = Events::new(reply);
                    loop {
                        match events.next().await {
                            Ok(Some(event)) => {
                                if !event.id.is_empty() {
                                    last_id = event.id.clone();
                                }
                                delay = event.retry_ms.unwrap_or(delay);
                                self.event(&event, false);
                            }
                            Ok(None) => break true,
                            Err(_) => break false,
                        }
                    }
                }
                _ => false,
            };
            failed = if ended { 0 } else { failed + 1 };
            if failed >= RECONNECTS {
                return;
            }
            sleep(Duration::from_millis(delay)).await;
        }
    }

    /// Tells a server that gave a session id that the session is over.
    pub(super) async fn end_session(&self) {
        if locked(&self.session_id).is_none() {
            return;
        }
        let request = http::Request::new("DELETE", &self.url)
            .headers(self.dressed(&[]))
            .timeout(self.timeout);
        match send_within_origin(request).await {
            Ok(reply) if matches!(reply.status, 200 | 204 | 405) => {}
            Ok(reply) => crate::warning!("mcp: ending a session gave HTTP {}", reply.status),
            Err(_) => crate::warning!("mcp: a session could not be ended"),
        }
    }
}

impl Session {
    pub(super) fn http(url: &str, headers: Vec<(String, String)>) -> Arc<Session> {
        let peer = Peer::new();
        let http = Arc::new(Http {
            peer: peer.clone(),
            url: url.to_owned(),
            headers,
            timeout: http::Timeout {
                connect: Some(30.0),
                read: Some(300.0),
            },
            streamable: true,
            session_id: Mutex::default(),
        });
        let listener = Mutex::default();
        Session::new(peer, Link::Http { http, listener })
    }

    /// Opens a legacy SSE stream, whose first event says where to post.
    pub(super) async fn sse(
        url: &str,
        headers: Vec<(String, String)>,
    ) -> Result<Arc<Session>, RpcError> {
        let limits = http::Timeout {
            connect: Some(5.0),
            read: Some(300.0),
        };
        let accept = named(&[
            ("accept", "text/event-stream"),
            ("cache-control", "no-store"),
        ]);
        let request = http::Request::new("GET", url)
            .headers(layered(&headers, &accept))
            .timeout(limits);
        let reply = send_within_origin(request)
            .await
            .map_err(RpcError::network)?;
        if !reply.ok() || !is_event_stream(&reply) {
            let why = format!("the server gave no event stream (HTTP {})", reply.status);
            return Err(RpcError::fatal(why));
        }
        let mut events = Events::new(reply);
        let endpoint = loop {
            match events.next().await {
                Ok(Some(event)) if event.name == "endpoint" => break event.data,
                Ok(Some(_)) => {}
                _ => {
                    return Err(RpcError::fatal(
                        "the server's event stream named no endpoint",
                    ))
                }
            }
        };
        let joined = reqwest::Url::parse(url)
            .ok()
            .and_then(|from| Some((from.join(&endpoint).ok()?, from)))
            .filter(|(to, from)| {
                to.origin() == from.origin()
                    && (to.username(), to.password()) == (from.username(), from.password())
            });
        let Some((endpoint, _)) = joined else {
            return Err(RpcError::fatal(
                "Endpoint origin does not match connection origin",
            ));
        };
        let peer = Peer::new();
        let http = Arc::new(Http {
            peer: peer.clone(),
            url: endpoint.into(),
            headers,
            timeout: limits,
            streamable: false,
            session_id: Mutex::default(),
        });
        let reader = ctx::spawn_owned({
            let http = http.clone();
            async move {
                while let Ok(Some(event)) = events.next().await {
                    http.event(&event, false);
                }
                http.peer.close();
            }
        });
        let link = Link::Sse {
            http,
            _reader: reader,
        };
        Ok(Session::new(peer, link))
    }
}

// ---- server-sent events ------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub(super) struct Event {
    pub(super) name: String,
    pub(super) data: String,
    /// The last id the stream gave, on this event or before it.
    pub(super) id: String,
    pub(super) retry_ms: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Broken {
    TooBig,
    Network,
}

pub(super) type Pieces = futures_util::stream::BoxStream<'static, Result<Vec<u8>, http::Error>>;

pub(super) struct Events {
    pieces: Pieces,
    held: Vec<u8>,
    /// Where to go on looking for a line's end in `held`.
    seen: usize,
    ended: bool,
    size: usize,
    id: String,
    name: String,
    data: Option<String>,
    retry_ms: Option<u64>,
    pending: bool,
}

impl Events {
    fn new(reply: http::Response) -> Events {
        Events::of(reply.chunks())
    }

    pub(super) fn of(pieces: Pieces) -> Events {
        Events {
            pieces,
            held: Vec::new(),
            seen: 0,
            ended: false,
            size: 0,
            id: String::new(),
            name: String::new(),
            data: None,
            retry_ms: None,
            pending: false,
        }
    }

    /// The next line, without its end: LF, CR LF or CR. An unfinished last line is dropped.
    async fn line(&mut self) -> Result<Option<String>, Broken> {
        loop {
            let end = self.held[self.seen..]
                .iter()
                .position(|b| matches!(b, b'\r' | b'\n'))
                .map(|at| self.seen + at);
            if let Some(at) = end {
                let next = self.held.get(at + 1);
                // A CR at the very end may be half of a CR LF.
                if self.held[at] == b'\n' || next.is_some() || self.ended {
                    let pair = self.held[at] == b'\r' && next == Some(&b'\n');
                    let line = String::from_utf8_lossy(&self.held[..at]).into_owned();
                    self.held.drain(..at + 1 + usize::from(pair));
                    self.seen = 0;
                    return Ok(Some(line));
                }
            }
            self.seen = end.unwrap_or(self.held.len());
            if self.size + self.seen > MAX_EVENT_BYTES {
                return Err(Broken::TooBig);
            }
            if self.ended {
                return Ok(None);
            }
            match self.pieces.next().await {
                Some(Ok(piece)) => self.held.extend_from_slice(&piece),
                Some(Err(_)) => return Err(Broken::Network),
                None => self.ended = true,
            }
        }
    }

    pub(super) async fn next(&mut self) -> Result<Option<Event>, Broken> {
        while let Some(line) = self.line().await? {
            if line.is_empty() {
                self.size = 0;
                if !std::mem::take(&mut self.pending) {
                    continue;
                }
                let name = std::mem::take(&mut self.name);
                return Ok(Some(Event {
                    name: if name.is_empty() {
                        "message".into()
                    } else {
                        name
                    },
                    data: self.data.take().unwrap_or_default(),
                    id: self.id.clone(),
                    retry_ms: self.retry_ms.take(),
                }));
            }
            if line.starts_with(':') {
                continue;
            }
            self.size += line.len();
            if self.size > MAX_EVENT_BYTES {
                return Err(Broken::TooBig);
            }
            let (field, value) = line.split_once(':').unwrap_or((&line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => self.name = value.to_owned(),
                "data" => match &mut self.data {
                    Some(data) => {
                        data.push('\n');
                        data.push_str(value);
                    }
                    None => self.data = Some(value.to_owned()),
                },
                "id" if !value.contains('\0') => self.id = value.to_owned(),
                "retry" => match value.trim().parse() {
                    Ok(ms) => self.retry_ms = Some(ms),
                    Err(_) => continue,
                },
                _ => continue,
            }
            self.pending = true;
        }
        Ok(None)
    }
}
