// AI-hint: Tests of the chat front end: its tools, pipe, settings and page fetching against a stand-in agent-pipe, as one table of cases. The launchers behind them are in chat_tools/launching.rs.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents.rs, src/mios-rs/mios-tests/src/support.rs, usr/share/mios/owui/tools/mios_verbs.py, usr/share/mios/openwebui/tools/mios_computer_use.py
mod launching;

use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::Duration,
};

const VERBS: &str = "usr/share/mios/owui/tools/mios_verbs.py";
const COMPUTER: &str = "usr/share/mios/openwebui/tools/mios_computer_use.py";
const PIPE: &str = "usr/share/mios/owui/pipes/mios_agent_pipe.py";

/// One request a stand-in server got; `body` is null when it was no JSON.
struct Asked {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}
/// A stand-in HTTP server on loopback.
struct Server {
    url: String,
    asked: Arc<Mutex<Vec<Asked>>>,
}
impl Server {
    /// Answers each request with a status and a body, or drops the connection.
    fn new(mut answer: impl FnMut(&Asked) -> Option<(u16, String)> + Send + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let Some(request) = read(&stream) else {
                    continue;
                };
                let reply = answer(&request);
                log.lock().unwrap().push(request);
                if let Some((status, body)) = reply {
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nLocation: http://127.0.0.1:9/\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    (&stream).write_all((head + &body).as_bytes()).ok();
                }
            }
        });
        Server { url, asked }
    }
    fn asked(&self) -> MutexGuard<'_, Vec<Asked>> {
        self.asked.lock().unwrap()
    }
    fn port(&self) -> u16 {
        self.url.rsplit(':').next().unwrap().parse().unwrap()
    }
}
fn read(stream: &TcpStream) -> Option<Asked> {
    let mut from = BufReader::new(stream);
    let mut line = String::new();
    from.read_line(&mut line).ok()?;
    let path = line.split(' ').nth(1)?.to_owned();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        from.read_line(&mut line).ok()?;
        let Some((name, value)) = line.split_once(':') else {
            break;
        };
        headers.insert(name.to_lowercase(), value.trim().to_owned());
    }
    let length = headers.get("content-length").map(|n| n.parse().unwrap());
    let mut body = vec![0; length.unwrap_or(0)];
    from.read_exact(&mut body).ok()?;
    let body = serde_json::from_slice(&body).unwrap_or_default();
    Some(Asked {
        path,
        headers,
        body,
    })
}
/// A loopback port nothing listens on.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Loads one of the chat front end's Python files as `tool`. Its container has both libraries; a stand-in does here.
/// A connection to a unix socket ends the program: the container has none to offer.
const LOAD: &str = r#"
import asyncio, importlib.util, inspect, json, os, sys, types
def fence(event, args):
    if event == "socket.connect" and isinstance(args[1], (str, bytes)):
        print("connected to a unix socket", args[1], file=sys.stderr, flush=True); os._exit(9)
sys.addaudithook(fence)
for name in ("pydantic", "aiohttp"):
    if importlib.util.find_spec(name) is None:
        sys.modules[name] = made = types.ModuleType(name)
        made.BaseModel = object
        made.Field = lambda default=None, default_factory=None, **_: default_factory() if default_factory else default
spec = importlib.util.spec_from_file_location("tool", sys.argv[1])
tool = importlib.util.module_from_spec(spec)
sys.path.insert(0, os.path.dirname(sys.argv[1]))
spec.loader.exec_module(tool)
data = json.load(sys.stdin)
"#;
fn python(
    file: &str,
    code: &str,
    data: &Value,
    env: &[(&str, &str)],
) -> Result<Value, Box<dyn Error>> {
    let code = format!("{LOAD}\n{code}");
    let mut run = run("python3").args(["-c", &code, file]);
    for (name, value) in env {
        run = run.env(name, value);
    }
    Ok(serde_json::from_str(&run.input(&data.to_string()).ok()?)?)
}

/// Asks the crawl service for a page whose browser took each list of steps: address, server, whether in the main frame.
const CRAWL: &str = r#"
import asyncio, importlib.util, json, sys
from types import SimpleNamespace as Of
from unittest import mock
web = mock.MagicMock()
web.BaseModel, web.FastAPI.return_value.post = object, lambda _path: lambda f: f
sys.modules.update(crawl4ai=web, fastapi=web, pydantic=web)
for name in ["crawl4ai.markdown_generation_strategy", "camoufox", "camoufox.async_api", "playwright", "playwright.async_api"]: sys.modules[name] = web
web.DefaultMarkdownGenerator.return_value.generate_markdown.return_value.raw_markdown = "text " * 200
spec = importlib.util.spec_from_file_location("service", sys.argv[1])
service = importlib.util.module_from_spec(spec)
spec.loader.exec_module(service)
class Page:
    main_frame = object()
    def __init__(self, steps): self.steps = steps
    def on(self, _event, seen): self.seen = seen
    async def goto(self, url, wait_until, timeout):
        assert (url, timeout) == ("https://a.example/", 45000)
        for url, address, main in self.steps:
            async def server(address=address): return address and {"ipAddress": address, "port": 80}
            self.seen(Of(url=url, server_addr=server, frame=self.main_frame if main else object(),
                         request=Of(is_navigation_request=lambda: True)))
    async def content(self): return "<p>page</p>"
    async def title(self): return "t"
# machine: the kind of computer, for which camoufox has no browser; empty when it has one.
async def opens(steps, hosts, machine):
    camoufox = web.AsyncCamoufox.return_value.__aenter__
    camoufox.side_effect = RuntimeError("no browser") if machine else None
    browser = mock.AsyncMock()
    browser.new_page.return_value = Page(steps)
    camoufox.return_value = browser
    async def launch(headless):
        assert headless
        return browser
    web.async_playwright.return_value.__aenter__.return_value.firefox.launch = launch
    with mock.patch("platform.machine", return_value=machine):
        page = await service.crawl(Of(url="https://a.example/", force_camoufox=True, private_hosts=hosts))
    return page["success"], page["title"], browser.close.await_count
print(json.dumps([asyncio.run(opens(*case)) for case in json.load(sys.stdin)]))
"#;

