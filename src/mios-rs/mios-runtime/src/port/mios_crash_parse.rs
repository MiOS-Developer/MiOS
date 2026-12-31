// AI-hint: Reads one web page through the local crawl service, or the page reader when that is down, and prints it as markdown in JSON.
// AI-related: usr/libexec/mios/mios-crawl, usr/lib/mios/crawl4ai/mios-crawl4ai-service.py, usr/libexec/mios/mios-web-extract
use crate::{
    shared::mios_public_web::{self, WEB},
    support::{self, Json, Outcome},
};
use std::time::Duration;

pub const TOOLS: &[crate::Tool] = &[("mios-crawl", main)];

const USAGE: &str =
    "usage: mios-crawl [-h] [--max-chars MAX_CHARS] [--camoufox] [--json] [--timeout TIMEOUT] url";
const HELP: &str = "
Fetch a URL via local Chrome (CDP) with Camoufox fallback -> LLM-ready markdown JSON.

  url                    absolute http(s) URL to fetch
  -h, --help             show this help message and exit
  --max-chars MAX_CHARS  truncate returned markdown to N chars (0 = no limit)
  --camoufox             force the Camoufox stealth path (skip Chrome CDP)
  --json                 emit JSON (always on)
  --timeout TIMEOUT      HTTP timeout to the crawl service (camoufox is slow)";

struct Args {
    url: String,
    max_chars: i64,
    camoufox: bool,
    timeout: f64,
}

fn is_negative_number(arg: &str) -> bool {
    let digits = arg.trim_start_matches('-');
    let (whole, part) = digits.split_once('.').unwrap_or(("", digits));
    let all_digits = |text: &str| text.chars().all(|c| c.is_ascii_digit());
    digits.len() + 1 == arg.len() && !part.is_empty() && all_digits(whole) && all_digits(part)
}

/// None when help was asked for. Options may be shortened, as `--max=5`.
fn parse(args: &[String], max_chars: i64) -> Result<Option<Args>, String> {
    let (mut urls, mut unknown) = (Vec::new(), Vec::new());
    let (mut max_chars, mut camoufox, mut timeout) = (max_chars, false, 90.0);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            urls.extend(rest.by_ref().cloned());
            break;
        }
        if arg == "-h" {
            return Ok(None);
        }
        if !arg.starts_with('-') || arg == "-" {
            urls.push(arg.clone());
            continue;
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        let known = ["--help", "--max-chars", "--camoufox", "--json", "--timeout"]
            .into_iter()
            .find(|option| name.len() > 2 && option.starts_with(name));
        match (known, inline) {
            (Some(option @ ("--max-chars" | "--timeout")), _) => {
                let value = inline
                    .or_else(|| rest.next().map(String::as_str))
                    .ok_or_else(|| format!("argument {option}: expected one argument"))?;
                let bad = || format!("argument {option}: invalid value: '{value}'");
                if option == "--timeout" {
                    timeout = value.trim().parse().map_err(|_| bad())?;
                } else {
                    max_chars = value.trim().parse().map_err(|_| bad())?;
                }
            }
            (Some(option), Some(value)) => {
                return Err(format!(
                    "argument {option}: ignored explicit argument '{value}'"
                ))
            }
            (Some("--help"), None) => return Ok(None),
            (Some("--camoufox"), None) => camoufox = true,
            (Some(_), None) => {}
            // As argparse reads it: text with a space, or a negative number, is not an option.
            (None, _) if arg.contains(' ') || is_negative_number(arg) => urls.push(arg.clone()),
            (None, _) => unknown.push(arg.clone()),
        }
    }
    if urls.is_empty() {
        return Err("the following arguments are required: url".into());
    }
    unknown.extend(urls.drain(1..));
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(Some(Args {
        url: urls.remove(0).trim().to_owned(),
        max_chars,
        camoufox,
        timeout,
    }))
}

/// `private_hosts` may be opened although they are inside; the service checks where the browser ends up.
fn ask_service(service: &str, private_hosts: &[String], args: &Args) -> Outcome<Json> {
    let private_hosts = private_hosts.iter().cloned().map(Json::Str).collect();
    let mut payload = vec![
        ("url".to_owned(), Json::Str(args.url.clone())),
        ("private_hosts".into(), Json::List(private_hosts)),
    ];
    if args.camoufox {
        payload.push(("force_camoufox".into(), Json::Bool(true)));
    }
    let payload = Json::Dict(payload).dumps(false, true);
    let headers = [
        ("Content-Type", "application/json"),
        ("User-Agent", "mios-crawl/2 (+local crawl service)"),
    ];
    let timeout = Duration::try_from_secs_f64(args.timeout)?;
    let url = format!("{service}/crawl");
    let (status, body) = if url.starts_with("https://") {
        let reply = support::http("POST", &url, &headers, Some(payload.as_bytes()), timeout)?;
        (reply.status, reply.body)
    } else {
        // support::http would send this loopback call to the proxy HTTPS_PROXY names.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .into();
        let mut request = agent.post(&url);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let mut reply = request.send(&payload)?;
        let status = reply.status().as_u16();
        let body = reply.body_mut().with_config().limit(256 << 20);
        (status, body.read_to_vec()?)
    };
    if !(200..300).contains(&status) {
        return Err(format!("HTTP Error {status}").into());
    }
    Json::parse(&String::from_utf8_lossy(&body))
}

