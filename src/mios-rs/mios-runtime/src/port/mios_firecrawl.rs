// AI-hint: Scrapes one web page to markdown JSON through the local Firecrawl API, falling back to mios-crawl, then mios-web-extract.
// AI-related: usr/libexec/mios/mios-firecrawl, usr/libexec/mios/mios-crawl, usr/libexec/mios/mios-web-extract
use crate::{
    shared::mios_public_web::{self, WEB},
    support::{self, Json, Outcome},
};
use std::{
    net::{TcpStream, ToSocketAddrs},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-firecrawl", main)];

const USAGE: &str = "usage: mios-firecrawl [-h] [--json] [--max-chars MAX_CHARS]
                      [--timeout TIMEOUT]
                      url";
const HELP: &str = "
positional arguments:
  url                   http(s) URL to scrape

options:
  -h, --help            show this help message and exit
  --json
  --max-chars MAX_CHARS
  --timeout TIMEOUT";

/// The URL, the character limit (0 or less: none) and the timeout in seconds; None when help was asked for.
fn parse(args: &[String]) -> Result<Option<(String, i64, f64)>, String> {
    let is_option = |arg: &str| {
        arg.len() > 1 && arg.starts_with('-') && !arg.contains(' ') && arg.parse::<f64>().is_err()
    };
    let (mut url, mut max_chars, mut timeout) = (None, 20000, 60.0);
    let mut extra = Vec::new();
    let mut only_positional = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if only_positional || !is_option(arg) {
            match url {
                None => url = Some(arg.trim().to_owned()),
                Some(_) => extra.push(arg.as_str()),
            }
            continue;
        }
        if arg == "--" {
            only_positional = true;
            continue;
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
        // No two long options share a first letter, so any prefix is unambiguous.
        let option = ["--help", "--json", "--max-chars", "--timeout"]
            .into_iter()
            .find(|name| flag.len() > 2 && name.starts_with(flag))
            .unwrap_or(if flag == "-h" { "--help" } else { "" });
        match (option, inline) {
            ("", _) => extra.push(arg),
            ("--help", None) => return Ok(None),
            ("--json", None) => {}
            ("--help" | "--json", Some(value)) => {
                return Err(format!(
                    "argument {option}: ignored explicit argument '{value}'"
                ))
            }
            _ => {
                let value = inline
                    .or_else(|| {
                        let next = rest.as_slice().first().filter(|next| !is_option(next))?;
                        rest.next();
                        Some(next.as_str())
                    })
                    .ok_or_else(|| format!("argument {option}: expected one argument"))?;
                let invalid = |kind| format!("argument {option}: invalid {kind} value: '{value}'");
                if option == "--timeout" {
                    timeout = value.trim().parse().map_err(|_| invalid("float"))?;
                } else {
                    max_chars = value.trim().parse().map_err(|_| invalid("int"))?;
                }
            }
        }
    }
    let url = url.ok_or("the following arguments are required: url")?;
    if !extra.is_empty() {
        return Err(format!("unrecognized arguments: {}", extra.join(" ")));
    }
    Ok(Some((url, max_chars, timeout)))
}

/// `url_env`, else the loopback port from `port_env` or `[ports].<key>`.
fn service_url(url_env: &str, port_env: &str, key: &str) -> Option<String> {
    let env = |name| std::env::var(name).unwrap_or_default().trim().to_owned();
    let named = env(url_env);
    if !named.is_empty() {
        return Some(named.trim_end_matches('/').to_owned());
    }
    let port = Some(env(port_env))
        .filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|port| port.parse().ok())
        .or_else(|| support::at(&support::config().ok()?, &format!("ports.{key}"))?.as_integer())?;
    (port > 0).then(|| format!("http://127.0.0.1:{port}"))
}