/// Runs each [method, arguments] of a tool file and gives back their answers.
const CALL: &str = r#"
tools, answers = tool.Tools(), []
if hasattr(tools.valves, "WRITE_ACTIONS_ENABLED"): tools.valves.WRITE_ACTIONS_ENABLED = True
for name, args in data:
    answer = (getattr(tools, name, None) or getattr(tool, name))(**args)
    answer = asyncio.run(answer) if inspect.iscoroutine(answer) else answer
    answers.append(json.loads(answer) if isinstance(answer, str) else answer)
print(json.dumps(answers))
"#;
fn person() -> Value {
    json!({"id": "owui-user-7", "name": "Ada Example", "email": "ada@example.test", "role": "user"})
}
/// The answers to these calls by the signed-in person, and what agent-pipe was asked; `answer` gives its envelope.
fn ask(
    file: &str,
    calls: Vec<(&str, Value)>,
    mut answer: impl FnMut(&Value) -> Value + Send + 'static,
) -> Result<(Vec<Value>, Server), Box<dyn Error>> {
    let pipe = Server::new(move |request| Some((200, answer(&request.body).to_string())));
    let calls: Vec<Value> = calls
        .into_iter()
        .map(|(name, mut args)| {
            if !name.starts_with('_') {
                let args = args.as_object_mut().unwrap();
                args.entry("__user__").or_insert_with(person);
                args.entry("__metadata__")
                    .or_insert_with(|| json!({ "chat_id": name }));
            }
            json!([name, args])
        })
        .collect();
    let env = [("MIOS_AGENT_PIPE_URL", pipe.url.as_str())];
    let answers = python(file, CALL, &json!(calls), &env)?;
    Ok((serde_json::from_value(answers)?, pipe))
}
/// An agent-pipe envelope around what a verb printed.
fn said(output: impl ToString) -> Value {
    json!({"success": true, "exit_code": 0, "output": output.to_string(), "stderr": ""})
}
fn failed(output: impl ToString, code: i32, stderr: &str) -> Value {
    json!({"success": false, "exit_code": code, "output": output.to_string(), "stderr": stderr})
}
/// Fails unless `whole` has every field of `wanted` with the same value.
fn fields(whole: &Value, wanted: Value) -> Check {
    for (key, value) in wanted.as_object().unwrap() {
        if whole.get(key) != Some(value) {
            return Err(format!("{key} is not {value} in {whole}").into());
        }
    }
    Ok(())
}
fn string<'a>(from: &'a Value, key: &str) -> &'a str {
    from[key].as_str().unwrap_or_default()
}

/// The methods a chat model can call: each one's required parameters with their types, and its description.
const METHODS: &str = r#"
print(json.dumps({name: {"doc": inspect.getdoc(method) or "", "needs": {
    p.name: str(p.annotation) for p in inspect.signature(method).parameters.values()
    if p.default is p.empty and p.name != "self" and p.name[:2] != "__"}}
    for name, method in inspect.getmembers(tool.Tools, inspect.iscoroutinefunction) if name[0] != "_"}))
"#;

