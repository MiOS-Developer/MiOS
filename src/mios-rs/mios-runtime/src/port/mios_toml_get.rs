// AI-hint: Searches the verb catalog in plain language through the agent-pipe tool-search endpoint.
// AI-related: usr/libexec/mios/mios-tool-search, usr/lib/mios/agent-pipe/mios_pipe/routing/toolsearch.py
use crate::support::{self, Json, Outcome};
use std::time::Duration;

pub const TOOLS: &[crate::Tool] = &[("mios-tool-search", tool_search)];

const USAGE: &str = "usage: mios-tool-search [-h] [--limit LIMIT] [--json] query [query ...]\n";
const HELP: &str = "
positional arguments:
  query          natural-language query

options:
  -h, --help     show this help message and exit
  --limit LIMIT
  --json         emit raw JSON
";

#[derive(Debug, PartialEq)]
struct Request {
    query: String,
    limit: i64,
    json: bool,
}

/// `None` is a request for help; `Err` is a usage error.
fn parse(args: &[String]) -> Result<Option<Request>, String> {
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let looks_like_flag = |arg: &str| {
        arg.len() > 1
            && arg.starts_with('-')
            && !arg.contains(' ')
            && !arg[1..].chars().all(|c| c.is_ascii_digit() || c == '.')
    };
    let (mut words, mut unknown) = (Vec::<&str>::new(), Vec::<&str>::new());
    let (mut limit, mut json, mut closed) = (5, false, false);
    let mut rest = args[..split].iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(n, v)| (n, Some(v)));
        let named = ["--help", "--limit", "--json"].into_iter().find(|full| {
            (name.len() > 2 && full.starts_with(name)) || (*full == "--help" && name == "-h")
        });
        match (named, inline) {
            (Some("--limit"), _) => {
                let value = inline
                    .or_else(|| rest.next_if(|next| !looks_like_flag(next)))
                    .ok_or("argument --limit: expected one argument")?;
                limit = value.trim().parse().map_err(|_| {
                    format!("argument --limit: invalid int value: {}", quoted(value))
                })?;
            }
            (Some(flag), Some(value)) => {
                return Err(format!(
                    "argument {flag}: ignored explicit argument '{value}'"
                ))
            }
            (Some("--help"), None) => return Ok(None),
            (Some(_), None) => json = true,
            (None, _) if looks_like_flag(arg) => unknown.push(arg),
            // The query is one run of words: a word after a later option is not part of it.
            (None, _) if closed => unknown.push(arg),
            (None, _) => {
                words.push(arg);
                continue;
            }
        }
        closed = !words.is_empty();
    }
    // After a closed query the `--` itself is one more unknown argument.
    let (rest, tail) = if closed {
        (&mut unknown, split)
    } else {
        (&mut words, split + 1)
    };
    rest.extend(args.iter().skip(tail).map(String::as_str));
    if words.is_empty() {
        return Err("the following arguments are required: query".into());
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(Some(Request {
        query: words.join(" "),
        limit,
        json,
    }))
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' | b'/' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `MIOS_AGENT_PIPE_URL`, else `[ports].agent_pipe` from every layer this account may read.
fn base_url() -> Outcome<String> {
    if let Some(url) = std::env::var("MIOS_AGENT_PIPE_URL")
        .ok()
        .filter(|url| !url.is_empty())
    {
        return Ok(url.trim_end_matches('/').to_owned());
    }
    let (config, _) = mios_resolver::resolve_merged_readable(None, false)?;
    let port = support::at(&config, "ports.agent_pipe")
        .and_then(toml::Value::as_integer)
        .ok_or("[ports].agent_pipe is unset in mios.toml")?;
    Ok(format!("http://localhost:{port}"))
}

fn search(base: &str, request: &Request) -> Outcome<Json> {
    let url = format!(
        "{base}/v1/tool-search?query={}&limit={}",
        percent_encode(&request.query),
        request.limit
    );
    let reply = support::http("GET", &url, &[], None, Duration::from_secs(15))?;
    if !(200..300).contains(&reply.status) {
        let reason = ureq::http::StatusCode::from_u16(reply.status)?;
        let reason = reason.canonical_reason().unwrap_or_default();
        return Err(format!("HTTP Error {}: {reason}", reply.status).into());
    }
    Json::parse(&String::from_utf8_lossy(&reply.body))
}

/// One line per hit, or None when a hit has no name.
fn render(hits: &[Json]) -> Option<String> {
    let text = |hit: &Json, key: &str| match hit.get(key) {
        None | Some(Json::Null) => String::new(),
        Some(Json::Str(text)) => text.clone(),
        Some(other) => other.dumps(false, false),
    };
    hits.iter()
        .map(|hit| {
            hit.get("name")?;
            let score = match hit.get("score") {
                Some(Json::Float(score)) => *score,
                Some(Json::Int(score)) => *score as f64,
                Some(Json::Bool(true)) => 1.0,
                _ => 0.0,
            };
            Some(format!(
                "  {}({})  [score={score:.3} tier={}]  {}\n",
                text(hit, "name"),
                text(hit, "sig"),
                text(hit, "tier"),
                text(hit, "desc").chars().take(80).collect::<String>()
            ))
        })
        .collect()
}

/// Python's `value or []` for the hits field.
fn is_empty(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) | Json::Int(0) => true,
        Json::Bool(true) | Json::Int(_) => false,
        Json::Float(number) => *number == 0.0,
        Json::Str(text) => text.is_empty(),
        Json::List(rows) => rows.is_empty(),
        Json::Dict(rows) => rows.is_empty(),
    }
}

