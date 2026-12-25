// AI-hint: Outgoing HTTP for the gateway: one request type with httpx's timeout rules, streamed bodies, and https through curl.
// AI-related: src/mios-rs/mios-runtime/src/support.rs, usr/lib/mios/agent-pipe/mios_pipe/kernel/httpclient.py
use crate::{app::App, kernel::config::toml_section};
use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use mios_runtime::{
    shared::mios_public_web::{self, Web, WEB},
    support::Outcome,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::Write,
    net::Ipv4Addr,
    pin::Pin,
    process::Stdio,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Seconds; None waits for ever. `read` limits the wait for the headers and for each piece of the body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timeout {
    pub connect: Option<f64>,
    pub read: Option<f64>,
}

impl From<f64> for Timeout {
    fn from(seconds: f64) -> Self {
        Timeout {
            connect: Some(seconds),
            read: Some(seconds),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub timeout: Timeout,
    pub verify_tls: bool,
    pub follow_redirects: bool,
    /// Pass by the proxy the environment names.
    pub direct: bool,
}

/// A transport failure. An HTTP error status is a Response, not an Error.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    ConnectTimeout(String),
    ReadTimeout(String),
    Connect(String),
    Other(String),
}

impl Error {
    pub fn is_timeout(&self) -> bool {
        matches!(self, Error::ConnectTimeout(_) | Error::ReadTimeout(_))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Error::ConnectTimeout(why)
        | Error::ReadTimeout(why)
        | Error::Connect(why)
        | Error::Other(why)) = self;
        f.write_str(why)
    }
}
impl std::error::Error for Error {}

type Body = Pin<Box<dyn Stream<Item = Result<Vec<u8>, Error>> + Send>>;

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub url: String,
    body: Body,
}

pub fn get(url: impl Into<String>) -> Request {
    Request::new("GET", url)
}

pub fn post(url: impl Into<String>, json: &Value) -> Request {
    let mut request = Request::new("POST", url);
    request.body = json.to_string().into();
    request.header("Content-Type", "application/json")
}

impl Request {
    pub fn new(method: &str, url: impl Into<String>) -> Request {
        Request {
            method: method.into(),
            url: url.into(),
            headers: Vec::new(),
            body: Bytes::new(),
            // httpx's default
            timeout: 5.0.into(),
            verify_tls: true,
            follow_redirects: false,
            direct: false,
        }
    }
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Request {
        // `post` sets a content type; a caller's own takes its place.
        if name.eq_ignore_ascii_case("content-type") {
            self.headers
                .retain(|(have, _)| !have.eq_ignore_ascii_case(name));
        }
        self.headers.push((name.into(), value.into()));
        self
    }
    pub fn headers(self, more: impl IntoIterator<Item = (String, String)>) -> Request {
        more.into_iter()
            .fold(self, |request, (name, value)| request.header(&name, value))
    }
    pub fn body(mut self, bytes: impl Into<Bytes>) -> Request {
        self.body = bytes.into();
        self
    }
    pub fn timeout(mut self, limit: impl Into<Timeout>) -> Request {
        self.timeout = limit.into();
        self
    }
    pub fn verify(mut self, on: bool) -> Request {
        self.verify_tls = on;
        self
    }
    pub fn redirects(mut self, on: bool) -> Request {
        self.follow_redirects = on;
        self
    }
    pub fn direct(mut self) -> Request {
        self.direct = true;
        self
    }

