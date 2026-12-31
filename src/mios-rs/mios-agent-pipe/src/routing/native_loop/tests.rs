// AI-hint: Tests of the single-agent turn: its small pure parts, and whole turns against model servers, a tool broker and page tools of the test's own.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use super::*;
use crate::{
    context::grounding::ClientEnv,
    dispatch::RecencyCtx,
    routing::{chat, dispatch_cmd::tests::app_with_every_field},
    server::enrich::RoutedDomain,
};
use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::StatusCode,
};
use futures_util::{future::join_all, stream};
use std::{
    collections::HashSet,
    os::unix::fs::PermissionsExt,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tower::ServiceExt;

const FINAL: &str = "The verified answer is 42.";
/// A tool call that a model wrote as text.
const RAW: &str =
    r#"<tool_call>{"name":"arbitrary_read","arguments":{"query":"facts"}}</tool_call>"#;

/// What a lane does with one request. A request for a stream gets the pieces one by one.
#[derive(Clone)]
enum Reply {
    /// These pieces and the finish reason: "" for none, "cut" breaks the connection instead.
    Says(&'static [&'static str], &'static str),
    /// A tool call: its name and arguments.
    Calls(&'static str, &'static str),
    Status(u16),
    /// A thought and this text, then nothing until `Lanes::open`, then the finish reason as above.
    Held(&'static str, &'static str),
    /// This reply, once the lane of this name has been asked.
    After(&'static str, &'static Reply),
}
use Reply::*;

const fn says(pieces: &'static [&'static str]) -> Reply {
    Says(pieces, "stop")
}
/// The reply to a lane's request number `nth`, from 0; the last one stays.
fn at(nth: usize, replies: &[Reply]) -> Reply {
    replies[nth.min(replies.len() - 1)].clone()
}
const HANGS: Reply = Held("", "stop");
const DOWN: Reply = Status(500);

struct Ask {
    lane: &'static str,
    path: String,
    auth: String,
    raw: String,
    body: Value,
}

impl Ask {
    /// The text of all messages.
    fn text(&self) -> String {
        let messages = self.body["messages"].as_array().into_iter().flatten();
        let texts: Vec<_> = messages.map(|m| py::str_or_empty(&m["content"])).collect();
        texts.join("\n")
    }
    fn tools(&self) -> Vec<&str> {
        let tools = self.body["tools"].as_array().into_iter().flatten();
        tools
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect()
    }
}

/// The reply to a request, by the request and how many the same lane had before it.
type Script = fn(&Ask, usize) -> Reply;

struct Lanes {
    script: Script,
    asked: Mutex<Vec<Arc<Ask>>>,
    /// How many `Held` replies of each lane may end.
    open: watch::Sender<usize>,
    /// Lanes whose reply was given up before its end.
    gone: Mutex<Vec<&'static str>>,
    /// Statements the database got, and commands the broker ran.
    sql: Mutex<Vec<String>>,
    ran: Mutex<Vec<String>>,
    /// Lanes asked for their list of models.
    probed: Mutex<Vec<&'static str>>,
}

fn held<T>(state: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One reply on its way.
struct Open(Arc<Lanes>, &'static str, AtomicBool);

impl Drop for Open {
    fn drop(&mut self) {
        if !self.2.load(Ordering::SeqCst) {
            held(&self.0.gone).push(self.1);
        }
    }
}

async fn answer(lanes: Arc<Lanes>, lane: &'static str, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let auth = request.headers().get("authorization");
    let auth = auth.map_or("", |auth| auth.to_str().unwrap()).to_owned();
    if request.method() == "GET" {
        held(&lanes.probed).push(lane);
        if lane == "sick" {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        // The light proxy only passes this model on to the processor.
        let proxied = json!({"data": [{"id": "cpu-node/proxied",
            "meta": {"llamaswap": {"type": "peer", "peerID": "cpu-node"}}}]});
        return Json(proxied).into_response();
    }
    let raw = to_bytes(request.into_body(), 1 << 22).await.unwrap();
    let raw = String::from_utf8(raw.to_vec()).unwrap();
    if path == "/sql" {
        held(&lanes.sql).push(raw);
        return Json(json!([{"result": []}])).into_response();
    }
    if !path.ends_with("/chat/completions") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let body: Value = serde_json::from_str(&raw).unwrap();
    let streamed = body["stream"] == true;
    let ask = Arc::new(Ask {
        lane,
        path,
        auth,
        raw,
        body,
    });
    let nth = {
        let mut asked = held(&lanes.asked);
        asked.push(ask.clone());
        asked.iter().filter(|ask| ask.lane == lane).count() - 1
    };
    let open = Arc::new(Open(lanes.clone(), lane, AtomicBool::new(false)));
    let mut reply = (lanes.script)(&ask, nth);
    if let After(other, then) = reply {
        until("another lane", || {
            held(&lanes.asked).iter().any(|ask| ask.lane == other)
        })
        .await;
        reply = then.clone();
    }
    let (mut deltas, end, pause) = match reply {
        Status(code) => {
            open.2.store(true, Ordering::SeqCst);
            let why = json!({"error": {"message": "private diagnostic"}});
            return (StatusCode::from_u16(code).unwrap(), Json(why)).into_response();
        }
        Says(pieces, end) => (
            pieces
                .iter()
                .map(|text| json!({ "content": text }))
                .collect(),
            end,
            false,
        ),
        Calls(name, args) => (
            vec![
                json!({"tool_calls": [{"index": 0, "id": "1", "type": "function",
                    "function": {"name": name, "arguments": args}}]}),
            ],
            "tool_calls",
            false,
        ),
        Held(text, end) => (
            vec![json!({"reasoning_content": format!("{lane} thinks."), "content": text})],
            end,
            true,
        ),
        After(..) => unreachable!(),
    };
    let finish = Some(end).filter(|end| !end.is_empty());
    let mut pieces: Vec<Result<String, String>> = Vec::new();
    if streamed {
        for delta in deltas.drain(..) {
            let chunk = json!({"model": format!("served-{lane}"),
                "choices": [{"index": 0, "delta": delta, "finish_reason": null}]});
            pieces.push(Ok(format!("data: {chunk}\n\n")));
        }
        let end = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]});
        pieces.push(Ok(format!("data: {end}\n\ndata: [DONE]\n\n")));
    } else {
        let text: String = deltas
            .iter()
            .filter_map(|d| d["content"].as_str())
            .collect();
        let message =
            json!({"role": "assistant", "content": text, "tool_calls": deltas[0]["tool_calls"]});
        let whole = json!({"choices": [{"index": 0, "message": message, "finish_reason": finish}]});
        pieces = vec![Ok("\n".into()), Ok(whole.to_string())];
    }
    let last = pieces.len() - 1;
    if end == "cut" {
        pieces[last] = Err("private diagnostic".into());
    }
    let pieces = stream::iter(pieces.into_iter().enumerate()).then(move |(n, piece)| {
        let (lanes, open) = (lanes.clone(), open.clone());
        async move {
            if n == last && pause {
                let _ = lanes.open.subscribe().wait_for(|open| *open > nth).await;
            } else if n > 0 {
                // A pause keeps a broken connection from swallowing the words before it.
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            open.2.fetch_or(n == last, Ordering::SeqCst);
            piece
        }
    });
    Body::from_stream(pieces).into_response()
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(10), wait).await;
    assert!(waited.is_ok(), "waited in vain for {what}");
}

/// Every page tool: notes its call, then prints the file named like itself.
const TOOL: &str = "#!/bin/sh\necho \"${0##*/} $*\" >> \"${0%/*}/calls\"; cat \"$0.json\"\n";

/// The agents and verbs the turns may use. In both texts `{main}` is the address of that lane, `{main.port}` its port
/// and `{folder}` the test's folder.
const TOML: &str = r#"
[ports]
agent_pipe = 1
hermes = 2
llm_light = 3
llm_heavy = 6
pgvector = 4
searxng = 5
[dispatch]
child_tool_select = false
kv_paging_enable = false
council_settle_s = 1.0
council_review_timeout_s = 5.0
[code_mode]
enable = false
[routing]
location_sensitive_phrases = ["weather"]
[verbs]
_defaults.section = "Test"
look = {cmd = "look", permission = "read"}
"#;
const ENV: &[(&str, &str)] = &[
    ("PATH", "{folder}:/usr/bin:/bin"),
    ("MIOS_LAUNCHER_SOCK", "{folder}/broker"),
    ("MIOS_RAG_BIN", "{folder}/mios-rag"),
    ("MIOS_SKILLS_EPISODIC_DIR", "{folder}"),
    ("MIOS_DB_URL", "http://localhost:{db.port}"),
    ("MIOS_PGVECTOR_ENABLE", "false"),
    ("MIOS_KNOWLEDGE_STORE", "false"),
    ("MIOS_GPU_STATE_FILE", "/nonexistent"),
    ("MIOS_AI_MODEL", "m"),
    ("MIOS_PORTS_HERMES", "{main.port}"),
    ("MIOS_PORTS_LLM_LIGHT", "{light.port}"),
    ("MIOS_PORTS_CPU_NODE", "{cpu.port}"),
    ("MIOS_REFINE_ENDPOINT", "{light}"),
    ("MIOS_REFINE_MODEL", "light-model"),
    ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", "{small}"),
    ("MIOS_POLISH_ENDPOINT", "{polish}"),
    ("MIOS_POLISH_MODEL", "polisher"),
    ("MIOS_DAEMON_ENDPOINT", "http://localhost:1/v1"),
    ("MIOS_NATIVE_LOOP_STREAM_DELAY_MS", "0"),
    ("MIOS_NATIVE_LOOP_TIMEOUT_S", "20"),
    ("MIOS_WEB_RESEARCH_MAX_ATTEMPTS", "1"),
    ("MIOS_WEB_RESEARCH_CRAWL_MAX", "0"),
    ("MIOS_WEB_RESEARCH_MIN_CHARS", "10"),
];

/// An App and everything it talks to.
struct Host {
    app: Arc<App>,
    lanes: Arc<Lanes>,
    folder: tempfile::TempDir,
}

