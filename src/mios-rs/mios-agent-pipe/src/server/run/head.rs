// AI-hint: The heads of requests as the Python server reads them: what it takes that the HTTP library refuses, the other way round, percent-encoded paths, and which websocket handshakes are whole.
// AI-related: src/mios-rs/mios-agent-pipe/src/server/run.rs, src/mios-rs/mios-agent-pipe/src/server/run/wire.rs, usr/lib/mios/agent-pipe/server.py
use super::HEAD_BYTES;
use crate::auth::{quote, unquote};
use axum::{
    http::{
        header,
        uri::{InvalidUri, PathAndQuery},
        HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri,
    },
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use hyper::Version;
use tokio::io::ReadBuf;

// ---- the bytes of a connection ---------------------------------------------------------------

/// Reads along with the HTTP library, to find where each request begins.
#[derive(Default)]
pub(super) struct Heads {
    /// How many of the next bytes belong to no head; u64::MAX once the connection is not followed any more.
    through: u64,
    /// The start of a head that is not whole yet.
    held: Vec<u8>,
    /// What the HTTP library has not read yet.
    ready: Vec<u8>,
    given: usize,
}

impl Heads {
    pub(super) fn through(&self) -> usize {
        usize::try_from(self.through).unwrap_or(usize::MAX)
    }

    /// This many bytes went straight through.
    pub(super) fn passed(&mut self, bytes: usize) {
        if self.through != u64::MAX {
            self.through -= bytes as u64;
        }
    }

    /// Hands over what is ready; false when nothing is.
    pub(super) fn give(&mut self, buf: &mut ReadBuf<'_>) -> bool {
        let left = &self.ready[self.given..];
        if left.is_empty() {
            return false;
        }
        let some = &left[..left.len().min(buf.remaining())];
        buf.put_slice(some);
        self.given += some.len();
        if self.given == self.ready.len() {
            self.ready.clear();
            self.given = 0;
        }
        true
    }

    /// The other end sends no more.
    pub(super) fn end(&mut self) {
        self.ready.append(&mut self.held);
    }

    /// Takes the bytes read while `through` is 0.
    pub(super) fn take(&mut self, bytes: &[u8]) {
        let mut from = self.held.len().saturating_sub(2);
        self.held.extend_from_slice(bytes);
        while self.through == 0 && !self.held.is_empty() {
            if matches!(self.held[0], b'\r' | b'\n') {
                // The HTTP library skips an empty line before a request, the Python refuses it. So must this byte be.
                self.ready.push(0);
                self.through = u64::MAX;
            } else if let Some(end) = end_of_head(&self.held, from) {
                let (head, rest) = self.held.split_at(end);
                self.through = rest_after(head);
                if is_chunked(head) && breaks_chunks(rest) {
                    // The Python refuses what comes along with the head, the HTTP library only what a handler reads.
                    self.ready.push(0);
                }
                self.ready.extend(encoded(head));
                self.held.drain(..end);
                from = 0;
            } else if self.held.len() > HEAD_BYTES {
                self.through = u64::MAX;
            } else {
                return;
            }
            let through = self.through().min(self.held.len());
            self.ready.extend(self.held.drain(..through));
            self.passed(through);
        }
    }
}

/// Where the empty line that ends a head ends itself.
fn end_of_head(bytes: &[u8], from: usize) -> Option<usize> {
    (from..bytes.len()).find_map(|at| match &bytes[at..] {
        [b'\n', b'\n', ..] => Some(at + 2),
        [b'\n', b'\r', b'\n', ..] => Some(at + 3),
        _ => None,
    })
}

/// The head with the characters of its target percent-encoded that the Python takes and the HTTP library does not.
fn encoded(head: &[u8]) -> Vec<u8> {
    let line = head.iter().position(|b| *b == b'\n').unwrap_or(head.len());
    let target = head[..line].iter().position(|b| *b == b' ');
    let (method, rest) = head.split_at(target.unwrap_or(line));
    let (target, rest) = rest.split_at(line - method.len());
    let mut out = method.to_vec();
    for byte in target {
        match byte {
            b'"' | b'#' | b'<' | b'>' | b'`' => out.extend(format!("%{byte:02X}").bytes()),
            _ => out.push(*byte),
        }
    }
    out.extend(rest);
    out
}

/// The names and values of a head, or of the lines behind the last chunk.
fn fields(lines: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    lines.split(|b| *b == b'\n').map(|line| {
        let colon = line.iter().position(|b| *b == b':');
        let (name, value) = line.split_at(colon.unwrap_or(0));
        (name, value.get(1..).unwrap_or_default())
    })
}

fn is_chunked(head: &[u8]) -> bool {
    fields(head).skip(1).any(|(name, value)| {
        name.eq_ignore_ascii_case(b"transfer-encoding")
            && value.trim_ascii().eq_ignore_ascii_case(b"chunked")
    })
}

/// Whether these first bytes of a chunked body are wrong already, however it goes on.
fn breaks_chunks(mut rest: &[u8]) -> bool {
    loop {
        let Some(end) = rest.windows(2).position(|two| two == b"\r\n") else {
            return false;
        };
        let (line, after) = (&rest[..end], &rest[end + 2..]);
        let digits = line.iter().take_while(|b| b.is_ascii_hexdigit()).count();
        let (size, more) = line.split_at(digits);
        let plain = match more {
            [b';', extension @ ..] => !extension.contains(&b'\n'),
            _ => more.iter().all(|b| matches!(b, b' ' | b'\t')),
        };
        let size = std::str::from_utf8(size).ok().filter(|_| digits <= 20);
        let size = size.and_then(|size| u128::from_str_radix(size, 16).ok());
        let Some(size) = size.filter(|_| plain) else {
            return true;
        };
        if size == 0 {
            return breaks_trailer(after);
        }
        let behind = usize::try_from(size)
            .ok()
            .and_then(|size| after.get(size..));
        match behind {
            Some([b'\r', b'\n', next @ ..]) => rest = next,
            None | Some([] | [b'\r']) => return false,
            Some(_) => return true,
        }
    }
}

/// Whether the headers behind the last chunk are whole and one of them is none.
fn breaks_trailer(lines: &[u8]) -> bool {
    if matches!(lines, [b'\n', ..] | [b'\r', b'\n', ..]) {
        return false;
    }
    let Some(end) = end_of_head(lines, 0) else {
        return false;
    };
    let whole = lines[..end].trim_ascii_end();
    whole.split(|b| *b == b'\n').enumerate().any(|(n, line)| {
        let folded = n > 0 && matches!(line, [b' ' | b'\t', ..]);
        !folded && fields(line).any(|(name, _)| HeaderName::from_bytes(name).is_err())
    })
}

/// The length of the body behind a head; u64::MAX when only the HTTP library can tell where the next head begins.
fn rest_after(head: &[u8]) -> u64 {
    let mut length = None;
    for (name, value) in fields(head).skip(1) {
        if name.eq_ignore_ascii_case(b"content-length") {
            let digits = std::str::from_utf8(value).unwrap_or("").trim();
            let plain = length.is_none() && digits.bytes().all(|b| b.is_ascii_digit());
            length = Some(digits.parse().ok().filter(|_| plain).unwrap_or(u64::MAX));
        } else if name.eq_ignore_ascii_case(b"transfer-encoding")
            || name.eq_ignore_ascii_case(b"upgrade")
        {
            return u64::MAX;
        }
    }
    if head.starts_with(b"CONNECT ") {
        return u64::MAX;
    }
    length.unwrap_or(0)
}

// ---- the parsed head -------------------------------------------------------------------------

/// The address with its path decoded once, as the Python's gates and routes see it, and only what must be encoded again;
/// None when that changes nothing. A whole URL, which only a proxy is asked for, is a path that nothing serves.
/// An error when this spelling is longer than an address can be: the encoded one must not pass in its place.
pub(super) fn respelled(uri: &Uri) -> Result<Option<Uri>, InvalidUri> {
    if uri.authority().is_some() {
        return format!("/{uri}").parse().map(Some);
    }
    if !uri.path().contains('%') {
        return Ok(None);
    }
    let path = quote(&unquote(uri.path(), false), "/:@!$&'()*+,;=[]");
    let whole = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    let plain = Uri::from(PathAndQuery::try_from(whole)?);
    Ok(Some(plain).filter(|plain| plain != uri))
}

/// Whether the body is framed in a way the Python knows: by its length, or in chunks and nothing else.
pub(super) fn is_plainly_framed(headers: &HeaderMap) -> bool {
    let mut codings = headers.get_all(header::TRANSFER_ENCODING).iter();
    codings
        .next()
        .is_none_or(|coding| coding.as_bytes().eq_ignore_ascii_case(b"chunked"))
        && codings.next().is_none()
}

/// The headers and the length of a line the Python's websocket library reads.
const WEBSOCKET_HEADERS: usize = 128;
const WEBSOCKET_LINE: usize = 8192;

/// The refusal of a request that asks for a websocket and is no whole handshake. A websocket passes no HTTP gate, so what
/// only looks like one must not reach a handler that answers plain requests.
pub(super) fn refuse_handshake<B>(request: &hyper::Request<B>) -> Option<Response> {
    let why = handshake(request).err()?;
    let (status, upgrade, more) = match why {
        Refused::Bad(_) => (StatusCode::BAD_REQUEST, None, ""),
        Refused::Upgrade(_) => (
            StatusCode::UPGRADE_REQUIRED,
            Some((header::UPGRADE, HeaderValue::from_static("websocket"))),
            "\nYou cannot access a WebSocket server directly with a browser. You need a WebSocket client.\n",
        ),
    };
    let (Refused::Bad(why) | Refused::Upgrade(why)) = why;
    let headers = [
        (header::CONNECTION, "close"),
        (header::CONTENT_TYPE, "text/plain"),
    ];
    let text = format!("Failed to open a WebSocket connection: {why}.\n{more}");
    let mut response = (status, headers, text).into_response();
    response.headers_mut().extend(upgrade);
    Some(response)
}

enum Refused {
    Bad(String),
    Upgrade(String),
}

fn handshake<B>(request: &hyper::Request<B>) -> Result<(), Refused> {
    let malformed = |why: &str| {
        let why = format!("did not receive a valid HTTP request; {why}");
        Err(Refused::Bad(why))
    };
    let (method, headers) = (request.method(), request.headers());
    let target = request.uri().to_string();
    // "METHOD TARGET HTTP/1.1" and "NAME: VALUE", each with its line end.
    if method.as_str().len() + target.len() + 12 > WEBSOCKET_LINE {
        return malformed("line too long");
    }
    if method != Method::GET {
        return malformed(&format!("unsupported HTTP method: {method}"));
    }
    if request.version() != Version::HTTP_11 {
        return malformed(&format!(
            "unsupported HTTP version: {:?}",
            request.version()
        ));
    }
    if headers.len() > WEBSOCKET_HEADERS {
        return malformed("too many HTTP headers");
    }
    if headers
        .iter()
        .any(|(name, value)| name.as_str().len() + value.len() + 4 > WEBSOCKET_LINE)
    {
        return malformed("line too long");
    }
    let upgrade = offers(headers, &header::CONNECTION, "Connection", "token")?;
    if !upgrade.iter().any(|o| o.eq_ignore_ascii_case("upgrade")) {
        let why = format!("invalid Connection header: {}", upgrade.join(", "));
        return Err(Refused::Upgrade(why));
    }
    let protocols = offers(headers, &header::UPGRADE, "Upgrade", "protocol")?;
    if !matches!(&protocols[..], [only] if only.eq_ignore_ascii_case("websocket")) {
        let why = format!("invalid Upgrade header: {}", protocols.join(", "));
        return Err(Refused::Upgrade(why));
    }
    let key = only(headers, "Sec-WebSocket-Key")?;
    if !STANDARD.decode(&key).is_ok_and(|key| key.len() == 16) {
        return Err(invalid("Sec-WebSocket-Key", &key));
    }
    let version = only(headers, "Sec-WebSocket-Version")?;
    if version != "13" {
        return Err(invalid("Sec-WebSocket-Version", &version));
    }
    Ok(())
}

fn invalid(name: &str, value: &str) -> Refused {
    Refused::Bad(match value {
        "" => format!("empty {name} header"),
        _ => format!("invalid {name} header: {value}"),
    })
}

fn text_of(value: &HeaderValue) -> String {
    String::from_utf8_lossy(value.as_bytes()).into_owned()
}

/// A header that must be there once.
fn only(headers: &HeaderMap, name: &str) -> Result<String, Refused> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => Ok(text_of(value)),
        (None, _) => {
            let key = name.to_ascii_lowercase();
            Err(Refused::Bad(format!("missing {name} header; '{key}'")))
        }
        _ => Err(invalid(name, &format!("multiple values; '{name}'"))),
    }
}