    /// Send it and wait for the status and headers; the body is read from the Response.
    pub async fn send(mut self) -> Result<Response, Error> {
        if let Some(url) = respelled(&self.url) {
            self.url = url;
        }
        // As in httpx, a login in the address replaces the caller's own credential.
        let login = |url: reqwest::Url| !url.username().is_empty() || url.password().is_some();
        if reqwest::Url::parse(&self.url).is_ok_and(login) {
            self.headers
                .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
        }
        if let Some((name, _)) = self.headers.iter().find(|(_, value)| !sendable(value)) {
            return Err(Error::Other(format!("Illegal value for header {name}")));
        }
        if !requestable(&self.url) {
            return Err(Error::Other("Invalid URL".into()));
        }
        // Some servers refuse a request that does not say what sends it.
        let named = |(name, _): &(String, String)| name.eq_ignore_ascii_case("user-agent");
        if !self.headers.iter().any(named) {
            self.headers.push(("User-Agent".into(), USER_AGENT.into()));
        }
        // Say that there is no body: some servers refuse a POST without a length.
        if self.body.is_empty() && matches!(self.method.as_str(), "POST" | "PUT" | "PATCH") {
            self.headers.push(("Content-Length".into(), "0".into()));
        }
        for _ in 0..=20 {
            let scheme = self.url.get(..8).unwrap_or_default();
            let response = if scheme.eq_ignore_ascii_case("https://") {
                by_curl(&self).await?
            } else {
                plain(&self).await?
            };
            let to = match response.header("location") {
                Some(to)
                    if self.follow_redirects
                        && matches!(response.status, 301 | 302 | 303 | 307 | 308) =>
                {
                    to.to_owned()
                }
                _ => return Ok(response),
            };
            let from = reqwest::Url::parse(&self.url).map_err(|e| Error::Other(e.to_string()))?;
            let next = from.join(&to).map_err(|e| Error::Other(e.to_string()))?;
            // Credentials stay with the origin they were given for.
            if next.origin() != from.origin() {
                self.headers.retain(|(name, _)| {
                    !["authorization", "cookie"].contains(&name.to_ascii_lowercase().as_str())
                });
            }
            if response.status == 303 && self.method != "HEAD"
                || matches!(response.status, 301 | 302) && self.method == "POST"
            {
                self.method = "GET".into();
                self.body.clear();
                self.headers.retain(|(name, _)| {
                    !["content-type", "content-length"]
                        .contains(&name.to_ascii_lowercase().as_str())
                });
            }
            self.url = next.into();
        }
        Err(Error::Other("too many redirects".into()))
    }
}

/// What `mios_public_web` says of the address, with the exceptions of the settings in use.
pub async fn judged<T: Send + 'static>(
    app: &App,
    url: &str,
    judge: fn(&Web, &str) -> Outcome<T>,
) -> Result<T, String> {
    let named = toml_section(app, "security")["web_fetch_private_hosts"].take();
    let url = url.to_owned();
    // It may ask the name servers.
    let work = tokio::task::spawn_blocking(move || {
        let exceptions = || {
            let named = named.as_array().into_iter().flatten();
            named
                .filter_map(Value::as_str)
                .map(mios_public_web::plain)
                .collect()
        };
        let web = Web {
            exceptions: &exceptions,
            ..WEB
        };
        judge(&web, &url).map_err(|why| why.to_string())
    });
    work.await.map_err(|why| why.to_string())?
}

