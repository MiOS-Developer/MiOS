// AI-hint: Reads the headers, cookies, forms and addresses of a sign-in request by the rules of the Python service, and builds the plain answers.
// AI-related: src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/mios/agent-pipe/mios_pipe/auth.py
use super::*;
use crate::access::authn::ip_address;
use axum::{http::StatusCode, response::IntoResponse, RequestExt};
use std::{fmt::Write, net::IpAddr};

/// Pages that services write and the Portal shows as its own: no other page may send the browser there.
const SERVICE_PAGES: [&str; 2] = ["/portal/proxy/", "/portal/search"];

// ---- reading requests --------------------------------------------------------------------------

/// A header, its bytes taken as Latin-1; the first when there are several.
pub(super) fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    Some(latin1(headers.get(name)?))
}

pub(super) fn latin1(value: &HeaderValue) -> String {
    value.as_bytes().iter().map(|byte| *byte as char).collect()
}

/// `authorization` after its first seven characters, which should be "Bearer ".
pub(super) fn bearer(headers: &HeaderMap) -> String {
    let text = header_text(headers, "authorization").unwrap_or_default();
    text.chars().skip(7).collect::<String>().trim().to_owned()
}

/// The credential in `authorization`, with or without "Bearer " before it.
pub(super) fn credential(headers: &HeaderMap) -> String {
    let text = header_text(headers, "authorization").unwrap_or_default();
    text.strip_prefix("Bearer ")
        .unwrap_or(&text)
        .trim()
        .to_owned()
}

/// A cookie as Python's http.cookies reads it; the last when there are several.
pub(super) fn cookie(conn: &Parts, name: &str) -> Option<String> {
    let headers = conn.headers.get_all(header::COOKIE);
    let all: Vec<String> = headers.iter().map(latin1).collect();
    all.iter()
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.split_once('='))
        .rfind(|(have, _)| have.trim() == name)
        .map(|(_, value)| unquote_cookie(value.trim()))
}

pub(super) fn unquote_cookie(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let (mut text, mut rest) = (String::new(), inner);
    while let Some(at) = rest.find('\\') {
        text.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let octal = rest
            .get(..3)
            .filter(|digits| digits.starts_with(['0', '1', '2', '3']));
        if let Some(code) = octal.and_then(|digits| u8::from_str_radix(digits, 8).ok()) {
            text.push(code as char);
            rest = &rest[3..];
        } else if let Some(plain) = rest.chars().next() {
            text.push(plain);
            rest = &rest[plain.len_utf8()..];
        } else {
            text.push('\\'); // a last one escapes nothing
        }
    }
    text + rest
}

pub(super) fn quote_cookie(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~:".contains(c);
    if value.chars().all(plain) && !value.is_empty() {
        return value.to_owned();
    }
    let mut text = String::from("\"");
    for c in value.chars() {
        match c {
            '"' | '\\' => text.extend(['\\', c]),
            _ if plain(c) || " ()/<=>?@[]{}".contains(c) => text.push(c),
            _ => drop(write!(text, "\\{:03o}", c as u32)),
        }
    }
    text + "\""
}

