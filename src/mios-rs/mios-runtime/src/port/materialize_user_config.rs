// AI-hint: Hands a sub-task to an A2A peer through the agent-pipe's /v1/a2a/dispatch endpoint and prints the peer's answer as JSON.
// AI-related: usr/libexec/mios/mios-a2a-delegate, usr/share/mios/mios.toml [verbs.a2a_delegate] [verbs.agent_route], usr/lib/tmpfiles.d/50-mios.conf
use crate::{
    shared::mios_agent_helpers::extract_artifact_text,
    support::{self, at, float_repr, Json, Outcome},
};
use std::time::Duration;

pub const TOOLS: &[crate::Tool] = &[("mios-a2a-delegate", run)];

const USAGE: &str = "usage: mios-a2a-delegate [-h] [--peer PEER] [--skill SKILL] [--text TEXT]
                         [--context-id CONTEXT_ID] [--timeout TIMEOUT]
                         [--list-peers] [--list-skills]
";
const OPTIONS: [&str; 8] = [
    "--help",
    "--peer",
    "--skill",
    "--text",
    "--context-id",
    "--timeout",
    "--list-peers",
    "--list-skills",
];

fn help(timeout: f64) -> String {
    format!(
        "{USAGE}
options:
  -h, --help            show this help message and exit
  --peer PEER           Target peer id (from /v1/a2a/peers).
  --skill SKILL         Route by skill name (first ready peer wins).
  --text TEXT           The sub-task prompt to send to the peer.
  --context-id CONTEXT_ID
                        Optional A2A contextId so the peer joins an existing
                        inter-agent conversation thread.
  --timeout TIMEOUT     Seconds to await peer response (default {}).
  --list-peers          Print the federated peer roster + exit.
  --list-skills         Print the federated skill catalog + exit.
",
        float_repr(timeout)
    )
}

#[derive(Debug, Default, PartialEq)]
struct Request {
    help: bool,
    peer: String,
    skill: String,
    text: String,
    context_id: String,
    timeout: f64,
    list_peers: bool,
    list_skills: bool,
}

/// The option `name` spells in full or as an unambiguous abbreviation.
fn option(name: &str) -> Result<Option<&'static str>, String> {
    if name.starts_with("-h") {
        return Ok(Some("--help"));
    }
    if !name.starts_with("--") {
        return Ok(None);
    }
    let found: Vec<_> = OPTIONS
        .into_iter()
        .filter(|o| o.starts_with(name))
        .collect();
    match found[..] {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        _ => Err(format!(
            "ambiguous option: {name} could match {}",
            found.join(", ")
        )),
    }
}

/// A prompt may start with a dash when it is a number or has a space, as argparse allows.
fn is_value(arg: &str) -> bool {
    let Some(tail) = arg.strip_prefix('-').filter(|tail| !tail.is_empty()) else {
        return true;
    };
    let number = tail.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && !tail.ends_with('.')
        && tail.parse::<f64>().is_ok();
    let name = arg.split('=').next().unwrap_or(arg);
    number || (arg.contains(' ') && option(name) == Ok(None))
}

fn seconds(text: &str) -> Result<f64, String> {
    let parsed = text.trim().parse();
    parsed.map_err(|_| format!("invalid float value: '{text}'"))
}

fn parse(args: &[String], timeout: f64) -> Result<Request, String> {
    let mut request = Request {
        timeout,
        ..Request::default()
    };
    let mut unknown = Vec::new();
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        if arg == "--" {
            unknown.push(arg);
            unknown.extend(rest.by_ref());
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        let Some(option) = option(name)? else {
            unknown.push(arg);
            continue;
        };
        if let "--help" | "--list-peers" | "--list-skills" = option {
            if let Some(value) = inline {
                return Err(format!(
                    "argument {option}: ignored explicit argument '{value}'"
                ));
            }
            match option {
                "--list-peers" => request.list_peers = true,
                "--list-skills" => request.list_skills = true,
                _ => {
                    request.help = true;
                    return Ok(request);
                }
            }
            continue;
        }
        let value = inline
            .or_else(|| rest.next().filter(|value| is_value(value)))
            .ok_or_else(|| format!("argument {option}: expected one argument"))?;
        match option {
            "--peer" => request.peer = value.into(),
            "--skill" => request.skill = value.into(),
            "--text" => request.text = value.into(),
            "--context-id" => request.context_id = value.into(),
            _ => {
                request.timeout =
                    seconds(value).map_err(|error| format!("argument --timeout: {error}"))?
            }
        }
    }
    if unknown.is_empty() {
        Ok(request)
    } else {
        Err(format!("unrecognized arguments: {}", unknown.join(" ")))
    }
}