impl Response {
    /// A reply made here instead of by a server.
    pub fn local(status: u16, json: &Value) -> Response {
        let kind = ("content-type".into(), "application/json".into());
        Response::from_parts(status, vec![kind], json.to_string().into_bytes())
    }
    /// A reply made here from its parts, such as one put back together after its body was read.
    pub fn from_parts(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Response {
        Response {
            status,
            headers,
            url: String::new(),
            body: Box::pin(futures_util::stream::iter([Ok(body)])),
        }
    }
    /// 2xx or 3xx, as httpx's `raise_for_status` accepts 2xx only: use `ok` for that.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(have, _)| have.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
    /// The body in pieces, as they arrive.
    pub fn chunks(self) -> Body {
        self.body
    }
    /// The whole body; more than `limit` bytes is an error.
    pub async fn bytes_limited(mut self, limit: usize) -> Result<Vec<u8>, Error> {
        let mut all = Vec::new();
        while let Some(piece) = self.body.next().await {
            let piece = piece?;
            if all.len() + piece.len() > limit {
                return Err(Error::Other(format!("response is over {limit} bytes")));
            }
            all.extend_from_slice(&piece);
        }
        Ok(all)
    }
    pub async fn bytes(self) -> Result<Vec<u8>, Error> {
        self.bytes_limited(256 << 20).await
    }
    pub async fn text(self) -> Result<String, Error> {
        Ok(String::from_utf8_lossy(&self.bytes().await?).into_owned())
    }
    pub async fn json(self) -> Result<Value, Error> {
        crate::py::loads_bytes(&self.bytes().await?).map_err(Error::Other)
    }
    /// The body's lines without their ends, as `aiter_lines()`.
    pub fn lines(self) -> Pin<Box<dyn Stream<Item = Result<String, Error>> + Send>> {
        Box::pin(futures_util::stream::unfold(
            (self.body, Vec::<u8>::new(), false),
            |(mut body, mut held, mut done)| async move {
                loop {
                    // A line ends with \n, \r\n or \r. After a \r at the very end, the \n may still be on its way.
                    let end = held.iter().position(|b| matches!(b, b'\n' | b'\r'));
                    if let Some(at) = end.filter(|at| done || held[*at..] != *b"\r") {
                        let ending = if held[at..].starts_with(b"\r\n") {
                            2
                        } else {
                            1
                        };
                        let rest = held.split_off(at + ending);
                        held.truncate(at);
                        let line = String::from_utf8_lossy(&held).into_owned();
                        return Some((Ok(line), (body, rest, done)));
                    }
                    if done {
                        if held.is_empty() {
                            return None;
                        }
                        let line = String::from_utf8_lossy(&held).into_owned();
                        return Some((Ok(line), (body, Vec::new(), true)));
                    }
                    match body.next().await {
                        Some(Ok(piece)) => held.extend_from_slice(&piece),
                        Some(Err(why)) => return Some((Err(why), (body, Vec::new(), true))),
                        None => done = true,
                    }
                }
            },
        ))
    }
}

async fn within<T>(
    limit: Option<f64>,
    work: impl std::future::Future<Output = T>,
    why: &str,
) -> Result<T, Error> {
    match limit {
        None => Ok(work.await),
        Some(seconds) => tokio::time::timeout(duration(seconds), work)
            .await
            .map_err(|_| Error::ReadTimeout(why.into())),
    }
}

fn duration(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
}

/// Apply the read limit to every piece of a body.
fn limited(body: Body, limit: Option<f64>) -> Body {
    Box::pin(futures_util::stream::unfold(
        Some(body),
        move |body| async move {
            let mut body = body?;
            match within(limit, body.next(), "timed out reading the response").await {
                Ok(Some(Ok(piece))) => Some((Ok(piece), Some(body))),
                Ok(Some(Err(why))) | Err(why) => Some((Err(why), None)),
                Ok(None) => None,
            }
        },
    ))
}

/// What a request calls itself unless the caller names something else.
const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// By the connect limit in milliseconds and whether they pass by the proxy.
type Clients = HashMap<(Option<u64>, bool), reqwest::Client>;

fn client(connect: Option<f64>, direct: bool) -> Result<reqwest::Client, Error> {
    // One pool per connect limit and proxy choice, because reqwest fixes them on the client.
    static CLIENTS: LazyLock<Mutex<Clients>> = LazyLock::new(Mutex::default);
    let key = (connect.map(|s| (s * 1000.0) as u64), direct);
    let mut clients = CLIENTS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(client) = clients.get(&key) {
        return Ok(client.clone());
    }
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        // It knows only one of the two forms: see `Inflate`.
        .deflate(false)
        .http1_allow_obsolete_multiline_headers_in_responses(true);
    if let Some(seconds) = connect {
        builder = builder.connect_timeout(duration(seconds));
    }
    if direct {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|e| Error::Other(e.to_string()))?;
    // A connection belongs to the runtime that opened it, and each test has its own.
    if !cfg!(test) {
        clients.insert(key, client.clone());
    }
    Ok(client)
}

fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut next = error.source();
    while let Some(cause) = next {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        next = cause.source();
    }
    text
}

/// Header values as httpx reads them: UTF-8 when all of them are, or else one character per byte.
fn header_texts(raw: Vec<(String, Vec<u8>)>) -> Vec<(String, String)> {
    let utf8 = raw.iter().all(|(_, v)| std::str::from_utf8(v).is_ok());
    let text = |bytes: Vec<u8>| match utf8 {
        true => String::from_utf8_lossy(&bytes).into_owned(),
        false => bytes.into_iter().map(char::from).collect(),
    };
    raw.into_iter().map(|(k, v)| (k, text(v))).collect()
}

/// How long the whole reply head may take. When the connect limit ended cannot be seen from here, so a peer that
/// accepts and never answers gets the longer of the two limits, not their sum; the margin lets a connect limit of the
/// same length report itself first.
fn head_limit(limits: Timeout) -> Option<f64> {
    let connect = limits.connect.unwrap_or(0.0);
    limits.read.map(|read| read.max(connect) + 0.05)
}