/// Fail quickly when nothing listens, instead of spending the whole timeout.
fn check_open(service: &str, url: &str) -> Outcome<()> {
    let uri: ureq::http::Uri = url.parse()?;
    let host = uri.host().unwrap_or("127.0.0.1");
    let https = uri.scheme_str() == Some("https");
    let port = match uri.port_u16() {
        Some(port) => port,
        None if !uri.authority().is_some_and(|a| a.as_str().ends_with(host)) => {
            return Err(format!("the {service} URL has no usable port").into())
        }
        None if https => 443,
        None => 80,
    };
    let open = (host, port).to_socket_addrs().is_ok_and(|mut found| {
        found.any(|at| TcpStream::connect_timeout(&at, Duration::from_millis(200)).is_ok())
    });
    if open {
        return Ok(());
    }
    Err(format!("{service} ({host}:{port}) port is closed").into())
}

/// The value unless it is one Python counts as false.
fn truthy(value: Option<&Json>) -> Option<&Json> {
    value.filter(|value| match value {
        Json::Null | Json::Bool(false) | Json::Int(0) => false,
        Json::Float(number) => *number != 0.0,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
        _ => true,
    })
}

fn first<'a>(from: &'a Json, keys: &[&str]) -> Option<&'a Json> {
    keys.iter().find_map(|key| truthy(from.get(key)))
}

/// The trimmed string under the first set key, or "" when none is set.
fn text<'a>(from: &'a Json, keys: &[&str]) -> Outcome<&'a str> {
    match first(from, keys) {
        None => Ok(""),
        Some(Json::Str(text)) => Ok(text.trim()),
        Some(_) => Err(format!("{} is not a string", keys[0]).into()),
    }
}

fn plain(value: &Json) -> String {
    match value {
        Json::Str(text) => text.clone(),
        other => other.dumps(false, false),
    }
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn truncate(text: &str, max_chars: i64) -> String {
    let limit = usize::try_from(max_chars).unwrap_or(0);
    match text.char_indices().nth(limit) {
        Some((end, _)) if limit > 0 => format!("{}\n[...truncated]", text[..end].trim_end()),
        _ => text.to_owned(),
    }
}

/// The proxy urllib picks for an http URL. ureq's own choice would send a loopback call to HTTPS_PROXY or ALL_PROXY.
fn http_proxy(url: &str) -> Outcome<Option<ureq::Proxy>> {
    let named = ["http_proxy", "HTTP_PROXY"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|proxy| !proxy.is_empty()));
    let uri = url.parse()?;
    match named {
        Some(named) if !ureq::Proxy::try_from_env().is_some_and(|p| p.is_no_proxy(&uri)) => {
            Ok(Some(ureq::Proxy::new(&named)?))
        }
        _ => Ok(None),
    }
}

/// `support::http` for an http URL, with urllib's choice of proxy.
fn plain_http(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Outcome<support::Reply> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .proxy(http_proxy(url)?)
        .build()
        .into();
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = match body {
        Some(bytes) => agent.run(request.body(bytes)?)?,
        None => agent.run(request.body(())?)?,
    };
    let status = response.status().as_u16();
    let body = response.body_mut().with_config().limit(256 << 20);
    Ok(support::Reply {
        status,
        body: body.read_to_vec()?,
    })
}

fn call(method: &str, url: &str, body: Option<&[u8]>, timeout: Duration) -> Outcome<Json> {
    let headers: &[_] = match body {
        Some(_) => &[("Content-Type", "application/json")],
        None => &[],
    };
    let reply = if url.starts_with("https://") {
        support::http(method, url, headers, body, timeout)?
    } else {
        plain_http(method, url, headers, body, timeout)?
    };
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP Error {}", reply.status).into());
    }
    Json::parse(&String::from_utf8_lossy(&reply.body))
}