/// The merged SSOT. As in `mios_toml.load_merged()`, a layer that cannot be read or does not parse is
/// passed over, so a broken file of one person's cannot stop delegation.
fn config(layers: &[std::path::PathBuf]) -> toml::Value {
    use mios_resolver::{db_overlay, merge, ports};
    let read = |path| std::fs::read_to_string(path).ok()?.parse().ok();
    let mut merged = toml::Value::Table(toml::Table::new());
    for layer in layers.iter().filter_map(read) {
        merge::deep_merge(&mut merged, toml::Value::Table(layer));
    }
    db_overlay::maybe_apply_db_overlay(&mut merged, false);
    ports::derive_ports(&mut merged);
    merged
}

fn port(config: &toml::Value) -> Outcome<i64> {
    let port = at(config, "ports.agent_pipe").and_then(toml::Value::as_integer);
    Ok(port
        .filter(|port| (1..=65535).contains(port))
        .ok_or("[ports].agent_pipe is missing or invalid")?)
}

/// `MIOS_AGENT_PIPE_URL`, else `[ports].agent_pipe`.
fn pipe_url() -> Outcome<String> {
    if let Some(url) = std::env::var("MIOS_AGENT_PIPE_URL")
        .ok()
        .filter(|url| !url.is_empty())
    {
        return Ok(url.trim_end_matches('/').to_owned());
    }
    let layers = mios_resolver::layers::resolve_layer_paths(None);
    Ok(format!("http://127.0.0.1:{}", port(&config(&layers))?))
}

/// `not text.strip()`: Python also strips the four separators that Rust does not call whitespace.
fn blank(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn head(body: &str) -> Json {
    Json::Str(body.chars().take(400).collect())
}

/// The endpoint's JSON; a failure becomes `{"error", "body"}`, as the endpoint itself reports one.
fn call(url: &str, body: Option<&Json>, timeout: f64) -> Json {
    let ask = || -> Outcome<Json> {
        let limit = Duration::try_from_secs_f64(timeout)
            .ok()
            .filter(|limit| std::time::Instant::now().checked_add(*limit).is_some())
            .ok_or("timeout value out of range")?;
        let mut headers = vec![("Accept", "application/json")];
        let sent = body.map(|body| body.dumps(false, true));
        if sent.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        let method = if sent.is_some() { "POST" } else { "GET" };
        let sent = sent.as_ref().map(String::as_bytes);
        let reply = support::http(method, url, &headers, sent, limit)?;
        let body = String::from_utf8_lossy(&reply.body);
        if (200..300).contains(&reply.status) {
            return Json::parse(&body);
        }
        let error = text(&format!("http {}", reply.status));
        Ok(dict([("error", error), ("body", head(&body))]))
    };
    ask().unwrap_or_else(|error| dict([("error", text(&error.to_string()))]))
}

fn truthy(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) | Json::Int(0) => false,
        Json::Float(number) => *number != 0.0,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
        _ => true,
    }
}