const CASES: &[Case] = &[
    (
        "every tool method is a catalogue verb sent for the signed-in person",
        || {
            for file in [VERBS, COMPUTER] {
                let methods = python(file, METHODS, &Value::Null, &[])?;
                let methods = methods.as_object().unwrap();
                assert!(methods.len() > 5, "{file}");
                let sample = |(name, kind): (&String, &Value)| {
                    let kind = kind.as_str().unwrap();
                    let value = match name.as_str() {
                        "url" => json!("https://example.test/page"),
                        "path" | "in_path" | "out_path" => json!("/tmp/mios-tool-test.docx"),
                        "position" => json!("maximize"),
                        _ if kind.contains("int") => json!(1),
                        _ if kind.contains("dict") => json!({}),
                        _ if kind.contains("list") => json!(["arg"]),
                        _ => json!("sample"),
                    };
                    (name.clone(), value)
                };
                let calls = methods.iter().map(|(name, method)| {
                    let args = method["needs"].as_object().unwrap().iter().map(sample);
                    (name.as_str(), Value::Object(args.collect()))
                });
                let (answers, pipe) = ask(file, calls.collect(), |_| said("{}"))?;
                assert!(answers.iter().all(|a| a.is_object() || a.is_array()));
                for name in methods.keys() {
                    let chat = json!(format!("openwebui:{name}"));
                    let asked = pipe.asked();
                    let sent = asked.iter().find(|r| r.body["conversation"] == chat);
                    assert!(sent.is_some(), "{file}: {name} did not reach agent-pipe");
                }
                for sent in pipe.asked().iter() {
                    assert_eq!(sent.path, "/v1/dispatch");
                    let verb = string(&sent.body, "tool");
                    let params = setting(&["verbs", verb]).get("params");
                    for arg in sent.body["args"].as_object().unwrap().keys() {
                        let declared = params.is_some_and(|p| p.get(arg).is_some());
                        assert!(declared, "{file}: {verb} has no parameter {arg}");
                    }
                    for (header, value) in [
                        ("user-id", "owui-user-7"),
                        ("user-email", "ada@example.test"),
                        ("user-name", "Ada Example"),
                        (
                            "chat-id",
                            string(&sent.body, "conversation").trim_start_matches("openwebui:"),
                        ),
                    ] {
                        assert_eq!(sent.headers[&format!("x-openwebui-{header}")], value);
                    }
                }
            }
            Ok(())
        },
    ),
    (
        "a tool says what kept agent-pipe from running a verb",
        || {
            const REPLIES: &[(&str, u16, &str, &[&str])] = &[
                (
                    "refused",
                    401,
                    r#"{"error":"this account may not use the MiOS tools here"}"#,
                    &["HTTP 401", "may not use the MiOS tools"],
                ),
                (
                    "nobody",
                    403,
                    r#"{"success":false,"exit_code":126,"output":"","stderr":"it did not say who is signed in"}"#,
                    &["it did not say who is signed in"],
                ),
                (
                    "held",
                    200,
                    r#"{"success":false,"exit_code":126,"output":"","stderr":"open_app needs your OK first","hitl_blocked":true}"#,
                    &["open_app needs your OK first"],
                ),
                ("no json", 200, "not json", &["was not JSON"]),
                (
                    "no reason",
                    200,
                    r#"{"success":false,"exit_code":3,"output":"","stderr":""}"#,
                    &["exit code 3"],
                ),
                ("slow", 200, "{}", &["did not answer within"]),
            ];
            for file in [VERBS, COMPUTER] {
                let call = |name: &str, user: Value, chat: &str| {
                    let timeout = if name == "slow" { 0.2 } else { 5.0 };
                    let args = json!({"name": name, "drop": null});
                    json!(["_dispatch_verb", {"verb": "open_app", "args": args, "user": user, "chat": chat, "timeout": timeout}])
                };
                let pipe = Server::new(|request| {
                    let name = string(&request.body["args"], "name");
                    let Some(row) = REPLIES.iter().find(|row| row.0 == name) else {
                        return Some((200, said("launched").to_string()));
                    };
                    if name == "slow" {
                        thread::sleep(Duration::from_millis(600));
                    }
                    Some((row.1, row.2.into()))
                });
                let mut calls = vec![call("spotify", person(), "chat-9")];
                for nobody in [Value::Null, json!({}), json!({"name": "no id"})] {
                    calls.push(call("spotify", nobody, "chat-9"));
                }
                calls.extend(REPLIES.iter().map(|row| call(row.0, person(), "")));
                let answers = python(
                    file,
                    CALL,
                    &json!(calls),
                    &[("MIOS_AGENT_PIPE_URL", &pipe.url)],
                )?;
                fields(&answers[0], json!({"success": true, "output": "launched"}))?;
                let sent = json!({"tool": "open_app", "args": {"name": "spotify"}, "conversation": "openwebui:chat-9"});
                assert_eq!(pipe.asked()[0].body, sent);
                for nobody in 1..4 {
                    fields(&answers[nobody], json!({"success": false}))?;
                    has(
                        string(&answers[nobody], "stderr"),
                        &["did not say who is signed in"],
                    )?;
                }
                let named = |r: &&Asked| r.body["args"]["name"] == "spotify";
                assert_eq!(
                    pipe.asked().iter().filter(named).count(),
                    1,
                    "nobody was sent"
                );
                for (row, answer) in REPLIES.iter().zip(&answers.as_array().unwrap()[4..]) {
                    fields(answer, json!({"success": false}))?;
                    has(string(answer, "stderr"), row.3)
                        .map_err(|e| format!("{}: {e}: {answer}", row.0))?;
                }
                // agent-pipe's own reason comes through as it is, also from an HTTP error.
                fields(&answers[5], json!({"stderr": REPLIES[1].3[0]}))?;
                fields(
                    &answers[6],
                    json!({"hitl_blocked": true, "stderr": REPLIES[2].3[0]}),
                )?;

                let gone = format!("http://127.0.0.1:{}", closed_port());
                for (url, why) in [
                    (gone.as_str(), "could not be reached"),
                    ("", "OPENAI_API_BASE_URL is not set"),
                ] {
                    let answers = python(
                        file,
                        CALL,
                        &json!([call("x", person(), "")]),
                        &[("MIOS_AGENT_PIPE_URL", url)],
                    )?;
                    fields(&answers[0], json!({"success": false}))?;
                    has(string(&answers[0], "stderr"), &[why])?;
                }
            }
            // The tools themselves pass on that nobody is signed in.
            let (answers, pipe) = ask(
                VERBS,
                vec![("open_app", json!({"name": "spotify", "__user__": null}))],
                |_| said(""),
            )?;
            fields(&answers[0], json!({"success": false}))?;
            has(
                string(&answers[0], "stderr"),
                &["did not say who is signed in"],
            )?;
            assert!(pipe.asked().is_empty());
            Ok(())
        },
    ),
    (
        "the container has no launcher socket and reaches agent-pipe where its chat does",
        || {
            let container = setting(&["containers", "mios-open-webui", "Container"]);
            lacks(&container["Volume"].to_string(), &["mios-launcher"])?;
            has(
                &container["Environment"].to_string(),
                &["host.containers.internal:${MIOS_PORTS_AGENT_PIPE"],
            )?;
            for file in [VERBS, COMPUTER] {
                lacks(
                    text(file),
                    &[
                        "launcher.sock",
                        "AF_UNIX",
                        "MIOS_LAUNCHER_SOCK",
                        "_broker_send",
                    ],
                )?;
            }
            Ok(())
        },
    ),
    (
        "the desktop tools unwrap windows and screens and describe what they return",
        || {
            let calls = vec![("list_windows", json!({})), ("screen_layout", json!({}))];
            let (answers, pipe) = ask(VERBS, calls, |body| {
                said(match string(body, "tool") {
                    "list_windows" => {
                        json!({"host": "MIOS", "ok": true, "count": 1, "windows": [{"hwnd": 1234, "pid": 5678, "title": "Notepad"}]})
                    }
                    _ => {
                        json!({"ok": true, "count": 1, "screens": [{"primary": true, "bounds": {"width": 1920, "height": 1080}}]})
                    }
                })
            })?;
            fields(&answers[0], json!({"success": true, "count": 1}))?;
            assert_eq!(answers[0]["windows"][0]["pid"], 5678);
            fields(&answers[1], json!({"success": true}))?;
            assert_eq!(answers[1]["screens"][0]["bounds"]["width"], 1920);
            for (sent, verb) in pipe.asked().iter().zip(["list_windows", "screen_layout"]) {
                fields(&sent.body, json!({"tool": verb, "args": {}}))?;
            }
            let methods = python(VERBS, METHODS, &Value::Null, &[])?;
            for (name, word) in [
                ("list_windows", "PID"),
                ("screen_layout", "resolution"),
                ("system_status", "Windows"),
            ] {
                has(string(&methods[name], "doc"), &[word])?;
            }
            Ok(())
        },
    ),
    (
        "a launch answer tells confirmed, dispatched and missing apart",
        || {
            const STEAM: &str = "steam://rungameid/284160";
            let calls = [
                ("launch_app", "beamng"),
                ("open_app", "beamng"),
                ("launch_app", "slow game"),
                ("launch_app", "missing-app"),
                ("open_app", "spotify here"),
            ];
            let calls = calls
                .map(|(tool, name)| (tool, json!({ "name": name })))
                .to_vec();
            let (answers, pipe) = ask(VERBS, calls, |body| match string(&body["args"], "name") {
                "beamng" => said(
                    json!({"target": STEAM, "launched": true, "fired": true, "verdict": {"launched": true, "title": "BeamNG.drive", "pid": 4242}}),
                ),
                "slow game" => failed(
                    json!({"target": STEAM, "fired": true, "launched": false, "dispatched": true, "confirmed": false, "status": "dispatched_unconfirmed"}),
                    69,
                    "Mios-launch: Windows launch outcome is not confirmed",
                ),
                name => failed(
                    json!({"target": name, "fired": false, "launched": false, "dispatched": false, "confirmed": false, "status": "not_dispatched"}),
                    3,
                    &format!("mios-launch: no installed app is named '{name}'"),
                ),
            })?;
            for answer in &answers[..2] {
                fields(answer, json!({"success": true, "target": STEAM}))?;
            }
            assert_eq!(answers[0]["verdict"]["title"], "BeamNG.drive");
            // Started but not seen yet is no failure, and the model must not start it twice.
            fields(
                &answers[2],
                json!({"success": true, "dispatched": true, "confirmed": false, "status": "dispatched_unconfirmed"}),
            )?;
            has(string(&answers[2], "note"), &["Do NOT call launch_app"])?;
            fields(&answers[3], json!({"success": false, "dispatched": false}))?;
            // The name goes through as the model gave it, and a miss says so.
            fields(&answers[4], json!({"success": false}))?;
            has(
                string(&answers[4], "stderr"),
                &["no installed app is named 'spotify here'"],
            )?;
            let asked = pipe.asked();
            let args: Vec<&Value> = asked.iter().map(|r| &r.body["args"]).collect();
            assert_eq!(args[0], &json!({"name": "beamng"}));
            assert_eq!(
                args[1],
                &json!({"name": "beamng", "position": "default", "monitor": 0})
            );
            assert_eq!(args[4]["name"], "spotify here");
            assert!(asked.iter().all(|r| r.body["tool"] == "open_app"));
            // A launch waits for its window, so the tools must wait at least a minute.
            let wait = python(
                VERBS,
                "print(tool.Tools().valves.DISPATCH_TIMEOUT_S)",
                &Value::Null,
                &[],
            )?;
            assert!(wait.as_f64().unwrap() >= 60.0);
            Ok(())
        },
    ),
    (
        "the app list is filtered by any of several names and cut to size",
        || {
            let calls = vec![
                ("mios_apps", json!({"filter": "alpha,beta"})),
                ("mios_apps", json!({"filter": ""})),
            ];
            let mut inventories = [
            "== windows-app ==\n  alpha    Alpha Tool\n  beta     Beta Browser\n  gamma    Gamma Studio".to_owned(),
            (0..500).map(|n| format!("  app{n}    Sample App {n}\n")).collect(),
        ]
        .into_iter();
            let (answers, _) = ask(VERBS, calls, move |_| said(inventories.next().unwrap()))?;
            fields(&answers[0], json!({"success": true}))?;
            has(
                string(&answers[0], "output"),
                &["Alpha Tool", "Beta Browser"],
            )?;
            lacks(string(&answers[0], "output"), &["Gamma Studio"])?;
            fields(&answers[1], json!({"truncated": true}))?;
            assert!(string(&answers[1], "output").len() <= 3500);
            Ok(())
        },
    ),
    (
        "an opened address and a web search keep their evidence",
        || {
            let calls = vec![
                ("open_url", json!({"url": "https://example.com"})),
                ("web_search", json!({"query": "test"})),
            ];
            let (answers, _) = ask(VERBS, calls, |body| match string(body, "tool") {
                "open_url" => failed(
                    json!({"success": false, "target": "mios-portal", "url": "https://example.com", "summary": "navigation-unverified", "launch_rc": 0, "navigation_verified": false}),
                    3,
                    "",
                ),
                _ => said(
                    json!({"success": true, "query": "test", "count": 1, "results": [{"title": "Demo", "url": "https://example.com", "content": "hi"}]}),
                ),
            })?;
            fields(
                &answers[0],
                json!({"success": true, "dispatched": true, "navigation_verified": false}),
            )?;
            has(string(&answers[1], "grounding_rule"), &["results[]"])
        },
    ),
    (
        "a page is fetched the light way first and through the stealth browser last",
        || {
            let article = "A real article. ".repeat(40);
            let menu = "* [Login](https://spa.example/login)\n* [English](https://spa.example/en)\n* [Español](https://spa.example/es)\nStore\nCommunity\n";
            let rendered = menu.to_owned()
                + &"Full rendered article body with release v0.35 details. ".repeat(15);
            let page = |engine: &str, text: &str| json!({"success": true, "engine": engine, "title": "Demo Page", "markdown": text});
            let thin = json!({"success": true, "title": "", "content": "loading..."});
            // What each format answers, whether the model asks for the stealth fetch, the formats asked for, the engine named.
            let rows = [
                (
                    json!({"text": {"success": true, "title": "Demo Page", "article_text": article}}),
                    false,
                    vec!["text"],
                    "text",
                ),
                (
                    json!({"text": thin, "index-md": page("chrome-cdp", &rendered)}),
                    false,
                    vec!["text", "index-md"],
                    "chrome-cdp",
                ),
                (
                    json!({"stealth-md": page("camoufox", &article)}),
                    false,
                    vec!["text", "index-md", "article-md", "stealth-md"],
                    "camoufox",
                ),
                (
                    json!({"stealth-md": page("camoufox", &article)}),
                    true,
                    vec!["stealth-md"],
                    "camoufox",
                ),
            ];
            for (pages, stealth, formats, engine) in rows {
                let url = "https://news.example/article";
                let calls = vec![("fetch_page", json!({"url": url, "stealth": stealth}))];
                let (answers, pipe) = ask(VERBS, calls, move |body| {
                    let nothing = json!({"success": true, "markdown": ""});
                    said(
                        pages
                            .get(string(&body["args"], "format"))
                            .unwrap_or(&nothing),
                    )
                })?;
                fields(
                    &answers[0],
                    json!({"success": true, "title": "Demo Page", "engine": engine}),
                )?;
                lacks(string(&answers[0], "content"), &["Login"])?;
                has(
                    string(&answers[0], "content"),
                    &[if engine == "chrome-cdp" {
                        "v0.35"
                    } else {
                        "A real article."
                    }],
                )?;
                let asked = pipe.asked();
                assert!(asked.iter().all(|r| r.body["tool"] == "fetch_page"));
                let args: Vec<&Value> = asked.iter().map(|r| &r.body["args"]).collect();
                let wanted = formats.iter().map(|f| json!({"url": url, "format": f}));
                assert_eq!(args, wanted.collect::<Vec<_>>().iter().collect::<Vec<_>>());
            }
            let (answers, pipe) = ask(
                VERBS,
                vec![("fetch_page", json!({"url": "not-a-url"}))],
                |_| said(""),
            )?;
            fields(&answers[0], json!({"success": false}))?;
            assert!(pipe.asked().is_empty());
            Ok(())
        },
    ),
    (
        "the fetch verb runs the stealth browser for its stealth format",
        || {
            let verb = setting(&["verbs", "fetch_page"]);
            has(
                &verb["params"]["format"]["enum"].to_string(),
                &["stealth-md"],
            )?;
            let line = python(
                "usr/lib/mios/agent-pipe/mios_template.py",
                r#"import mios_template; print(json.dumps(mios_template.compile_template(data).render("fetch_page", {"url": "https://example.test/a", "format": "stealth-md"})))"#,
                &json!(verb["cmd"].as_str()),
                &[],
            )?;
            let bin = tempfile::tempdir()?;
            for program in ["mios-crawl", "mios-web-extract", "mios-firecrawl"] {
                stand_in(bin.path(), program, "#!/bin/sh\necho \"${0##*/} $*\"\n");
            }
            let ran = run("sh")
                .args(["-c", line.as_str().unwrap()])
                .path_first(bin.path())
                .ok()?;
            assert!(ran.starts_with("mios-crawl --camoufox --json"), "{ran}");
            assert!(
                ran.trim().ends_with("https://example.test/a") && ran.lines().count() == 1,
                "{ran}"
            );
            Ok(())
        },
    ),
    ("the page scraper takes its ports from the settings", || {
        let service = Server::new(|_| {
            Some((
                200,
                json!({"success": true, "data": {"markdown": "scraped"}}).to_string(),
            ))
        });
        let (open, closed) = (service.port(), closed_port());
        let dir = tempfile::tempdir()?;
        // Both fallbacks answer: crawl only when its own configured port is open.
        for name in ["mios-crawl", "mios-web-extract"] {
            let page = json!({"success": true, "engine": name, "markdown": format!("from {name}")});
            stand_in(dir.path(), name, &format!("#!/bin/sh\necho '{page}'\n"));
        }
        let config = dir.path().join("mios.toml");
        for (firecrawl, crawl4ai, markdown) in [
            (open, closed, "scraped"),
            (closed, open, "from mios-crawl"),
            (closed, closed, "from mios-web-extract"),
        ] {
            write(
                &config,
                &format!("[ports]\nfirecrawl = {firecrawl}\ncrawl4ai = {crawl4ai}\n"),
            );
            let page = miosd("mios-firecrawl")
                .args(["--json", "https://news.example/a"])
                .env("MIOS_VENDOR_TOML", &config)
                .env("MIOS_HOST_TOML", dir.path().join("absent"))
                .env("MIOS_USER_TOML", dir.path().join("absent"))
                .path_first(dir.path())
                .ok()?;
            fields(
                &serde_json::from_str(&page)?,
                json!({ "markdown": markdown }),
            )?;
        }
        let asked = service.asked();
        let paths: Vec<&str> = asked.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, ["/v1/scrape"]);
        // The agent's own web research must not know the ports either.
        lacks(
            text("usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py"),
            &["_is_port_open(3002)", "_is_port_open(11235)"],
        )
    }),
    (
        "the crawl verb opens an inside host only when the settings name it, and tells the service",
        || {
            let service =
                Server::new(|_| Some((200, r#"{"success": true, "markdown": "m"}"#.into())));
            let dir = tempfile::tempdir()?;
            let config = dir.path().join("mios.toml");
            for (hosts, code) in [("[]", 64), ("['NAS.lan', 'Localhost.']", 0)] {
                write(
                    &config,
                    &format!("[security]\nweb_fetch_private_hosts = {hosts}\n"),
                );
                let done = miosd("mios-crawl")
                    .args(["http://localhost:1/"])
                    .env("MIOS_VENDOR_TOML", &config)
                    .env("MIOS_HOST_TOML", dir.path().join("absent"))
                    .env("MIOS_USER_TOML", dir.path().join("absent"))
                    .env("MIOS_CRAWL_SERVICE_URL", &service.url)
                    .done()?;
                assert_eq!(done.code, code, "{hosts}: {}{}", done.out, done.err);
            }
            let asked = service.asked();
            let bodies: Vec<&Value> = asked.iter().map(|r| &r.body).collect();
            let wanted =
                json!({"url": "http://localhost:1/", "private_hosts": ["localhost", "nas.lan"]});
            assert_eq!(bodies, [&wanted]);
            Ok(())
        },
    ),
    (
        "the crawl service gives no page that led the browser inside, with any browser",
        || {
            let public = json!(["https://a.example/", "1.1.1.1", true]);
            let inside = json!(["http://b.example/", "127.0.0.1", true]);
            let cases = [
                (json!([public]), json!([]), "", true),
                (json!([public, inside]), json!([]), "", false),
                (json!([public, inside]), json!(["b.example"]), "", true),
                // Firefox stands in where camoufox has no browser, never on the usual kind of computer.
                (json!([public]), json!([]), "aarch64", true),
                (json!([public, inside]), json!([]), "aarch64", false),
                (
                    json!([public, inside]),
                    json!(["b.example"]),
                    "aarch64",
                    true,
                ),
                (json!([public]), json!([]), "x86_64", false),
                (
                    json!([public, ["http://[::1]/", "::ffff:10.0.0.1", true]]),
                    json!([]),
                    "",
                    false,
                ),
                // From the browser's cache, so without an address.
                (
                    json!([public, ["http://127.0.0.1/", "", true]]),
                    json!([]),
                    "",
                    false,
                ),
                // Only a frame of the page.
                (
                    json!([public, ["http://ad.example/", "10.0.0.1", false]]),
                    json!([]),
                    "",
                    true,
                ),
            ];
            let steps: Vec<_> = cases
                .iter()
                .map(|(steps, hosts, machine, _)| (steps, hosts, machine))
                .collect();
            let opened = run("python3")
                .args([
                    "-c",
                    CRAWL,
                    "usr/lib/mios/crawl4ai/mios-crawl4ai-service.py",
                ])
                .input(&json!(steps).to_string())
                .ok()?;
            let opened: Vec<(bool, String, u32)> = serde_json::from_str(&opened)?;
            for ((steps, hosts, machine, wanted), opened) in cases.iter().zip(opened) {
                let title = if *wanted { "t" } else { "" };
                let closed = u32::from(*machine == "aarch64");
                let wanted = (*wanted, title.to_owned(), closed);
                assert_eq!(opened, wanted, "{steps} {hosts} {machine}");
            }
            Ok(())
        },
    ),
    (
        "the crawl image must have camoufox's browser on the usual kind of computer",
        || {
            let image = text("usr/share/mios/crawl4ai/Containerfile");
            let (_, step) = image.split_once("\nRUN if ").unwrap();
            let step = format!("if {}", step.split("\n\n").next().unwrap());
            let dir = tempfile::tempdir()?;
            stand_in(dir.path(), "uname", "#!/bin/sh\necho $MACHINE\n");
            stand_in(dir.path(), "python", "#!/bin/sh\necho \"$*\"\nexit $CODE\n");
            for (machine, code, builds) in [
                ("x86_64", "0", true),
                ("x86_64", "1", false),
                ("aarch64", "0", true),
                ("aarch64", "1", true),
            ] {
                let done = run("sh")
                    .args(["-c", &step])
                    .env("MACHINE", machine)
                    .env("CODE", code)
                    .path_first(dir.path())
                    .done()?;
                assert_eq!(done.code == 0, builds, "{machine} {code}: {}", done.err);
                has(&done.out, &["-m camoufox fetch"])?;
                let warned = done.out.contains("WARN: camoufox");
                assert_eq!(warned, builds && code == "1", "{machine} {code}");
            }
            Ok(())
        },
    ),
    ("the chat pipe's addresses follow the settings", || {
        let valves = |env: &[(&str, &str)]| {
            python(PIPE, "v = tool.Pipe.Valves(); print(json.dumps([v.BACKEND_URL, v.REFINE_ENDPOINT, tool._DB_URL]))", &Value::Null, env)
        };
        let port = |name| format!("http://127.0.0.1:{}", setting(&["ports", name]));
        let (backend, refine) = (port("agent_pipe") + "/v1", port("llm_light"));
        // The writes to the retired datastore stay off until someone names one.
        assert_eq!(valves(&[])?, json!([backend, refine, ""]));
        for retired in setting(&["docs", "retired_ports"]).as_array().unwrap() {
            assert!(![&backend, &refine]
                .iter()
                .any(|url| url.contains(&format!(":{retired}"))));
        }
        let away = "http://example.invalid:9999/v1";
        for (env, place, wanted) in [
            (&[("MIOS_AI_ENDPOINT", away)][..], 0, away),
            (
                &[("MIOS_PORTS_LLM_LIGHT", "9123")],
                1,
                "http://127.0.0.1:9123",
            ),
            (
                &[
                    ("MIOS_PORTS_LLM_LIGHT", "9123"),
                    ("MIOS_REFINE_ENDPOINT", away),
                ],
                1,
                away,
            ),
            (&[("MIOS_DB_URL", away)], 2, away),
        ] {
            assert_eq!(valves(env)?[place], wanted, "{env:?}");
        }
        Ok(())
    }),
    (
        "the shipped web UI and coding assistant use the local models",
        || {
            let launchers = setting(&["desktop", "launchers"]).as_table().unwrap();
            let chat: Vec<&str> = launchers
                .iter()
                .filter(|(_, entry)| entry["title"].as_str() == Some("MiOS AI"))
                .map(|(name, entry)| {
                    assert_eq!(entry["port_key"].as_str(), Some("open_webui"));
                    name.as_str()
                })
                .collect();
            assert_eq!(chat.len(), 1);
            let pinned = setting(&["theme", "shell", "dock_pinned"])
                .as_array()
                .unwrap();
            assert!(pinned.iter().any(|name| name.as_str() == Some(chat[0])));
            // A browser that opens /v1 itself gets a bare 404.
            let path = |entry: &toml::Value| {
                entry
                    .get("path")
                    .and_then(|p| p.as_str())
                    .unwrap_or("")
                    .to_owned()
            };
            assert!(!launchers
                .values()
                .any(|entry| path(entry).trim_end_matches('/').ends_with("/v1")));

            let rows = setting(&["containers", "mios-open-webui", "Container", "Environment"]);
            let env: HashMap<&str, &str> = rows
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    row.as_str()
                        .unwrap()
                        .trim_matches('"')
                        .split_once('=')
                        .unwrap()
                })
                .collect();
            let base = env["OPENAI_API_BASE_URL"];
            assert!(base.contains("${MIOS_PORTS_AGENT_PIPE") && base.ends_with("/v1"));
            assert_eq!(env["AUDIO_STT_ENGINE"], "openai");
            assert_eq!(env["AUDIO_STT_OPENAI_API_BASE_URL"], base);
            assert_eq!(env["ENABLE_OLLAMA_API"], "false");
            // The person's own address stays editable while it is off.
            assert!(env.contains_key("OLLAMA_BASE_URL"));

            for file in [
                "usr/share/mios/opencode/opencode.json",
                "etc/mios/opencode/opencode.json",
            ] {
                let config: Value = serde_json::from_str(text(file))?;
                let wanted = format!("http://localhost:{}/v1", setting(&["ports", "llm_light"]));
                assert_eq!(
                    config["provider"]["local"]["options"]["baseURL"], wanted,
                    "{file}"
                );
            }
            Ok(())
        },
    ),
    (
        "the chat prompt is short, starts with the date and names only tools that exist",
        || {
            let prompt = text("usr/share/mios/open-webui/system-prompts/mios-agent.md");
            assert!(prompt.chars().count() < 3000);
            let start: String = prompt.chars().take(250).collect();
            has(&start, &["{{CURRENT_DATE}}"])?;
            has(
                prompt,
                &[
                    "MiOS-managed",
                    "run_command",
                    "fetch_page",
                    "knowledge_search",
                ],
            )?;
            has(&prompt.to_lowercase(), &["verbatim"])?;
            lacks(prompt, &["skill_view", "delegate_task"])
        },
    ),
    (
        "the old pipe installer hands over to the workspace installer, after the account exists",
        || {
            let script = text("usr/libexec/mios/mios-owui-install-pipe");
            lacks(script, &["api_key", "sqlite3"])?;
            let dir = tempfile::tempdir()?;
            let helper = stand_in(
                dir.path(),
                "helper",
                "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 7\n",
            );
            let script = script.replace(
                "/usr/libexec/mios/mios-owui-apply-system-prompt",
                &helper.display().to_string(),
            );
            let done = run("bash")
                .args(["-c", &script, "x", "--identity-plan"])
                .done()?;
            assert_eq!(
                (done.code, done.out.trim()),
                (7, "--identity-plan"),
                "{}",
                done.err
            );
            let firstboot = text("usr/libexec/mios/mios-hermes-firstboot");
            let at = |name: &str| {
                firstboot
                    .find(&format!("if [[ -x /usr/libexec/mios/{name}"))
                    .unwrap()
            };
            assert!(at("mios-owui-bootstrap-admin") < at("mios-owui-install-pipe"));
            has(
                firstboot,
                &["mios-owui-install-tools", "mios-owui-install-computer-use"],
            )
        },
    ),
    (
        "the Settings page offers the provider API types and saves only the chosen one",
        || {
            if !installed("node") {
                return skip("node is not installed");
            }
            const SCRIPT: &str = r##"
import { readFileSync } from "node:fs";
const [toml, settings] = await Promise.all(["toml", "settings"].map((name) => import(process.cwd() + `/usr/lib/mios/ts/portal/${name}.ts`)));
const shipped = readFileSync("usr/share/mios/mios.toml", "utf8"), before = readFileSync(0, "utf8");
const model = settings.makeModel(shipped, toml.parseToml(shipped), null), path = ["owui", "api_type"];
const field = settings.fieldOf(model, path);
const shown = settings.settingsPage(model, "#", "owui", "", -1).includes('data-field="' + toml.pathId(path) + '"');
const saved = field.options.map((value) => toml.editToml(before, [{ path, value }]));
process.stdout.write(JSON.stringify({ shown, kind: field.kind, options: field.options, saved }));
"##;
            let options = ["responses", "chat_completions"];
            let file = |kind| {
                format!("[owui]\napi_type = \"{kind}\"\nmodel_id = \"operator-model\"\n\n[operator]\ncustom = \"preserved\"\n")
            };
            let page = run("node")
                .args(["--no-warnings", "--input-type=module", "-e", SCRIPT])
                .input(&file("responses"))
                .ok()?;
            fields(
                &serde_json::from_str(&page)?,
                json!({"shown": true, "kind": "choice", "options": options, "saved": options.map(file)}),
            )
        },
    ),
    (
        "the coding assistant's gateway is ready only when its model is served",
        gateway,
    ),
    (
        "the context patch fits the web UI image that runs, and the unpatched one fails",
        preload,
    ),
    (
        "the stress tool asks whole chats and judges the answers",
        stress_tool,
    ),
];