/// Undoes percent-encoding, in a form also "+" for a space.
pub(crate) fn unquote(text: &str, form: bool) -> String {
    let (mut bytes, mut rest) = (Vec::new(), text.as_bytes());
    while let [first, after @ ..] = rest {
        rest = after;
        let hex = |digit: &u8| (*digit as char).to_digit(16);
        match (first, after) {
            (b'%', [high, low, after @ ..]) if hex(high).is_some() && hex(low).is_some() => {
                let value = hex(high).unwrap_or(0) * 16 + hex(low).unwrap_or(0);
                bytes.push(value as u8);
                rest = after;
            }
            (b'+', _) if form => bytes.push(b' '),
            _ => bytes.push(*first),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `urllib.parse.quote`, for the characters that need it.
pub(super) fn quote(text: &str, safe: &str) -> String {
    text.bytes().fold(String::new(), |mut quoted, byte| {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || "_.-~".contains(c) || safe.contains(c) {
            quoted.push(c);
        } else {
            let _ = write!(quoted, "%{byte:02X}");
        }
        quoted
    })
}

/// The fields of a query, empty ones too; of two with one name the last.
pub(super) fn query(conn: &Parts) -> HashMap<String, String> {
    let text = conn.uri.query().unwrap_or_default();
    let pairs = text.split('&').filter(|pair| !pair.is_empty());
    pairs
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .map(|(name, value)| (unquote(name, true), unquote(value, true)))
        .collect()
}

/// The filled-in fields of a posted form, or the answer for a body that cannot be read.
pub(super) async fn form(conn: &Parts, body: Body) -> Result<HashMap<String, String>, Response> {
    let bytes = whole(conn, body).await?;
    let text = String::from_utf8_lossy(&bytes);
    let pairs = text.split('&').filter_map(|pair| pair.split_once('='));
    let filled = pairs.filter(|(_, value)| !value.is_empty());
    Ok(filled
        .map(|(name, value)| (unquote(name, true), unquote(value, true)))
        .collect())
}

/// The body, within the size limit every route has.
pub(super) async fn whole(conn: &Parts, body: Body) -> Result<Bytes, Response> {
    let request = Request::from_parts(conn.clone(), body);
    let read = request.extract::<Bytes, _>().await;
    read.map_err(IntoResponse::into_response)
}

/// Whether the request asks for a websocket.
pub(super) fn is_websocket(headers: &HeaderMap) -> bool {
    let has = |name, want: &str| {
        let text = header_text(headers, name).unwrap_or_default();
        text.split(',')
            .any(|token| token.trim().eq_ignore_ascii_case(want))
    };
    has("connection", "upgrade") && has("upgrade", "websocket")
}

/// The path without percent-encoding. In the gates only refusals go by it.
pub(super) fn decoded_path(conn: &Parts) -> String {
    unquote(conn.uri.path(), false)
}

/// Lets the routes match the path without its percent-encoding, once every gate has passed the request. A path the gates
/// know by name stays as it was sent and so finds no route: they did not recognise it.
pub async fn route_decoded_path(mut request: Request) -> Request {
    let sent = request.uri();
    if !sent.path().contains('%') {
        return request;
    }
    let path = unquote(sent.path(), false);
    if path.starts_with("/portal/") || SIGN_IN_PATHS.contains(&path.as_str()) {
        return request;
    }
    let query = sent.query().map(|query| format!("?{query}"));
    let target = quote(&path, "/:@!$&'()*+,;=") + &query.unwrap_or_default();
    if let Ok(uri) = target.parse() {
        *request.uri_mut() = uri;
    }
    request
}

// ---- answers -----------------------------------------------------------------------------------

pub(super) fn respond(
    status: u16,
    headers: &[(HeaderName, &str)],
    body: impl Into<Body>,
) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or_default();
    for (name, value) in headers {
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

pub(super) fn json_answer(status: u16, body: &Value, headers: &[(HeaderName, &str)]) -> Response {
    let mut all = vec![(header::CONTENT_TYPE, "application/json")];
    all.extend_from_slice(headers);
    respond(status, &all, body.to_string())
}

pub(super) const NO_STORE: (HeaderName, &str) = (header::CACHE_CONTROL, "no-store");

pub(super) fn refuse(error: &str, status: u16) -> Response {
    json_answer(status, &json!({ "error": error }), &[NO_STORE])
}

/// How a websocket is refused before it opens.
pub(super) fn closed() -> Response {
    respond(403, &[], ())
}

pub(super) fn redirect(to: &str) -> Response {
    let to = quote(to, ":/%#?=@[]!$&'()*+,;");
    respond(303, &[(header::LOCATION, &to)], ())
}

pub(super) fn set_cookie(response: &mut Response, conn: &Parts, start: &str, path: &str) {
    let secure = ["", "; Secure"][usize::from(scope(conn).scheme == "https")];
    let text = format!("{start}; Path={path}; SameSite=lax{secure}");
    if let Ok(value) = HeaderValue::from_str(&text) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

/// Take an ended login's cookie away, so the login page does not trust it.
pub(super) fn forget(response: &mut Response, conn: &Parts) {
    let now = chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT");
    let name = own_cookie(conn, PORTAL_COOKIE);
    let start = format!("{name}=\"\"; expires={now}; Max-Age=0");
    set_cookie(response, conn, &start, "/");
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

// ---- addresses ---------------------------------------------------------------------------------

/// `urllib.parse.urlsplit`, the empty one for a bad address or port 0.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Url {
    pub(super) scheme: String,
    pub(super) netloc: String,
    pub(super) path: String,
    pub(super) query: String,
    pub(super) fragment: String,
}

impl Url {
    pub(super) fn of(text: &str) -> Url {
        Url::parse(text).unwrap_or_default()
    }

    fn parse(text: &str) -> Option<Url> {
        let text = text.trim_start_matches(|c: char| c <= ' ');
        let text = text.replace(['\t', '\r', '\n'], "");
        let is_scheme = |scheme: &str| {
            let legal = |c: char| c.is_ascii_alphanumeric() || "+-.".contains(c);
            scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(legal)
        };
        let (scheme, rest) = match text.split_once(':') {
            Some((scheme, rest)) if is_scheme(scheme) => (scheme.to_ascii_lowercase(), rest),
            _ => (String::new(), text.as_str()),
        };
        let (netloc, rest) = match rest.strip_prefix("//") {
            Some(rest) => rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len())),
            None => ("", rest),
        };
        let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let url = Url {
            scheme,
            netloc: netloc.into(),
            path: path.into(),
            query: query.into(),
            fragment: fragment.into(),
        };
        let (host, port) = url.host_port()?;
        let port_ok = port.is_empty()
            || port.bytes().all(|digit| digit.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port != 0);
        let paired = netloc.contains('[') == netloc.contains(']');
        (port_ok && paired && netloc.is_ascii() && !host.contains(['[', ']'])).then_some(url)
    }

    /// None for brackets that do not hold an IPv6 address (or a later form of one).
    fn host_port(&self) -> Option<(&str, &str)> {
        let place = self.netloc.rsplit('@').next()?;
        let Some((before, bracketed)) = place.split_once('[') else {
            return Some(place.split_once(':').unwrap_or((place, "")));
        };
        let (host, after) = bracketed.split_once(']')?;
        let future = || {
            let (version, rest) = host.strip_prefix('v')?.split_once('.')?;
            let hex = !version.is_empty() && version.bytes().all(|c| c.is_ascii_hexdigit());
            (hex && !rest.is_empty()).then_some(())
        };
        let known = matches!(ip_address(host), Some(IpAddr::V6(_))) || future().is_some();
        let port = match after {
            "" => "",
            _ => after.strip_prefix(':')?,
        };
        (before.is_empty() && known).then_some((host, port))
    }

    pub(super) fn hostname(&self) -> Option<String> {
        let host = self.host_port()?.0;
        let name = match host.split_once('%') {
            Some((name, zone)) => format!("{}%{zone}", name.to_lowercase()),
            None => host.to_lowercase(),
        };
        (!name.is_empty()).then_some(name)
    }

    /// Scheme, host and port, which make one site to a browser; None without a host.
    fn origin(&self) -> Option<(&str, String, Option<u16>)> {
        let port = self.host_port()?.1.parse().ok();
        let usual = match self.scheme.as_str() {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        };
        Some((&self.scheme, self.hostname()?, port.or(usual)))
    }

    pub(super) fn on_this_device(&self) -> bool {
        self.scheme == "http"
            && self
                .hostname()
                .is_some_and(|host| LOOPBACK.contains(&host.as_str()))
    }
}

/// The name or address in the request's Host; an address when it sent none, "" for a bad one.
pub(crate) fn requested_host(headers: &HeaderMap) -> String {
    let host = header_text(headers, "host").filter(|host| !host.is_empty());
    let host = host.as_deref().unwrap_or("[::]");
    url_hostname(&format!("//{host}")).unwrap_or_default()
}

/// Compares in the same time wherever the texts differ. An empty one equals nothing.
pub(crate) fn same(left: &str, right: &str) -> bool {
    let differ = left
        .bytes()
        .zip(right.bytes())
        .fold(0, |differ, (a, b)| differ | (a ^ b));
    left.len() == right.len() && !left.is_empty() && std::hint::black_box(differ) == 0
}

/// Python's `_url(text).hostname`: lower case, without the brackets of an IPv6 address; None for a bad address.
pub fn url_hostname(text: &str) -> Option<String> {
    Url::parse(text)?.hostname()
}

/// Whether the request was not sent by another site's page.
pub fn own_page(conn: &Parts) -> bool {
    let sent = |name: &str| header_text(&conn.headers, name);
    let Some(origin) = sent("origin") else {
        // A link from another page is fine, a picture or script it loads from here is not.
        let from = sent("sec-fetch-site").unwrap_or_else(|| "none".into());
        let path = decoded_path(conn);
        return ["none", "same-origin"].contains(&from.as_str())
            || sent("sec-fetch-mode").as_deref() == Some("navigate")
                && !SERVICE_PAGES.iter().any(|page| path.starts_with(page));
    };
    let scheme = match scope(conn).scheme.as_str() {
        "ws" => "http",
        "wss" => "https",
        scheme => scheme,
    };
    let host = sent("host").unwrap_or_default();
    let (theirs, ours) = (Url::of(&origin), Url::of(&format!("{scheme}://{host}")));
    // To a browser every machine of a tailnet is one site. A page cannot choose its own Origin, nor the Host it asks.
    theirs.origin().is_some() && theirs.origin() == ours.origin()
}

/// A plain page around this HTML, never cached.
pub fn page(html: &str, status: u16) -> Response {
    let text = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>MiOS sign-in</title>
<meta name="viewport" content="width=device-width, initial-scale=1"><meta name="color-scheme" content="light dark">
<style>body{{font:18px/1.5 system-ui,sans-serif;max-width:34em;margin:2em auto;padding:0 1em}}button,input{{font:inherit;padding:.4em 1em}}
li{{margin:.8em 0}}</style></head><body>{html}</body></html>"#
    );
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        NO_STORE,
        (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
    ];
    respond(status, &headers, text)
}