/// Whether httpx would send this header value: ASCII without spaces around it. A credential whose
/// variable is unset ("Bearer ") must fail here instead of going out empty.
fn sendable(value: &str) -> bool {
    value.is_ascii() && value.trim_matches([' ', '\t', '\x0b', '\x0c']) == value
}

/// The URL as this client can use it, where httpx takes more: a port is whatever Python's int() reads, and the
/// WebSocket schemes mean plain HTTP.
fn respelled(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let plain = match scheme.to_ascii_lowercase().as_str() {
        "ws" => "http",
        "wss" => "https",
        _ => scheme,
    };
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = authority.rfind('@').map_or(0, |at| at + 1);
    let colon = authority.rfind(':').filter(|at| {
        let after_host = authority[host..].rfind(']').map_or(host, |end| host + end);
        *at >= after_host && !authority[at + 1..].bytes().all(|b| b.is_ascii_digit())
    });
    let number = colon.and_then(|at| {
        let port = crate::py::int(&Value::from(&authority[at + 1..]))?;
        Some((at, u16::try_from(port).ok()?))
    });
    match number {
        Some((at, port)) => Some(format!("{plain}://{}:{port}{tail}", &authority[..at])),
        None => (plain != scheme).then(|| format!("{plain}://{rest}")),
    }
}

/// Whether httpx would send to this URL. The URL parser here is a browser's: it repairs `http:/host` and
/// `http:host`, ends the host at a backslash, decodes `%` in it, drops line breaks and turns full-width digits or
/// `127.0.0.1.` into an address, so it would reach a host that the Python refuses to name.
fn requestable(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    let address = |url: reqwest::Url| Some(url.host_str()?.parse::<Ipv4Addr>().is_ok());
    let respelled = !name.is_ascii() || name.ends_with('.');
    let readdressed = respelled && reqwest::Url::parse(url).ok().and_then(address) == Some(true);
    !readdressed
        && !url.starts_with(char::is_whitespace)
        && !url.contains(|c: char| c.is_ascii_control())
        && !host.is_empty()
        && !host.contains('%')
        && !authority.contains('\\')
}

/// A `deflate` body. Servers send it with or without the zlib frame; as in httpx, what fails as the first at its start is
/// read as the second.
#[derive(Default)]
struct Inflate {
    state: Option<flate2::Decompress>,
    ended: bool,
}

impl Inflate {
    fn next(&mut self, piece: &[u8]) -> Result<Vec<u8>, Error> {
        if self.ended || piece.is_empty() {
            return Ok(Vec::new());
        }
        if self.state.is_none() {
            let mut framed = flate2::Decompress::new(true);
            if let Ok((out, ended)) = inflate(&mut framed, piece) {
                (self.state, self.ended) = (Some(framed), ended);
                return Ok(out);
            }
        }
        let state = self
            .state
            .get_or_insert_with(|| flate2::Decompress::new(false));
        let (out, ended) = inflate(state, piece).map_err(|e| Error::Other(e.to_string()))?;
        self.ended = ended;
        Ok(out)
    }
}

/// All that `piece` gives, and whether the data ends in it.
fn inflate(
    state: &mut flate2::Decompress,
    mut piece: &[u8],
) -> Result<(Vec<u8>, bool), flate2::DecompressError> {
    let mut out = Vec::new();
    loop {
        out.reserve(16 << 10);
        let (read, written) = (state.total_in(), out.len());
        let status = state.decompress_vec(piece, &mut out, flate2::FlushDecompress::None)?;
        let read = (state.total_in() - read) as usize;
        piece = &piece[read..];
        match status {
            flate2::Status::StreamEnd => return Ok((out, true)),
            _ if read == 0 && out.len() == written => return Ok((out, false)),
            _ => {}
        }
    }
}

