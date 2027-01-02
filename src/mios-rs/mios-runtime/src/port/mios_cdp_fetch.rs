// AI-hint: Reads a page's rendered title and text from the DevTools browser as one JSON line, and writes the CephFS client cache settings into the [client] section of ceph.conf.
// AI-related: usr/libexec/mios/mios-cdp-fetch, usr/libexec/mios/mios-ceph-configure, usr/libexec/mios/mios-hermes-browser
use crate::{
    shared::mios_public_web::{self, WEB},
    support::{self, at, config, float_repr, quiet_pipe, standard_flags, Json, Outcome},
};
use serde_json::{json, Value};
use std::{
    env, fs,
    net::{TcpStream, ToSocketAddrs},
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};
use tungstenite::{
    client::IntoClientRequest,
    protocol::{WebSocket, WebSocketConfig},
    Message,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-cdp-fetch", cdp_fetch),
    ("mios-ceph-configure", ceph_configure),
];

const DOC: &str = "mios-cdp-fetch <url> [max_chars]

Opens the url in a new tab of the DevTools browser (started when it is down), waits for
its text, prints one JSON line {url, title, text} and closes the tab. The text starts
with the first long paragraph and is cut to max_chars (default 6000). Only public pages are
read: no address inside this machine or its networks, also when a page leads there.";

/// The main text, led by its first real paragraph. `toWellFormed` replaces an emoji the cut split in half.
const TEXT: &str = "(function(){var e=document.querySelector(\
'#mw-content-text .mw-parser-output,main,article,#content,[role=main]')||document.body;\
var lead='';var ps=e.querySelectorAll('p');\
for(var i=0;i<ps.length;i++){var t=(ps[i].innerText||'').trim();if(t.length>60){lead=t;break;}}\
return ((lead?lead+'\\n\\n':'')+(e.innerText||'')).slice(0,MAX).toWellFormed();})()";

/// The longest wait for the next DevTools message; pings do not extend it.
const REPLY_LIMIT: Duration = Duration::from_secs(25);

fn cdp_fetch(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-cdp-fetch", DOC, args) {
        return code;
    }
    let Some(url) = args.first() else {
        eprintln!("usage: mios-cdp-fetch <url> [max_chars]");
        return 2;
    };
    let set = |name| env::var(name).ok().filter(|value| !value.is_empty());
    let base = set("MIOS_SERVICES_WEBTOOLS_CDP_URL").unwrap_or_else(|| {
        let port = set("MIOS_PORTS_CHROME_CDP").unwrap_or_else(|| "9222".into());
        format!("http://127.0.0.1:{port}")
    });
    match fetch(&base, url, args.get(1).map_or("6000", String::as_str)) {
        Ok(line) => {
            quiet_pipe();
            println!("{line}");
            0
        }
        Err(error) => {
            eprintln!("mios-cdp-fetch: {error}");
            1
        }
    }
}

fn fetch(base: &str, url: &str, max_chars: &str) -> Outcome<String> {
    let max_chars: i64 = max_chars
        .trim()
        .parse()
        .map_err(|_| format!("max_chars is not a number: {max_chars}"))?;
    mios_public_web::check(&WEB, url)?;
    if !ensure_browser(base) {
        return Err(format!("CDP browser not available on {base}").into());
    }
    let tab = devtools(base, "PUT", &format!("/json/new?{}", quoted(url)))?;
    let socket = tab["webSocketDebuggerUrl"]
        .as_str()
        .ok_or("no webSocketDebuggerUrl for tab")?;
    let page = read_page(socket, max_chars);
    if let Some(id) = tab["id"].as_str() {
        // The answer is Chrome's plain-text notice, or an error no caller can act on.
        let _ = devtools(base, "PUT", &format!("/json/close/{id}"));
    }
    let (title, text) = page?;
    let row = |key: &str, value: &str| (key.to_owned(), Json::Str(value.to_owned()));
    Ok(Json::Dict(vec![
        row("url", url),
        row("title", &title),
        row("text", &text),
    ])
    .dumps(false, true))
}

fn devtools(base: &str, method: &str, path: &str) -> Outcome<Value> {
    let url = format!("{base}{path}");
    // A PUT with no body goes out chunked, and Chrome drops the connection on the chunk that ends it.
    let body = (method == "PUT").then_some(&b""[..]);
    let reply = support::http(method, &url, &[], body, Duration::from_secs(8))?;
    if reply.status >= 400 {
        return Err(format!("{method} {path}: HTTP {}", reply.status).into());
    }
    Ok(serde_json::from_slice(&reply.body)?)
}