/// The query as Python's repr() quotes it: single quotes unless only those occur in it.
fn quoted(query: &str) -> String {
    let mark = if query.contains('\'') && !query.contains('"') {
        '"'
    } else {
        '\''
    };
    let inner: String = query
        .chars()
        .map(|c| match c {
            '\'' | '"' if c != mark => c.to_string(),
            _ => c.escape_debug().to_string(),
        })
        .collect();
    format!("{mark}{inner}{mark}")
}

fn tool_search(args: &[String]) -> i32 {
    support::quiet_pipe();
    let request = match parse(args) {
        Ok(Some(request)) => request,
        Ok(None) => {
            print!("{USAGE}{HELP}");
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}mios-tool-search: error: {why}");
            return 2;
        }
    };
    let answer = base_url().and_then(|base| {
        if !base.starts_with("https://") {
            // The shared client also sends plain http through these; urllib uses http_proxy alone.
            for name in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"] {
                std::env::remove_var(name);
            }
        }
        search(&base, &request)
    });
    let data = match answer {
        Ok(data) => data,
        Err(why) => {
            eprintln!("mios-tool-search: agent-pipe unreachable: {why}");
            return 1;
        }
    };
    if request.json {
        println!("{}", data.dumps(false, true));
        return 0;
    }
    let lines = match (&data, data.get("hits")) {
        (Json::Dict(_), None) => Some(String::new()),
        (_, Some(hits)) if is_empty(hits) => Some(String::new()),
        (_, Some(Json::List(hits))) => render(hits),
        _ => None,
    };
    match lines {
        None => {
            eprintln!("mios-tool-search: agent-pipe sent a reply that is not a list of hits");
            1
        }
        Some(lines) if lines.is_empty() => {
            eprintln!("mios-tool-search: no hits for {}", quoted(&request.query));
            2
        }
        Some(lines) => {
            print!("{lines}");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Option<Request>, String> {
        parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn arguments_parse_as_before() {
        let request = |query: &str, limit, json| {
            Ok(Some(Request {
                query: query.into(),
                limit,
                json,
            }))
        };
        assert_eq!(
            parsed(&["--json", "--limit", "3", "a b", "c"]),
            request("a b c", 3, true)
        );
        assert_eq!(parsed(&["a", "--lim", "-5", "--j"]), request("a", -5, true));
        assert_eq!(parsed(&["-5", "-x y"]), request("-5 -x y", 5, false));
        assert_eq!(
            parsed(&["a", "--", "b", "--json"]),
            request("a b --json", 5, false)
        );
        assert_eq!(parsed(&["-h", "--bogus"]), Ok(None));
        for (args, why) in [
            (
                &["--bogus"][..],
                "the following arguments are required: query",
            ),
            (&["-x", "a"], "unrecognized arguments: -x"),
            (&["a", "--limit", "3", "b"], "unrecognized arguments: b"),
            (&["a", "--json", "--", "b"], "unrecognized arguments: -- b"),
            (
                &["--limit", "x", "a"],
                "argument --limit: invalid int value: 'x'",
            ),
            (
                &["a", "--limit", "--json"],
                "argument --limit: expected one argument",
            ),
            (
                &["--json=1", "a"],
                "argument --json: ignored explicit argument '1'",
            ),
        ] {
            assert_eq!(parsed(args), Err(why.to_owned()), "{args:?}");
        }
    }

    #[test]
    fn hits_print_as_before() {
        let hits = Json::parse(&format!(
            r#"[{{"name":"open_url","sig":"url: str","desc":"{}","tier":"core","score":0.81234}},
                {{"name":"b","score":0.0625}},{{"name":"c","score":1,"desc":"café"}}]"#,
            "d".repeat(100)
        ));
        let Ok(Json::List(hits)) = hits else {
            panic!("fixture")
        };
        assert_eq!(
            render(&hits),
            Some(format!(
                "  open_url(url: str)  [score=0.812 tier=core]  {}\n  b()  [score=0.062 tier=]  \n  c()  [score=1.000 tier=]  café\n",
                "d".repeat(80)
            ))
        );
        assert_eq!(render(&[Json::Dict(vec![])]), None);
    }

    #[test]
    fn an_empty_reply_and_the_query_read_as_in_python() {
        for (text, empty) in [
            ("null", true),
            ("0", true),
            ("\"\"", true),
            ("{}", true),
            ("[]", true),
            ("[0]", false),
            ("1", false),
        ] {
            assert_eq!(is_empty(&Json::parse(text).unwrap()), empty, "{text}");
        }
        for (query, shown) in [
            ("a é", "'a é'"),
            ("it's", "\"it's\""),
            ("'\"\n\\", "'\\'\"\\n\\\\'"),
        ] {
            assert_eq!(quoted(query), shown);
        }
    }

    #[test]
    fn the_endpoint_gets_the_encoded_query_and_an_http_error_is_reported() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            let first = server.recv().unwrap();
            let url = first.url().to_owned();
            first
                .respond(tiny_http::Response::from_string(r#"{"hits":[]}"#))
                .unwrap();
            let second = server.recv().unwrap();
            second.respond(tiny_http::Response::empty(500)).unwrap();
            url
        });
        let request = Request {
            query: "a b/c~é&?=+".into(),
            limit: 3,
            json: false,
        };
        assert_eq!(
            search(&base, &request).unwrap().dumps(false, true),
            r#"{"hits": []}"#
        );
        assert_eq!(
            search(&base, &request).unwrap_err().to_string(),
            "HTTP Error 500: Internal Server Error"
        );
        assert_eq!(
            worker.join().unwrap(),
            "/v1/tool-search?query=a%20b/c~%C3%A9%26%3F%3D%2B&limit=3"
        );
    }
}