async fn plain(request: &Request) -> Result<Response, Error> {
    let classify = |e: reqwest::Error| {
        // Error texts are stored and shown, and a URL can hold an address or a secret.
        let e = e.without_url();
        match (e.is_connect(), e.is_timeout()) {
            (true, true) => Error::ConnectTimeout(chain(&e)),
            (true, false) => Error::Connect(chain(&e)),
            (false, true) => Error::ReadTimeout(chain(&e)),
            _ => Error::Other(chain(&e)),
        }
    };
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|e| Error::Other(e.to_string()))?;
    let mut builder =
        client(request.timeout.connect, request.direct)?.request(method, &request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let chosen = |(name, _): &(String, String)| name.eq_ignore_ascii_case("accept-encoding");
    if !request.headers.iter().any(chosen) {
        builder = builder.header("Accept-Encoding", "gzip, deflate");
    }
    if !request.body.is_empty() {
        builder = builder.body(request.body.clone());
    }
    let limit = head_limit(request.timeout);
    let response = within(limit, builder.send(), "timed out waiting for the response")
        .await?
        .map_err(classify)?;
    let raw = response.headers().iter();
    let raw = raw.map(|(k, v)| (k.to_string(), v.as_bytes().to_vec()));
    let mut headers = header_texts(raw.collect());
    let status = response.status().as_u16();
    let pieces = response
        .bytes_stream()
        .map(move |piece| piece.map(|b| b.to_vec()).map_err(classify));
    let deflated = |(name, value): &(String, String)| {
        name == "content-encoding" && value.trim().eq_ignore_ascii_case("deflate")
    };
    let body: Body = if headers.iter().any(deflated) {
        headers.retain(|(name, _)| !["content-encoding", "content-length"].contains(&&**name));
        let mut inflate = Inflate::default();
        Box::pin(pieces.map(move |piece| inflate.next(&piece?)))
    } else {
        Box::pin(pieces)
    };
    Ok(Response {
        status,
        headers,
        url: request.url.clone(),
        body: limited(body, request.timeout.read),
    })
}