/// `urllib.parse.quote(url, safe=":/?&=%#@")`
fn quoted(url: &str) -> String {
    url.bytes().fold(String::new(), |out, byte| {
        if byte.is_ascii_alphanumeric() || b"_.-~:/?&=%#@".contains(&byte) {
            out + char::from(byte).encode_utf8(&mut [0; 4])
        } else {
            out + &format!("%{byte:02X}")
        }
    })
}

fn ensure_browser(base: &str) -> bool {
    let up = || devtools(base, "GET", "/json/version").is_ok();
    if up() {
        return true;
    }
    let started = support::run(
        &["mios-hermes-browser", "ensure"],
        None,
        Some(Duration::from_secs(40)),
    );
    // Exit 3: this host does not run the agent browser, so no port will ever open.
    if let Some(refused) = started.ok().filter(|done| done.code == 3) {
        eprint!("{}", String::from_utf8_lossy(&refused.stderr));
        return false;
    }
    (0..20).any(|_| {
        sleep(Duration::from_secs(1));
        up()
    })
}

fn read_page(url: &str, max_chars: i64) -> Outcome<(String, String)> {
    let request = url.into_client_request()?;
    let uri = request.uri();
    if uri.scheme_str() != Some("ws") {
        return Err("the tab's debugger URL is not ws://".into());
    }
    let host = uri.host().unwrap_or_default();
    let limit = Duration::from_secs(15);
    // `localhost` can name ::1 first while the browser listens on 127.0.0.1 only.
    let mut tried = Err("the tab's debugger host has no address".into());
    for address in format!("{host}:{}", uri.port_u16().unwrap_or(80)).to_socket_addrs()? {
        tried = TcpStream::connect_timeout(&address, limit).map_err(|error| error.to_string());
        if tried.is_ok() {
            break;
        }
    }
    let stream = tried?;
    stream.set_read_timeout(Some(limit))?;
    // Chrome sends a reply as one frame, so a frame may be as large as a message (64 MiB).
    let sizes = WebSocketConfig::default();
    let sizes = sizes.max_frame_size(sizes.max_message_size);
    let (mut socket, _) = tungstenite::client::client_with_config(request, stream, Some(sizes))
        .map_err(|error| format!("DevTools handshake: {error}"))?;
    socket.get_ref().set_read_timeout(Some(REPLY_LIMIT))?;

    for id in 1..=40 {
        let size = "(document.body && document.body.innerText || '').length";
        if evaluate(&mut socket, id, size)?.as_i64() > Some(50) {
            break;
        }
        sleep(Duration::from_millis(500));
    }
    let mut text = |id, expression: &str| -> Outcome<String> {
        let value = evaluate(&mut socket, id, expression)?;
        Ok(value.as_str().unwrap_or_default().to_owned())
    };
    let page = (
        text(41, "document.title.toWellFormed()")?,
        text(42, &TEXT.replace("MAX", &max_chars.to_string()))?,
    );
    // Where redirects and the page's own scripts led by the time its text was read.
    mios_public_web::check(&WEB, &text(43, "location.href")?)?;
    Ok(page)
}

/// The value of `expression` in the page; null when the page threw or has none.
fn evaluate(socket: &mut WebSocket<TcpStream>, id: u32, expression: &str) -> Outcome<Value> {
    let params = json!({"expression": expression, "returnByValue": true});
    let command = json!({"id": id, "method": "Runtime.evaluate", "params": params});
    socket.send(Message::text(command.to_string()))?;
    let mut heard = Instant::now();
    loop {
        let message = socket.read()?;
        if message.is_text() || message.is_binary() {
            let mut reply: Value = serde_json::from_slice(&message.into_data())?;
            if reply["id"] == id {
                return Ok(reply["result"]["result"]["value"].take());
            }
            heard = Instant::now();
        } else if heard.elapsed() > REPLY_LIMIT {
            return Err("DevTools sent no reply".into());
        }
    }
}

/// What a machine gets for a key [storage.cephfs] leaves out.
const CLIENT_DEFAULTS: [(&str, &str); 5] = [
    ("client_cache_size", "16384"),
    ("client_cache_after_readdir", "true"),
    ("client_readahead_max_bytes", "33554432"),
    ("client_reconnect_stale_interval", "30"),
    ("fuse_disable_pagecache", "false"),
];

fn ceph_configure(_: &[String]) -> i32 {
    let path = env::var("MIOS_CEPH_CONF").unwrap_or_else(|_| "/etc/ceph/ceph.conf".into());
    match configure_client(&path) {
        Ok(()) => {
            quiet_pipe();
            println!("Successfully configured [client] section in {path}");
            0
        }
        Err(error) => {
            eprintln!("mios-ceph-configure: error: {error}");
            1
        }
    }
}