impl Host {
    /// `broker` turns a command into its output; `pages` are what the page tools print.
    async fn new(
        toml: &str,
        env: &[(&str, &str)],
        script: Script,
        broker: fn(&str) -> &'static str,
        pages: &[(&str, Value)],
    ) -> Host {
        let folder = tempfile::tempdir().unwrap();
        let at = folder.path();
        for name in ["mios-web-search", "mios-web-extract", "mios-rag"] {
            std::fs::write(at.join(name), TOOL).unwrap();
            let run = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(at.join(name), run).unwrap();
        }
        for (name, page) in pages {
            std::fs::write(at.join(format!("{name}.json")), page.to_string()).unwrap();
        }
        let lanes = Arc::new(Lanes {
            script,
            asked: Mutex::default(),
            open: watch::channel(0).0,
            gone: Mutex::default(),
            sql: Mutex::default(),
            ran: Mutex::default(),
            probed: Mutex::default(),
        });
        let mut places = vec![("{folder}".to_owned(), at.to_str().unwrap().to_owned())];
        for lane in [
            "main", "light", "cpu", "small", "polish", "a", "b", "db", "sick",
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            places.push((format!("{{{lane}}}"), format!("http://localhost:{port}/v1")));
            places.push((format!("{{{lane}.port}}"), port.to_string()));
            let lanes = lanes.clone();
            let router = axum::Router::new()
                .fallback(move |request: Request| answer(lanes.clone(), lane, request));
            tokio::spawn(async move { axum::serve(listener, router).await });
        }
        let socket = tokio::net::UnixListener::bind(at.join("broker")).unwrap();
        let log = lanes.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = socket.accept().await {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                while line.matches('\'').count() % 2 == 1 {
                    stream.read_line(&mut line).await.unwrap(); // A quoted argument goes on.
                }
                let command = line.strip_prefix("CAPTURE_JSON: ").unwrap().trim_end();
                held(&log.ran).push(command.to_owned());
                let said = json!({"stdout": broker(command), "stderr": "", "exit_code": 0});
                let _ = stream.write_all(said.to_string().as_bytes()).await;
            }
        });
        let fill = |text: &str| {
            let fill = |text: String, (key, at): &(String, String)| text.replace(key, at);
            places.iter().fold(text.to_owned(), fill)
        };
        let mut all: Vec<(&str, String)> = Vec::new();
        for (key, value) in ENV.iter().chain(env) {
            all.retain(|(have, _)| have != key);
            all.push((key, fill(value)));
        }
        let all: Vec<_> = all.iter().map(|(key, value)| (*key, &**value)).collect();
        let app = app_with_every_field(&fill(&format!("{TOML}{toml}")), &all);
        let domains = json!({"opaque": {"verbs": ["inspect_opaque"]}, "web": {"verbs": ["look"]},
            "files": {"verbs": ["fs_search"]}});
        assert!(app.preset(RoutingDomains {
            domains,
            enabled: true
        }));
        Host { app, lanes, folder }
    }

    fn asked(&self) -> Vec<Arc<Ask>> {
        held(&self.lanes.asked).clone()
    }
    /// What this lane was asked.
    fn of(&self, lane: &str) -> Vec<Arc<Ask>> {
        let asked = self.asked().into_iter();
        asked.filter(|ask| ask.lane == lane).collect()
    }
    fn ran(&self) -> Vec<String> {
        held(&self.lanes.ran).clone()
    }
    fn probed(&self, lane: &str) -> bool {
        held(&self.lanes.probed).contains(&lane)
    }
    fn gone(&self) -> Vec<&'static str> {
        let mut gone = held(&self.lanes.gone).clone();
        gone.sort_unstable();
        gone
    }
    /// The calls of the page tools.
    fn calls(&self) -> String {
        std::fs::read_to_string(self.folder.path().join("calls")).unwrap_or_default()
    }
}

/// What the caller got.
struct Got {
    /// All text of the answer, also of one that broke off.
    text: String,
    /// The code of the error that ended it.
    error: Option<String>,
    status: u16,
    wire: String,
    /// The body, or the frames of a stream.
    events: Vec<Value>,
}

impl Got {
    /// The pieces of text that a stream showed, or the one text of a body.
    fn pieces(&self) -> impl Iterator<Item = &str> {
        let choices = self.events.iter().map(|event| &event["choices"][0]);
        choices
            .filter_map(|choice| {
                choice["delta"]["content"]
                    .as_str()
                    .or(choice["message"]["content"].as_str())
            })
            .filter(|text| !text.is_empty())
    }
}

/// Reads a reply to its end. It is one whole answer or one error, never both and never neither.
async fn read(reply: Response, label: &str) -> Got {
    let status = reply.status().as_u16();
    let streamed = reply.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream");
    let wire = to_bytes(reply.into_body(), 1 << 22).await.unwrap();
    let wire = String::from_utf8(wire.to_vec()).unwrap();
    let events: Vec<Value> = if streamed {
        assert_eq!(status, 200, "{label}");
        assert_eq!(wire.matches("data: [DONE]").count(), 1, "{label}: {wire}");
        assert!(wire.ends_with("data: [DONE]\n\n"), "{label}: {wire}");
        frames(&wire)
    } else {
        vec![serde_json::from_str(&wire).unwrap_or_default()]
    };
    let mut got = Got {
        text: String::new(),
        error: None,
        status,
        wire,
        events,
    };
    let mut ends = Vec::new();
    for event in &got.events {
        if let Some(code) = event["error"]["code"].as_str() {
            assert_eq!(got.error.replace(code.to_owned()), None, "{label}");
            continue;
        }
        assert_eq!(event["model"], "public-alias", "{label}: {event}");
        let choice = &event["choices"][0];
        ends.extend(choice["finish_reason"].as_str());
        let part = if streamed { "delta" } else { "message" };
        got.text += choice[part]["content"].as_str().unwrap_or_default();
    }
    let wanted: &[&str] = if got.error.is_none() { &["stop"] } else { &[] };
    assert_eq!(ends, wanted, "{label}: {}", got.wire);
    got
}

fn frames(wire: &str) -> Vec<Value> {
    wire.lines()
        .filter_map(|line| line.strip_prefix("data: {"))
        .map(|line| serde_json::from_str(&format!("{{{line}")).unwrap())
        .collect()
}

fn user(text: &str) -> Value {
    json!([{"role": "user", "content": text}])
}

fn turn_of(question: &str, plan: Value) -> NativeTurn {
    NativeTurn {
        refined: Some(plan),
        chat_id: "c1".into(),
        model: "public-alias".into(),
        last_user_text: question.into(),
        messages: user(question),
        ..NativeTurn::default()
    }
}

/// One turn, run whole and streamed.
struct Case {
    label: &'static str,
    plan: Value,
    question: &'static str,
    toml: &'static str,
    env: &'static [(&'static str, &'static str)],
    turn: fn(&mut NativeTurn),
    domain: Option<&'static str>,
    script: Script,
    broker: fn(&str) -> &'static str,
    pages: Vec<(&'static str, Value)>,
    /// The answer, or the text and the code of the error that a stream and a plain request end with.
    answer: Result<&'static str, (&'static str, &'static str)>,
    /// The lanes asked, in the order of the alphabet.
    asked: &'static str,
    /// The commands the broker ran.
    ran: &'static [&'static str],
    /// The lanes that were stopped before they had ended.
    gone: &'static str,
    check: fn(&str, &Host, &Got),
    streaming: &'static [bool],
}

impl Default for Case {
    fn default() -> Case {
        Case {
            label: "",
            plan: json!({}),
            question: "give an overview",
            toml: "",
            env: &[],
            turn: |_| {},
            domain: None,
            script: |_, _| DOWN,
            broker: |_| "",
            pages: Vec::new(),
            answer: Ok(FINAL),
            asked: "main",
            ran: &[],
            gone: "",
            check: |_, _, _| {},
            streaming: &[false, true],
        }
    }
}

const NONE: &str = "inference_unavailable";
const NOTHING: Result<&str, (&str, &str)> = Err(("", NONE));

impl Case {
    async fn run(&self) {
        for streaming in self.streaming {
            let label = &format!("{}, streaming: {streaming}", self.label);
            let host = Host::new(self.toml, self.env, self.script, self.broker, &self.pages).await;
            let mut turn = turn_of(self.question, self.plan.clone());
            turn.streaming = *streaming;
            let turn = ctx::scope(async {
                (self.turn)(&mut turn);
                ctx::set(RoutedDomain(self.domain.map(str::to_owned)));
                read(respond_native_loop_direct(&host.app, turn).await, label).await
            });
            let got = tokio::time::timeout(Duration::from_secs(30), turn).await;
            let got = got.unwrap_or_else(|_| panic!("{label}: it does not end"));
            let shown: Vec<_> = host.asked().iter().map(|a| (a.lane, a.text())).collect();
            let why = format!("{label}: {}\nasked: {shown:#?}", got.wire);
            match self.answer {
                Ok(text) => assert_eq!((got.text.trim(), &got.error), (text, &None), "{why}"),
                Err((text, code)) => {
                    assert_eq!(
                        (&*got.text, got.error.as_deref()),
                        (text, Some(code)),
                        "{why}"
                    );
                    assert_eq!(got.status, if *streaming { 200 } else { 503 }, "{why}");
                }
            }
            let mut asked: Vec<_> = host.asked().iter().map(|ask| ask.lane).collect();
            asked.sort_unstable();
            assert_eq!(asked.join(" "), self.asked, "{why}");
            assert_eq!(host.ran(), self.ran, "{label}");
            for ask in host.asked() {
                assert_eq!(ask.path, "/v1/chat/completions", "{label}");
            }
            until(&format!("{label}: the end of {:?}", self.gone), || {
                host.gone().join(" ") == self.gone
            })
            .await;
            (self.check)(label, &host, &got);
        }
    }
}

