// AI-hint: The /v1/audio routes: speech from the local text-to-speech service and transcriptions from the local speech-to-text service.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/audio.py, src/mios-rs/mios-agent-pipe/src/http.rs
use crate::{
    app::App,
    http,
    kernel::config::{env_str, toml_section},
    py::{self, strip},
    warning,
};
use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json,
};
use regex::bytes::Regex;
use serde_json::json;
use std::sync::Arc;

/// POST /v1/audio/speech and POST /v1/audio/transcriptions.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/v1/audio/speech", post(speech))
        .route("/v1/audio/transcriptions", post(transcriptions))
}

/// The service's URL: its own variable, else the loopback address with the port from the variable or `[ports]`.
fn service_url(app: &App, url_env: &str, port_env: &str, port_key: &str) -> Option<String> {
    let given = env_str(app, url_env, "");
    if !given.trim().is_empty() {
        let url = given.trim().trim_end_matches('/').to_owned();
        return Some(url).filter(|url| !url.is_empty());
    }
    let port = env_str(app, port_env, "");
    let port = Some(port.trim())
        .filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|port| port.parse::<u64>().ok())
        .filter(|port| *port > 0)
        .or_else(|| toml_section(app, "ports")[port_key].as_u64())
        .filter(|port| *port > 0)?;
    let host = [
        env_str(app, "MIOS_NETWORK_LOOPBACK", ""),
        py::str_or_empty(&toml_section(app, "network")["loopback"]),
    ]
    .iter()
    .map(|host| host.trim())
    .find(|host| !host.is_empty())
    .unwrap_or("127.0.0.1")
    .to_owned();
    Some(format!("http://{host}:{port}"))
}

fn default_voice(app: &App) -> String {
    let voice = env_str(app, "MIOS_SERVICES_PIPER_VOICE", "");
    if !voice.trim().is_empty() {
        return voice.trim().to_owned();
    }
    strip(&py::str_or_empty(
        &toml_section(app, "services")["piper"]["voice"],
    ))
    .to_owned()
}

fn bad_request(message: &str) -> Response {
    let error = json!({"message": message, "type": "invalid_request_error"});
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": error
        })),
    )
        .into_response()
}

fn server_error(status: StatusCode, message: &str, code: &str) -> Response {
    let error = json!({"message": message, "type": "server_error", "code": code});
    (status, Json(json!({ "error": error }))).into_response()
}

/// The kind of a transport failure, without the address or text it may carry.
fn kind(error: &http::Error) -> &'static str {
    match error {
        http::Error::ConnectTimeout(_) => "connect timeout",
        http::Error::ReadTimeout(_) => "read timeout",
        http::Error::Connect(_) => "connection failed",
        http::Error::Other(_) => "bad reply",
    }
}

async fn speech(State(app): State<Arc<App>>, body: Body) -> Response {
    let Some(base) = service_url(&app, "MIOS_PIPER_URL", "MIOS_PORTS_PIPER", "piper") else {
        return server_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Local Piper TTS service port is not configured in SSOT",
            "tts_unavailable",
        );
    };
    let parsed = to_bytes(body, usize::MAX).await.ok();
    let Some(body) = parsed.and_then(|body| py::loads_bytes(&body).ok()) else {
        return bad_request("invalid JSON body");
    };
    if py::truthy(&body) && !body.is_object() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    }
    let mut text = py::str_or_empty(&body["input"]);
    if text.is_empty() {
        text = py::str_or_empty(&body["text"]);
    }
    let text = strip(&text);
    if text.is_empty() {
        return bad_request("'input' text is required");
    }
    // Clients send generic voice names ("alloy") when none is configured; a Piper voice id has a locale tag.
    let asked = py::str_or_empty(&body["voice"]);
    let voice = if asked.contains(['-', '_']) {
        strip(&asked).to_owned()
    } else {
        default_voice(&app)
    };
    let mut payload = json!({"text": text});
    if !voice.is_empty() {
        payload["voice"] = voice.into();
    }
    let request = http::post(format!("{base}/synthesize"), &payload).timeout(30.0);
    let reply = async {
        let reply = request.send().await?;
        Ok((reply.status, reply.bytes().await?))
    };
    match reply.await {
        Ok((200, sound)) if !sound.is_empty() => {
            ([(header::CONTENT_TYPE, "audio/wav")], sound).into_response()
        }
        Ok((status, _)) => server_error(
            StatusCode::BAD_GATEWAY,
            &format!("Local Piper TTS synthesis failed (HTTP {status})"),
            "tts_failed",
        ),
        Err(why) => {
            warning!("audio/speech proxy to Piper failed: {}", kind(&why));
            server_error(
                StatusCode::BAD_GATEWAY,
                "Local Piper TTS service is unavailable",
                "tts_unavailable",
            )
        }
    }
}