/// The items of every header of this name: tokens, of which a protocol may have two with a slash between them.
fn offers(
    headers: &HeaderMap,
    name: &HeaderName,
    shown: &str,
    kind: &str,
) -> Result<Vec<String>, Refused> {
    let is_token = |c: char| c.is_ascii_alphanumeric() || "-!#$%&'*+.^_`|~".contains(c);
    let blank = |c: char| c == ' ' || c == '\t';
    let after_token = |text: &str| text.find(|c| !is_token(c)).unwrap_or(text.len());
    let mut items = Vec::new();
    for value in headers.get_all(name) {
        let text = text_of(value);
        let expected = |what: &str, rest: &str| {
            let at = text.chars().count() - rest.chars().count();
            invalid(shown, &format!("expected {what} at {at} in {text}"))
        };
        // An empty item counts for nothing, but the first header value must hold one that is not.
        let next = |rest: &str| {
            let separators = |c| c == ',' || blank(c);
            rest.len() - rest.trim_start_matches(separators).len()
        };
        let mut rest = match text.strip_prefix(',') {
            Some(_) => &text[next(&text)..],
            None => &text[..],
        };
        loop {
            let mut end = after_token(rest);
            if end == 0 {
                return Err(expected(kind, rest));
            }
            if let (Some(second), "protocol") = (rest[end..].strip_prefix('/'), kind) {
                end += match after_token(second) {
                    0 => 0,
                    more => more + 1,
                };
            }
            items.push(rest[..end].to_owned());
            rest = rest[end..].trim_start_matches(blank);
            if !rest.is_empty() && !rest.starts_with(',') {
                return Err(expected("comma", rest));
            }
            rest = &rest[next(rest)..];
            if rest.is_empty() {
                break;
            }
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::sched::tests::rows;

    /// What the HTTP library reads when `sent` arrives in pieces of this size.
    fn read(sent: &[u8], step: usize) -> Vec<u8> {
        let (mut heads, mut out) = (Heads::default(), Vec::new());
        let mut sent = sent;
        while !sent.is_empty() {
            let piece = step.min(sent.len());
            let piece = match heads.through() {
                0 => {
                    heads.take(&sent[..piece]);
                    piece
                }
                through => {
                    let piece = piece.min(through);
                    out.extend(&sent[..piece]);
                    heads.passed(piece);
                    piece
                }
            };
            sent = &sent[piece..];
            let mut room = [0; 5];
            let mut buf = ReadBuf::new(&mut room);
            while heads.give(&mut buf) {
                out.extend(buf.filled());
                buf.clear();
            }
        }
        heads.end();
        out.extend(heads.ready);
        out
    }

    #[test]
    fn heads_are_handed_over_as_the_python_reads_them() {
        let quoted = "GET /a?b=\"<c>\"`# HTTP/1.1\r\nHost: \"<x>\"\r\n";
        let encoded = "GET /a?b=%22%3Cc%3E%22%60%23 HTTP/1.1\r\nHost: \"<x>\"\r\n";
        let body = "GET /\"<\r\n\r\n\"";
        let length = format!("content-length: {}\r\n\r\n{body}", body.len());
        let chunks = "Transfer-Encoding: chunked\r\n\r\n1\r\n<\r\n0\r\n\r\n";
        let long = format!("GET /{} HTTP/1.1", "<".repeat(HEAD_BYTES));
        for (sent, seen) in [
            // One after the other, also behind a body.
            (
                format!("{quoted}\r\n{quoted}{length}{quoted}\r\n"),
                format!("{encoded}\r\n{encoded}{length}{encoded}\r\n"),
            ),
            (
                quoted.replace('\r', "") + "\n",
                encoded.replace('\r', "") + "\n",
            ),
            // What follows chunks or an upgrade, or a length that is none, is left alone.
            (
                format!("{quoted}{chunks}{quoted}\r\n"),
                format!("{encoded}{chunks}{quoted}\r\n"),
            ),
            (
                format!("{quoted}Upgrade: websocket\r\n\r\n{quoted}\r\n"),
                format!("{encoded}Upgrade: websocket\r\n\r\n{quoted}\r\n"),
            ),
            (
                format!("{quoted}Content-Length: +1\r\n\r\n{quoted}\r\n"),
                format!("{encoded}Content-Length: +1\r\n\r\n{quoted}\r\n"),
            ),
            // Neither a method, nor half a head, nor one that is too long.
            (
                "G\"T / HTTP/1.1\r\n\r\n".into(),
                "G\"T / HTTP/1.1\r\n\r\n".into(),
            ),
            (quoted.into(), quoted.into()),
            (long.clone(), long),
            // An empty line before a request spoils it.
            (
                "\r\nGET / HTTP/1.1\r\n\r\n".into(),
                "\0\r\nGET / HTTP/1.1\r\n\r\n".into(),
            ),
            (format!("{quoted}\r\n\n"), format!("{encoded}\r\n\0\n")),
        ] {
            for step in [1, 2, 7, 40, 1 << 16] {
                let got = read(sent.as_bytes(), step);
                assert_eq!(String::from_utf8_lossy(&got), seen, "in steps of {step}");
            }
        }

        // A body that comes broken together with its head spoils it.
        let head = "POST / HTTP/1.1\r\nTransfer-Encoding: Chunked \r\n\r\n";
        for (body, broken) in [
            ("", false),
            ("z", false),
            ("zz\r\n", true),
            ("\r\n", true),
            ("-1\r\n", true),
            (" 3\r\nabc\r\n0\r\n\r\n", true),
            ("3 \t\r\nabc\r\n0\r\n\r\n", false),
            ("3;x=\"a;b\"\r\nabc\r\n0\r\n\r\n", false),
            ("3;x\nabc\r\n0\r\n\r\n", true),
            ("3\nabc\r\n0\r\n\r\n", true),
            ("3\r\nab", false),
            ("3\r\nabc\r", false),
            ("3\r\nabcX\r\n", true),
            ("3\r\nabc\n0\r\n\r\n", true),
            ("3\r\nabc\r\nzz\r\n", true),
            ("00000000000000000003\r\nabc\r\n0\r\n\r\n", false),
            ("000000000000000000003\r\nabc\r\n0\r\n\r\n", true),
            ("FFFFFFFFFFFFFFFFFFFF\r\n", false),
            ("0\r\nA: b\r\n c\r\n\r\n", false),
            ("0\r\nbad trailer\r\n\r\n", true),
            ("0\r\nbad trailer\r\n", false),
            ("0\r\n\r\nzz\r\n", false),
        ] {
            let sent = format!("{head}{body}");
            let seen = read(sent.as_bytes(), 1 << 16);
            let spoiled = if broken { "\0" } else { "" };
            assert_eq!(seen, format!("{spoiled}{sent}").as_bytes(), "{body:?}");
            // What follows later is for whoever reads the body.
            assert_eq!(read(sent.as_bytes(), head.len()), sent.as_bytes());
        }
    }

    #[tokio::test]
    async fn paths_are_decoded_once_and_half_a_handshake_is_refused() {
        // "=" keeps the address as it was sent.
        for [sent, seen] in rows(
            "/v1/%74ools          | /v1/tools
             /v1%2Fverbs?a=%2F    | /v1/verbs?a=%2F
             /a%2541%3Fb%23%00%   | /a%2541%3Fb%23%00%25
             /%ff/%C3%A9%20;=     | /%EF%BF%BD/%C3%A9%20;=
             /%2Fevil/x           | //evil/x
             /%6cogin?a=%6c       | /login?a=%6c
             /v1/%61gents%2F      | /v1/agents/
             /%2541%3f%%4         | /%2541%3F%25%254
             /a%2e%2E/%+1/%ff     | /a../%25+1/%EF%BF%BD
             /a%2e%2E/%+1/%é      | /a../%25+1/%25%C3%A9
             /v1/trace/%ff%fe     | /v1/trace/%EF%BF%BD%EF%BF%BD
             http://127.0.0.1:1/health?x=1 | /http://127.0.0.1:1/health?x=1
             /v1/tools?a=%2F      | =
             /login?a=%6c         | =
             *                    | =
             /                    | =",
        ) {
            let got = respelled(&sent.parse().unwrap()).unwrap();
            let got = got.map_or("=".into(), |uri| uri.to_string());
            assert_eq!(got, seen, "{sent}");
        }
        // Each of these bytes becomes nine.
        let long = format!("/%6cogin/{}", "%e9".repeat(9000));
        assert!(respelled(&long.parse().unwrap()).is_err());

        // Method, further headers or one that long, the four headers of a handshake ('' is an empty one, KEY a good
        // key), and the refusal; none for a whole handshake.
        for row in rows(
            "GET  | 124  | Upgrade                  | websocket      | KEY     | 13 |     |
             GET  | 0    | ,, keep-alive ,,Upgrade, | WebSocket      | KEY     | 13 |     |
             GET  | 125  | Upgrade                  | websocket      | KEY     | 13 | 400 | HTTP; too many HTTP headers.
             POST | 0    | Upgrade                  | websocket      | KEY     | 13 | 400 | HTTP; unsupported HTTP method: POST.
             GET  | long | Upgrade                  | websocket      | KEY     | 13 | 400 | HTTP; line too long.
             GET  | 0    | Upgrade                  | websocket      |         | 13 | 400 | missing Sec-WebSocket-Key header; 'sec-websocket-key'.
             GET  | 0    | Upgrade                  | websocket      | KEY KEY | 13 | 400 | invalid Sec-WebSocket-Key header: multiple values; 'Sec-WebSocket-Key'.
             GET  | 0    | Upgrade                  | websocket      | YWJj    | 13 | 400 | invalid Sec-WebSocket-Key header: YWJj.
             GET  | 0    | Upgrade                  | websocket      | KEY     | '' | 400 | empty Sec-WebSocket-Version header.
             GET  | 0    | Upgrade                  | websocket      | KEY     | 8  | 400 | invalid Sec-WebSocket-Version header: 8.
             GET  | 0    | a b, upgrade             | websocket      | KEY     | 13 | 400 | invalid Connection header: expected comma at 2 in a b, upgrade.
             GET  | 0    | Upgrade                  | ''             | KEY     | 13 | 400 | invalid Upgrade header: expected protocol at 0 in .
             GET  | 0    | Upgrade                  | h2c/1, websocket | KEY   | 13 | 426 | invalid Upgrade header: h2c/1, websocket.",
        ) {
            let [method, extra, connection, upgrade, keys, version, status, why] = row;
            let mut request = hyper::Request::builder().method(method).uri("/x");
            for n in 0..extra.parse().unwrap_or(0) {
                request = request.header(format!("x{n}"), "1");
            }
            if extra == "long" {
                request = request.header("x", "a".repeat(WEBSOCKET_LINE - 4));
            }
            let single = [("connection", connection), ("upgrade", upgrade), ("sec-websocket-version", version)];
            let keys = keys.split_whitespace().map(|key| ("sec-websocket-key", key));
            for (name, value) in single.into_iter().chain(keys) {
                let value = value.replace("''", "").replace("KEY", "dGhlIHNhbXBsZSBub25jZQ==");
                request = request.header(name, value);
            }
            let refusal = refuse_handshake(&request.body(()).unwrap());
            assert_eq!(refusal.is_none(), status.is_empty(), "{row:?}");
            let Some(refusal) = refusal else { continue };
            let (parts, body) = refusal.into_parts();
            let body = axum::body::to_bytes(body, 1 << 14).await.unwrap();
            let why = why.replace("HTTP; ", "did not receive a valid HTTP request; ");
            let hint = match status {
                "426" => "\nYou cannot access a WebSocket server directly with a browser. You need a WebSocket client.\n",
                _ => "",
            };
            let text = format!("Failed to open a WebSocket connection: {why}\n{hint}");
            assert_eq!(std::str::from_utf8(&body), Ok(&*text), "{row:?}");
            assert_eq!(parts.status.as_str(), status, "{row:?}");
            assert_eq!(parts.headers["content-type"], "text/plain", "{row:?}");
            assert_eq!(parts.headers["connection"], "close", "{row:?}");
            assert_eq!(parts.headers.contains_key("upgrade"), status == "426", "{row:?}");
        }
    }
}