/// The page as the lighter single-page reader sees it, or None when that fails too.
fn read_page(url: &str, max_chars: i64) -> Option<String> {
    let limit = if max_chars > 0 { max_chars } else { 4000 }.to_string();
    let argv = ["mios-web-extract", "-n", &limit, url];
    let done = support::run(&argv, None, Some(Duration::from_secs(60))).ok()?;
    let text = String::from_utf8(done.stdout).ok()?.trim().to_owned();
    if done.code != 0 || text.is_empty() {
        return None;
    }
    Some(page_text(text))
}

/// The reader answers in JSON or in plain text.
fn page_text(text: String) -> String {
    let Ok(page) = Json::parse(&text) else {
        return text;
    };
    let first = |from: &Json, keys: &[&str]| {
        keys.iter()
            .filter_map(|key| from.get(key)?.as_str())
            .find(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let results = match page.get("results") {
        Some(Json::List(rows)) if rows.iter().all(|row| matches!(row, Json::Dict(_))) => rows,
        _ => &Vec::new(),
    };
    if !results.is_empty() {
        let rows = results
            .iter()
            .map(|row| first(row, &["text", "content"]).unwrap_or_default());
        let joined = rows.collect::<Vec<_>>().join("\n\n");
        if !joined.is_empty() {
            return joined;
        }
    }
    first(&page, &["text", "markdown", "content"]).unwrap_or(text)
}

fn clip(mut text: String, max_chars: i64) -> String {
    let limit = usize::try_from(max_chars).unwrap_or(0);
    if limit > 0 {
        if let Some((end, _)) = text.char_indices().nth(limit) {
            text.truncate(end);
            text.push_str("\n\n[...truncated...]");
        }
    }
    text
}

fn truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(value) => *value,
        Json::Int(value) => *value != 0,
        Json::Float(value) => *value != 0.0,
        Json::Str(value) => !value.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
    }
}