async fn transcriptions(State(app): State<Arc<App>>, headers: HeaderMap, body: Body) -> Response {
    let Some(base) = service_url(&app, "MIOS_WHISPER_URL", "MIOS_PORTS_WHISPER", "whisper") else {
        return server_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Local Whisper STT service port is not configured in SSOT",
            "stt_unavailable",
        );
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .map(|value| latin1(value.as_bytes()))
        .unwrap_or_default();
    let body = to_bytes(body, usize::MAX).await.ok();
    let Some(fields) = body
        .as_ref()
        .and_then(|body| form_fields(&content_type, body))
    else {
        return bad_request("multipart/form-data body is required");
    };
    let field = |name: &str| fields.iter().rev().find(|field| field.name == name);
    let plain = |name: &str| {
        let field = field(name).filter(|field| field.file.is_none());
        field.map_or(String::new(), |field| strip(&text(field.data)).to_owned())
    };
    let Some((sound, (file_name, file_type))) =
        field("file").and_then(|field| Some((field.data, field.file.as_ref()?)))
    else {
        return bad_request("'file' upload field is required");
    };
    if sound.is_empty() {
        return bad_request("empty audio file");
    }
    let or = |text: &str, default: &str| if text.is_empty() { default } else { text }.to_owned();

    let mark = py::uuid_hex();
    let mut form = String::new();
    let language = plain("language");
    for (name, value) in [("response_format", "json"), ("language", &language)] {
        if !value.is_empty() {
            form.push_str(&format!(
                "--{mark}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            ));
        }
    }
    form.push_str(&format!(
        "--{mark}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
        escaped(&or(file_name, "audio.wav")),
        or(file_type, "audio/wav")
    ));
    let mut form = form.into_bytes();
    form.extend_from_slice(sound);
    form.extend_from_slice(format!("\r\n--{mark}--\r\n").as_bytes());

    let request = http::Request::new("POST", format!("{base}/inference"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={mark}"),
        )
        .body(form)
        .timeout(60.0);
    let reply = async {
        let reply = request.send().await?;
        match reply.status {
            200 => Ok(Ok(reply.json().await?)),
            status => Ok(Err(status)),
        }
    };
    match reply.await {
        Ok(Ok(parsed)) => {
            let text = strip(&py::str_or_empty(&parsed["text"])).to_owned();
            if plain("response_format").to_lowercase() == "text" {
                return text.into_response();
            }
            Json(json!({ "text": text })).into_response()
        }
        Ok(Err(status)) => server_error(
            StatusCode::BAD_GATEWAY,
            &format!("Local Whisper STT failed (HTTP {status})"),
            "stt_failed",
        ),
        Err(why) => {
            warning!(
                "audio/transcriptions proxy to Whisper failed: {}",
                kind(&why)
            );
            server_error(
                StatusCode::BAD_GATEWAY,
                "Local Whisper STT service is unavailable",
                "stt_unavailable",
            )
        }
    }
}

// ---- multipart/form-data -----------------------------------------------------------------------

const MAX_PARTS: usize = 1000;
const MAX_FIELD_BYTES: usize = 1 << 20;
const MAX_BOUNDARY_BYTES: usize = 256;
const MAX_HEADERS: usize = 8;
const MAX_HEADER_BYTES: usize = 4096 + 128;

struct Field<'a> {
    name: String,
    /// The file's name and content type; None for a plain field.
    file: Option<(String, String)>,
    data: &'a [u8],
}

/// The parts of a posted form, none for any other content type. None when the form is malformed or over a limit; a
/// part that is cut off is left out.
fn form_fields<'a>(content_type: &str, body: &'a [u8]) -> Option<Vec<Field<'a>>> {
    let (kind, options) = header_options(content_type);
    if kind != "multipart/form-data" {
        return Some(Vec::new());
    }
    let boundary = option(&options, "boundary")?;
    if boundary.len() > MAX_BOUNDARY_BYTES {
        return None;
    }
    let boundary = regex::escape(&boundary);
    let delimiter = Regex::new(&format!(
        r"(?:\A|\r\n)--{boundary}(?:(?P<end>--)|[ \t]*\r\n)"
    ))
    .ok()?;
    let start = body
        .iter()
        .position(|b| !b"\r\n".contains(b))
        .unwrap_or(body.len());
    let (body, mut at) = (&body[start..], 0);
    let mut fields = Vec::new();
    let mut files = 0;
    let mut found = delimiter.captures(body);
    if found.is_none() && !body.is_empty() {
        return None;
    }
    let opened = found.as_ref().and_then(|found| found.get(0));
    if body.first() == Some(&b'-') && opened.is_none_or(|opened| opened.start() != 0) {
        return None;
    }
    while let Some(opened) = found.filter(|found| found.name("end").is_none()) {
        at = opened.get(0)?.end().max(at);
        let (mut disposition, mut file_type, mut count) = (String::new(), None, 0);
        loop {
            let rest = &body[at..];
            let len = rest.windows(2).position(|pair| pair == b"\r\n");
            // The body may end inside a header; what is there of it is still checked.
            let line = &rest[..len.unwrap_or(rest.len())];
            if line.is_empty() || len.is_none() && line == b"\r" {
                if len.is_none() {
                    return Some(fields);
                }
                at += 2;
                break;
            }
            count += 1;
            let colon = line.iter().position(|b| *b == b':');
            let (name, value) = line.split_at(colon.unwrap_or(line.len()));
            let value = value.strip_prefix(b":").unwrap_or(value);
            let whole = match len {
                Some(_) => value,
                None => value.strip_suffix(b"\r").unwrap_or(value),
            };
            if count > MAX_HEADERS
                || line.len() > MAX_HEADER_BYTES
                || name.is_empty()
                || !name.iter().all(is_token)
                || whole.iter().any(|b| b"\r\n".contains(b))
            {
                return None;
            }
            let Some(len) = len else {
                return Some(fields);
            };
            colon?;
            at += len + 2;
            let value = latin1(value).trim_start_matches(' ').to_owned();
            match latin1(name).to_ascii_lowercase().as_str() {
                "content-disposition" => disposition = value,
                "content-type" => file_type = file_type.or(Some(value)),
                _ => {}
            }
        }
        let (_, options) = header_options(&disposition);
        let name = option(&options, "name")?;
        let file = option(&options, "filename").map(|name| (name, file_type.unwrap_or_default()));
        files += usize::from(file.is_some());
        if files > MAX_PARTS || fields.len() + 1 - files > MAX_PARTS {
            return None;
        }
        // The line break that ends the headers may also begin the next delimiter.
        found = delimiter.captures_at(body, at - 2);
        let end = found.as_ref().and_then(|found| found.get(0));
        let data = &body[at..end.map_or(body.len(), |end| end.start().max(at))];
        if file.is_none() && data.len() > MAX_FIELD_BYTES {
            return None;
        }
        if end.is_some() {
            fields.push(Field { name, file, data });
        }
    }
    Some(fields)
}