fn quoted(text: &str) -> Result<String, Error> {
    if text.contains(['\n', '\r', '\0']) {
        return Err(Error::Other("a header or URL has a line break".into()));
    }
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// The headers as curl's configuration has them, without those curl would add or drop by itself.
fn curl_headers(headers: &[(String, String)]) -> Result<String, Error> {
    let mut config = String::new();
    let named = |(name, _): &(String, String)| name.eq_ignore_ascii_case("content-type");
    if !headers.iter().any(named) {
        config.push_str("header = \"Content-Type:\"\n");
    }
    for (name, value) in headers {
        let header = match value.as_str() {
            "" => format!("{name};"),
            value => format!("{name}: {value}"),
        };
        config.push_str(&format!("header = {}\n", quoted(&header)?));
    }
    Ok(config)
}

/// The URL and headers go in on stdin, so no token reaches the process list.
async fn by_curl(request: &Request) -> Result<Response, Error> {
    let other = |e: std::io::Error| Error::Other(e.to_string());
    let mut config = format!(
        "url = {}\nrequest = {}\nheader = \"Expect:\"\n",
        quoted(&request.url)?,
        quoted(&request.method)?
    );
    config.push_str(&curl_headers(&request.headers)?);
    if request.method == "HEAD" {
        config.push_str("head\n");
    }
    let mut held = None;
    if !request.body.is_empty() {
        let mut file = tempfile::NamedTempFile::new().map_err(other)?;
        file.write_all(&request.body).map_err(other)?;
        config.push_str(&format!(
            "data-binary = {}\n",
            quoted(&format!("@{}", file.path().display()))?
        ));
        held = Some(file);
    }
    let mut command = tokio::process::Command::new("curl");
    // -q first: the caller's ~/.curlrc must not change the request.
    command.args([
        "-q",
        "-sSN",
        "-i",
        "--globoff",
        "--compressed",
        "--suppress-connect-headers",
    ]);
    command.args(["--proto", "=https", "-K", "-"]);
    if let Some(seconds) = request.timeout.connect {
        command.args(["--connect-timeout", &format!("{seconds:.3}")]);
    }
    if !request.verify_tls {
        command.arg("-k");
    }
    if request.direct {
        command.args(["--noproxy", "*"]);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(other)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(config.as_bytes()).await.map_err(other)?;
    }
    let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(Error::Other("curl has no output".into()));
    };
    let mut reader = BufReader::new(stdout);
    let limit = head_limit(request.timeout);
    let head = within(
        limit,
        async {
            loop {
                let (mut status, mut headers, mut line) = (0u16, Vec::new(), Vec::new());
                loop {
                    line.clear();
                    if reader.read_until(b'\n', &mut line).await.unwrap_or(0) == 0 {
                        return None;
                    }
                    let text = line.trim_ascii_end();
                    if text.is_empty() {
                        break;
                    }
                    if let (true, Some((_, value))) = (
                        line.starts_with(b" ") || line.starts_with(b"\t"),
                        headers.last_mut(),
                    ) {
                        // The value of the line before goes on.
                        let value: &mut Vec<u8> = value;
                        value.push(b' ');
                        value.extend(text.trim_ascii_start());
                    } else if status == 0 {
                        let text = String::from_utf8_lossy(text);
                        status = text.split(' ').nth(1)?.parse().ok()?;
                    } else if let Some(at) = text.iter().position(|b| *b == b':') {
                        let name = String::from_utf8_lossy(&text[..at]).to_ascii_lowercase();
                        headers.push((name, text[at + 1..].trim_ascii().to_vec()));
                    }
                }
                // 1xx replies come before the real one.
                if status >= 200 {
                    return Some((status, header_texts(headers)));
                }
            }
        },
        "timed out waiting for the response",
    )
    .await?;
    let finish = move |mut child: tokio::process::Child| async move {
        let mut said = String::new();
        let _ = stderr.read_to_string(&mut said).await;
        let code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
        let said = said.trim().to_owned();
        match code {
            0 => Ok(()),
            28 => Err(Error::ConnectTimeout(said)),
            5 | 6 | 7 | 35 | 60 => Err(Error::Connect(said)),
            _ => Err(Error::Other(said)),
        }
    };
    let Some((status, headers)) = head else {
        return Err(finish(child)
            .await
            .err()
            .unwrap_or_else(|| Error::Other("curl gave no reply".into())));
    };
    let body =
        futures_util::stream::unfold(Some((reader, child, finish, held)), |state| async move {
            let (mut reader, child, finish, held) = state?;
            let mut piece = vec![0; 16 << 10];
            match reader.read(&mut piece).await {
                Ok(0) => finish(child).await.err().map(|why| (Err(why), None)),
                Ok(n) => {
                    piece.truncate(n);
                    Some((Ok(piece), Some((reader, child, finish, held))))
                }
                Err(e) => Some((Err(Error::Other(e.to_string())), None)),
            }
        });
    Ok(Response {
        status,
        headers,
        url: request.url.clone(),
        body: limited(Box::pin(body), request.timeout.read),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body as Out, http::HeaderMap, routing::any, Router};
    use serde_json::json;
    use tokio::net::TcpListener;

    #[test]
    fn urls_headers_and_bodies_are_read_as_httpx_reads_them() {
        for (url, read) in [
            ("http://h:+9101/x", "http://h:9101/x"),
            ("http://h:9101 /x", "http://h:9101/x"),
            ("http://u:p@[::1]: 80?a:b", "http://u:p@[::1]:80?a:b"),
            ("WS://h/x", "http://h/x"),
            ("wss://h:443", "https://h:443"),
        ] {
            assert_eq!(respelled(url).as_deref(), Some(read), "{url}");
        }
        let kept = "http://u:+1@h/x http://[::1]/x http://h:9101/a:b http://h:-1/x http://h:+70000/x http://h:x ftp://h";
        for url in kept.split(' ') {
            assert_eq!(respelled(url), None, "{url}");
        }

        // One value that is not UTF-8 changes how all are read.
        for (other, read) in [
            (&b"b"[..], ["caf\u{e9}", "b"]),
            (b"\xe9", ["caf\u{c3}\u{a9}", "\u{e9}"]),
        ] {
            let raw = [&b"caf\xc3\xa9"[..], other].map(|value| ("a".to_owned(), value.to_vec()));
            let texts = header_texts(raw.into()).into_iter().map(|(_, text)| text);
            assert!(texts.eq(read), "header values with {other:?}");
        }
        let given = [("X-A", ""), ("X-B", "a \"b\"")].map(|(k, v)| (k.into(), v.into()));
        assert_eq!(
            curl_headers(&given).unwrap(),
            "header = \"Content-Type:\"\nheader = \"X-A;\"\nheader = \"X-B: a \\\"b\\\"\"\n",
            "curl's configuration"
        );
        for (connect, read, limit) in [(20.0, Some(20.0), Some(20.05)), (3.0, None, None)] {
            let connect = Some(connect);
            let got = head_limit(Timeout { connect, read });
            assert_eq!(got, limit, "head limit of {connect:?} and {read:?}");
        }

        use flate2::{write, Compression};
        let text = "peer ".repeat(20_000);
        let mut framed = write::ZlibEncoder::new(Vec::new(), Compression::default());
        let mut bare = write::DeflateEncoder::new(Vec::new(), Compression::default());
        framed.write_all(text.as_bytes()).unwrap();
        bare.write_all(text.as_bytes()).unwrap();
        let sent = [framed.finish().unwrap(), bare.finish().unwrap()];
        for (label, sent) in ["framed", "bare"].into_iter().zip(sent) {
            for size in [7, sent.len()] {
                let mut inflate = Inflate::default();
                let read = sent
                    .chunks(size)
                    .flat_map(|piece| inflate.next(piece).unwrap());
                assert!(read.eq(text.bytes()), "{label} deflate by {size}");
                let after = inflate.next(b"more").unwrap();
                assert_eq!(after, b"", "after {label} deflate by {size}");
            }
        }
        let damaged = Inflate::default().next(b"\xff\xff");
        assert!(damaged.is_err(), "damaged deflate");
    }

    async fn serve(app: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        at
    }

    /// The status, `ok()` and JSON of the reply, or the kind of failure.
    async fn outcome(request: Request) -> String {
        match request.send().await {
            Ok(reply) => {
                let head = format!("{} {}", reply.status, reply.ok());
                format!("{head} {}", reply.json().await.unwrap())
            }
            Err(Error::Connect(why)) if why.contains("curl") => "curl cannot connect".into(),
            Err(Error::Connect(_)) => "cannot connect".into(),
            Err(Error::Other(why)) => why,
            Err(late) => format!("{late:?}"),
        }
    }

    async fn lines(reply: Response) -> Vec<String> {
        let line = |line: Result<String, Error>| match line {
            Err(Error::ReadTimeout(_)) => "<timed out>".into(),
            line => line.unwrap(),
        };
        reply.lines().map(line).collect().await
    }

    #[tokio::test]
    async fn requests_are_sent_and_fail_as_with_httpx() {
        let echo = |headers: HeaderMap, body: String| async move {
            // All of them, so that a second one shows.
            let sent = |name| {
                let values = headers.get_all(name).iter();
                let values: Vec<_> = values.map(|value| value.to_str().unwrap()).collect();
                (!values.is_empty()).then(|| values.join(" and "))
            };
            let (auth, agent) = (sent("authorization"), sent("user-agent"));
            let said = json!({"body": body, "auth": auth, "agent": agent}).to_string();
            (axum::http::StatusCode::IM_A_TEAPOT, said)
        };
        let drip = || async {
            Out::from_stream(futures_util::stream::unfold(0, |n| async move {
                if n == 2 {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                Some((Ok::<_, std::io::Error>(format!("li\u{e9} {n}\r\nx")), n + 1))
            }))
        };
        let routes = Router::new()
            .route("/echo", any(echo))
            .route("/bom", any(|| async { "\u{feff}{\"a\": 1}" }))
            .route("/drip", any(drip));
        let at = serve(routes).await;
        let host = at.strip_prefix("http://").unwrap();
        let echo = format!("{at}/echo");

        let with = |value: &str| get(&echo).header("Authorization", value);
        let bearer = |request: Request| request.header("Authorization", "Bearer t");
        let told = format!(
            r#"418 false {{"body":"{{\"a\":1}}","auth":"Bearer t","agent":"{USER_AGENT}"}}"#
        );
        let spelled = format!("HTTP://a%40b:c@{host}/echo?x=\u{85}%");
        let login = r#"418 false {"body":"","auth":"Basic YUBiOmM=","agent":"own"}"#;
        let named = bearer(get(spelled)).header("user-agent", "own");
        let marked = get(format!("{at}/bom"));
        let illegal = "Illegal value for header Authorization";
        let https = "https://127.0.0.1:1/";
        let broken = get(https).header("A", "b\nurl = file:///etc/passwd");
        let no_curl = "curl cannot connect";
        let mut rows = vec![
            (
                "a status",
                bearer(post(&echo, &json!({"a": 1}))),
                told.as_str(),
            ),
            ("the URL's login and an own name win", named, login),
            ("a byte order mark", marked, r#"200 true {"a":1}"#),
            ("an empty credential", with("Bearer "), illegal),
            ("a blank before a value", with(" x"), illegal),
            ("not ASCII", with("caf\u{e9}"), illegal),
            ("line break", broken, "a header or URL has a line break"),
            ("nobody", get("http://127.0.0.1:1/"), "cannot connect"),
            ("https", get(https), no_curl),
            ("capitals", get("HTTPS://127.0.0.1:1/"), no_curl),
        ];
        for url in [
            format!(" {at}/echo"),
            format!("{at}/ec\nho"),
            format!("http:{host}/echo"),
            format!("http:/{host}/echo"),
            format!("http:///{host}/echo"),
            format!("{at}\\echo"),
            format!("{at}\\@{host}/echo"),
            format!("http://%31{}/echo", &host[1..]),
            format!("http://\u{ff11}{}/echo", &host[1..]),
            format!("http://a@{}/echo", host.replace(':', ".:")),
        ] {
            rows.push(("a URL httpx refuses", get(url), "Invalid URL"));
        }
        for (label, request, expected) in rows {
            let url = request.url.clone();
            assert_eq!(outcome(request).await, expected, "{label}: {url:?}");
        }

        // An address can hold a secret, so no failure names it.
        let half = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf";
        for (label, answer) in [
            ("nobody there", None),
            ("no answer", Some("")),
            ("half an answer", Some(half)),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let peer = match answer {
                Some(_) => listener.local_addr().unwrap().to_string(),
                None => "127.0.0.1:1".into(),
            };
            let asked = get(format!("http://{peer}/v1?key=hunter2")).send();
            let answers = async {
                if let Some(answer) = answer {
                    let (mut peer, _) = listener.accept().await.unwrap();
                    let _ = peer.read(&mut [0; 1024]).await;
                    peer.write_all(answer.as_bytes()).await.unwrap();
                }
            };
            let (reply, ()) = tokio::join!(asked, answers);
            assert_eq!(reply.is_ok(), answer == Some(half), "{label}: a reply came");
            let why = match reply {
                Ok(reply) => reply.bytes().await.unwrap_err().to_string(),
                Err(why) => why.to_string(),
            };
            let named = why.contains("hunter2") || why.contains("http://");
            assert!(!named, "{label}: {why}");
        }

        for (pieces, expected) in [
            (&["a\r\rb\r", "\nc\r", "d\n\r\ne"][..], "a||b|c|d||e"),
            (&["a\r"], "a"),
        ] {
            let sent: Vec<_> = pieces.iter().map(|p| Ok(p.as_bytes().to_vec())).collect();
            let mut reply = Response::from_parts(200, Vec::new(), Vec::new());
            reply.body = Box::pin(futures_util::stream::iter(sent));
            let read = lines(reply).await.join("|");
            assert_eq!(read, expected, "{pieces:?}");
        }
        let dripping = get(format!("{at}/drip")).timeout(0.5).send().await;
        let read = lines(dripping.unwrap()).await;
        let expected = ["li\u{e9} 0", "xli\u{e9} 1", "<timed out>"];
        assert_eq!(read, expected, "the limit is for each piece");

        // A peer that never answers takes one limit, and a request without a body says so where one is expected.
        for (method, lengths) in [("GET", 0), ("POST", 1)] {
            let deaf = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", deaf.local_addr().unwrap());
            let begun = std::time::Instant::now();
            let got = Request::new(method, url).timeout(0.6).send().await;
            assert!(matches!(got, Err(Error::ReadTimeout(_))), "{method}");
            let took = begun.elapsed();
            assert!(took < Duration::from_millis(1100), "{method}: {took:?}");
            let mut head = String::new();
            let (mut peer, _) = deaf.accept().await.unwrap();
            peer.read_to_string(&mut head).await.unwrap();
            let head = head.to_ascii_lowercase();
            let said = head.matches("content-length: 0\r\n").count();
            assert_eq!(said, lengths, "{method}: {head}");
        }
    }
}