/// Wait for a scrape the API queued instead of answering.
fn poll(base: &str, job: &str, timeout: Duration) -> Outcome<Json> {
    let start = Instant::now();
    let url = format!("{base}/v1/scrape/{job}");
    while start.elapsed() < timeout {
        let state = call("GET", &url, None, Duration::from_secs(10))
            .map_err(|e| format!("Failed to poll Firecrawl status: {e}"))?;
        let status = text(&state, &["status"]).unwrap_or_default().to_lowercase();
        if !matches!(state, Json::Dict(_))
            || status == "completed"
            || first(&state, &["data", "markdown"]).is_some()
        {
            return Ok(state);
        }
        if status == "failed" {
            return Err(
                format!("Failed to poll Firecrawl status: Firecrawl job {job} failed").into(),
            );
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(format!("Timed out waiting for Firecrawl job {job}").into())
}

fn scrape(base: Option<&str>, url: &str, max_chars: i64, timeout: f64) -> Outcome<Json> {
    let base = base.ok_or("Firecrawl endpoint is not configured in SSOT")?;
    check_open("Firecrawl", base)?;
    let timeout = Duration::try_from_secs_f64(timeout)?;
    let request = dict([
        ("url", Json::Str(url.into())),
        ("formats", Json::List(vec![Json::Str("markdown".into())])),
        ("onlyMainContent", Json::Bool(true)),
    ])
    .dumps(false, true);
    let endpoint = format!("{base}/v1/scrape");
    let mut reply = call("POST", &endpoint, Some(request.as_bytes()), timeout)?;
    if first(&reply, &["data"]).is_none() {
        if let Some(job) = first(&reply, &["jobId", "job_id", "id"]).map(plain) {
            reply = poll(base, &job, timeout)?;
        }
    }
    let data = match first(&reply, &["data"]) {
        Some(Json::List(rows)) => &rows[0],
        found => found.unwrap_or(&Json::Null),
    };
    let markdown = text(data, &["markdown"])?;
    if markdown.is_empty() || first(&reply, &["success"]).is_none() {
        return Err("firecrawl returned empty markdown".into());
    }
    let meta = match first(data, &["metadata"]) {
        None => &Json::Null,
        Some(meta @ Json::Dict(_)) => meta,
        Some(_) => return Err("metadata is not an object".into()),
    };
    let links = match first(data, &["links"]) {
        None => Vec::new(),
        Some(Json::List(rows)) => rows.iter().take(50).cloned().collect(),
        Some(_) => return Err("links is not a list".into()),
    };
    Ok(dict([
        ("success", Json::Bool(true)),
        ("engine", Json::Str("firecrawl".into())),
        ("url", Json::Str(url.into())),
        (
            "title",
            Json::Str(text(meta, &["title", "ogTitle"])?.into()),
        ),
        ("markdown", Json::Str(truncate(markdown, max_chars))),
        ("links", Json::List(links)),
    ]))
}

/// The output of a fallback command that succeeded, with Python's text-mode line ends.
fn output(argv: &[&str]) -> Option<String> {
    let limit = Duration::from_secs(60);
    let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
    let (send, receive) = std::sync::mpsc::channel();
    // On its own thread: a grandchild that keeps stdout open must not hold this program past the limit.
    std::thread::spawn(move || {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let _ = send.send(support::run(&argv, None, Some(limit)));
    });
    let done = receive
        .recv_timeout(limit + Duration::from_secs(1))
        .ok()?
        .ok()?;
    (done.code == 0 && !done.timed_out).then_some(())?;
    let text = String::from_utf8(done.stdout).ok()?;
    Some(text.replace("\r\n", "\n").replace('\r', "\n"))
}

fn fallback_crawl(url: &str, max_chars: i64) -> Option<Json> {
    let base = service_url("MIOS_CRAWL_SERVICE_URL", "MIOS_PORTS_CRAWL4AI", "crawl4ai")?;
    check_open("crawl4ai", &base).ok()?;
    let limit = if max_chars > 0 { max_chars } else { 20000 }.to_string();
    let page = Json::parse(&output(&[
        "mios-crawl",
        "--json",
        "--max-chars",
        &limit,
        url,
    ])?)
    .ok()?;
    let usable =
        first(&page, &["success"]).is_some() && !text(&page, &["markdown"]).ok()?.is_empty();
    usable.then_some(page)
}

fn extracted(printed: &str) -> String {
    let page = Json::parse(printed).unwrap_or(Json::Null);
    let results = match page.get("results") {
        Some(Json::List(rows)) if rows.iter().all(|row| matches!(row, Json::Dict(_))) => rows
            .iter()
            .map(|row| first(row, &["text", "content"]).map_or(String::new(), plain))
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    };
    if !results.is_empty() {
        return results;
    }
    first(&page, &["text", "markdown", "content"]).map_or(printed.to_owned(), plain)
}

fn fallback_extract(url: &str, max_chars: i64) -> Option<Json> {
    let limit = if max_chars > 0 { max_chars } else { 4000 }.to_string();
    let printed = output(&["mios-web-extract", "-n", &limit, url])?;
    let printed = Some(printed.trim()).filter(|text| !text.is_empty())?;
    Some(dict([
        ("success", Json::Bool(true)),
        ("engine", Json::Str("web_extract_fallback".into())),
        ("url", Json::Str(url.into())),
        ("title", Json::Str(String::new())),
        (
            "markdown",
            Json::Str(truncate(&extracted(printed), max_chars)),
        ),
        ("links", Json::List(Vec::new())),
    ]))
}

/// Why the URL is not opened at all.
fn refused(url: &str) -> Option<String> {
    let lower = url.to_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Some("pass a concrete http(s) URL, not a query".into());
    }
    let refusal = mios_public_web::check(&WEB, url).err()?;
    Some(refusal.to_string())
}

fn main(args: &[String]) -> i32 {
    let (url, max_chars, timeout) = match parse(args) {
        Ok(Some(asked)) => asked,
        Ok(None) => {
            support::quiet_pipe();
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(error) => {
            eprintln!("{USAGE}\nmios-firecrawl: error: {error}");
            return 2;
        }
    };
    if let Some(error) = refused(&url) {
        let refusal = dict([
            ("success", Json::Bool(false)),
            ("engine", Json::Str("firecrawl".into())),
            ("url", Json::Str(url)),
            ("error", Json::Str(error)),
        ]);
        support::quiet_pipe();
        println!("{}", refusal.dumps(false, true));
        return 64;
    }
    let base = service_url("MIOS_FIRECRAWL_URL", "MIOS_PORTS_FIRECRAWL", "firecrawl");
    let page = scrape(base.as_deref(), &url, max_chars, timeout).or_else(|e| {
        fallback_crawl(&url, max_chars)
            .or_else(|| fallback_extract(&url, max_chars))
            .ok_or(e)
    });
    let (page, code) = match page {
        Ok(page) => (page, 0),
        Err(e) => {
            let error = format!(
                "firecrawl scrape unavailable: {e} (crawl4ai and web_extract fallbacks also returned nothing)"
            );
            let failure = dict([
                ("success", Json::Bool(false)),
                ("engine", Json::Str("firecrawl".into())),
                ("url", Json::Str(url)),
                ("error", Json::Str(error)),
                ("markdown", Json::Str(String::new())),
            ]);
            (failure, 1)
        }
    };
    support::quiet_pipe();
    println!("{}", page.dumps(false, false));
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrapes_a_page_through_the_api() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        // The API's answers in turn, the job it is polled for after the first, the character limit and the outcome.
        for (replies, job, max_chars, expected) in [
            (
                &[
                    (200_u16, r#"{"job_id":7}"#),
                    (200, r#"{"status":"active"}"#),
                    (
                        200,
                        r#"{"status":"Completed","success":true,"data":[{"markdown":"done"}]}"#,
                    ),
                ][..],
                "7",
                0,
                Ok(
                    r#"{"success": true, "engine": "firecrawl", "url": "https://e.x/p", "title": "", "markdown": "done", "links": []}"#,
                ),
            ),
            (
                &[(200, r#"{"id":"j2"}"#), (200, r#"{"status":"failed"}"#)],
                "j2",
                0,
                Err("Failed to poll Firecrawl status: Firecrawl job j2 failed"),
            ),
            (
                &[(
                    200,
                    r##"{"success":true,"data":{"markdown":"  # Héllo \"x\"\n\n😀 world  ","metadata":{"ogTitle":" Tïtle "},"links":["l0"]}}"##,
                )],
                "",
                8,
                Ok(
                    r##"{"success": true, "engine": "firecrawl", "url": "https://e.x/p", "title": "Tïtle", "markdown": "# Héllo\n[...truncated]", "links": ["l0"]}"##,
                ),
            ),
            (&[(500, "no")], "", 0, Err("HTTP Error 500")),
            (
                &[(200, r#"{"data":{"markdown":"x"}}"#)],
                "",
                0,
                Err("firecrawl returned empty markdown"),
            ),
            (
                &[(200, "[1]")],
                "",
                0,
                Err("firecrawl returned empty markdown"),
            ),
        ] {
            let answer = |(status, body): &(u16, &str)| {
                let mut request = server.recv().unwrap();
                let mut asked = format!("{} {} ", request.method(), request.url());
                request.as_reader().read_to_string(&mut asked).unwrap();
                let reply = tiny_http::Response::from_string(*body).with_status_code(*status);
                request.respond(reply).unwrap();
                asked
            };
            let (page, asked) = std::thread::scope(|scope| {
                let worker = scope.spawn(|| replies.iter().map(answer).collect::<Vec<_>>());
                let page = scrape(Some(&base), "https://e.x/p", max_chars, 5.0);
                (page, worker.join().unwrap())
            });
            let page = page
                .map(|p| p.dumps(false, false))
                .map_err(|e| e.to_string());
            let page = page.as_deref().map_err(String::as_str);
            assert_eq!(page, expected, "{replies:?}");
            let mut requests = vec![format!("GET /v1/scrape/{job} "); replies.len()];
            requests[0] = r#"POST /v1/scrape {"url": "https://e.x/p", "formats": ["markdown"], "onlyMainContent": true}"#.into();
            assert_eq!(asked, requests, "{replies:?}");
        }
        for (port, expected) in [
            (99999, "the Firecrawl URL has no usable port"),
            (1, "Firecrawl (127.0.0.1:1) port is closed"),
        ] {
            let base = format!("http://127.0.0.1:{port}");
            let error = scrape(Some(&base), "https://e.x/p", 0, 5.0).unwrap_err();
            assert_eq!(error.to_string(), expected, "{base}");
        }
    }

    #[test]
    fn reads_arguments_and_fallback_output() {
        for (args, expected) in [
            (
                &["--max", "-4", " u ", "--t=2"][..],
                Ok(Some(("u", -4, 2.0))),
            ),
            (&["-h"], Ok(None)),
            (&["--", "-x"], Ok(Some(("-x", 20000, 60.0)))),
            (
                &["--nope"],
                Err("the following arguments are required: url"),
            ),
            (&["a", "b"], Err("unrecognized arguments: b")),
            (
                &["--max-chars", "1.5", "a"],
                Err("argument --max-chars: invalid int value: '1.5'"),
            ),
            (
                &["a", "--timeout"],
                Err("argument --timeout: expected one argument"),
            ),
        ] {
            let parsed = parse(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
            let expected = expected
                .map(|asked| asked.map(|(url, chars, seconds)| (url.to_owned(), chars, seconds)))
                .map_err(str::to_owned);
            assert_eq!(parsed, expected, "{args:?}");
        }
        let inside = "127.0.0.1 is an address inside this machine or its networks; the web reader opens only public \
                      pages ([security].web_fetch_private_hosts names exceptions)";
        for (url, expected) in [
            ("a query", Some("pass a concrete http(s) URL, not a query")),
            ("HTTP://127.0.0.1:1/f", Some(inside)),
            ("https://1.1.1.1/f", None),
        ] {
            assert_eq!(refused(url).as_deref(), expected, "{url}");
            if expected.is_some() {
                assert_eq!(main(&[url.to_owned()]), 64, "{url}");
            }
        }
        // Python's line ends; a failed command or invalid UTF-8 is refused.
        for (script, expected) in [
            (r"printf 'a\r\nb\rc'", Some("a\nb\nc")),
            ("echo x; exit 3", None),
            (r"printf 'a\377'", None),
        ] {
            let printed = output(&["sh", "-c", script]);
            assert_eq!(printed.as_deref(), expected, "{script}");
        }
        for (printed, markdown) in [
            ("plain text", "plain text"),
            (
                r#"{"content":"C","results":[{"text":"a"},{"content":"b"}]}"#,
                "a\n\nb",
            ),
            (r#"{"text":"T","results":[1]}"#, "T"),
            (r#"{"results":[{}]}"#, r#"{"results":[{}]}"#),
        ] {
            assert_eq!(extracted(printed), markdown, "{printed}");
        }
    }
}