/// A byte that a header name may hold.
fn is_token(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b)
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// UTF-8, or Latin-1 when it is not.
fn text(bytes: &[u8]) -> String {
    std::str::from_utf8(bytes).map_or_else(|_| latin1(bytes), str::to_owned)
}

/// `type; key=value; key="value"` with lower-case type and keys. Extended `key*` values are not allowed in forms and
/// are left out.
fn header_options(value: &str) -> (String, Vec<(String, String)>) {
    let (mut segments, mut quoted, mut escaped) = (vec![String::new()], false, false);
    for c in value.chars() {
        if c == ';' && !quoted {
            segments.push(String::new());
            continue;
        }
        if let Some(segment) = segments.last_mut() {
            segment.push(c);
        }
        if escaped {
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        }
    }
    let kind = segments.remove(0).trim_matches([' ', '\t']).to_lowercase();
    let options = segments.iter().filter_map(|segment| {
        let (key, value) = segment.split_once('=').unwrap_or((segment, ""));
        let key = key.trim_matches([' ', '\t']).to_lowercase();
        let mut value = value.trim_matches([' ', '\t']).to_owned();
        if key.contains('*') {
            return None;
        }
        if let Some(inner) = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
        {
            value = inner.replace("\\\\", "\\").replace("\\\"", "\"");
        }
        // Some clients send the file's whole path.
        if key == "filename" && (value.get(1..3) == Some(":\\") || value.starts_with("\\\\")) {
            value = value.rsplit('\\').next().unwrap_or_default().to_owned();
        }
        Some((key, value))
    });
    (kind, options.collect())
}