fn crawl(service: &str, private_hosts: &[String], args: &Args) -> (Json, i32) {
    let text = |value: &str| Json::Str(value.to_owned());
    let dict = |rows: Vec<(&str, Json)>| {
        Json::Dict(rows.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    };
    let refused = |error: String| {
        dict(vec![
            ("success", Json::Bool(false)),
            ("engine", text("none")),
            ("url", text(&args.url)),
            ("markdown", text("")),
            ("error", Json::Str(error)),
        ])
    };
    let lower = args.url.to_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        let error = "crawl needs an absolute http(s) URL, not a query \
                     (use web_search to find a URL first)";
        return (refused(error.into()), 64);
    }
    if let Err(error) = mios_public_web::check(&WEB, &args.url) {
        return (refused(error.to_string()), 64);
    }
    let reply = match ask_service(service, private_hosts, args) {
        Ok(reply) => reply,
        Err(error) => {
            let Some(page) = read_page(&args.url, args.max_chars) else {
                return (
                    refused(format!(
                        "crawl service unavailable: {error} (mios-crawl4ai.service down on \
                         {service}; web_extract fallback also returned nothing)"
                    )),
                    1,
                );
            };
            let page = dict(vec![
                ("success", Json::Bool(true)),
                ("engine", text("web_extract_fallback")),
                ("url", text(&args.url)),
                ("title", text("")),
                ("markdown", Json::Str(clip(page, args.max_chars))),
                ("links", Json::Int(0)),
            ]);
            return (page, 0);
        }
    };
    let field = |key: &str, default: &str| {
        let value = reply.get(key).filter(|value| truthy(value));
        value.cloned().unwrap_or_else(|| text(default))
    };
    let markdown = reply.get("markdown").and_then(Json::as_str).unwrap_or("");
    let success = reply.get("success").is_some_and(truthy);
    let mut out = vec![
        ("success", Json::Bool(success)),
        ("engine", field("engine", "none")),
        ("url", field("url", &args.url)),
        ("title", field("title", "")),
        (
            "markdown",
            Json::Str(clip(markdown.to_owned(), args.max_chars)),
        ),
        ("links", reply.get("links").cloned().unwrap_or(Json::Int(0))),
    ];
    if !success {
        let error = field("error", "page returned no extractable content");
        out.push(("error", error));
    }
    (dict(out), i32::from(!success))
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let max_chars = std::env::var("MIOS_CRAWL_MAX_CHARS").unwrap_or_else(|_| "20000".into());
    let Ok(max_chars) = max_chars.trim().parse() else {
        eprintln!("mios-crawl: MIOS_CRAWL_MAX_CHARS is not a whole number: '{max_chars}'");
        return 1;
    };
    let args = match parse(args, max_chars) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(error) => {
            eprintln!("{USAGE}\nmios-crawl: error: {error}");
            return 2;
        }
    };
    let service = std::env::var("MIOS_CRAWL_SERVICE_URL").unwrap_or_else(|_| {
        let port = std::env::var("MIOS_PORTS_CRAWL4AI").unwrap_or_default();
        let port = Some(port.trim()).filter(|port| !port.is_empty());
        format!("http://127.0.0.1:{}", port.unwrap_or("8810"))
    });
    let private_hosts = mios_public_web::exceptions();
    let (page, code) = crawl(service.trim_end_matches('/'), &private_hosts, &args);
    // Only a refused address is written as ASCII.
    println!("{}", page.dumps(false, code == 64));
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &[&str]) -> Result<Option<Args>, String> {
        let line: Vec<_> = line.iter().map(|arg| arg.to_string()).collect();
        parse(&line, 20000)
    }

    #[test]
    fn command_lines_and_reader_answers_are_understood() {
        let no_url = "the following arguments are required: url";
        for query in ["-5", "-1.5", "-.5", "-site:x some words", "-"] {
            assert_eq!(args(&[query]).unwrap().unwrap().url, query);
        }
        assert_eq!(args(&[]).err().as_deref(), Some(no_url));
        for (line, expected) in [
            ("-x", no_url),
            ("--5", no_url),
            ("-5.", no_url),
            ("-1.2.3", no_url),
            ("a --bogus b", "unrecognized arguments: --bogus b"),
            (
                "a --max-chars",
                "argument --max-chars: expected one argument",
            ),
            (
                "--json=1 a",
                "argument --json: ignored explicit argument '1'",
            ),
        ] {
            let words: Vec<_> = line.split(' ').collect();
            assert_eq!(args(&words).err().as_deref(), Some(expected), "{line}");
        }
        for (text, expected) in [
            ("plain é", "plain é"),
            (r#"{"text":"","markdown":"m","content":"c"}"#, "m"),
            (
                r#"{"results":[{"text":"a"},{"content":"b"}],"text":"t"}"#,
                "a\n\nb",
            ),
            (r#"{"results":[{}],"text":"t"}"#, "t"),
            (r#"{"results":["a","b"],"text":"t"}"#, "t"),
            (r#"{"other":1}"#, r#"{"other":1}"#),
        ] {
            assert_eq!(page_text(text.to_owned()), expected, "{text}");
        }
    }

    #[test]
    fn a_page_is_fetched_through_the_crawl_service() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let service = format!("http://{}", server.server_addr());
        let private_hosts = ["nas.lan".to_owned()];
        for (label, line, asked, reply, code, page) in [
            (
                "clipped by characters",
                &[" http://h/ok ", "--max=4", "--cam"][..],
                r#"{"url": "http://h/ok", "private_hosts": ["nas.lan"], "force_camoufox": true}"#,
                r#"{"success":true,"engine":"chrome-cdp","url":"http://h/ok?r","title":"Tïtle","markdown":"abc€def","links":3}"#,
                0,
                r#"{"success": true, "engine": "chrome-cdp", "url": "http://h/ok?r", "title": "Tïtle", "markdown": "abc€\n\n[...truncated...]", "links": 3}"#,
            ),
            (
                "failed crawl",
                &["http://h/fail"][..],
                r#"{"url": "http://h/fail", "private_hosts": ["nas.lan"]}"#,
                r#"{"success":false,"engine":"none","title":null,"markdown":null,"error":""}"#,
                1,
                r#"{"success": false, "engine": "none", "url": "http://h/fail", "title": "", "markdown": "", "links": 0, "error": "page returned no extractable content"}"#,
            ),
        ] {
            let (body, (found, status)) = std::thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    let mut request = server.recv().unwrap();
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    let reply = tiny_http::Response::from_string(reply);
                    request.respond(reply).unwrap();
                    body
                });
                let done = crawl(&service, &private_hosts, &args(line).unwrap().unwrap());
                (worker.join().unwrap(), done)
            });
            assert_eq!(body, asked, "{label}");
            assert_eq!(
                (found.dumps(false, false).as_str(), status),
                (page, code),
                "{label}"
            );
        }
        // A query or an address inside is refused before any request.
        for (url, shown, expected) in [
            (
                "é query",
                r"\u00e9 query",
                "crawl needs an absolute http(s) URL, not a query (use web_search to find a URL first)",
            ),
            (
                "http://127.0.0.1:1/é",
                r"http://127.0.0.1:1/\u00e9",
                "127.0.0.1 is an address inside this machine or its networks; the web reader opens only public \
                 pages ([security].web_fetch_private_hosts names exceptions)",
            ),
        ] {
            let (page, code) = crawl(&service, &private_hosts, &args(&[url]).unwrap().unwrap());
            assert_eq!(code, 64, "{url}");
            assert_eq!(
                page.dumps(false, true),
                format!(
                    r#"{{"success": false, "engine": "none", "url": "{shown}", "markdown": "", "error": "{expected}"}}"#
                )
            );
        }
        assert!(server.try_recv().unwrap().is_none());
    }
}