fn configure_client(path: &str) -> Outcome<()> {
    let config = config()?;
    let settings = CLIENT_DEFAULTS.map(|(key, default)| {
        let value = match at(&config, &format!("storage.cephfs.{key}")) {
            None => default.to_owned(),
            Some(toml::Value::String(text)) => text.clone(),
            Some(toml::Value::Float(number)) => float_repr(*number),
            Some(other) => other.to_string(),
        };
        (key, value)
    });
    if let Some(folder) = Path::new(path).parent() {
        fs::create_dir_all(folder)?;
    }
    let (mut sections, faults) = match fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => parse_ini(&text),
            Err(_) => (Vec::new(), vec!["not UTF-8".into()]),
        },
        Err(_) => Default::default(),
    };
    if !faults.is_empty() {
        let faults = faults.join("; ");
        eprintln!("Warning: Failed to parse existing ceph.conf: {faults}. Overwriting.");
    }
    let client = section(&mut sections, "client");
    for (key, value) in settings {
        put(client, key, value);
    }
    fs::write(path, render_ini(&sections))
        .map_err(|error| format!("cannot write {path}: {error}"))?;
    Ok(())
}

type Section = (String, Vec<(String, String)>);

fn section<'a>(sections: &'a mut Vec<Section>, name: &str) -> &'a mut Vec<(String, String)> {
    let index = sections.iter().position(|section| section.0 == name);
    let index = index.unwrap_or_else(|| {
        sections.push((name.to_owned(), Vec::new()));
        sections.len() - 1
    });
    &mut sections[index].1
}

fn put(rows: &mut Vec<(String, String)>, key: &str, value: String) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.to_owned(), value)),
    }
}

/// configparser's reading: repeated sections merge, a deeper indent continues a value, comment lines
/// are dropped. A line that is neither is a fault and is left out; one before any section ends the read.
fn parse_ini(text: &str) -> (Vec<Section>, Vec<String>) {
    let (mut sections, mut faults) = (Vec::<Section>::new(), Vec::new());
    let mut current: Option<String> = None;
    let mut key: Option<String> = None;
    let mut indent = 0;
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for (number, line) in text.lines().enumerate() {
        let clean = line.trim();
        if clean.starts_with(['#', ';']) {
            continue;
        }
        let depth = line.chars().take_while(|c| c.is_whitespace()).count();
        if let (Some(name), Some(key)) = (&current, &key) {
            if clean.is_empty() || depth > indent {
                let rows = section(&mut sections, name);
                if let Some(row) = rows.iter_mut().find(|row| row.0 == *key) {
                    row.1.push('\n');
                    row.1.push_str(clean);
                }
                continue;
            }
        }
        if clean.is_empty() {
            continue;
        }
        indent = depth;
        let header = clean
            .strip_prefix('[')
            .and_then(|rest| rest.rsplit_once(']'));
        if let Some((name, _)) = header.filter(|found| !found.0.is_empty()) {
            section(&mut sections, name);
            current = Some(name.to_owned());
            key = None;
            continue;
        }
        let Some(name) = &current else {
            faults.push(format!("line {} is before any section", number + 1));
            break;
        };
        match clean.split_once(['=', ':']) {
            Some((option, value)) if !option.is_empty() => {
                let option = option.trim_end();
                put(
                    section(&mut sections, name),
                    option,
                    value.trim().to_owned(),
                );
                key = Some(option.to_owned());
            }
            _ => faults.push(format!("line {} has no key and value", number + 1)),
        }
    }
    (sections, faults)
}