/// The last value of `key`. The header was read as Latin-1, so its bytes are decoded again.
fn option(options: &[(String, String)], key: &str) -> Option<String> {
    let (_, value) = options.iter().rev().find(|(have, _)| have == key)?;
    let bytes: Vec<u8> = value.chars().filter_map(|c| u8::try_from(c).ok()).collect();
    Some(text(&bytes))
}

/// A file name for a quoted form parameter: it can end neither the quotes nor the line.
fn escaped(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '"' => "%22".into(),
            '\\' => "\\\\".into(),
            c if c < ' ' && c != '\u{1b}' => format!("%{:02X}", c as u32),
            c => c.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tower::ServiceExt;

    type Seen = Arc<Mutex<Vec<String>>>;

    /// Both services on one address; it keeps what it was sent, with the form's boundary replaced.
    async fn services() -> (Arc<App>, Seen) {
        let seen = Seen::default();
        let kept = seen.clone();
        let sound = |name: &'static str, reply: &'static str| {
            let kept = kept.clone();
            post(
                move |headers: HeaderMap, body: axum::body::Bytes| async move {
                    let kind = headers["content-type"].to_str().unwrap();
                    let mark = kind.split_once("boundary=").map_or("\0", |(_, mark)| mark);
                    let body = String::from_utf8(body.to_vec()).unwrap();
                    kept.lock()
                        .unwrap()
                        .push(format!("{name} {}", body.replace(mark, "MARK")));
                    reply
                },
            )
        };
        let at = axum::Router::new()
            .route("/synthesize", sound("speak", "RIFFdata"))
            .route(
                "/inference",
                sound("hear", "\u{feff}{\"text\": \"\\u001c hello \"}"),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, at).await });
        let toml = format!(
            "[ports]\npiper = {port}\nwhisper = {port}\n[services.piper]\nvoice = 'en_US-x'\n"
        );
        (App::for_test(&toml, &[]), seen)
    }

    async fn send(app: &Arc<App>, path: &str, kind: &str, body: Vec<u8>) -> (u16, String, String) {
        let request = axum::http::Request::post(path)
            .header("content-type", kind)
            .body(Body::from(body))
            .unwrap();
        let reply = router().with_state(app.clone()).oneshot(request).await;
        let reply = reply.unwrap();
        let kind = reply.headers()["content-type"].to_str().unwrap().to_owned();
        let status = reply.status().as_u16();
        let body = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        (status, kind, String::from_utf8(body.to_vec()).unwrap())
    }

    const FILE: &str = "Content-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\
                        Content-Type: audio/x\r\n\r\n";

    fn fault(message: &str, kind: &str, code: &str) -> String {
        let mut error = json!({"message": message, "type": kind});
        if !code.is_empty() {
            error["code"] = code.into();
        }
        json!({ "error": error }).to_string()
    }

    #[tokio::test]
    async fn recordings_are_forwarded_as_a_new_form_or_refused() {
        let (app, seen) = services().await;
        let path = "/v1/audio/transcriptions";
        let form = "multipart/form-data; boundary=B";
        let part = |head: &str| format!("Content-Disposition: form-data; {head}\r\n\r\n");
        let cases = [
            (
                format!(
                    "--B\r\n{FILE}SOUND\r\n--B\r\n{} de \r\n--B\r\n{}TEXT\r\n--B--\r\n",
                    part("name=\"language\"").replace("\r\n\r\n", "\r\n\r\n\u{1f}"),
                    part("name=\"response_format\"")
                ),
                "text/plain; charset=utf-8",
                "hello",
                "\r\n--MARK\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nde",
                "a.wav\"\r\nContent-Type: audio/x\r\n\r\nSOUND",
            ),
            (
                format!(
                    "preamble\r\n--B \t\r\n{}\r\n--Bx\r\n--B--tail",
                    part("NAME=file; filename=\"C:\\\\x\\\\q\\\"\u{e9};.wav\"")
                ),
                "application/json",
                "{\"text\":\"hello\"}",
                "",
                "q%22\u{e9};.wav\"\r\nContent-Type: audio/wav\r\n\r\n\r\n--Bx",
            ),
            (
                format!(
                    "\r\n--B\r\n{}S\r\n--B--",
                    part("name=\"file\"; filename=\"\"")
                ),
                "application/json",
                "{\"text\":\"hello\"}",
                "",
                "audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nS",
            ),
        ];
        for (body, kind, answer, language, file) in cases {
            let reply = send(&app, path, form, body.into()).await;
            assert_eq!(reply, (200, kind.into(), answer.into()), "{file}");
            assert_eq!(
                seen.lock().unwrap().pop().unwrap(),
                format!(
                    "hear --MARK\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson{language}\
                     \r\n--MARK\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file}\r\n--MARK--\r\n"
                ),
                "{file}"
            );
        }

        let malformed = "multipart/form-data body is required";
        let missing = "'file' upload field is required";
        let field = "--B\r\nContent-Disposition: form-data; name=\"file\"\r\n\r\n";
        #[rustfmt::skip]
        let bad = [
            (form, format!("--B\r\n{FILE}\r\n--B--"), "empty audio file"),
            (form, format!("--B\r\n{FILE}--B--"), "empty audio file"),
            (form, format!("{field}S\r\n--B--"), missing),
            (form, format!("--B\r\n{FILE}SOUND"), missing),
            (form, "--B\r\nContent-Dis".into(), missing),
            (form, String::new(), missing),
            (form, "--B\r\nContent-Disposition: form-data\r\n\r\nS\r\n--B--".into(), malformed),
            (form, format!("--C\r\n{FILE}S\r\n--C--"), malformed),
            (form, "hello".into(), malformed),
            (form, format!("{field}{}\r\n--B--", "a".repeat(MAX_FIELD_BYTES + 1)), malformed),
            (form, format!("--B\r\n{}{FILE}S\r\n--B--", "a: b\r\n".repeat(8)), malformed),
            (form, format!("--B\r\nA b: c\r\n{FILE}S\r\n--B--"), malformed),
            (form, format!("--B\r\nA: b\rc\r\n{FILE}S\r\n--B--"), malformed),
            ("multipart/form-data", format!("--B\r\n{FILE}S\r\n--B--"), malformed),
            ("application/json", "{}".into(), missing),
        ];
        for (kind, body, message) in bad {
            let start = py::head(&body, 60).to_owned();
            let reply = send(&app, path, kind, body.into()).await;
            let expected = fault(message, "invalid_request_error", "");
            assert_eq!((reply.0, reply.2), (400, expected), "{kind} {start:?}");
        }
        assert!(seen.lock().unwrap().is_empty());

        let failing = format!("{}/absent", service_url(&app, "", "", "whisper").unwrap());
        #[rustfmt::skip]
        let down = [
            ("no port", "", 503, "Local Whisper STT service port is not configured in SSOT", "stt_unavailable"),
            ("down", "http://127.0.0.1:1", 502, "Local Whisper STT service is unavailable", "stt_unavailable"),
            ("failing", &failing, 502, "Local Whisper STT failed (HTTP 404)", "stt_failed"),
        ];
        for (label, url, status, message, code) in down {
            let app = App::for_test("", &[("MIOS_WHISPER_URL", url)]);
            let body = format!("--B\r\n{FILE}S\r\n--B--");
            let reply = send(&app, path, form, body.into()).await;
            assert_eq!(
                (reply.0, reply.2),
                (status, fault(message, "server_error", code)),
                "{label}"
            );
        }
    }

    #[tokio::test]
    async fn speech_finds_its_service_and_voice_and_reports_failures() {
        let hosted = "[network]\nloopback = '127.0.0.9'\n[ports]\nwhisper = 81";
        let port = ("MIOS_PORTS_WHISPER", "18178");
        let host = ("MIOS_NETWORK_LOOPBACK", "localhost");
        let url = |url: &'static str| ("MIOS_WHISPER_URL", url);
        #[rustfmt::skip]
        let places = [
            (hosted, &[port][..], Some("http://127.0.0.9:18178")),
            (hosted, &[port, host], Some("http://localhost:18178")),
            (hosted, &[], Some("http://127.0.0.9:81")),
            ("", &[port], Some("http://127.0.0.1:18178")),
            (hosted, &[port, host, url("http://127.0.0.1:19001")], Some("http://127.0.0.1:19001")),
            (hosted, &[url(" http://127.0.0.1:19001/ ")], Some("http://127.0.0.1:19001")),
            ("", &[], None),
        ];
        for (toml, env, expected) in places {
            let app = App::for_test(toml, env);
            let got = service_url(&app, "MIOS_WHISPER_URL", "MIOS_PORTS_WHISPER", "whisper");
            assert_eq!(got.as_deref(), expected, "{toml} {env:?}");
        }

        let (app, seen) = services().await;
        let failing = format!("{}/absent", service_url(&app, "", "", "piper").unwrap());
        let served = |url: &str| App::for_test("", &[("MIOS_PIPER_URL", url)]);
        let (off, down) = (served(""), served("http://127.0.0.1:1/"));
        let failing = served(&failing);
        let hi = r#"{"input": "hi"}"#;
        let refused = |message| fault(message, "invalid_request_error", "");
        let failed = |message, code| fault(message, "server_error", code);
        let sound = || "RIFFdata".to_owned();
        #[rustfmt::skip]
        let cases = [
            (&app, r#"{"input": " hi ", "voice": "alloy"}"#, 200, sound(), Some(r#"{"text":"hi","voice":"en_US-x"}"#)),
            (&app, "\u{feff}{\"text\": \"\\u001chi\\u001f\", \"voice\": \"de_DE-y\"}", 200, sound(), Some(r#"{"text":"hi","voice":"de_DE-y"}"#)),
            (&app, r#"{"input": "Hello there.", "voice": "en_US-lessac-medium"}"#, 200, sound(), Some(r#"{"text":"Hello there.","voice":"en_US-lessac-medium"}"#)),
            (&app, "null", 400, refused("'input' text is required"), None),
            (&app, r#"{"input": ""}"#, 400, refused("'input' text is required"), None),
            (&app, r#"{"input": "   \n\t  "}"#, 400, refused("'input' text is required"), None),
            (&app, "{", 400, refused("invalid JSON body"), None),
            (&app, "[1]", 500, "Internal Server Error".to_owned(), None),
            (&off, hi, 503, failed("Local Piper TTS service port is not configured in SSOT", "tts_unavailable"), None),
            (&down, hi, 502, failed("Local Piper TTS service is unavailable", "tts_unavailable"), None),
            (&failing, hi, 502, failed("Local Piper TTS synthesis failed (HTTP 404)", "tts_failed"), None),
        ];
        for (app, body, status, answer, sent) in cases {
            let reply = send(app, "/v1/audio/speech", "application/json", body.into()).await;
            assert_eq!((reply.0, reply.2), (status, answer), "{body}");
            assert_eq!(reply.1 == "audio/wav", status == 200, "{body}");
            let got = seen.lock().unwrap().pop();
            assert_eq!(got, sent.map(|sent| format!("speak {sent}")), "{body}");
        }
    }
}