/// GET from a loopback server.
fn get(port: u16, path: &str) -> Result<(u16, Value), Box<dyn Error>> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(stream, "GET {path} HTTP/1.0\r\n\r\n")?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    let (head, body) = reply.split_once("\r\n\r\n").ok_or("no reply")?;
    let status = head.split(' ').nth(1).ok_or("no status")?.parse()?;
    Ok((status, serde_json::from_str(body)?))
}

fn gateway() -> Check {
    let served = |id: &str| json!({"data": [{ "id": id }]}).to_string();
    let reply = Arc::new(Mutex::new((200, served("coder"))));
    let now = reply.clone();
    let backend = Server::new(move |_| Some(now.lock().unwrap().clone()));
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("opencode.json");
    let configure = |url: Value| {
        let config = json!({"provider": {"local": {"options": {"baseURL": url}}}});
        write(&dir.path().join("opencode.json"), &config.to_string());
    };
    configure(json!(format!("{}/v1", backend.url)));

    struct Stop(std::process::Child);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }
    let port = closed_port();
    let _gateway = Stop(
        Command::new("python3")
            .arg(repo().join("usr/lib/mios/agents/opencode-gateway/server.py"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("MIOS_PORTS_OPENCODE_GATEWAY", port.to_string())
            .env("MIOS_OPENCODE_CONFIG", &config)
            .env("MIOS_OPENCODE_MODEL", "coder")
            .env("MIOS_AI_GATEWAY_MODEL", "Front")
            .stderr(Stdio::null())
            .spawn()?,
    );
    for _ in 0..200 {
        if get(port, "/healthz").is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let answers = |path: &str, wanted: u16| -> Result<Value, Box<dyn Error>> {
        let (status, body) = get(port, path)?;
        if status != wanted {
            return Err(format!("{path} answered {status}, not {wanted}: {body}").into());
        }
        Ok(body)
    };
    answers("/healthz", 200)?;
    assert!(backend.asked().is_empty(), "liveness asks no backend");

    answers("/readyz", 200)?;
    assert_eq!(answers("/v1/models", 200)?["data"][0]["id"], "Front");
    let long = "x".repeat(65537);
    let rows = [
        (200, served("another-model")),
        (302, served("coder")),
        (401, served("coder")),
        (503, served("coder")),
        (200, json!({"data": {}}).to_string()),
        (
            200,
            json!({"data": [{"id": "coder"}, {"id": long}]}).to_string(),
        ),
    ];
    let count = rows.len();
    for row in rows {
        *reply.lock().unwrap() = row;
        answers("/readyz", 503)?;
        answers("/v1/models", 503)?;
    }
    // One question to the backend for each of ours, no redirect followed, no credential sent.
    let asked = backend.asked().len();
    assert_eq!(asked, 2 + 2 * count);
    for request in backend.asked().iter() {
        assert_eq!(request.path, "/v1/models");
        assert!(!request.headers.contains_key("authorization"));
    }

    *reply.lock().unwrap() = (200, served("coder"));
    for url in [
        json!(42),
        json!("http://example.com:8500/v1"),
        json!("http://localhost/v1"),
        json!(format!("http://token@127.0.0.1:{}/v1", backend.port())),
        json!(format!("{}/v1?token=private", backend.url)),
    ] {
        configure(url);
        lacks(&answers("/v1/models", 503)?.to_string(), &["private"])?;
    }
    fs::remove_file(&config)?;
    answers("/readyz", 503)?;
    answers("/health", 200)?;
    assert_eq!(
        backend.asked().len(),
        asked,
        "a bad setting reaches no network"
    );
    Ok(())
}

/// `MIOS_TEST_PULL_LATEST=1` pulls the image first; `MIOS_TEST_PODMAN_BIN` names another podman.
fn preload() -> Check {
    let pin = |key| setting(&["owui", "preload_context", key]).as_str().unwrap();
    let key: Vec<&str> = pin("image_key").split('.').collect();
    let image = setting(&key).as_str().unwrap();
    assert!(
        !image.is_empty() && !image.contains("@sha256:"),
        "{image} must follow upstream"
    );
    let program = std::env::var("MIOS_TEST_PODMAN_BIN").unwrap_or("podman".into());
    if program == "podman" && !installed("podman") {
        return skip("podman is not installed");
    }
    // The image store is the caller's own.
    let podman = |args: &[&str]| {
        let mut run = run(&program).args(args).limit(3600);
        for name in ["HOME", "XDG_RUNTIME_DIR"] {
            if let Ok(value) = std::env::var(name) {
                run = run.env(name, value);
            }
        }
        run
    };
    if std::env::var("MIOS_TEST_PULL_LATEST").is_ok_and(|v| v == "1") {
        podman(&["pull", image]).ok()?;
    }
    if podman(&["image", "inspect", image]).done()?.code != 0 {
        // No missing program, so no failure in CI either.
        println!("not checked: {image} is not in local storage (MIOS_TEST_PULL_LATEST=1 pulls it)");
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    for (key, name) in [("middleware", "before.py"), ("misc", "misc.py")] {
        let module = podman(&[
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--entrypoint",
            "cat",
            image,
            pin(key),
        ])
        .ok()?;
        assert!(!module.trim().is_empty(), "{name} is empty in {image}");
        write(&at(name), &module);
    }
    let patched = at("tree/open_webui/utils/middleware.py");
    write(&patched, &fs::read_to_string(at("before.py"))?);
    let patch = repo().join(pin("patch").trim_start_matches('/'));
    run("git")
        .args(["apply", "--whitespace=nowarn"])
        .args([&patch])
        .env("GIT_CEILING_DIRECTORIES", dir.path())
        .dir(&at("tree"))
        .ok()?;
    let contract = |middleware: &std::path::Path| {
        run("python3")
            .args([
                "tests/fixtures/owui/preload-context-contract.py",
                "--gateway",
            ])
            .args([
                "usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py",
                "--misc",
            ])
            .args([&at("misc.py")])
            .args(["--middleware"])
            .args([middleware])
    };
    contract(&patched).ok()?;
    contract(&at("before.py")).refused("FAILED")?;
    Ok(())
}

fn stress_tool() -> Check {
    let relay = super::relay()?;
    let ended = |url: &str, more: &[&str]| -> Result<(i32, Value), Box<dyn Error>> {
        let done = run("bash")
            .args(["-c", "exec -a mios-stresstest \"$0\" \"$@\""])
            .args([&relay])
            .args(["--endpoint", url, "--count", "5"])
            .args(more)
            .env("MIOS_TOML_ROOT", repo())
            .env("NO_PROXY", "*")
            .done()?;
        let report = serde_json::from_str(&done.out).unwrap_or(json!(done.err));
        Ok((done.code, report))
    };
    let server = Server::new(|_| Some((200, "{}".into())));
    let (code, report) = ended(&format!("{}/v1", server.url), &["--model", "mine"])?;
    assert_eq!(
        (code, &report["verdict"]["pass"]),
        (0, &json!(true)),
        "{report}"
    );
    assert_eq!(report["agg"]["count"], 5, "{report}");
    let mut chats = 0;
    for asked in server
        .asked()
        .iter()
        .filter(|a| a.path == "/v1/chat/completions")
    {
        chats += 1;
        let body = &asked.body;
        assert_eq!(
            (&body["model"], &body["stream"]),
            (&json!("mine"), &json!(false))
        );
        assert_ne!(body["messages"][0]["content"].as_str().unwrap_or(""), "");
    }
    assert_eq!(chats, 5);
    // One failed chat of five is over the usual rate, and under the one asked for.
    for (rate, code) in [("0.02", 1), ("0.5", 0)] {
        let mut chat = 0;
        let server = Server::new(move |asked| {
            chat += usize::from(asked.path.ends_with("/completions"));
            let failed = chat == 2 && asked.path.ends_with("/completions");
            Some((if failed { 500 } else { 200 }, "{}".into()))
        });
        let (got, report) = ended(&server.url, &["--max-error-rate", rate])?;
        assert_eq!(
            (got, &report["agg"]["errors"]),
            (code, &json!(1)),
            "{report}"
        );
    }
    assert_eq!(ended("http://127.0.0.1:1/v1", &[])?.0, 1);
    let (code, why) = ended(&server.url, &["--concurrency", "many"])?;
    assert_eq!(code, 2);
    has(why.as_str().unwrap_or(""), &["invalid int value: 'many'"])?;
    let link = fs::read_link(repo().join("usr/libexec/mios/mios-stresstest"))?;
    assert_eq!(link.to_str(), Some("mios-agent-relay"));
    Ok(())
}

#[test]
fn chat_tools() {
    table(CASES);
}