/// What the caller sees of the dispatch reply, and the exit status.
fn outcome(task: &Json, target: &str) -> (Json, i32) {
    let error = match task {
        Json::Dict(_) => task.get("error").filter(|error| truthy(error)).cloned(),
        _ => Some(text("no response")),
    };
    if let Some(error) = error {
        let detail = task.get("body").and_then(Json::as_str).unwrap_or_default();
        let ok = ("ok", Json::Bool(false));
        return (dict([ok, ("error", error), ("detail", head(detail))]), 1);
    }
    let field = |holder: Option<&Json>, key: &str| {
        let found = holder.and_then(|holder| holder.get(key));
        found.cloned().unwrap_or(Json::Null)
    };
    let state = field(task.get("status"), "state");
    let answer = dict([
        ("ok", Json::Bool(state.as_str() == Some("completed"))),
        ("peer_id", text(target)),
        ("status", state),
        ("task_id", field(Some(task), "id")),
        ("context_id", field(Some(task), "contextId")),
        ("response", Json::Str(extract_artifact_text(task))),
    ]);
    (answer, 0)
}

fn run(args: &[String]) -> i32 {
    support::quiet_pipe();
    let default = std::env::var("MIOS_A2A_DELEGATE_TIMEOUT").map_or(Ok(120.0), |set| seconds(&set));
    let default = match default {
        Ok(default) => default,
        Err(error) => {
            eprintln!("MIOS_A2A_DELEGATE_TIMEOUT: {error}");
            return 1;
        }
    };
    let request = match parse(args, default) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("{USAGE}mios-a2a-delegate: error: {error}");
            return 2;
        }
    };
    if request.help {
        print!("{}", help(default));
        return 0;
    }
    let base = match pipe_url() {
        Ok(base) => base,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    if request.list_peers || request.list_skills {
        let list = if request.list_peers {
            "peers"
        } else {
            "skills"
        };
        let found = call(&format!("{base}/v1/a2a/{list}"), None, 10.0);
        println!("{}", found.dumps(false, true));
        return 0;
    }
    let target = if request.peer.is_empty() {
        &request.skill
    } else {
        &request.peer
    };
    let missing = if blank(&request.text) {
        Some("missing --text")
    } else {
        target.is_empty().then_some("missing --peer or --skill")
    };
    if let Some(error) = missing {
        let refusal = dict([("ok", Json::Bool(false)), ("error", text(error))]);
        eprintln!("{}", refusal.dumps(false, true));
        return 2;
    }
    let mut body = vec![("text".to_owned(), text(&request.text))];
    for (key, value) in [
        ("peer_id", &request.peer),
        ("skill", &request.skill),
        ("contextId", &request.context_id),
    ] {
        if !value.is_empty() {
            body.push((key.into(), text(value)));
        }
    }
    let url = format!("{base}/v1/a2a/dispatch");
    let task = call(&url, Some(&Json::Dict(body)), request.timeout);
    let (answer, status) = outcome(&task, target);
    println!("{}", answer.dumps(false, true));
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_and_the_port_read_as_in_python() {
        let read = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
            parse(&args, 120.0)
        };
        let full = Request {
            peer: "p".into(),
            text: "--foo bar".into(),
            context_id: "q".into(),
            timeout: 0.3,
            ..Request::default()
        };
        let short = ["--p", "p", "--te", "--foo bar", "--con=q", "--ti", "0.3"];
        assert_eq!(read(&short), Ok(full));
        for prompt in ["-5", "-", "-a b", "--peer a", "--foo=a b", ""] {
            assert_eq!(read(&["--text", prompt]).unwrap().text, prompt);
        }
        assert_eq!(read(&["--text=--peer"]).unwrap().text, "--peer");
        assert!(read(&["--text", "x", "-h", "--bogus"]).unwrap().help);
        #[rustfmt::skip]
        let refusals = [
            ("--list", "ambiguous option: --list could match --list-peers, --list-skills"),
            ("--text --peer p", "argument --text: expected one argument"),
            ("--text -- --peer", "argument --text: expected one argument"),
            ("--timeout abc", "argument --timeout: invalid float value: 'abc'"),
            ("--list-peers=3", "argument --list-peers: ignored explicit argument '3'"),
            ("--text x extra --z", "unrecognized arguments: extra --z"),
        ];
        for (args, error) in refusals {
            let split: Vec<_> = args.split(' ').collect();
            assert_eq!(read(&split), Err(error.into()), "{args}");
        }
        assert!(blank("") && blank(" \n\u{a0}\x1c"));
        assert!(!blank(" x ") && !blank("\u{200b}"));

        // The highest layer that parses gives the port.
        let dir = tempfile::tempdir().unwrap();
        let port_of = |layers: &[&str]| {
            let mut paths = vec![dir.path().join("absent")];
            for (index, text) in layers.iter().enumerate() {
                let path = dir.path().join(index.to_string());
                std::fs::write(&path, text).unwrap();
                paths.insert(index, path);
            }
            port(&config(&paths)).map_err(|error| error.to_string())
        };
        let refused = "[ports].agent_pipe is missing or invalid";
        let vendor = "[ports]\nagent_pipe = 8700\n";
        for (layers, wanted) in [
            (&[vendor][..], Ok(8700)),
            (&[vendor, "[ports]\nagent_pipe = 9\n"], Ok(9)),
            (&[vendor, "not toml [[["], Ok(8700)),
            (&["[ports]\n"], Err(refused.to_owned())),
            (&["ports = 3"], Err(refused.to_owned())),
            (&[], Err(refused.to_owned())),
        ] {
            assert_eq!(port_of(layers), wanted, "{layers:?}");
        }
        for bad in ["0", "65536", "-1", "\"8700\"", "true", "1.5"] {
            let host = format!("[ports]\nagent_pipe = {bad}\n");
            assert_eq!(port_of(&[vendor, &host]), Err(refused.into()), "{bad}");
        }
    }

    #[test]
    fn a_peers_reply_or_failure_prints_as_in_python() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/a2a/dispatch", server.server_addr());
        let long = format!("{}{}", "x".repeat(390), "é".repeat(30));
        let cut = format!("{}{}", "x".repeat(390), r"\u00e9".repeat(10));
        let cut = format!(r#"{{"ok": false, "error": "http 503", "detail": "{cut}"}}"#);
        #[rustfmt::skip]
        let rows = [
            (200u16, r#"{"id":"t1","contextId":"c","status":{"state":"completed"},"artifacts":[{"parts":[{"kind":"text","text":"hé"}]}]}"#,
             r#"{"ok": true, "peer_id": "p", "status": "completed", "task_id": "t1", "context_id": "c", "response": "h\u00e9"}"#, 0),
            (200, r#"{"status":{"state":"working"},"id":5}"#,
             r#"{"ok": false, "peer_id": "p", "status": "working", "task_id": 5, "context_id": null, "response": ""}"#, 0),
            (503, long.as_str(), cut.as_str(), 1),
            (200, "null", r#"{"ok": false, "error": "no response", "detail": ""}"#, 1),
            (200, r#"{"error":{"code":-3},"body":"why"}"#, r#"{"ok": false, "error": {"code": -3}, "detail": "why"}"#, 1),
        ];
        for (status, reply, line, exit) in rows {
            let (task, sent) = std::thread::scope(|scope| {
                let peer = scope.spawn(|| {
                    let mut request = server.recv().unwrap();
                    let mut sent = String::new();
                    request.as_reader().read_to_string(&mut sent).unwrap();
                    let reply = tiny_http::Response::from_string(reply).with_status_code(status);
                    request.respond(reply).unwrap();
                    sent
                });
                let task = call(&url, Some(&dict([("text", text("hi é"))])), 5.0);
                (task, peer.join().unwrap())
            });
            assert_eq!(sent, r#"{"text": "hi \u00e9"}"#, "{reply}");
            let (answer, code) = outcome(&task, "p");
            let answer = answer.dumps(false, true);
            assert_eq!((answer.as_str(), code), (line, exit), "{reply}");
        }

        // Nobody answers from here on.
        for timeout in [0.2, 0.0, -1.0, f64::NAN, f64::INFINITY, 1e19] {
            let task = call(&url, None, timeout);
            assert_eq!(outcome(&task, "p").1, 1, "{timeout}");
        }
        drop(server);
        assert!(call(&url, None, 5.0).get("error").is_some());
    }
}