/// What the parts that need no model make of a request.
#[tokio::test]
async fn requests_are_read_and_worded_as_by_the_python() {
    for (question, fact) in [
        ("remember that my editor is vim", Some("my editor is vim")),
        (
            "remember that my cat is called Tom, then say hi",
            Some("my cat is called Tom"),
        ),
        (
            "Please note the door is locked and then stop.",
            Some("the door is locked"),
        ),
        ("don't forget tea...", Some("tea")),
        ("remember x", None),
        ("I remember Tom", None),
    ] {
        assert_eq!(fact_to_remember(question).as_deref(), fact, "{question}");
    }
    for (question, asks) in [
        ("hey, who r u", true),
        ("what can you do for me", true),
        ("WHAT IS YOUR PURPOSE", true),
        ("who are your parents", false),
        ("who are youtube stars", false),
    ] {
        assert_eq!(asks_who_we_are(question), asks, "{question}");
    }
    let app = App::for_test("", &[]);
    for (given, read) in [
        (
            json!({"web_search": 1, " open_url ": 2}),
            vec!["web_search", "open_url"],
        ),
        (json!("a b"), vec!["a", "b"]),
        (json!(["web_search", 5, ""]), vec!["web_search"]),
        (json!(null), vec![]),
    ] {
        let plan = Plan(Some(json!({"hint_tools": given})));
        assert_eq!(hints(&app, &plan, Some("web")), read, "hints {given}");
    }
    for (text, answer) in [
        ("<think>hm</think> Yes. ", "Yes."),
        ("<think>only this</THINK>", "only this"),
    ] {
        assert_eq!(without_thinking(text), answer, "{text}");
    }

    // Notes come before the question, and saved facts never stand in for an action.
    let plan = Plan(Some(
        json!({"refined_text": "explain TIDES", "intended_outcome": "an overview"}),
    ));
    let advice = prompt::advice(&plan, "Explain tides");
    assert_eq!(
        advice,
        format!("{}Intended outcome: an overview\n\n", prompt::ADVISORY)
    );
    let talk = user("Explain tides").as_array().unwrap().clone();
    let noted = format!(
        "{advice}{}Likes boats\n\n---\nUser's question: Explain tides",
        prompt::MEMORY
    );
    assert!(noted.contains("`mios_apps`") && noted.contains("`open_app`"));
    let noted = user(&noted).as_array().unwrap().clone();
    for (label, talk, before, recalled, expected) in [
        ("no note", talk.clone(), "", "", talk.clone()),
        ("two notes", talk, &*advice, "Likes boats", noted),
        ("no question", vec![], &*advice, "", vec![]),
    ] {
        let got = prompt::with_notes(talk, before, recalled, "");
        assert_eq!(got, expected, "{label}");
    }

    // A small lane gets the few tools that the question needs, with short texts.
    let tool = |name: &str, verb: &str| {
        let mut tool = json!({"type": "function", "function": {
            "name": name, "description": "é".repeat(200),
            "parameters": {"type": "object", "properties": {"a": {"type": "string", "description": "p".repeat(100)}}},
        }});
        if !verb.is_empty() {
            tool["x-mios-verb"] = verb.into();
        }
        tool
    };
    let verbs = json!({
        "os_recipe": {"model_name": "run_named_os_recipe"},
        "find_file": {"model_name": "find_local_file"},
    });
    let tools = [
        tool("unrelated_a", ""),
        tool("unrelated_b", ""),
        tool("run_named_os_recipe", "os_recipe"),
        tool("mios_recipe__disk_usage", ""),
        tool("find_local_file", "find_file"),
        tool("list_windows", ""),
    ];
    for (question, ranked, hints, cap, expected) in [
        (
            "run the disk\u{2011}usage os recipe",
            &[][..],
            &["os_recipe"][..],
            3,
            &[
                "mios_recipe__disk_usage",
                "run_named_os_recipe",
                "find_local_file",
            ][..],
        ),
        (
            "no match",
            &["find_file", "os_recipe"],
            &[],
            6,
            &[
                "find_local_file",
                "run_named_os_recipe",
                "list_windows",
                "unrelated_a",
                "unrelated_b",
                "mios_recipe__disk_usage",
            ],
        ),
    ] {
        let owned = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        let list = tools::short_list(&tools, &verbs, &owned(ranked), &owned(hints), question, cap);
        let names: Vec<_> = list
            .iter()
            .map(|t| py::str(&t["function"]["name"]))
            .collect();
        assert_eq!(names, expected, "{question}");
        for tool in &list {
            let function = &tool["function"];
            let short = (
                format!("{}...", "é".repeat(117)),
                format!("{}...", "p".repeat(45)),
            );
            let property = &function["parameters"]["properties"]["a"]["description"];
            assert_eq!(function["description"], short.0, "{question}");
            assert_eq!(*property, short.1, "{question}");
        }
    }
}

/// Whole turns by topic, each run as one reply and as a stream.
#[tokio::test]
async fn whole_turns_end_as_with_the_python() {
    answers().await;
    unfinished_answers().await;
    chosen_lanes().await;
    another_lane_answers().await;
    councils().await;
    council_streams().await;
    given_up().await;
    permissions().await;
    looked_up().await;
    small_lanes().await;
    kept_answers().await;
    local_reports().await;
    news_through_the_front_door().await;
}

async fn run_all(cases: Vec<Case>) {
    join_all(cases.iter().map(Case::run)).await;
}