fn render_ini(sections: &[Section]) -> String {
    let mut out = String::new();
    // configparser writes its shared [DEFAULT] section first, and only when it holds something.
    let shared = |section: &&Section| section.0 == "DEFAULT";
    let first = sections.iter().filter(shared).filter(|s| !s.1.is_empty());
    for (name, rows) in first.chain(sections.iter().filter(|s| !shared(s))) {
        out.push_str(&format!("[{name}]\n"));
        for (key, value) in rows {
            let value = value.trim_end().replace('\n', "\n\t");
            out.push_str(&format!("{key} = {value}\n"));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A DevTools stand-in: lists one tab, answers each evaluation with the next value, returns the paths it saw.
    fn browser(values: Vec<Value>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let http = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let sockets = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", http.server_addr());
        let worker = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut values = Some(values);
            while !seen.iter().any(|path: &String| path.contains("/close/")) {
                let request = http.recv().unwrap();
                seen.push(format!("{} {}", request.method(), request.url()));
                let opened = request.url().starts_with("/json/new");
                let tab = json!({"id": "T1", "webSocketDebuggerUrl":
                    format!("ws://{}/devtools/page/T1", sockets.local_addr().unwrap())});
                request
                    .respond(tiny_http::Response::from_string(tab.to_string()))
                    .unwrap();
                if let Some(values) = values.take_if(|_| opened) {
                    let mut page = tungstenite::accept(sockets.accept().unwrap().0).unwrap();
                    for value in values {
                        let asked = page.read().unwrap();
                        let asked: Value = serde_json::from_str(asked.to_text().unwrap()).unwrap();
                        let expression = asked["params"]["expression"].as_str().unwrap();
                        if let Some((_, cut)) = expression.split_once(".slice(") {
                            seen.push(format!("cut {}", cut.split_once(')').unwrap().0));
                        }
                        let event = json!({"method": "Page.loadEventFired"});
                        let reply =
                            json!({"id": asked["id"], "result": {"result": {"value": value}}});
                        page.send(Message::text(event.to_string())).unwrap();
                        page.send(Message::text(reply.to_string())).unwrap();
                    }
                }
            }
            seen
        });
        (base, worker)
    }

    #[test]
    fn a_page_is_read_and_its_tab_always_closed() {
        let title = json!("Títle 😀");
        let (base, worker) = browser(vec![
            json!(0),
            json!(51),
            title,
            json!("a\n\"b\""),
            json!("http://1.1.1.1/moved"),
        ]);
        assert_eq!(
            fetch(&base, "http://h/pagé 1?q=\"c\"&d=%20#f", " 40 ").unwrap(),
            r#"{"url": "http://h/pag\u00e9 1?q=\"c\"&d=%20#f", "title": "T\u00edtle \ud83d\ude00", "text": "a\n\"b\""}"#
        );
        assert_eq!(
            worker.join().unwrap(),
            [
                "GET /json/version",
                "PUT /json/new?http://h/pag%C3%A9%201?q=%22c%22&d=%20",
                "cut 0,40",
                "PUT /json/close/T1"
            ]
        );

        let inside = "127.0.0.1 is an address inside this machine or its networks";
        for (label, values, wanted) in [
            ("a tab that hangs up", vec![], ""),
            (
                "a page that went inside",
                vec![
                    json!(51),
                    json!("t"),
                    json!("secret"),
                    json!("http://127.0.0.1:8700/"),
                ],
                inside,
            ),
            (
                "a page that went nowhere",
                vec![json!(51), json!("t"), json!("secret"), json!("about:blank")],
                "'about:blank' is no plain web address",
            ),
            (
                "a page that does not say where it is",
                vec![json!(51), json!("t"), json!("secret"), json!(null)],
                "'' is no plain web address",
            ),
        ] {
            let (base, worker) = browser(values);
            let error = fetch(&base, "http://1.1.1.1/", "6000")
                .unwrap_err()
                .to_string();
            assert!(error.starts_with(wanted), "{label}: {error}");
            assert_eq!(
                worker.join().unwrap().last().unwrap(),
                "PUT /json/close/T1",
                "{label}"
            );
        }
        // Refused before the browser is asked: nothing listens at this base, and nothing is started.
        for (url, max_chars, wanted) in [
            ("http://h/", "1x", "max_chars is not a number: 1x"),
            ("http://127.0.0.1:8700/", "6000", inside),
            (
                "file:///etc/passwd",
                "6000",
                "'file:///etc/passwd' is no plain web address",
            ),
        ] {
            let error = fetch("http://127.0.0.1:1", url, max_chars)
                .unwrap_err()
                .to_string();
            assert!(error.starts_with(wanted), "{url}: {error}");
        }
    }

    /// The rewritten texts are what the Python's configparser wrote for these files.
    #[test]
    fn ceph_conf_is_rewritten_as_configparser_does() {
        #[rustfmt::skip]
        let files = [
            ("# top\n[global]\nfsid = 1\nmon host = 10.0.0.1:6789,\n   10.0.0.2:6789\n\n   10.0.0.3:6789\n\n; note\nauth: cephx ; inline\n[osd] trailing\nbogus line\nx=1\nEmpty =\n[DEFAULT]\ncommon = yes\n[global]\nfsid = 2\n[solo]\n",
             "[DEFAULT]\ncommon = yes\n\n[global]\nfsid = 2\nmon host = 10.0.0.1:6789,\n\t10.0.0.2:6789\n\t\n\t10.0.0.3:6789\nauth = cephx ; inline\n\n[osd]\nx = 1\nEmpty = \n\n[solo]\n\n",
             &["line 12 has no key and value"][..]),
            ("x = 1\n[client]\nk = 2\n", "", &["line 1 is before any section"]),
            ("[a]\r\nb = 1\rc = 2\r\n", "[a]\nb = 1\nc = 2\n\n", &[]),
        ];
        for (text, kept, wanted) in files {
            let (mut sections, faults) = parse_ini(text);
            assert_eq!(faults, wanted, "{text}");
            let client = section(&mut sections, "client");
            put(client, "client_cache_size", "9".into());
            let kept = format!("{kept}[client]\nclient_cache_size = 9\n\n");
            assert_eq!(render_ini(&sections), kept, "{text}");
        }
    }
}