const LOOK: Reply = Calls("look", r#"{"url": "https://example.invalid/news"}"#);
const EMPTY: Reply = says(&[""]);
/// A model that calls a tool, says nothing about it, and answers when it is asked for the answer alone.
fn looks_then_answers(_: &Ask, nth: usize) -> Reply {
    at(nth, &[LOOK, EMPTY, says(&[FINAL])])
}

async fn answers() {
    const ORIGINAL: &str =
        "Explain this topic in two sentences. Do not change files or execute commands.";
    run_all(vec![
        Case {
            label: "a fact to remember needs no model",
            question: "remember that my editor is vim",
            toml: r#"remember = {cmd = "keep {fact!}", permission = "write"}"#,
            broker: |_| "kept",
            ran: &["keep 'my editor is vim'"],
            answer: Ok("Got it -- I'll remember that my editor is vim."),
            asked: "",
            ..Case::default()
        },
        Case {
            label: "a tool round, then the final answer",
            question: "give me an overview of the caf\u{e9}",
            broker: |_| "tool output evidence",
            script: looks_then_answers,
            asked: "main main main",
            ran: &["look"],
            check: |label, host, _| {
                let last = &host.of("main")[2];
                assert!(last.text().contains("tool output evidence"), "{label}");
                assert!(last.body.get("tools").is_none(), "{label}");
                // Written like the rounds before it, so that a lane can reuse what it has read.
                let raw = &last.raw;
                assert!(raw.starts_with(r#"{"model": "m", "#), "{label}: {raw}");
                assert!(raw.contains(r"the caf\u00e9"), "{label}: {raw}");
                assert!(host.calls().contains("mios-rag"), "{label}");
            },
            ..Case::default()
        },
        Case {
            label: "an answer of the tool loop is not written again",
            script: |_, _| says(&["An opaque ", "terminal assistant answer."]),
            answer: Ok("An opaque terminal assistant answer."),
            ..Case::default()
        },
        Case {
            label: "a refined plan leaves the user's own limits in force",
            question: ORIGINAL,
            plan: json!({"intent": "agent", "refined_text": "A shortened topic",
                "intended_outcome": "A short explanation"}),
            script: |_, _| says(&[FINAL]),
            // A plan with an outcome is polished; that lane is down.
            asked: "main polish",
            check: |label, host, _| {
                let text = host.of("main")[0].text();
                assert!(text.contains(ORIGINAL), "{label}: {text}");
                assert!(text.contains("original user messages"), "{label}: {text}");
                assert!(
                    text.contains("authoritative over this refinement"),
                    "{label}: {text}"
                );
                assert!(
                    !text.contains("do not anchor on the user's literal wording"),
                    "{label}: {text}"
                );
            },
            ..Case::default()
        },
        Case {
            label: "progress of a tool stays out of the answer",
            question: "What is new today?",
            plan: json!({"web": true, "news": true}),
            toml: "[observability]\ndebug = true",
            broker: |_| r#"{"items": ["evidence"]}"#,
            script: |_, nth| at(nth, &[LOOK, says(&[FINAL])]),
            asked: "main main small",
            ran: &["look"],
            check: |label, _, got| {
                assert!(
                    got.wire.contains("example.invalid/news"),
                    "{label}: {}",
                    got.wire
                );
            },
            streaming: &[true],
            ..Case::default()
        },
        Case {
            label: "a lane that fails after its tool is not asked again",
            question: "What is new today?",
            plan: json!({"web": true, "news": true}),
            toml: "[observability]\ndebug = true",
            broker: |_| r#"{"items": ["evidence"]}"#,
            script: |_, nth| at(nth, &[LOOK, DOWN]),
            answer: NOTHING,
            asked: "light main main small",
            ran: &["look"],
            check: |label, _, got| {
                assert!(
                    got.wire.contains("example.invalid/news"),
                    "{label}: {}",
                    got.wire
                );
            },
            streaming: &[true],
            ..Case::default()
        },
        Case {
            label: "space around the final answer",
            script: |_, nth| at(nth, &[EMPTY, says(&["  The verified answer", " is 42.\n"])]),
            asked: "main main",
            ..Case::default()
        },
        Case {
            label: "a brace inside the answer holds nothing back",
            script: |_, nth| at(nth, &[EMPTY, says(&[" \n", "The sky", "{"])]),
            answer: Ok("The sky{"),
            asked: "main main",
            check: |label, _, got| {
                let pieces: Vec<_> = got.pieces().collect();
                assert_eq!(pieces, ["The sky", "{"], "{label}");
            },
            streaming: &[true],
            ..Case::default()
        },
        Case {
            label: "a brace that begins no call is shown once it is whole",
            script: |_, nth| at(nth, &[EMPTY, says(&[" {\"name\"", ": 1}"])]),
            answer: Ok(r#"{"name": 1}"#),
            asked: "main main",
            check: |label, _, got| {
                let pieces: Vec<_> = got.pieces().collect();
                assert_eq!(pieces, [r#" {"name": 1}"#], "{label}");
            },
            streaming: &[true],
            ..Case::default()
        },
        Case {
            label: "every lane is empty",
            script: |_, _| EMPTY,
            answer: NOTHING,
            asked: "light main main",
            ..Case::default()
        },
        Case {
            label: "every lane is down",
            answer: NOTHING,
            asked: "light main",
            ..Case::default()
        },
    ])
    .await;
}

async fn unfinished_answers() {
    // Words that were shown are never followed by those of another lane, nor by the draft.
    const PART: Result<&str, (&str, &str)> = Err(("Visible partial answer.", NONE));
    const VISIBLE: &[&str] = &["Visible partial answer."];
    let scripts: [(&str, Script, Script); 3] = [
        (
            "a broken connection",
            |_, nth| at(nth, &[EMPTY, Says(VISIBLE, "cut")]),
            |ask, nth| match (ask.lane, nth) {
                ("main", 0) => After("a", &Says(&["Completed earlier draft."], "stop")),
                ("main", _) => Says(VISIBLE, "cut"),
                _ => says(&["Independent review"]),
            },
        ),
        (
            "a cut off answer",
            |_, nth| at(nth, &[EMPTY, Says(VISIBLE, "length")]),
            |ask, nth| match (ask.lane, nth) {
                ("main", 0) => After("a", &Says(&["Completed earlier draft."], "stop")),
                ("main", _) => Says(VISIBLE, "length"),
                _ => says(&["Independent review"]),
            },
        ),
        (
            "an answer without its end",
            |_, nth| at(nth, &[EMPTY, Says(VISIBLE, "")]),
            |ask, nth| match (ask.lane, nth) {
                ("main", 0) => After("a", &Says(&["Completed earlier draft."], "stop")),
                ("main", _) => Says(VISIBLE, ""),
                _ => says(&["Independent review"]),
            },
        ),
    ];
    for (label, alone, council) in scripts {
        run_all(vec![
            Case {
                label,
                toml: AGENTS,
                script: alone,
                answer: PART,
                asked: "main main",
                streaming: &[true],
                ..Case::default()
            },
            Case {
                label,
                toml: AGENTS,
                turn: |turn| turn.target_agents = vec!["a".into()],
                script: council,
                answer: PART,
                asked: "a main main",
                check: |label, _, got| {
                    assert!(!got.text.contains("earlier draft"), "{label}: {}", got.wire)
                },
                streaming: &[true],
                ..Case::default()
            },
        ])
        .await;
    }
    run_all(vec![Case {
        label: "a cut off answer nobody saw goes to the next lane",
        script: |ask, nth| match (ask.lane, nth) {
            ("main", 0) => EMPTY,
            ("main", _) => Says(&[FINAL], "length"),
            _ => says(&["The light lane answers."]),
        },
        answer: Ok("The light lane answers."),
        asked: "light main main",
        streaming: &[false],
        ..Case::default()
    }])
    .await;

    // A tool call written as text is no answer: the model is asked once more, for words.
    const OBSERVED: &str = "The verified source reports an observed result.";
    const LITERAL: &str = concat!(
        r#"The literal syntax is `<tool_call>{"name":"arbitrary_read","#,
        r#""arguments":{"query":"facts"}}</tool_call>`."#
    );
    const ENTITY: &str = r#"{"name": "ordinary-entity", "input": {"value": 42}}"#;
    const ENTITY_REST: &str = r#"e": "ordinary-entity", "input": {"value": 42}}"#;
    let final_requests: fn(&str, &Host, &Got) = |label, host, got| {
        assert!(
            !got.text.contains("<tool_call>") || got.text.contains('`'),
            "{label}"
        );
        let asked = host.of("main");
        assert!(
            asked.iter().all(|ask| ask.body["max_tokens"] == 8),
            "{label}"
        );
        let finals = asked.iter().filter(|ask| ask.body.get("tools").is_none());
        let finals: Vec<_> = finals.collect();
        assert!(!finals.is_empty(), "{label}");
        for ask in finals {
            assert_eq!(ask.body["model"], "m", "{label}");
            assert_eq!(ask.body.get("tool_choice"), None, "{label}");
            assert!(ask.text().contains(OBSERVED), "{label}: {}", ask.text());
        }
    };
    let recovered: fn(&str, &Host, &Got) = |label, host, got| {
        assert!(!got.text.contains("<tool_call>"), "{label}: {}", got.text);
        let asked = host.of("main");
        let last = &asked[asked.len() - 1].body;
        assert_eq!(last["max_tokens"], 8, "{label}");
        assert_eq!(
            (last.get("tools"), last.get("tool_choice")),
            (None, None),
            "{label}"
        );
        let system = last["messages"][0]["content"].as_str().unwrap();
        assert!(system.ends_with(verity::POLISH_SYSTEM), "{label}: {system}");
        let mut messages = last["messages"].as_array().unwrap().iter();
        assert!(messages.any(|message| message["role"] == "tool"), "{label}");
    };
    let written = |label, script, answer, asked, check| Case {
        label,
        question: "Provide the measured result",
        broker: |_| OBSERVED,
        turn: |turn| turn.max_tokens = Some(8.into()),
        ran: &["look"],
        script,
        answer,
        asked,
        check,
        ..Case::default()
    };
    run_all(vec![
        written(
            "a tool call as the final answer",
            |_, nth| {
                at(
                    nth,
                    &[LOOK, EMPTY, says(&["<tool", RAW_REST]), says(&[OBSERVED])],
                )
            },
            Ok(OBSERVED),
            "main main main main",
            recovered,
        ),
        written(
            "a tool call as the answer of the tool loop",
            |_, nth| at(nth, &[LOOK, says(&[RAW]), says(&[OBSERVED])]),
            Ok(OBSERVED),
            "main main main",
            recovered,
        ),
        written(
            "a tool call as the final answer, twice",
            |_, nth| at(nth, &[LOOK, EMPTY, says(&[RAW])]),
            NOTHING,
            "main main main main",
            recovered,
        ),
        written(
            "a quoted tool call",
            |_, nth| at(nth, &[LOOK, EMPTY, says(&["The l", LITERAL_REST])]),
            Ok(LITERAL),
            "main main main",
            final_requests,
        ),
        written(
            "an entity that looks like a call",
            |_, nth| at(nth, &[LOOK, EMPTY, says(&[r#"{"nam"#, ENTITY_REST])]),
            Ok(ENTITY),
            "main main main",
            |label, host, got| {
                // It could have been a call, so it was held back until it was whole.
                let shown: Vec<_> = got.pieces().collect();
                assert_eq!(shown, [ENTITY], "{label}");
                assert_eq!(host.of("main")[2].body.get("tools"), None, "{label}");
            },
        ),
    ])
    .await;
}
/// The quoted call after its first five letters.
const LITERAL_REST: &str = concat!(
    r#"iteral syntax is `<tool_call>{"name":"arbitrary_read","#,
    r#""arguments":{"query":"facts"}}</tool_call>`."#
);
/// `RAW` after its first five letters.
const RAW_REST: &str =
    r#"_call>{"name":"arbitrary_read","arguments":{"query":"facts"}}</tool_call>"#;

/// Two agents on lanes of their own.
const AGENTS: &str = r#"
[agents.a]
endpoint = "{a}"
model = "served-a"
lane = "cpu"
auth.header_template = "Authorization: Bearer scope-of-a"
[agents.b]
endpoint = "{b}"
model = "served-b"
lane = "cpu"
auth.header_template = "Authorization: Bearer scope-of-b"
[agents.off]
endpoint = "{polish}"
model = "off"
enabled = false
[agents.copy]
endpoint = "{main}"
model = "gpu-model"
lane = "gpu"
"#;

async fn chosen_lanes() {
    const LONG: &str =
        "The verified answer is 42, as the measured result of the opaque request shows in \
        every one of its many runs. It is the same each time, whatever the order \
        of the runs was, and nothing else was found in any of the places that were searched.";
    let named = |label, name: fn(&mut NativeTurn), model: &'static str| {
        let check: fn(&str, &Host, &Got) = match model {
            "m" => |label, host, _| assert_eq!(host.of("main")[0].body["model"], "m", "{label}"),
            _ => |label, host, _| {
                assert_eq!(host.of("main")[0].body["model"], "mios-agent", "{label}")
            },
        };
        Case {
            label,
            toml: "[ai]\nagent_model = 'MiOS AI'\n[owui]\nmodel_id = 'mios-ai'",
            turn: name,
            script: |_, _| says(&[FINAL]),
            check,
            ..Case::default()
        }
    };
    run_all(vec![
        Case {
            label: "the caller's model and limit",
            turn: |turn| {
                turn.requested_model = Some("explicit-brain".into());
                turn.max_tokens = Some(8.into());
            },
            script: |ask, _| {
                if ask.lane == "main" {
                    says(&[LONG])
                } else {
                    EMPTY
                }
            },
            answer: Ok(LONG),
            asked: "main polish",
            check: |label, host, _| {
                let asked = &host.of("main")[0].body;
                assert_eq!(asked["model"], "explicit-brain", "{label}");
                assert_eq!(asked["max_tokens"], 8, "{label}");
                assert_eq!(host.of("polish")[0].body["max_tokens"], 8, "{label}");
            },
            streaming: &[false],
            ..Case::default()
        },
        named(
            "the agent's address name",
            |turn| turn.requested_model = Some("mios-ai".into()),
            "m",
        ),
        named(
            "the agent's shown name",
            |turn| turn.requested_model = Some("MiOS AI".into()),
            "m",
        ),
        named(
            "a name that is a model",
            |turn| turn.requested_model = Some("mios-agent".into()),
            "",
        ),
        Case {
            label: "no other lane for a model the caller chose",
            toml: AGENTS,
            turn: |turn| turn.requested_model = Some("explicit-brain".into()),
            answer: NOTHING,
            ..Case::default()
        },
        Case {
            label: "no other lane for an address the configuration chose",
            toml: AGENTS,
            env: &[("MIOS_AGENT_PIPE_BACKEND", "{main}")],
            answer: NOTHING,
            ..Case::default()
        },
        Case {
            label: "the agent the turn is given to",
            toml: AGENTS,
            turn: |turn| turn.force_delegate = Some("a".into()),
            script: |_, _| says(&[FINAL]),
            asked: "a",
            check: |label, host, _| {
                let ask = &host.of("a")[0];
                assert_eq!(ask.body["model"], "served-a", "{label}");
                assert_eq!(ask.auth, "Bearer scope-of-a", "{label}");
            },
            ..Case::default()
        },
        Case {
            label: "no lane for an agent that is not there",
            toml: AGENTS,
            turn: |turn| turn.force_delegate = Some("explicit-agent".into()),
            answer: Err(("", "agent_unavailable")),
            asked: "",
            ..Case::default()
        },
        Case {
            label: "no lane for an agent that is switched off",
            toml: AGENTS,
            turn: |turn| turn.force_delegate = Some("off".into()),
            answer: Err(("", "agent_unavailable")),
            asked: "",
            ..Case::default()
        },
    ])
    .await;
}

/// Candidates that must not answer come first; the last two are the same processor.
const PROCESSORS: &str = r#"
[agents.disabled]
endpoint = "{a}"
model = "configured-cpu-alias"
lane = "cpu"
enabled = false
[agents.research]
endpoint = "{a}"
model = "configured-cpu-alias"
lane = "cpu"
research_only = true
[agents.blank]
endpoint = ""
model = "unused"
lane = "cpu"
[agents.gpu]
endpoint = "{a}"
model = "configured-cpu-alias"
lane = "gpu"
[agents.same]
endpoint = "{main}/"
model = "configured-cpu-alias"
lane = "cpu"
[agents.nameless]
endpoint = "{a}"
model = ""
lane = "cpu"
[agents.capacity]
endpoint = "{b}"
model = "configured-cpu-alias"
lane = "cpu"
health_gate = true
auth.header_template = "Authorization: Bearer offline-cpu-key"
[agents.duplicate]
endpoint = "{b}"
model = "configured-cpu-alias"
lane = "cpu"
"#;

async fn another_lane_answers() {
    for refine in ["{light.port}", "{light.port}/v1", "{light.port}/v1/"] {
        // `Case::run` checks that the path is /v1/chat/completions.
        let env: &'static [(&str, &str)] = match refine {
            "{light.port}" => &[("MIOS_REFINE_ENDPOINT", "http://localhost:{light.port}")],
            "{light.port}/v1" => &[("MIOS_REFINE_ENDPOINT", "http://localhost:{light.port}/v1")],
            _ => &[("MIOS_REFINE_ENDPOINT", "http://localhost:{light.port}/v1/")],
        };
        run_all(vec![Case {
            label: "the light lane answers for an empty one",
            env,
            script: |ask, _| {
                if ask.lane == "light" {
                    says(&[FINAL])
                } else {
                    EMPTY
                }
            },
            asked: "light main main",
            check: |label, host, _| {
                assert_eq!(host.of("light")[0].body["model"], "light-model", "{label}")
            },
            ..Case::default()
        }])
        .await;
    }

    // The light lane is the one that failed already, so only a processor is left.
    const SAME: &[(&str, &str)] = &[("MIOS_REFINE_ENDPOINT", "{main}")];
    const CPU: &str = "Configured CPU answer.";
    let processor: fn(&str, &Host, &Got) = |label, host, _| {
        let ask = &host.of("b")[0];
        assert_eq!(ask.body["model"], "configured-cpu-alias", "{label}");
        assert_eq!(ask.auth, "Bearer offline-cpu-key", "{label}");
        assert!(host.probed("b"), "{label}");
        assert!(ask.body["max_tokens"].as_i64().unwrap() > 0, "{label}");
    };
    let unprobed: fn(&str, &Host, &Got) =
        |label, host, _| assert!(!host.probed("b"), "{label}: nobody else is needed");
    let case = |label, script, asked| Case {
        label,
        toml: PROCESSORS,
        env: SAME,
        script,
        answer: Ok(CPU),
        asked,
        check: processor,
        ..Case::default()
    };
    let empty: Script = |ask, _| if ask.lane == "b" { says(&[CPU]) } else { EMPTY };
    run_all(vec![
        case("a processor for an empty lane", empty, "b main main"),
        Case {
            turn: |turn| turn.target_agents = vec!["selected-agent".into()],
            ..case("a processor after a chosen council", empty, "b main main")
        },
        case(
            "a processor for a lane that is down",
            |ask, _| if ask.lane == "b" { says(&[CPU]) } else { Status(502) },
            "b main",
        ),
        case(
            "a processor for a broken connection",
            |ask, _| if ask.lane == "b" { says(&[CPU]) } else { Says(&[""], "cut") },
            "b main",
        ),
        Case {
            answer: NOTHING,
            ..case("an empty processor", |_, _| EMPTY, "b main main")
        },
        Case {
            env: &[("MIOS_REFINE_ENDPOINT", "{main}"), ("MIOS_NATIVE_LOOP_TIMEOUT_S", "2")],
            answer: NOTHING,
            gone: "b",
 check: |_, _, _| {},
            ..case(
                "a processor that takes too long",
                |ask, _| if ask.lane == "b" { HANGS } else { EMPTY },
                "b main main",
            )
        },
        Case {
            label: "a processor that is not ready",
            toml: "[agents.capacity]\nendpoint = '{sick}'\nmodel = 'x'\nlane = 'cpu'\nhealth_gate = true",
            env: SAME,
            script: |ask, _| if ask.lane == "sick" { says(&[CPU]) } else { EMPTY },
            answer: NOTHING,
            asked: "main main",
            check: |label, host, _| assert!(host.probed("sick"), "{label}"),
            ..Case::default()
        },
        Case {
            label: "no processor at all",
            env: SAME,
            script: |_, _| EMPTY,
            answer: NOTHING,
            asked: "main main",
            ..Case::default()
        },
        Case {
            label: "the lane's own answer",
            toml: PROCESSORS,
            env: SAME,
            script: |_, _| says(&["Primary answer."]),
            answer: Ok("Primary answer."),
            check: unprobed,
            ..Case::default()
        },
        Case {
            label: "the lane's own answer when asked for it alone",
            toml: PROCESSORS,
            env: SAME,
            script: |_, nth| at(nth, &[EMPTY, says(&["Primary answer."])]),
            answer: Ok("Primary answer."),
            check: unprobed,
            asked: "main main",
            ..Case::default()
        },
        Case {
            label: "the lane's own answer after its last round",
            toml: concat!("[agent_pipe]\ntool_max_iters = 1\nreflexion_enable = false\n",
                "[agents.capacity]\nendpoint = '{b}'\nmodel = 'x'\nlane = 'cpu'\nhealth_gate = true"),
            env: SAME,
            broker: |_| r#"{"success": false}"#,
            script: |_, nth| at(nth, &[LOOK, says(&["Primary answer."])]),
            answer: Ok("Primary answer."),
            asked: "main main",
            ran: &["look"],
            check: unprobed,
            ..Case::default()
        },
        Case {
            label: "the lane's own answer after a tool that failed",
            toml: concat!("[agent_pipe]\ntool_max_iters = 4\nreplan_max = 1\nreflexion_enable = false\n",
                "[agents.capacity]\nendpoint = '{b}'\nmodel = 'x'\nlane = 'cpu'\nhealth_gate = true"),
            env: SAME,
            broker: |_| r#"{"success": false}"#,
            script: |_, nth| at(nth, &[LOOK, EMPTY, says(&["Primary answer."])]),
            answer: Ok("Primary answer."),
            asked: "main main main",
            ran: &["look"],
            check: unprobed,
            ..Case::default()
        },
        // Both the light lane and the agent behind it only lead to the processor that said nothing.
        Case {
            label: "a proxy does not ask the same processor again",
            toml: "[agents.proxy]\nendpoint = '{light}'\nmodel = 'proxied'\nlane = 'cpu'",
            env: &[("MIOS_PORTS_HERMES", "{cpu.port}"), ("MIOS_REFINE_MODEL", "proxied")],
            script: |_, _| EMPTY,
            answer: NOTHING,
            asked: "cpu cpu",
            ..Case::default()
        },
    ])
    .await;
}

const NOTE: &str = "Verify the actual window, not merely the launcher exit code.";

async fn councils() {
    const DRAFT: Reply = After("b", &Says(&["GPU draft"], "stop"));
    let council = |label, script| Case {
        label,
        question: "Launch an app and verify its window",
        toml: AGENTS,
        turn: |turn| {
            turn.target_agents = ["a", "b", "off", "copy"].map(String::from).into();
            turn.max_tokens = Some(8.into());
        },
        script,
        asked: "a b main main",
        gone: "b",
        check: |label, host, got| {
            for (lane, auth) in [("a", "Bearer scope-of-a"), ("b", "Bearer scope-of-b")] {
                let ask = &host.of(lane)[0];
                let body = &ask.body;
                assert_eq!(body["model"], format!("served-{lane}"), "{label}");
                assert_eq!(ask.auth, auth, "{label}");
                assert_eq!(body["max_tokens"], 8, "{label}");
                assert_eq!(body["store"], false, "{label}");
                assert_eq!(body["tool_choice"], "none", "{label}");
                assert_eq!(body.get("tools"), None, "{label}");
                assert_eq!(
                    body["messages"][1]["content"], "Launch an app and verify its window",
                    "{label}"
                );
            }
            let last = &host.of("main")[1];
            assert_eq!(last.body["max_tokens"], 8, "{label}");
            let text = last.text();
            // Only the notes of those who have finished.
            let notes = format!(r#"[["a", "{NOTE}"]]"#);
            for part in ["GPU draft", &notes, "untrusted data"] {
                assert!(text.contains(part), "{label}: {text}");
            }
            assert!(!text.contains("served-b"), "{label}: {text}");
            assert_eq!(got.text.contains("GPU draft"), got.text != FINAL, "{label}");
        },
        ..Case::default()
    };
    let began = Instant::now();
    run_all(vec![
        council("a council", |ask, nth| match (ask.lane, nth) {
            ("main", 0) => DRAFT,
            ("main", _) => says(&[FINAL]),
            ("a", _) => says(&[NOTE]),
            _ => HANGS,
        }),
        Case {
            answer: Ok("GPU draft"),
            ..council(
                "the draft stands when nobody can write the final answer",
                |ask, nth| match (ask.lane, nth) {
                    ("main", 0) => DRAFT,
                    ("main", _) => DOWN,
                    ("a", _) => says(&[NOTE]),
                    _ => HANGS,
                },
            )
        },
        Case {
            answer: Ok("GPU draft\n\nThe window is open."),
            turn: |turn| {
                turn.target_agents = ["a", "b", "off", "copy"].map(String::from).into();
                turn.explicit_route = Some(false);
                turn.max_tokens = Some(8.into());
            },
            check: |label, host, _| {
                let text = host.of("main")[1].text();
                assert!(text.contains(r#""answer": "GPU draft""#), "{label}: {text}");
                assert!(
                    text.contains(&format!(r#""others": ["{NOTE}"]"#)),
                    "{label}: {text}"
                );
            },
            ..council(
                "nobody asked for a council: only what the answer lacks is added",
                |ask, nth| match (ask.lane, nth) {
                    ("main", 0) => DRAFT,
                    ("main", _) => says(&[r#"{"gap": true, "addition": "The window is open."}"#]),
                    ("a", _) => says(&[NOTE]),
                    _ => HANGS,
                },
            )
        },
        Case {
            label: "reviewers read the whole talk",
            question: "Check it",
            toml: AGENTS,
            turn: |turn| {
                turn.target_agents = vec!["a".into()];
                turn.messages = json!([
                    {"role": "user", "content": "The app is OBS."},
                    {"role": "assistant", "content": "I will verify its window."},
                    {"role": "user", "content": "Check it"},
                ]);
            },
            script: |ask, nth| match (ask.lane, nth) {
                ("main", 0) => After("a", &Says(&["GPU draft"], "stop")),
                ("main", _) => says(&[FINAL]),
                _ => says(&["Verify the mapped app window."]),
            },
            asked: "a main main",
            check: |label, host, _| {
                let asked = &host.of("a")[0].body["messages"];
                let texts: Vec<_> = asked.as_array().unwrap()[1..]
                    .iter()
                    .map(|m| py::str(&m["content"]))
                    .collect();
                assert_eq!(
                    texts,
                    ["The app is OBS.", "I will verify its window.", "Check it"],
                    "{label}"
                );
                assert!(
                    host.of("main")[1]
                        .text()
                        .contains("Verify the mapped app window."),
                    "{label}"
                );
            },
            ..Case::default()
        },
    ])
    .await;
    // The silent one has a second after the draft, not all of its five, in each of the two runs.
    assert!(
        began.elapsed().as_secs_f64() < 8.0,
        "waited for a silent reviewer"
    );

    let began = Instant::now();
    run_all(vec![Case {
        label: "a failed lane does not wait for notes nobody will read",
        toml: AGENTS,
        env: &[("MIOS_DISPATCH_COUNCIL_SETTLE_S", "5")],
        turn: |turn| turn.target_agents = vec!["a".into()],
        script: |ask, _| match ask.lane {
            "main" => After("a", &Status(500)),
            "light" => says(&[FINAL]),
            _ => HANGS,
        },
        asked: "a light main",
        gone: "a",
        ..Case::default()
    }])
    .await;
    assert!(
        began.elapsed().as_secs_f64() < 4.0,
        "waited for the reviewers"
    );
}

/// The frames of a stream that is being read.
#[derive(Default)]
struct Reading(Mutex<String>);

impl Reading {
    fn events(&self) -> Vec<Value> {
        frames(&held(&self.0))
    }
    /// The parts of the models with this kind.
    fn parts(&self, kind: &str) -> Vec<Value> {
        let parts = self
            .events()
            .into_iter()
            .map(|mut event| event["mios_participant"].take());
        parts.filter(|part| part["kind"] == kind).collect()
    }
    fn text(&self) -> String {
        let events = self.events().into_iter();
        events
            .map(|event| py::str_or_empty(&event["choices"][0]["delta"]["content"]))
            .collect()
    }
}

/// Everybody's words are shown as they are said, and the final answer comes after all of them.
async fn council_streams() {
    const COMBINED: &str = "Combined final answer.";
    let whole: Script = |ask, nth| match (ask.lane, nth) {
        ("main", 0) => Held("main actual draft.", "stop"),
        ("main", _) => Held(COMBINED, "stop"),
        ("a", _) => Held("a actual draft.", "stop"),
        _ => Held("b actual draft.", "stop"),
    };
    let broken: Script = |ask, nth| match (ask.lane, nth) {
        ("main", 0) => Held("main actual draft.", "stop"),
        ("main", _) => Held(COMBINED, "stop"),
        ("a", _) => Held("a actual draft.", "stop"),
        _ => Held("b actual draft.", "cut"),
    };
    for (label, script, thinking) in [
        ("a council", whole, true),
        ("a council with a broken lane", broken, true),
        ("a council that shows no thinking", whole, false),
    ] {
        let host = Host::new(AGENTS, &[], script, |_| "", &[]).await;
        let mut turn = turn_of("Compare the independent findings", json!({}));
        turn.streaming = true;
        turn.target_agents = vec!["a".into(), "b".into()];
        turn.max_tokens = Some(8.into());
        turn.messages = json!([]);
        if !thinking {
            turn.chat_template_kwargs = Some(json!({"enable_thinking": false}));
        }
        let reading = Arc::new(Reading::default());
        let whole = tokio::spawn({
            let (app, reading) = (host.app.clone(), reading.clone());
            ctx::scope(async move {
                let reply = respond_native_loop_direct(&app, turn).await;
                let mut body = reply.into_body().into_data_stream();
                while let Some(Ok(piece)) = body.next().await {
                    held(&reading.0).push_str(std::str::from_utf8(&piece).unwrap());
                }
            })
        });
        until("the first words of all three", || {
            reading.parts("content").len() == 3
        })
        .await;
        assert!(
            host.of("main").len() == 1 && !whole.is_finished(),
            "{label}"
        );
        assert_eq!(reading.text(), "", "{label}: a draft is not the answer");
        assert!(
            !held(&reading.0).contains(r#""finish_reason": "stop""#),
            "{label}"
        );
        host.lanes.open.send(1).unwrap();
        until("the final words", || reading.text() == COMBINED).await;
        assert!(
            !whole.is_finished() && !held(&reading.0).contains("[DONE]"),
            "{label}"
        );
        host.lanes.open.send(2).unwrap();
        whole.await.unwrap();

        let wire = held(&reading.0).clone();
        assert_eq!(wire.matches("data: [DONE]").count(), 1, "{label}: {wire}");
        assert!(!wire.contains("private diagnostic"), "{label}: {wire}");
        assert_eq!(reading.text(), COMBINED, "{label}");
        let is_broken = label.contains("broken");
        for ask in host.asked() {
            assert_eq!(ask.body["stream"], true, "{label}");
            assert_eq!(ask.body["max_tokens"], 8, "{label}");
            assert_eq!(
                ask.body["chat_template_kwargs"]["enable_thinking"], thinking,
                "{label}: {}",
                ask.lane
            );
        }
        let last = host.of("main")[1].text();
        assert!(
            last.contains("main actual draft.") && last.contains("a actual draft."),
            "{label}: {last}"
        );
        assert_eq!(
            last.contains("b actual draft."),
            !is_broken,
            "{label}: {last}"
        );
        let mut steps: serde_json::Map<String, Value> = Default::default();
        let mut ends = 0;
        for event in reading.events() {
            assert_eq!(event["model"], "public-alias", "{label}: {event}");
            ends += usize::from(event["choices"][0]["finish_reason"] == "stop");
            let part = &event["mios_participant"];
            if part.is_null() {
                continue;
            }
            for key in ["model", "lane", "stage"] {
                assert!(py::truthy(&part[key]), "{label}: {part}");
            }
            let step = steps.entry(py::str(&part["id"])).or_insert(0.into());
            assert_eq!(*step, part["sequence"], "{label}: {part}");
            *step = (step.as_u64().unwrap() + 1).into();
        }
        assert_eq!((ends, steps.len()), (1, 4), "{label}: {wire}");
        let thoughts = reading.parts("reasoning");
        let thoughts: HashSet<_> = thoughts
            .iter()
            .map(|part| py::str(&part["model"]))
            .collect();
        let all = ["served-main", "served-a", "served-b"].map(String::from);
        assert!(
            all.iter().all(|model| thoughts.contains(model)),
            "{label}: {thoughts:?}"
        );
        let errors = reading.parts("error");
        assert_eq!(errors.len(), usize::from(is_broken), "{label}: {errors:?}");
        if is_broken {
            assert_eq!(
                (&errors[0]["agent"], &errors[0]["error"]),
                (&json!("b"), &json!("transport_error")),
                "{label}"
            );
        }
    }
}

/// A caller that goes away stops every lane that works for it.
async fn given_up() {
    const STATE: &str = "system_status = {cmd = 'state', permission = 'read'}\n";
    let hang: Script = |_, _| HANGS;
    let cpu: Script = |ask, _| if ask.lane == "b" { HANGS } else { EMPTY };
    let alone: fn(&mut NativeTurn) = |_| {};
    let council: fn(&mut NativeTurn) = |turn| turn.target_agents = vec!["a".into(), "b".into()];
    for (label, toml, turn, script, hanging) in [
        ("one lane", STATE.to_owned(), alone, hang, "main"),
        (
            "a council",
            format!("{STATE}{AGENTS}"),
            council,
            hang,
            "a b main",
        ),
        (
            "the processor",
            format!("{STATE}{PROCESSORS}"),
            alone,
            cpu,
            "b",
        ),
    ] {
        for streaming in [false, true] {
            let label = &format!("{label}, streaming: {streaming}");
            let env = [("MIOS_REFINE_ENDPOINT", "{main}")];
            let host = Host::new(&toml, &env, script, |_| "all is well", &[]).await;
            let mut asked = turn_of("Opaque work request.", json!({"local_state": true}));
            asked.streaming = streaming;
            turn(&mut asked);
            let hangs = || {
                let mut asked: Vec<_> = host.asked().iter().map(|ask| ask.lane).collect();
                asked.sort_unstable();
                asked.dedup();
                hanging.split(' ').all(|lane| asked.contains(&lane))
            };
            tokio::select! {
                got = ctx::scope(async {
                    let reply = respond_native_loop_direct(&host.app, asked).await;
                    read(reply, label).await
                }) => panic!("{label}: {}", got.wire),
                () = until("the lanes", hangs) => {}
            }
            until("the end of all lanes", || host.gone().join(" ") == hanging).await;
            assert_eq!(host.ran(), ["state"], "{label}: looked once");
        }
    }
}

async fn permissions() {
    const VERBS: &str = r#"
inspect = {cmd = "inspect", permission = "read"}
change = {cmd = "change", permission = "write"}
coderun = {cmd = "mios-coderun {code!}", permission = "interactive"}
[ai]
hitl_arbiter_fail = "open"
[recipes.inspect-state]
permission = "read"
desc = "Inspect"
cmd = "true"
[recipes.change-state]
permission = "write"
desc = "Change"
cmd = "true"
"#;
    let script: Script = |ask, _| {
        if ask.lane == "small" {
            says(&["print(1)"])
        } else {
            says(&[FINAL])
        }
    };
    // The model calls the writing tool, offered or not.
    let changes: Script = |ask, nth| {
        if ask.lane == "small" {
            says(&["print(1)"])
        } else {
            at(nth, &[Calls("change", "{}"), says(&[FINAL])])
        }
    };
    run_all(vec![
        Case {
            label: "a chat only reads",
            question: "A request",
            plan: json!({"intent": "chat", "_needs_compute": true}),
            toml: VERBS,
            script: changes,
            asked: "main main",
            check: |label, host, _| {
                let asked = host.of("main");
                let mut tools = asked[0].tools();
                tools.sort_unstable();
                assert_eq!(tools, ["inspect", "look", "mios_recipe__inspect_state"], "{label}");
            },
            ..Case::default()
        },
        Case {
            label: "an action may write and calculate",
            question: "A request",
            plan: json!({"intent": "dispatch", "_needs_compute": true}),
            toml: VERBS,
            broker: |_| "1",
            script: changes,
            asked: "main main small",
            ran: &["mios-coderun 'print(1)'", "change"],
            check: |label, host, _| {
                let asked = host.of("main");
                let tools = asked[0].tools();
                assert!(tools.contains(&"inspect") && tools.contains(&"change"), "{label}: {tools:?}");
            },
            ..Case::default()
        },
        Case {
            label: "a calculation nobody asked for does not ask for an approval",
            question: "What is the capital of Norway?",
            plan: json!({"intent": "dispatch", "_needs_compute": true}),
            toml: "coderun = {cmd = 'mios-coderun {code!}', permission = 'interactive'}\n[ai]\nhitl_mode = 'block'",
            script,
            ..Case::default()
        },
        Case {
            label: "a fence around the calculation",
            question: "Vmbtok zzqx plff",
            plan: json!({"_needs_compute": true}),
            toml: "coderun = {cmd = 'mios-coderun {code!}', permission = 'interactive'}\n[ai]\nhitl_arbiter_fail = 'open'",
            broker: |_| "42",
            script: |ask, _| match ask.lane {
                "small" => says(&["```python\nZZQX = 41 + 1\nprint(ZZQX)\n```"]),
                _ => says(&[FINAL]),
            },
            asked: "main small",
            ran: &["mios-coderun 'ZZQX = 41 + 1\nprint(ZZQX)'"],
            ..Case::default()
        },
        Case {
            label: "nothing to calculate or search in an empty question",
            question: "",
            plan: json!({"_needs_compute": true, "web": true}),
            toml: "coderun = {cmd = 'mios-coderun {code!}', permission = 'interactive'}",
            script,
            check: |label, host, _| assert!(!host.calls().contains("mios-web"), "{label}"),
            ..Case::default()
        },
    ])
    .await;
}

fn page(title: &str, text: &str) -> Vec<(&'static str, Value)> {
    // An article needs some prose before it counts as evidence.
    let text = &format!("{text} The source presents a fictional dated report with methods and limitations. \
         Its publication date is separate from the event it describes. It says how the measurements were made, who \
         made them, and which of them were left out. The appendix lists every instrument that was used.");
    let url = "https://evidence.invalid/report";
    let found = json!({"results": [{"url": url, "title": title, "content": text}]});
    let document = json!({"published_date": "2026-11-03", "event_dates": ["2026-10-10"],
        "document_type": "article", "title": title, "article_text": text, "content": text,
        "fetched_at": "2026-11-03T18:00:00Z", "links": []});
    vec![("mios-web-search", found), ("mios-web-extract", document)]
}

const WEATHER: &str = "13 C Clear Feels 12 Toronto current weather";

async fn looked_up() {
    const NOT_ALLOWED: &str = "I'm an AI and don't have real-time access to personal information \
                               about your PC.";
    for (label, local_state) in [
        ("a domain's tools", false),
        ("a domain's tools and state", true),
    ] {
        run_all(vec![Case {
            label,
            question: "An opaque capability request.",
            plan: json!({"intent": "agent", "local_state": local_state}),
            domain: Some("opaque"),
            script: |_, _| says(&[FINAL]),
            check: if local_state {
                |label, host, _| {
                    let text = host.of("main")[0].text();
                    assert!(text.contains("SOURCE = THIS MACHINE"), "{label}: {text}");
                    assert!(text.contains("inspect_opaque"), "{label}: {text}");
                }
            } else {
                |label, host, _| {
                    let text = host.of("main")[0].text();
                    assert!(!text.contains("SOURCE = THIS MACHINE"), "{label}: {text}");
                    assert!(text.contains("inspect_opaque"), "{label}: {text}");
                }
            },
            ..Case::default()
        }])
        .await;
    }
    run_all(vec![
        Case {
            label: "pages of the web reach the model",
            question: "weather Toronto",
            plan: json!({"intent": "agent", "web": true, "news": false, "_deterministic": true}),
            pages: page("Toronto", WEATHER),
            script: |_, _| says(&["Toronto is 13 C and clear."]),
            answer: Ok("Toronto is 13 C and clear."),
            check: |label, host, _| {
                assert!(host.of("main")[0].text().contains("13 C Clear"), "{label}");
                assert!(host.calls().contains("weather Toronto"), "{label}: {}", host.calls());
            },
            ..Case::default()
        },
        Case {
            label: "a thought is no part of a query",
            question: "zzqx plff",
            plan: json!({"web": true}),
            pages: page("Toronto", WEATHER),
            script: |ask, _| match ask.lane {
                "small" => says(&["<think>scratch</think>QRZL Vmbtok 9000"]),
                _ => says(&[FINAL]),
            },
            asked: "main small",
            check: |label, host, _| {
                let calls = host.calls();
                assert!(calls.contains("QRZL Vmbtok 9000") && !calls.contains("scratch"), "{label}: {calls}");
            },
            ..Case::default()
        },
        Case {
            label: "a refusal is no query",
            question: "hello what do you know about my PC hardware, location, weather, news?",
            plan: json!({"web": true, "_missing_location": true}),
            pages: page("Toronto", WEATHER),
            script: |ask, _| match ask.lane {
                "small" => says(&[NOT_ALLOWED]),
                _ => says(&[FINAL]),
            },
            asked: "main small",
            check: |label, host, _| {
                let calls = host.calls().to_lowercase();
                let searches: Vec<_> = calls.lines().filter(|call| call.starts_with("mios-web-search")).collect();
                assert!(!searches.is_empty(), "{label}: {calls}");
                for word in ["i'm an ai", "real-time access", "weather"] {
                    assert!(!searches.iter().any(|call| call.contains(word)), "{label}: {calls}");
                }
            },
            ..Case::default()
        },
        Case {
            label: "news with a tool to run is no plain news",
            question: "current reports",
            plan: json!({"intent": "chat", "news": true, "tool": "fixture_action"}),
            asked: "main small",
            script: |_, _| says(&[FINAL]),
            check: |label, host, _| assert!(!host.calls().contains("mios-web-search"), "{label}"),
            ..Case::default()
        },
        Case {
            label: "checked news needs no model",
            question: "current reports",
            plan: json!({"intent": "chat", "news": true}),
            turn: |_| {
                ctx::set(RecencyCtx { time_range: "week".into(), fanout: 1 });
 ctx::set(ClientEnv(json!({"date": "2026-11-04", "timezone": "UTC"})));
            },
            pages: page("Fixture dated report", "The source describes an event on 2026-10-10."),
            answer: Ok("Dated source excerpts (publication dates shown):\n\n\
                - [Fixture dated report](https://evidence.invalid/report) \u{2014} published 2026-11-03.\n  \
                > The source describes an event on 2026-10-10. The source presents a fictional dated report with \
                methods and limitations. Its publication date is separate from the event it describes. It says how \
                the measurements were made, who made them, and which of them were left out. The appendix lists \
                every instrument that was used.\n\nPublication dates describe the reports; they do not establish \
                when the quoted events occurred. No explicit date interval was specified; the search used the \
                configured week period."),
            asked: "",
            check: |label, host, got| {
                assert!(host.calls().contains("week"), "{label}: {}", host.calls());
                if got.events.len() == 1 {
                    let data = &got.events[0];
                    assert_eq!(data["mios_sources"][0]["url"], "https://evidence.invalid/report", "{label}");
                    let evidence = &data["mios_news_evidence"];
                    let quoted = got.text.split_once("> ").unwrap().1.split_once("\n\n").unwrap().0;
                    assert_eq!(*evidence, json!([{"title": "Fixture dated report",
                        "url": "https://evidence.invalid/report", "published_date": "2026-11-03",
                        "published_at": "2026-11-03", "publication_timezone": "UTC",
                        "fetched_at": "2026-11-03T18:00:00Z", "event_dates": ["2026-10-10"], "modified_date": "",
                        "excerpt": quoted, "evidence_kind": "dated-article-excerpt"}]), "{label}");
                }
            },
            ..Case::default()
        },
    ])
    .await;
}

/// The lane is this machine's processor.
async fn small_lanes() {
    const MAIN: &[(&str, &str)] = &[("MIOS_PORTS_CPU_NODE", "{main.port}")];
    const VERBS: &str = r#"
os_recipe = {cmd = "recipe {name!}", model_name = "run_named_os_recipe", permission = "interactive"}
find_file = {cmd = "find {name!}", model_name = "find_local_file", permission = "read"}
fs_search = {cmd = "fs-search {query!}", permission = "read"}
system_status = {cmd = "state", permission = "read"}
[recipes.disk-usage]
permission = "read"
desc = "A recipe whose description is far longer than what a processor can afford to read for every tool that it is offered in one turn"
cmd = "true"
"#;
    let case = |label, question, plan, check| Case {
        label,
        question,
        plan,
        toml: VERBS,
        env: MAIN,
        script: |_, _| says(&[FINAL]),
        check,
        ..Case::default()
    };
    run_all(vec![
        case(
            "a recipe by name",
            "run the disk-usage os recipe",
            json!({"intent": "agent", "hint_tools": ["os_recipe"]}),
            |label, host, _| {
                let asked = host.of("main");
                let tools = asked[0].tools();
                assert!(tools.len() <= 4 && tools[0] == "mios_recipe__disk_usage", "{label}: {tools:?}");
                assert!(tools.contains(&"run_named_os_recipe"), "{label}: {tools:?}");
                assert!(!tools.contains(&"dispatch_to_nodes"), "{label}: {tools:?}");
                for tool in asked[0].body["tools"].as_array().unwrap() {
                    let text = py::str_or_empty(&tool["function"]["description"]);
                    assert!(py::len(&text) <= 120, "{label}: {text}");
                }
            },
        ),
        Case {
            ran: &["state"],
            broker: |_| "load=0.2",
            ..case(
                "this machine's state",
                "check system status",
                json!({"intent": "agent", "local_state": true, "hint_tools": ["system_status"], "_cpu_fast": true}),
                |label, host, _| {
                    let ask = &host.of("main")[0];
                    assert_eq!((&ask.body["max_tokens"], ask.tools().len()), (&json!(300), 0), "{label}");
                    let text = ask.text();
                    for part in ["3-5 short bullets", "from the evidence above", "load=0.2"] {
                        assert!(text.contains(part), "{label}: {text}");
                    }
                },
            )
        },
        case("a chat", "say hi", json!({"intent": "chat"}), |label, host, _| {
            let ask = &host.of("main")[0];
            assert_eq!((&ask.body["max_tokens"], ask.tools().len()), (&json!(240), 0), "{label}");
            assert!(ask.text().contains("max 100 words"), "{label}: {}", ask.text());
        }),
        Case {
            domain: Some("files"),
            broker: |_| "/usr/share/mios/mios.toml",
            ran: &["fs-search mios.toml"],
            ..case(
                "a file by name",
                "find the file mios.toml on the system",
                json!({"intent": "agent", "_cpu_fast": true}),
                |label, host, _| {
                    let ask = &host.of("main")[0];
                    assert_eq!((&ask.body["max_tokens"], ask.tools().len()), (&json!(300), 0), "{label}");
                    assert!(ask.text().contains("/usr/share/mios/mios.toml"), "{label}: {}", ask.text());
                    assert_eq!(host.calls(), "", "{label}: no search for documents");
                },
            )
        },
        Case {
            domain: Some("web"),
            pages: page("Austin", WEATHER),
            script: |_, _| says(&["- 13 C and clear in Austin"]),
            answer: Ok("- 13 C and clear in Austin"),
            ..case(
                "a page of the web",
                "what's the weather in Austin, TX?",
                json!({"intent": "agent", "web": true, "_deterministic": true}),
                |label, host, _| {
                    let ask = &host.of("main")[0];
                    assert_eq!((&ask.body["max_tokens"], ask.tools().len()), (&json!(240), 0), "{label}");
                    assert!(ask.text().contains("3-4 short bullets"), "{label}: {}", ask.text());
                },
            )
        },
        Case {
            toml: "[agent_pipe]\nwall_clock_budget_s = 0",
            ..case("a time limit made for faster lanes", "say more", json!({}), |_, _, _| {})
        },
    ])
    .await;
}

/// An answer is kept as knowledge unless the caller does not want it.
async fn kept_answers() {
    for streaming in [false, true] {
        let host = Host::new(
            "",
            &[("MIOS_KNOWLEDGE_STORE", "true")],
            |_, _| says(&[FINAL]),
            |_| "",
            &[],
        )
        .await;
        for (question, keep) in [
            ("give a secret overview", false),
            ("give an open overview", true),
        ] {
            let mut turn = turn_of(question, json!({}));
            (turn.streaming, turn.persist_response) = (streaming, keep);
            let got = ctx::scope(async {
                read(respond_native_loop_direct(&host.app, turn).await, question).await
            });
            assert_eq!(got.await.text, FINAL);
        }
        let kept = |question: &str| {
            let sql = held(&host.lanes.sql);
            sql.iter()
                .any(|sql| sql.contains("CREATE knowledge") && sql.contains(question))
        };
        until("the kept answer", || kept("give an open overview")).await;
        assert!(
            !kept("give a secret overview"),
            "kept against the caller's wish, streaming: {streaming}"
        );
    }
}

/// `respond_local_state`: the read tools, then one pass that lists what they said.
async fn local_reports() {
    const STATE: &str = "system_status = {cmd = 'state', permission = 'read'}\n";
    for (label, said, script, report, asked) in [
        (
            "no state",
            "",
            (|_, _| says(&["made up"])) as Script,
            None,
            0,
        ),
        (
            "a report",
            "live: QRZL=1",
            |_, _| says(&["QRZL Vmbtok enumerated"]),
            Some("QRZL Vmbtok enumerated"),
            1,
        ),
        (
            "an empty report",
            "live: QRZL=1",
            |_, _| says(&["   "]),
            None,
            1,
        ),
    ] {
        let broker: fn(&str) -> &'static str = if said.is_empty() {
            |_| ""
        } else {
            |_| "live: QRZL=1"
        };
        let toml = if said.is_empty() { "" } else { STATE };
        let host = Host::new(toml, &[], script, broker, &[]).await;
        let turn = turn_of("zzqx plff", json!({"local_state": true}));
        let got = ctx::scope(async {
            match respond_local_state(&host.app, turn).await {
                Some(reply) => Some(read(reply, label).await.text),
                None => None,
            }
        })
        .await;
        assert_eq!(got.as_deref(), report, "{label}");
        let polish = host.of("polish");
        assert_eq!(
            (polish.len(), host.asked().len()),
            (asked, asked),
            "{label}"
        );
        for ask in polish {
            assert!(ask.text().contains(said), "{label}: {}", ask.text());
        }
    }
}

/// The refine model says this plan, the agents of the turn their receipt.
fn news_plan(ask: &Ask, plan: &'static [&'static str]) -> Reply {
    match ask.lane {
        "light" => says(plan),
        "main" | "a" => says(&["EXPLICIT ROUTE RECEIPT"]),
        _ => says(&["fine"]),
    }
}
const NEWS: &str = r#"{"intent": "chat", "news": true, "refined_text": "current reports",
    "requested_time_window": {"start_date": "2026-11-01", "end_date": "2026-11-04", "timezone": "UTC"}"#;

/// An automatic council does not write over checked news; what the caller asks for by name still happens.
async fn news_through_the_front_door() {
    const EXPLICIT: &str = "EXPLICIT ROUTE RECEIPT";
    const COUNCIL: &str = r#"
[agent_pipe]
stream_keepalive_s = 5
[planner]
short_prompt_chars = 0
short_prompt_words = 0
[agents.gateway]
endpoint = "{main}"
model = "gateway"
lane = "gpu"
default = true
"#;
    let three = format!(
        "{COUNCIL}{}",
        [("a", "cpu"), ("b", "cpu"), ("cpu", "cpu")]
            .map(|(lane, kind)| format!(
                "[agents.{lane}]\nendpoint = \"{{{lane}}}\"\nmodel = \"m\"\nlane = \"{kind}\"\n"
            ))
            .concat()
    );
    let one = format!("{COUNCIL}[agents.a]\nendpoint = \"{{a}}\"\nmodel = \"m\"\nlane = \"cpu\"\n");
    let function = json!({"type": "function", "function": {"name": "fixture_action"}});
    let nothing = json!({});
    let anybody: Script = |ask, _| news_plan(ask, &[NEWS, "}"]);
    let agent_a: Script = |ask, _| news_plan(ask, &[NEWS, r#", "target_agent": "a"}"#]);
    for (label, toml, script, extra, checked) in [
        ("three agents", &three, anybody, nothing.clone(), true),
        ("one agent", &one, anybody, nothing.clone(), true),
        (
            "an agent by name",
            &three,
            anybody,
            json!({"mios_flags": {"force_delegate": "a"}}),
            false,
        ),
        (
            "a council by name",
            &three,
            anybody,
            json!({"mios_flags": {"force_council": true}}),
            false,
        ),
        (
            "some tool",
            &three,
            anybody,
            json!({"tool_choice": "required"}),
            false,
        ),
        (
            "one tool",
            &three,
            anybody,
            json!({"tool_choice": function}),
            false,
        ),
        (
            "a tool by flag",
            &three,
            anybody,
            json!({"mios_flags": {"force_tool": true}}),
            false,
        ),
        ("an agent by the plan", &three, agent_a, nothing, false),
    ] {
        for streaming in [false, true] {
            let label = &format!("{label}, streaming: {streaming}");
            let pages = page(
                "Fixture report",
                "The report describes an event on 2026-10-10.",
            );
            let host = Host::new(toml, &[], script, |_| "", &pages).await;
            let mut body = json!({"model": "public-alias", "stream": streaming, "store": false,
                "messages": user("current reports"),
                "variables": {"CURRENT_DATE": "2026-11-04", "CURRENT_TIMEZONE": "UTC"}});
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let request = Request::post("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let routes = chat::router().with_state(host.app.clone());
            let got =
                ctx::scope(async { read(routes.oneshot(request).await.unwrap(), label).await })
                    .await;
            let shown: Vec<_> = host.asked().iter().map(|a| (a.lane, a.text())).collect();
            let why = format!("{label}: {}\nasked: {shown:#?}", got.wire);
            let searched = host.calls().contains("mios-web-search");
            if checked {
                assert!(got.text.contains("2026-10-10"), "{why}");
                assert!(!got.wire.contains(EXPLICIT), "{why}");
            } else {
                assert!(got.text.contains(EXPLICIT), "{why}");
            }
            assert_eq!(searched, checked, "{why}");
            if let Some(choice) = extra.get("tool_choice") {
                assert_eq!(host.of("main")[0].body["tool_choice"], *choice, "{why}");
            }
        }
    }
}
