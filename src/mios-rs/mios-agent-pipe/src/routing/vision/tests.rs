// AI-hint: Runs image turns and client-tool turns against loopback models and a broker of the tests' own.
// AI-related: usr/lib/mios/agent-pipe/test_mios_vision.py, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use super::*;
use crate::routing::chat::RecordActive;
use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{HeaderMap, Request},
    routing::{any, post},
    Router,
};
use std::{
    collections::VecDeque,
    convert::Infallible,
    io,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UnixListener},
    sync::mpsc,
};
use tower::ServiceExt;

const TOML: &str = r#"
    [ports]
    agent_pipe = 8640
    [verbs]
    _defaults.section = "Test"
    system_status = {description = "State of the host", model_name = "mios_verbs_system_status", cmd = "status"}
    launch_app = {model_name = "open_app", cmd = "launch {name!}", permission = "read"}
    [ai]
    agent_model = "public"
    hitl_arbiter_fail = "open"
    hitl_arbiter_url = "http://127.0.0.1:1"
"#;
/// What the server adds to a caller's tools.
const ADDED: [&str; 2] = ["mios_verbs_system_status", "open_app"];

type Reply = Arc<dyn Fn(&Value) -> Response + Send + Sync>;
type Log<T> = Arc<Mutex<Vec<T>>>;

/// A model that gives these replies in order, then the last one for ever, and keeps every request; with it a broker and a
/// database that keep every command.
struct Model {
    at: String,
    asked: Log<(HeaderMap, Value)>,
    ran: Log<String>,
    stored: Log<String>,
    folder: tempfile::TempDir,
}

impl Model {
    async fn start(replies: Vec<Reply>) -> Model {
        let (asked, ran, stored) = (Log::default(), Log::default(), Log::<String>::default());
        let (seen, replies) = (asked.clone(), Arc::new(Mutex::new(VecDeque::from(replies))));
        let chat = move |headers: HeaderMap, body: String| {
            let body: Value = serde_json::from_str(&body).unwrap();
            let mut replies = replies.lock().unwrap();
            let reply = match replies.len() {
                1 => replies[0].clone(),
                _ => replies.pop_front().unwrap(),
            };
            let answer = reply(&body);
            seen.lock().unwrap().push((headers, body));
            async move { answer }
        };
        let served = |id: &str| json!({"id": id, "meta": {"n_ctx": 65536}});
        let models = json!({"data": [served("small"), served("big")]}).to_string();
        let gif = || async { ([("content-type", "image/gif")], moving_gif()) };
        let rows = stored.clone();
        let sql = move |body: String| async move {
            rows.lock().unwrap().push(body);
            r#"[{"result": []}]"#
        };
        let app = Router::new()
            .route("/v1/chat/completions", any(chat))
            .route("/v1/models", any(|| async { models }))
            .route("/sql", any(sql))
            .route("/moving.gif", any(gif))
            .route("/page", any(|| async { "no picture here" }))
            .route("/synthesize", any(|| async { "RIFF" }))
            .route("/inference", any(|| async { r#"{"text": "heard"}"# }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let folder = tempfile::tempdir().unwrap();
        let broker = UnixListener::bind(folder.path().join("broker")).unwrap();
        let commands = ran.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = broker.accept().await {
                let (mut stream, mut line) = (BufReader::new(stream), String::new());
                stream.read_line(&mut line).await.unwrap();
                let command = line.strip_prefix("CAPTURE_JSON: ").unwrap().trim_end();
                commands.lock().unwrap().push(command.to_owned());
                let receipt = json!({"stdout": "actual fixture receipt", "exit_code": 0});
                let _ = stream.write_all(receipt.to_string().as_bytes()).await;
            }
        });
        Model {
            at,
            asked,
            ran,
            stored,
            folder,
        }
    }

    fn app(&self) -> Arc<App> {
        self.app_with("", &[])
    }

    fn app_with(&self, toml: &str, env: &[(&str, &str)]) -> Arc<App> {
        let (v1, broker) = (format!("{}/v1", self.at), self.folder.path().join("broker"));
        let own = [
            ("MIOS_AGENT_PIPE_TOOL_BACKEND", v1.as_str()),
            ("MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "small"),
            (
                "MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY",
                "http://127.0.0.1:1/v1",
            ),
            ("MIOS_AGENT_PIPE_VISION_ENDPOINT", &self.at),
            ("MIOS_AGENT_PIPE_VISION_MODEL", "seer"),
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "k"),
            ("MIOS_LAUNCHER_SOCK", broker.to_str().unwrap()),
            ("MIOS_DB_URL", &self.at),
            ("MIOS_PGVECTOR_ENABLE", "false"),
            ("MIOS_GPU_STATE_FILE", "/nonexistent"),
            // Embeddings: nobody answers.
            ("MIOS_PORTS_LLM_LIGHT", "1"),
        ];
        App::for_test(&format!("{TOML}{toml}"), &[&own, env].concat())
    }

    fn asked(&self) -> Vec<Value> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|(_, body)| body.clone()).collect()
    }

    fn streaming(&self) -> Vec<Value> {
        let asked = self.asked();
        asked.iter().map(|sent| sent["stream"].clone()).collect()
    }

    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }
}

/// Red, green and blue frames.
fn moving_gif() -> Vec<u8> {
    let mut data = Vec::new();
    let mut gif = image::codecs::gif::GifEncoder::new(&mut data);
    for colour in [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]] {
        let picture = image::RgbaImage::from_pixel(4, 2, image::Rgba(colour));
        gif.encode_frame(image::Frame::new(picture)).unwrap();
    }
    drop(gif);
    data
}

fn raw(status: u16, text: impl Into<String>) -> Reply {
    let (status, text) = (StatusCode::from_u16(status).unwrap(), text.into());
    Arc::new(move |_| (status, text.clone()).into_response())
}

fn cut_reply() -> Response {
    let pieces = [Ok("{"), Err(io::Error::other("gone"))];
    Body::from_stream(futures_util::stream::iter(pieces)).into_response()
}

fn says(message: Value) -> Reply {
    raw(200, json!({"choices": [{"message": message}]}).to_string())
}

fn words(content: &str) -> Value {
    json!({"role": "assistant", "content": content})
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments.to_string()}})
}

fn calls(calls: &[Value]) -> Value {
    json!({"role": "assistant", "content": null, "tool_calls": calls})
}

fn turn(text: &str, tools: &[&str]) -> Value {
    let tool = |name: &&str| {
        json!({"type": "function", "function": {"name": name, "description": "The caller's own",
            "parameters": {"type": "object", "properties": {"detail": {"type": "boolean"}}}}})
    };
    json!({"messages": [{"role": "user", "content": text}], "tools": tools.iter().map(tool).collect::<Vec<_>>()})
}

/// The JSON that a text holds.
fn parsed(text: &Value) -> Value {
    serde_json::from_str(text.as_str().unwrap()).unwrap()
}

fn offered(request: &Value) -> Vec<String> {
    rows(&request["tools"]).iter().map(tool_name).collect()
}

async fn read(response: Response) -> (u16, String) {
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn answer(app: &Arc<App>, body: &Value, streaming: bool) -> (u16, String) {
    ctx::scope(async {
        read(client_tools_complete(app, body, streaming, "chat", "public").await).await
    })
    .await
}

/// The status and JSON of an answer that is not streamed.
async fn reply(app: &Arc<App>, body: &Value) -> (u16, Value) {
    let (status, text) = answer(app, body, false).await;
    (status, serde_json::from_str(&text).unwrap())
}

type End = (u16, &'static str);

/// The error of an answer with this status and code; a stream has status 200.
async fn refused(label: &str, app: &Arc<App>, body: &Value, streaming: bool, end: End) -> Value {
    let (status, text) = answer(app, body, streaming).await;
    let error = match status {
        200 => frames(&text).pop().unwrap(),
        _ => serde_json::from_str(&text).unwrap(),
    };
    let error = error["error"].clone();
    let got = (status, error["code"].as_str());
    assert_eq!(got, (end.0, Some(end.1)), "{label}: {text}");
    error
}

fn frames(text: &str) -> Vec<Value> {
    assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
    let data = text.lines().filter_map(|line| line.strip_prefix("data: "));
    data.filter_map(|data| serde_json::from_str(data).ok())
        .collect()
}

/// The tool calls of a stream, put together from their pieces.
fn streamed_calls(events: &[Value]) -> Vec<Value> {
    let mut whole: Vec<Value> = Vec::new();
    let deltas = events
        .iter()
        .map(|event| &event["choices"][0]["delta"]["tool_calls"]);
    for piece in deltas.flat_map(rows) {
        let (at, mut piece) = (piece["index"].as_u64().unwrap() as usize, piece.clone());
        if let Some(call) = whole.get_mut(at) {
            let more =
                text_of(&call["function"], "arguments") + &text_of(&piece["function"], "arguments");
            call["function"]["arguments"] = more.into();
        } else {
            piece.as_object_mut().unwrap().shift_remove("index");
            whole.push(piece);
        }
    }
    whole
}

/// The entries of a list of names.
fn list(names: &Value) -> Vec<&str> {
    rows(names).iter().filter_map(Value::as_str).collect()
}

/// Who may run what: a call runs here only when the server offered that very name and the whole batch is its own.
/// Columns: the caller's tool, the tools the model calls, whether the server adds its own, the commands that run.
async fn ownership() {
    let last = words("Read-only mocked result");
    for row in rows(&json!([
        [
            "the caller's tool",
            "browser_back",
            ["browser_back"],
            true,
            []
        ],
        [
            "the caller's verb",
            "system_status",
            ["system_status"],
            false,
            []
        ],
        [
            "the caller's alias",
            "mios_verbs_system_status",
            ["mios_verbs_system_status"],
            false,
            []
        ],
        [
            "the caller's application",
            "open_app",
            ["open_app"],
            false,
            []
        ],
        [
            "a verb behind the caller's alias",
            "mios_verbs_system_status",
            ["system_status"],
            false,
            []
        ],
        [
            "a verb behind an added alias",
            "browser_back",
            ["system_status"],
            true,
            []
        ],
        ["an unknown tool", "browser_back", ["nobody"], true, []],
        ["a call without a name", "browser_back", [""], true, []],
        [
            "the host's before the caller's",
            "browser_back",
            ["open_app", "browser_back"],
            true,
            []
        ],
        [
            "the caller's before the host's",
            "browser_back",
            ["browser_back", "open_app"],
            true,
            []
        ],
        [
            "the host's alone",
            "browser_back",
            ["open_app"],
            true,
            ["launch owned-fixture"]
        ]
    ])) {
        let [label, own, made, added, runs] = rows(row) else {
            panic!("{row}")
        };
        let (own, runs) = (own.as_str().unwrap(), list(runs));
        let arguments = json!({"name": "owned-fixture"});
        let made: Vec<_> = list(made)
            .iter()
            .map(|name| call(&format!("call_{name}"), name, arguments.clone()))
            .collect();
        let message = calls(&made);
        let mut replies = vec![says(message.clone())];
        replies.extend((!runs.is_empty()).then(|| says(last.clone())));
        let model = Model::start(replies).await;
        let (app, body) = (model.app(), turn("perform requested actions", &[own]));
        let (status, got) = ctx::scope(async {
            ctx::set(RecordActive(true));
            reply(&app, &body).await
        })
        .await;
        let envelope = json!([got["id"], got["object"], got["model"]]);
        let wanted = json!(["chat", "chat.completion", "public"]);
        assert_eq!((status, envelope), (200, wanted), "{label}");
        assert!(got["usage"]["total_tokens"].as_i64() >= Some(2), "{label}");
        let choice = &got["choices"][0];
        if runs.is_empty() {
            assert_eq!(choice["message"], message, "{label}");
            assert_eq!(choice["finish_reason"], "tool_calls", "{label}");
            assert_eq!(model.asked().len(), 1, "{label}");
            let text = answer(&app, &body, true).await.1;
            assert!(text.contains(r#""finish_reason": "tool_calls""#), "{text}");
            let events = frames(&text);
            let start = &events[0]["choices"][0]["delta"];
            assert_eq!(*start, json!({"role": "assistant"}), "{label}");
            assert_eq!(streamed_calls(&events), made, "{label}");
            let [.., end, usage] = &events[..] else {
                panic!("{label}")
            };
            assert_eq!(end["choices"][0]["finish_reason"], "tool_calls", "{label}");
            assert_eq!(usage["choices"], json!([]), "{label}");
        } else {
            assert_eq!(choice["message"], last, "{label}");
            assert_eq!(choice["finish_reason"], "stop", "{label}");
            let told = rows(&model.asked()[1]["messages"]).last().cloned().unwrap();
            let to = json!([told["role"], told["tool_call_id"]]);
            assert_eq!(to, json!(["tool", "call_open_app"]), "{label}");
            assert_eq!(parsed(&told["content"])["success"], true, "{label}");
            // The record of the call names the caller's session.
            let row = [r#"kind = "tool_io""#, r#"owui_chat_id = "chat""#];
            let kept = |sql: &String| row.iter().all(|part| sql.contains(part));
            let limit = Instant::now() + Duration::from_secs(10);
            while !model.stored.lock().unwrap().iter().any(kept) {
                assert!(Instant::now() < limit, "{:?}", model.stored);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(model.ran(), runs, "{label}");
        let asked = model.asked();
        assert_eq!(asked.len(), 2, "{label}");
        let mut tools = vec![own];
        tools.extend(ADDED.iter().filter(|_| *added == true));
        for request in asked {
            assert_eq!(offered(&request), tools, "{label}");
            assert_eq!(request["tools"][0], body["tools"][0], "{label}");
        }
    }
}

/// What the caller chose and what the model is sent; null means nothing under that name.
async fn requests() {
    let harness =
        |n: usize| -> Vec<String> { (0..n).map(|n| format!("harness_tool_{n}")).collect() };
    let all = json!(["f1", ADDED[0], ADDED[1]]);
    let twice = |own: usize, again: usize| [harness(own), harness(again)].concat();
    let named = |name: &str| json!({"type": "function", "function": {"name": name}});
    let below = [harness(23), ADDED.map(String::from).to_vec()].concat();
    for row in rows(&json!([
        ["nothing", ["f1"], {}, all,
            {"model": "small", "stream": false, "temperature": 0.15, "tool_choice": null, "parallel_tool_calls": false,
             "chat_template_kwargs": null}],
        ["a temperature", ["f1"], {"temperature": 0.6}, all, {"temperature": 0.6}],
        ["thinking", ["f1"], {"chat_template_kwargs": {"enable_thinking": true, "unsupported_budget": 9000}}, all,
            {"chat_template_kwargs": {"enable_thinking": true}}],
        ["no thinking", ["f1"], {"chat_template_kwargs": {"enable_thinking": false, "unsupported_budget": 9000}}, all,
            {"chat_template_kwargs": {"enable_thinking": false}}],
        ["text", ["f1"], {"chat_template_kwargs": "true"}, all, {"chat_template_kwargs": null}],
        ["thinking as text", ["f1"], {"chat_template_kwargs": {"enable_thinking": "true"}}, all, {"chat_template_kwargs": null}],
        ["thinking as a number", ["f1"], {"chat_template_kwargs": {"enable_thinking": 1}}, all, {"chat_template_kwargs": null}],
        ["a list", ["f1"], {"chat_template_kwargs": [true]}, all, {"chat_template_kwargs": null}],
        ["no tools", ["f1"], {"tool_choice": "none"}, [], {"tools": null, "tool_choice": null}],
        ["no tools, in capitals", ["f1"], {"tool_choice": "NONE"}, [], {"tools": null, "tool_choice": null}],
        ["no tools, with spaces", ["f1"], {"tool_choice": " None "}, [], {"tools": null, "tool_choice": null}],
        ["none of 169 tools", harness(169), {"tool_choice": "none"}, [], {"tools": null, "tool_choice": null}],
        ["any tool", ["f1"], {"tool_choice": "auto"}, all, {"tool_choice": "auto"}],
        ["a verb of the host", ["system_status", "client_extra"], {}, ["system_status", "client_extra"], {}],
        ["one tool below the cap", harness(23), {}, below, {}],
        ["as many tools as the cap", harness(24), {}, harness(24), {}],
        ["more tools than the cap", harness(25), {}, harness(25), {}],
        ["the tools of many servers", harness(169), {"tool_choice": "auto"}, harness(169), {"tool_choice": "auto"}],
        ["175 tools", harness(175), {}, harness(175), {}],
        ["193 tools", harness(193), {}, harness(193), {}],
        ["50 of 193 tools twice", twice(143, 50), {}, harness(143), {}],
        ["35 of 175 tools twice", twice(140, 35), {"tool_choice": "auto"}, harness(140), {"tool_choice": "auto"}],
        ["entries that are no tools", [], {"tools": ["not-a-dict", null, named("f1")]}, all, {}],
        ["two verbs of the host", ["open_app", "system_status"], {}, ["open_app", "system_status"], {}],
        ["no tool of the caller's", [], {}, ADDED, {}],
        ["a tool without a name", [""], {}, ["", ADDED[0], ADDED[1]], {}],
        ["a tool twice", ["dup_fn", "dup_fn", "other_fn"], {}, ["dup_fn", "other_fn", ADDED[0], ADDED[1]], {}]
    ])) {
        let [label, own, chosen, tools, sent] = rows(row) else {
            panic!("{row}")
        };
        let model = Model::start(vec![says(words("plain answer"))]).await;
        let mut body = turn("hi", &list(own));
        let chosen = chosen.as_object().unwrap().clone();
        body.as_object_mut().unwrap().extend(chosen);
        let (_, got) = reply(&model.app(), &body).await;
        assert_eq!(
            got["choices"][0]["message"],
            words("plain answer"),
            "{label}"
        );
        let asked = model.asked();
        assert_eq!(
            (asked.len(), json!(offered(&asked[0]))),
            (1, tools.clone()),
            "{label}"
        );
        for (key, value) in sent.as_object().unwrap() {
            let value = Some(value).filter(|value| !value.is_null());
            assert_eq!(asked[0].get(key), value, "{label}: {key}");
        }
    }
}

/// A failed or empty inference is an error, and never a turn without tools.
async fn failures() {
    for (label, failure) in [
        ("an error", raw(502, "{}")),
        ("a cut reply", Arc::new(|_| cut_reply())),
        ("no message", raw(200, "{}")),
        ("an empty message", says(words(""))),
    ] {
        for streaming in [false, true] {
            let model = Model::start(vec![failure.clone()]).await;
            let body = turn("hey there", &["caller_tool"]);
            refused(label, &model.app(), &body, streaming, LOST).await;
            let asked: Vec<_> = model.asked().iter().map(offered).collect();
            assert_eq!(asked, [[&["caller_tool"][..], &ADDED].concat()], "{label}");
        }
    }
}

/// The end of a turn that no model answered.
const LOST: End = (502, "inference_unavailable");

/// Results of the host's tools always reach the last request, no action runs twice, and no call that ran is given back.
async fn synthesis() {
    let open = |id: &str, name: &str| call(id, "open_app", json!({ "name": name }));
    let plan = |list: &[Value]| {
        let mut message = calls(list);
        message["content"] = "planning".into();
        says(message)
    };
    let first = || plan(&[open("one", "first")]);
    let second = || plan(&[open("duplicate", "first"), open("two", "second")]);
    let summary = words("Actual fixture results summarized");
    let said = says(summary.clone());
    let ids = &["one", "duplicate", "two"][..];
    let twice = &["launch first", "launch second"][..];
    #[rustfmt::skip]
    let cases = [
        ("a summary", vec![first(), second(), says(words("")), said], 4, ids, twice, true),
        ("no summary", vec![first(), second(), says(words(""))], 4, ids, twice, false),
        ("calls without end", vec![first()], MAX_ROUNDS + 1, &["one"; MAX_ROUNDS], &twice[..1], false),
    ];
    for (label, replies, requests, results, ran, answered) in cases {
        let (model, body) = (
            Model::start(replies).await,
            turn("fixture actions", &["caller_tool"]),
        );
        if answered {
            let (status, got) = reply(&model.app(), &body).await;
            let message = &got["choices"][0]["message"];
            assert_eq!((status, message), (200, &summary), "{label}");
        } else {
            refused(label, &model.app(), &body, false, LOST).await;
        }
        let asked = model.asked();
        assert_eq!(asked.len(), requests, "{label}");
        let last = asked.last().unwrap();
        for key in ["tools", "tool_choice", "parallel_tool_calls"] {
            assert_eq!(last.get(key), None, "{label}: {key}");
        }
        let told = rows(&last["messages"]).iter();
        let told: Vec<_> = told.filter(|m| m["role"] == "tool").collect();
        let to: Vec<_> = told.iter().map(|m| &m["tool_call_id"]).collect();
        assert_eq!(to, results, "{label}");
        for (at, message) in told.iter().enumerate() {
            let result = parsed(&message["content"]);
            let (success, key, said) = if at > 0 && results[at] != "two" {
                let said = "Duplicate tool call detected; this action was not repeated.";
                (false, "stderr", said)
            } else {
                (true, "output", "actual fixture receipt")
            };
            assert_eq!(
                (&result["success"], &result[key]),
                (&json!(success), &json!(said)),
                "{label}: {at}"
            );
        }
        assert_eq!(model.ran(), ran, "{label}");
    }
}

/// The model is told the time and who it is, and its token counts are passed on.
async fn the_lead_and_the_usage() {
    let usage = json!({"prompt_tokens": 120, "completion_tokens": 12, "total_tokens": 132});
    let said = json!({"choices": [{"message": words("Today is today.")}], "usage": usage});
    let model = Model::start(vec![raw(200, said.to_string())]).await;
    let mut body = turn("check date", &["system_status"]);
    let rule = json!({"role": "system", "content": "Today: {{CURRENT_DATE}}"});
    body["messages"].as_array_mut().unwrap().insert(0, rule);
    let before = Local::now();
    let (_, got) = reply(&model.app(), &body).await;
    assert_eq!(got["usage"], usage);
    let text = answer(&model.app(), &body, true).await.1;
    assert!(
        text.contains(r#""usage": {"prompt_tokens": 120"#) && text.contains(r#""choices": []"#),
        "{text}"
    );
    assert_eq!(frames(&text).last().unwrap()["usage"], usage);
    let lead = model.asked()[0]["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        lead.starts_with("[Live host clock: ") && lead.contains(IDENTITY),
        "{lead}"
    );
    // The day may change while the test runs.
    let told = |now: DateTime<Local>| {
        let day = now.format("%Y-%m-%d").to_string();
        py::head(&lead, 220).contains(&day) && lead.ends_with(&format!("\n\nToday: {day}"))
    };
    assert!(told(before) || told(Local::now()), "{lead}");
}

async fn corrections() {
    let uri = "customproto://launch/999";
    let model = Model::start(vec![
        says(calls(&[call("c1", "run_command", json!({"command": uri}))])),
        says(calls(&[call("c2", "open_app", json!({"name": uri}))])),
    ])
    .await;
    let body = turn(&format!("Open {uri}"), &["open_app", "run_command"]);
    let (_, got) = reply(&model.app(), &body).await;
    let made = &got["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(made["function"]["name"], "open_app");
    let asked = model.asked();
    assert_eq!(asked.len(), 2);
    // Fitting the request to the context may move system messages, so only their presence is checked.
    let told = |role: &str| {
        let mut messages = rows(&asked[1]["messages"])
            .iter()
            .filter(|m| has_role(m, &[role]));
        messages.find(|m| text_of(m, "content").contains("Guardrail rejected `run_command`"))
    };
    assert_eq!(told("tool").unwrap()["tool_call_id"], "c1");
    assert!(told("system").is_some());

    // A skipped search is asked for by name.
    let model = Model::start(vec![
        says(words("I know this already.")),
        says(calls(&[call("c1", "web_search", json!({"query": "x"}))])),
    ])
    .await;
    let mut body = turn("Search the web for x", &["web_search", "caller_tool"]);
    body["max_tokens"] = json!(900);
    let (_, text) = answer(&model.app(), &body, false).await;
    assert!(text.contains("web_search"), "{text}");
    let asked = model.asked();
    assert_eq!(asked[0]["max_tokens"], 900);
    assert_eq!(
        (&asked[1]["max_tokens"], offered(&asked[1])),
        (&json!(256), vec!["web_search".into()])
    );
    assert_eq!(asked[1]["tool_choice"]["function"]["name"], "web_search");

    // An invented web answer is written again from the results, unless that is switched off.
    let true_text = "Retrieved source: Crimson Desert (https://news.example/crimson-desert).";
    let second = json!({"choices": [{"message": {"content": true_text}}],
                        "usage": {"prompt_tokens": 50, "completion_tokens": 15}});
    let fake =
        "1. Cyber Maneuver 2026 by Orbital Labs\n2. Star Wars Galaxy of Realism by LucasArts";
    let page = json!({"results": [{"title": "Crimson Desert Launches", "url": "https://news.example/crimson-desert"}]});
    let mut body = turn("search the web for realistic games", &["web_search"]);
    let messages = body["messages"].as_array_mut().unwrap();
    messages.push(calls(&[call("c1", "web_search", json!({}))]));
    messages.push(json!({"role": "tool", "tool_call_id": "c1", "content": page.to_string()}));
    let names = HashSet::from(["web_search".to_owned()]);
    for (on, said, requests, total) in [
        ("true", true_text, 2, json!(65)),
        ("false", fake, 1, Value::Null),
    ] {
        let model = Model::start(vec![
            says(json!({"content": fake})),
            raw(200, second.to_string()),
        ])
        .await;
        let app = model.app_with("", &[("MIOS_VERITY_ANTIFAB_ENABLE", on)]);
        let turn = client_tools_loop(&app, &body, &names, "chat");
        let (message, usage) = ctx::scope(turn).await.unwrap();
        assert_eq!(
            (message, &usage["total_tokens"]),
            (json!({"content": said}), &total),
            "{on}"
        );
        let asked = model.asked();
        assert_eq!(asked.len(), requests, "{on}");
        if let Some(again) = asked.get(1) {
            assert_eq!(
                (again.get("tools"), &again["temperature"]),
                (None, &json!(0.0))
            );
        }
        let lead = asked[0]["messages"][0]["content"].as_str().unwrap();
        assert!(lead.ends_with(SYNTHESIS_RULE), "{on}: {lead}");
    }
}

// ---- tools in namespaces ---------------------------------------------------------------------------

const CUSTOM: &str = "hello\n雪 \"quoted\" \\ suffix";

fn namespaces() -> Value {
    let parameters =
        json!({"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]});
    let space = |name: &str| {
        json!({"type": "namespace", "name": name, "description": format!("{name} tools"), "tools": [
            {"type": "function", "name": "search", "strict": false, "parameters": parameters}]})
    };
    json!({"model": "public", "stream": false, "store": false, "max_tokens": 71, "parallel_tool_calls": true,
        "metadata": {"session_id": "fixture-session"},
        "tool_choice": {"type": "function", "function": {"name": "search", "namespace": "beta"}},
        "tools": [space("alpha"), space("beta")],
        "messages": [
            {"role": "user", "content": "search both"},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "prior", "type": "function",
                "namespace": "alpha", "function": {"name": "search", "arguments": "{\"q\":\"before\"}"}}]},
            {"role": "tool", "tool_call_id": "prior", "content": "prior evidence"},
            {"role": "user", "content": "continue"}]})
}

fn custom_tools() -> Value {
    let space =
        |name: &str, tool: Value| json!({"type": "namespace", "name": name, "tools": [tool]});
    let custom = |syntax: &str, definition: &str| {
        json!({"type": "custom", "name": "transform",
               "format": {"type": "grammar", "syntax": syntax, "definition": definition}})
    };
    json!({"model": "public", "tools": [
            space("alpha", json!({"type": "function", "name": "transform", "parameters": {"type": "object"}})),
            space("beta", custom("regex", "(?s)hello.*")),
            space("gamma", custom("lark", "start: \"hello\" /[0-9]+/"))],
        "tool_choice": {"type": "custom", "name": "transform", "namespace": "beta"},
        "messages": [
            {"role": "user", "content": "transform"},
            {"role": "assistant", "tool_calls": [{"id": "previous", "type": "custom", "namespace": "beta",
                "custom": {"name": "transform", "input": CUSTOM}}]},
            {"role": "tool", "tool_call_id": "previous", "content": "caller evidence"}]})
}

fn flat_custom() -> Value {
    json!({"model": "public", "messages": [{"role": "user", "content": "transform"}],
        "tools": [{"type": "custom", "custom": {"name": "transform", "format": {"type": "text"}}}],
        "tool_choice": {"type": "custom", "custom": {"name": "transform"}}})
}

fn event(calls: Value, finish: Option<&str>) -> String {
    let event =
        json!({"choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": finish}]});
    format!("data: {}\n\n", py::dumps(&event))
}

/// A model that calls every tool it was given, under `name` if there is one, with these arguments. Its stream cuts names,
/// arguments and events in two.
fn engine(name: Option<&'static str>, arguments: &Value) -> Reply {
    let arguments: Vec<String> = rows(arguments).iter().map(py::dumps).collect();
    Arc::new(move |request| {
        let names = offered(request);
        let names = names.iter().map(|alias| name.unwrap_or(alias));
        let list: Vec<_> = names.zip(&arguments).enumerate().collect();
        if request["stream"] != true {
            let made: Vec<_> = list
                .iter()
                .map(|(at, (name, arguments))| {
                    json!({"id": format!("call_{at}"),
                "type": "function", "function": {"name": name, "arguments": arguments}})
                })
                .collect();
            let body = json!({"id": "fixture", "model": "backend", "object": "chat.completion",
                "choices": [{"index": 0, "message": calls(&made), "finish_reason": "tool_calls"}]});
            return body.to_string().into_response();
        }
        let part = |text: &str, from: usize, to: usize| {
            text[from.min(text.len())..to.min(text.len())].to_owned()
        };
        let mut pieces = Vec::new();
        for (from, to) in [(0, 4), (4, 11), (11, usize::MAX)] {
            let made: Vec<_> = list
                .iter()
                .map(|(at, (name, arguments))| {
                    let mut call =
                        json!({"index": at, "function": {"arguments": part(arguments, from, to)}});
                    match from {
                        0 => {
                            call["id"] = format!("call_{at}").into();
                            call["type"] = "function".into();
                            call["function"]["name"] = part(name, 0, 17).into();
                        }
                        4 => call["function"]["name"] = part(name, 17, usize::MAX).into(),
                        _ => {}
                    }
                    call
                })
                .collect();
            let event = event(made.into(), None);
            let (start, rest) = event.split_at(11);
            pieces.extend([start.to_owned(), rest.to_owned()]);
        }
        pieces.push(event(json!([]), Some("tool_calls")) + "data: [DONE]\n\n");
        Body::from_stream(futures_util::stream::iter(
            pieces.into_iter().map(Ok::<_, Infallible>),
        ))
        .into_response()
    })
}

/// A stream that sends `first` and then stays open until the reader leaves, which ends the sender's `closed`.
fn open_stream(first: String) -> (Reply, mpsc::Sender<String>) {
    let (out, pieces) = mpsc::channel::<String>(1);
    out.try_send(first).unwrap();
    let kept = Mutex::new(Some(pieces));
    let reply: Reply = Arc::new(move |_| {
        let pieces = kept.lock().unwrap().take().unwrap();
        Body::from_stream(futures_util::stream::unfold(pieces, |mut pieces| async {
            pieces
                .recv()
                .await
                .map(|piece| (Ok::<_, Infallible>(piece), pieces))
        }))
        .into_response()
    });
    (reply, out)
}

/// Waits until the reader of an `open_stream` is gone.
async fn left(sender: &mpsc::Sender<String>) {
    let limit = Duration::from_secs(10);
    let closed = tokio::time::timeout(limit, sender.closed()).await;
    closed.expect("the model's stream is still open");
}

/// Tools in namespaces reach the model under flat names and come back under the caller's; none runs here.
async fn namespaced_tools() {
    let of = |model: &Model| {
        let v1 = format!("{}/v1", model.at);
        model.app_with("", &[("MIOS_AGENT_PIPE_BACKEND", &v1)])
    };
    let mixed = |first: &str| json!([{}, {"input": first}, {"input": "hello17"}]);
    // Columns: the request, what the model puts into the calls, the caller's tools, the chosen one, the one in the
    // history and its arguments, the calls the caller gets.
    for row in rows(&json!([
        ["functions", namespaces(), [{"q": "value"}, {"q": "value"}], [["alpha", "search"], ["beta", "search"]], 1,
            [0, {"q": "before"}], [
            {"id": "call_0", "type": "function", "namespace": "alpha",
             "function": {"name": "search", "arguments": "{\"q\": \"value\"}"}},
            {"id": "call_1", "type": "function", "namespace": "beta",
             "function": {"name": "search", "arguments": "{\"q\": \"value\"}"}}]],
        ["custom tools", custom_tools(), mixed(CUSTOM),
            [["alpha", "transform"], ["beta", "transform"], ["gamma", "transform"]], 1, [1, {"input": CUSTOM}], [
            {"id": "call_0", "type": "function", "namespace": "alpha",
             "function": {"name": "transform", "arguments": "{}"}},
            {"id": "call_1", "type": "custom", "namespace": "beta", "custom": {"name": "transform", "input": CUSTOM}},
            {"id": "call_2", "type": "custom", "namespace": "gamma",
             "custom": {"name": "transform", "input": "hello17"}}]],
        ["a custom tool alone", flat_custom(), [{"input": CUSTOM}], [[null, "transform"]], 0, null,
            [{"id": "call_0", "type": "custom", "custom": {"name": "transform", "input": CUSTOM}}]]
    ])) {
        let [label, body, arguments, names, chosen, past, made] = rows(row) else {
            panic!("{row}")
        };
        let model = Model::start(vec![engine(None, arguments)]).await;
        let app = of(&model);
        let (status, got) = reply(&app, body).await;
        assert_eq!((status, &got["model"]), (200, &json!("public")), "{label}");
        let message = &got["choices"][0]["message"];
        assert_eq!(message["tool_calls"], *made, "{label}");
        let events = frames(&answer(&app, body, true).await.1);
        assert_eq!(json!(streamed_calls(&events)), *made, "{label}");
        assert_eq!(model.streaming(), [false, true], "{label}");
        for sent in model.asked() {
            let aliases = offered(&sent);
            let different: HashSet<_> = aliases.iter().collect();
            assert_eq!(different.len(), rows(names).len(), "{label}");
            for (own, tool) in rows(names).iter().zip(rows(&sent["tools"])) {
                let (alias, name) = (tool_name(tool), own[1].as_str().unwrap());
                let start = format!("mios_tool_{name}_");
                assert!(alias.starts_with(&start) && alias.len() <= 64, "{alias}");
                assert_eq!(tool["type"], "function", "{label}");
                let about = text_of(&tool["function"], "description");
                let (about, _) = about.split_once('\n').unwrap();
                let about = parsed(&about.strip_prefix("Caller tool ").into());
                let own = json!({"namespace": own[0], "name": name});
                assert_eq!(about, own, "{label}");
            }
            let alias = |at: &Value| aliases[at.as_u64().unwrap() as usize].as_str();
            let choice = json!({"type": "function", "function": {"name": alias(chosen)}});
            assert_eq!(sent["tool_choice"], choice, "{label}");
            for key in ["max_tokens", "store", "parallel_tool_calls", "metadata"] {
                assert_eq!(sent.get(key), body.get(key), "{label}: {key}");
            }
            if past.is_null() {
                continue;
            }
            let given = &body["tools"][0]["tools"][0]["parameters"];
            let parameters = &sent["tools"][0]["function"]["parameters"];
            assert_eq!(parameters, given, "{label}");
            let old = &sent["messages"][1]["tool_calls"][0]["function"];
            assert_eq!(old["name"], alias(&past[0]), "{label}");
            assert_eq!(parsed(&old["arguments"]), past[1], "{label}");
            let id = |body: &Value| body["messages"][2]["tool_call_id"].clone();
            assert_eq!(id(&sent), id(body), "{label}");
        }
        assert!(model.ran().is_empty(), "{label}");
    }

    let model = Model::start(vec![raw(200, "{}")]).await;
    let mut four = custom_tools();
    four["tools"].as_array_mut().unwrap().push(Value::Null);
    for row in rows(&json!([
        ["a malformed schema", namespaces(), "/tools/0/tools/0/parameters", "malformed"],
        ["an unknown namespace", namespaces(), "/tool_choice/function/namespace", "missing"],
        ["a namespace twice", namespaces(), "/tools/1/name", "alpha"],
        ["a malformed grammar", custom_tools(), "/tools/1/tools/0/format/definition", "["],
        ["another kind of tool", four, "/tools/3", {"type": "web_search", "secret": "private-value"}]
    ])) {
        let label = row[0].as_str().unwrap();
        let mut body = row[1].clone();
        *body.pointer_mut(row[2].as_str().unwrap()).unwrap() = row[3].clone();
        let error = refused(
            label,
            &of(&model),
            &body,
            false,
            (400, "invalid_tool_schema"),
        )
        .await;
        if row[3].is_object() {
            let why = text_of(&error, "message");
            assert_eq!(error["param"], "tools[3].type");
            assert!(
                why.contains("web_search") && !why.contains("private-value"),
                "{why}"
            );
        }
    }
    assert!(model.asked().is_empty());

    let bad = (502, "invalid_backend_tool_call");
    let q = json!([{"q": "value"}, {"q": "value"}]);
    for (label, body, model) in [
        (
            "an unknown function",
            namespaces(),
            engine(Some("unknown"), &q),
        ),
        (
            "a forbidden input",
            custom_tools(),
            engine(None, &mixed("wrong")),
        ),
    ] {
        let app = of(&Model::start(vec![model]).await);
        refused(label, &app, &body, false, bad).await;
        refused(label, &app, &body, true, (200, bad.1)).await;
        let text = answer(&app, &body, true).await.1;
        assert!(
            label.contains("input") || !text.contains(r#""namespace":"#),
            "{text}"
        );
    }
    let unknown =
        json!([{"index": 0, "id": "x", "function": {"name": "unknown", "arguments": "{}"}}]);
    let (stream, sender) = open_stream(event(unknown, None));
    let app = of(&Model::start(vec![stream]).await);
    refused("an open stream", &app, &namespaces(), true, (200, bad.1)).await;
    left(&sender).await;

    let loading = json!({"error": {"code": "busy", "message": "loading"}});
    let app = of(&Model::start(vec![raw(503, loading.to_string())]).await);
    let error = refused("loading", &app, &namespaces(), true, (503, "busy")).await;
    assert_eq!(error["message"], "loading");

    for body in [namespaces(), custom_tools()] {
        let (stream, sender) = open_stream(": waiting\n\n".into());
        let model = Model::start(vec![stream]).await;
        let app = of(&model);
        let reader = tokio::spawn(async move { answer(&app, &body, true).await });
        while model.asked().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!sender.is_closed() && !reader.is_finished());
        reader.abort();
        assert!(reader.await.unwrap_err().is_cancelled());
        left(&sender).await;
    }
}

/// The Responses route keeps a custom call a custom call, whole and streamed.
async fn responses() {
    let arguments = json!([{}, {"input": CUSTOM}, {"input": "hello17"}]);
    let model = Model::start(vec![engine(None, &arguments)]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let backend = format!("{}/v1", model.at);
    let app = model.app_with(
        "",
        &[
            ("MIOS_AGENT_PIPE_BACKEND", &backend),
            ("MIOS_PORTS_AGENT_PIPE", &port),
        ],
    );
    let chat = |State(app): State<Arc<App>>, body: String| async move {
        let body: Value = serde_json::from_str(&body).unwrap();
        client_tools_complete(&app, &body, body["stream"] == true, "bridge", "public").await
    };
    let gateway = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(app.clone());
    tokio::spawn(async move { axum::serve(listener, gateway).await });
    let tools = custom_tools();
    let body = |stream: bool| {
        json!({"model": "public", "stream": stream, "tools": tools["tools"], "tool_choice": tools["tool_choice"], "input": [
            {"role": "user", "content": "transform"},
            {"type": "custom_tool_call", "call_id": "previous", "namespace": "beta", "name": "transform", "input": CUSTOM},
            {"type": "custom_tool_call_output", "call_id": "previous", "output": "caller evidence"}]})
    };
    let ask = |stream: bool| {
        let request = Request::post("/v1/responses").body(Body::from(body(stream).to_string()));
        let route = crate::routing::chat::router().with_state(app.clone());
        async move { read(route.oneshot(request.unwrap()).await.unwrap()).await.1 }
    };
    let whole: Value = serde_json::from_str(&ask(false).await).unwrap();
    let kinds: Vec<_> = rows(&whole["output"])
        .iter()
        .map(|item| text_of(item, "type"))
        .collect();
    assert_eq!(
        kinds,
        ["function_call", "custom_tool_call", "custom_tool_call"]
    );
    let made = &whole["output"][1];
    assert_eq!(
        (&made["input"], &made["namespace"]),
        (&json!(CUSTOM), &json!("beta"))
    );

    let text = ask(true).await;
    let events = text.lines().filter_map(|line| line.strip_prefix("data: "));
    let events: Vec<Value> = events
        .map(|data| serde_json::from_str(data).unwrap())
        .collect();
    for (kind, field) in [("delta", "delta"), ("done", "input")] {
        let kind = format!("response.custom_tool_call_input.{kind}");
        let of_kind: Vec<_> = events
            .iter()
            .filter(|event| event["type"] == kind)
            .collect();
        let inputs: Vec<_> = of_kind.iter().map(|event| &event[field]).collect();
        assert_eq!(inputs, [CUSTOM, "hello17"], "{kind}");
        for event in of_kind {
            assert!(
                event["item_id"].is_string()
                    && event["output_index"].is_u64()
                    && event["sequence_number"].is_u64(),
                "{event}"
            );
        }
    }
    let made = &events.last().unwrap()["response"]["output"][1];
    assert_eq!(
        (&made["type"], &made["input"]),
        (&json!("custom_tool_call"), &json!(CUSTOM))
    );
    assert_eq!(model.streaming(), [false, true]);
}

// ---- which model answers -----------------------------------------------------------------------------

/// Marks the heavy lane as running. Only root may write the receipt's folder.
fn write_receipt(path: &Path, heavy: &str) {
    let receipt = json!({"schema": 1, "engine": "llamacpp", "backend": "cuda", "endpoint": heavy, "model": "big",
        "captured_unix_s": py::now() - 1.0, "expires_unix_s": py::now() + 60.0, "container_id": "c", "image_id": "i",
        "process_id": 42, "executable_sha256": "a".repeat(64), "source_commit": "b".repeat(40),
        "actual_native_device": "card", "native_gpu_layers": 12, "native_gpu_buffer_bytes": 4096});
    std::fs::write(path, receipt.to_string()).unwrap();
}

/// Needs root, as the heavy lane's receipt does.
async fn lanes() {
    let home = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
    let path = home.path().join("receipt.json");
    let toml = format!(
        "[ai.engine_policy]\nprimary_receipt_file = \"{}\"\n",
        path.display()
    );
    write_receipt(&path, "http://127.0.0.1:1/v1");
    if std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&path).unwrap()) != 0 {
        eprintln!("not run without root: the rows about the heavy lane");
        return;
    }

    // The light lane fails while the heavy one comes up: the same request goes there, once.
    let handback = calls(&[call("owned-call", "open_app", json!({"name": "fixture"}))]);
    let mut body = turn("perform the fixture request", &["open_app"]);
    body["tools"][0]["function"]["parameters"] =
        json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]});
    body["tool_choice"] = json!({"type": "function", "function": {"name": "open_app"}});
    body["parallel_tool_calls"] = true.into();
    type Fail = fn() -> Response;
    let failures: [(&str, Fail); 3] = [
        ("cut", cut_reply),
        ("refused", || {
            (StatusCode::BAD_GATEWAY, r#"{"error": "fixture"}"#).into_response()
        }),
        ("malformed", || "{}".into_response()),
    ];
    let pair = |failure: Fail, there: Reply| {
        let (path, toml) = (path.clone(), &toml);
        async move {
            std::fs::remove_file(&path).unwrap();
            let heavy = Model::start(vec![there]).await;
            let heavy_url = format!("{}/v1", heavy.at);
            let url = heavy_url.clone();
            let light = Model::start(vec![Arc::new(move |_| {
                write_receipt(&path, &url);
                failure()
            })])
            .await;
            let app = light.app_with(
                toml,
                &[
                    ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", &heavy_url),
                    ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY_MODEL", "big"),
                ],
            );
            (light, heavy, app)
        }
    };
    // When both fail that is an error, after one request to each.
    for (label, failure) in failures {
        for streaming in [false, true] {
            let (light, heavy, app) = pair(failure, raw(502, "{}")).await;
            refused(label, &app, &body, streaming, LOST).await;
            for model in [light, heavy] {
                let asked: Vec<_> = model.asked().iter().map(|r| r["tools"].clone()).collect();
                assert_eq!(asked, [body["tools"].clone()], "{label}");
            }
        }
    }
    for (label, failure) in failures {
        let (light, heavy, app) = pair(failure, says(handback.clone())).await;
        let (status, got) = reply(&app, &body).await;
        assert_eq!(
            (status, &got["choices"][0]["message"]),
            (200, &handback),
            "{label}: {got}"
        );
        let (mut first, mut second) = (light.asked(), heavy.asked());
        assert_eq!((first.len(), second.len()), (1, 1), "{label}");
        let (mut first, mut second) = (first.remove(0), second.remove(0));
        assert_eq!(
            (first["model"].take(), second["model"].take()),
            (json!("small"), json!("big")),
            "{label}"
        );
        assert_eq!(first, second, "{label}");
        for key in ["tools", "tool_choice", "parallel_tool_calls"] {
            assert_eq!(second[key], body[key], "{label}: {key}");
        }
        assert!(light.ran().is_empty() && heavy.ran().is_empty(), "{label}");
    }

    // The caller's public name means the best lane; any other model, or a backend set by hand, stays as it is.
    let q = json!([{"q": "value"}, {"q": "value"}]);
    let missing =
        json!({"error": {"type": "invalid_request_error", "message": "selected model not found"}})
            .to_string();
    for row in rows(&json!([
        [
            "the public name",
            "public",
            false,
            false,
            "heavy",
            "big",
            200
        ],
        [
            "a model by name",
            "raw-caller-model",
            false,
            false,
            "light",
            "raw-caller-model",
            200
        ],
        [
            "a model nobody has",
            "raw-caller-model",
            false,
            true,
            "light",
            "raw-caller-model",
            404
        ],
        [
            "a backend set by hand",
            "public",
            true,
            false,
            "other",
            "configured-model",
            200
        ]
    ])) {
        let [label, model, by_hand, refuses, who, used, status] = rows(row) else {
            panic!("{row}")
        };
        let (by_hand, refuses) = (*by_hand == true, *refuses == true);
        let working = || engine(None, &q);
        let light = Model::start(vec![if refuses {
            raw(404, missing.clone())
        } else {
            working()
        }])
        .await;
        let (heavy, other) = (
            Model::start(vec![working()]).await,
            Model::start(vec![working()]).await,
        );
        let port = light.at.rsplit(':').next().unwrap();
        let (own, big, hand) = (
            format!("http://localhost:{port}/v1"),
            format!("{}/v1", heavy.at),
            format!("{}/v1", other.at),
        );
        write_receipt(&path, &big);
        let mut env = vec![
            ("MIOS_AGENT_PIPE_BACKEND_LIGHT", "1"),
            ("MIOS_PORTS_LLM_LIGHT", port),
            ("MIOS_AI_MODEL", "small"),
            ("MIOS_AGENT_PIPE_TOOL_BACKEND", &own),
            ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", &big),
            ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY_MODEL", "big"),
        ];
        if by_hand {
            env.extend([
                ("MIOS_AGENT_PIPE_BACKEND", hand.as_str()),
                ("MIOS_AGENT_PIPE_BACKEND_MODEL", "configured-model"),
            ]);
        }
        let app = light.app_with(&toml, &env);
        let key = (hostport(&big).to_owned(), "X-Node-Key: gpu-key".to_owned());
        app.part::<Config>()
            .agent_auth_by_hostport
            .lock()
            .unwrap()
            .extend([key]);
        let mut body = namespaces();
        body["model"] = model.clone();
        let (got, text) = answer(&app, &body, false).await;
        assert_eq!(
            (json!(got), text.contains("selected model not found")),
            (status.clone(), refuses),
            "{label}: {text}"
        );
        for (name, model) in [("light", &light), ("heavy", &heavy), ("other", &other)] {
            let asked = model.asked.lock().unwrap();
            assert_eq!(asked.len(), usize::from(who == name), "{label}: {name}");
            for (headers, sent) in asked.iter() {
                assert_eq!(sent["model"], *used, "{label}");
                let sent = ["x-node-key", "authorization"]
                    .map(|key| headers.get(key).map(|value| value.to_str().unwrap()));
                let wanted = if who == "heavy" {
                    [Some("gpu-key"), None]
                } else {
                    [None, Some("Bearer k")]
                };
                assert_eq!(sent, wanted, "{label}");
            }
        }
    }
}

// ---- pictures and sound --------------------------------------------------------------------------------

/// The vision model sees remote pictures inline, and its failure is said.
async fn pictures() {
    let stream = "data: {\"x\": \"\u{e9}\"}\n\ndata: [DONE]\n\n".to_owned();
    let model = Model::start(vec![
        raw(200, r#"{"seen": true}"#),
        raw(200, stream.clone()),
        raw(200, "{\"error\": \"Failed to load model\"}"),
        raw(503, "down"),
    ])
    .await;
    let app = model.app();
    let ask = |app: &Arc<App>, content: Value, streaming: bool| {
        let (app, body) = (
            app.clone(),
            json!({"messages": [{"role": "user", "content": content}]}),
        );
        ctx::scope(
            async move { read(vision_complete(&app, &body, streaming, "c1", "m").await).await },
        )
    };
    for row in rows(&json!([
        ["an answer", "moving.gif", false, r#"{"seen":true}"#, "", 1],
        ["a stream", "moving.gif", true, stream, "", 2],
        [
            "a model that does not load",
            "moving.gif",
            false,
            null,
            "vision model isn't loaded",
            3
        ],
        [
            "a model that is down",
            "moving.gif",
            true,
            null,
            "vision model isn't loaded",
            4
        ],
        [
            "a page that is no picture",
            "page",
            false,
            null,
            "I couldn't open that image",
            4
        ]
    ])) {
        let [label, path, streaming, exact, part, requests] = rows(row) else {
            panic!("{row}")
        };
        let path = path.as_str().unwrap();
        let url = format!("{}/{path}", model.at);
        let picture = json!([{"type": "image_url", "image_url": {"url": url}}]);
        let (status, text) = ask(&app, picture, *streaming == true).await;
        assert_eq!(status, 200, "{label}");
        assert_eq!(text, exact.as_str().unwrap_or(&text), "{label}");
        assert!(text.contains(part.as_str().unwrap()), "{label}: {text}");
        assert_eq!(json!(model.asked().len()), *requests, "{label}");
    }
    let asked = model.asked().remove(0);
    let url = asked["messages"][0]["content"][0]["image_url"]["url"]
        .as_str()
        .unwrap();
    let png = url.strip_prefix("data:image/png;base64,").unwrap();
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png).unwrap();
    let picture = image::load_from_memory(&png).unwrap().to_rgb8();
    assert_eq!(
        (picture.dimensions(), picture.get_pixel(0, 0).0),
        ((4, 2), [0, 255, 0])
    );
    assert_eq!(
        (&asked["model"], &asked["stream"]),
        (&json!("seer"), &json!(false))
    );

    let none = model.app_with("", &[("MIOS_AGENT_PIPE_VISION_MODEL", " ")]);
    let (_, body) = ask(&none, json!("what's in this image?"), false).await;
    let start = r#"{"id":"c1","object":"chat.completion","created":"#;
    assert!(
        body.starts_with(start) && UNAVAILABLE.contains("can't read images"),
        "{body}"
    );
    let end = format!(
        r#","model":"m","choices":[{{"index":0,"message":{{"role":"assistant","content":"{UNAVAILABLE}"}},"finish_reason":"stop"}}]}}"#
    );
    assert!(body.ends_with(&end), "{body}");
    assert_eq!(model.asked().len(), 4);
}

/// Which redirects and pages lead to a picture. 127.0.0.1 is excepted, so it stands for a public host; 127.0.0.2, the
/// same server, is inside.
async fn picture_addresses() {
    let asked = Log::<String>::default();
    let seen = asked.clone();
    let serve = move |headers: HeaderMap, uri: axum::http::Uri| async move {
        let host = headers["host"].to_str().unwrap();
        let host = host.split(':').next().unwrap();
        seen.lock().unwrap().push(format!("{host}{}", uri.path()));
        let next = uri.query().unwrap_or_default();
        match uri.path() {
            "/gif" => ([("content-type", "image/gif")], moving_gif()).into_response(),
            "/go" => (StatusCode::FOUND, [("location", next)]).into_response(),
            _ => format!(r#"<meta property="og:image" content="{next}">"#).into_response(),
        }
    };
    let listener = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let service = Router::new().fallback(serve);
    tokio::spawn(async move { axum::serve(listener, service).await });

    let app = App::for_test("[security]\nweb_fetch_private_hosts = ['127.0.0.1']", &[]);
    // curl finds this name without asking the resolver.
    let secure = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    secure.set_nonblocking(true).unwrap();
    let curl = format!(
        "https://x.localhost:{}/",
        secure.local_addr().unwrap().port()
    );
    // The steps, and how many are asked for before one is refused.
    let (nine, ten) = ("out/go ".repeat(9), "out/go ".repeat(10));
    for (steps, opened) in [
        ("out/gif", None),
        ("in/gif", None),
        ("out/go out/gif", None),
        ("out/go /gif", None),
        ("out/go in/gif", Some(1)),
        ("a%20b@out/go in/gif", Some(1)),
        ("a%20b@out/page in/gif", Some(1)),
        ("a%20b@in/go in/gif", None),
        ("out/go curl/gif", Some(1)),
        ("out/page curl/gif", Some(1)),
        ("in/go in/gif", None),
        ("in/go out/gif", None),
        ("in/go out/go in/gif", Some(2)),
        ("out/page out/gif", None),
        ("out/page /gif", None),
        ("out/page in/gif", Some(1)),
        ("out/page out/go in/gif", Some(2)),
        ("out/go out/page in/gif", Some(2)),
        ("in/page in/gif", None),
        ("in/page out/go in/gif", Some(2)),
        (&format!("{nine}out/gif"), None),
        (&format!("{ten}out/gif"), Some(10)),
        (&format!("out/page {nine}out/gif"), None),
        (&format!("out/page {ten}out/gif"), Some(11)),
    ] {
        let steps: Vec<_> = steps.split(' ').collect();
        let url = steps.iter().rev().fold(String::new(), |next, step| {
            let (login, step) = step.split_at(step.find('@').map_or(0, |at| at + 1));
            let step = step
                .replace("curl/", &curl)
                .replace("out/", &format!("http://{login}127.0.0.1:{port}/"))
                .replace("in/", &format!("http://{login}127.0.0.2:{port}/"));
            format!("{step}?{next}")
        });
        let mut messages = json!([{"content": [{"type": "image_url", "image_url": {"url": url}}]}]);
        let complete = images::inline_all(&app, &mut messages).await;
        assert_eq!(complete, opened.is_none(), "{steps:?}");
        let held = &messages[0]["content"][0]["image_url"]["url"];
        let inline = held.as_str().unwrap().starts_with("data:image/png;base64,");
        assert_eq!(inline, complete, "{steps:?}");
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        assert_eq!(
            asked.len(),
            opened.unwrap_or(steps.len()),
            "{steps:?}: {asked:?}"
        );
        assert!(secure.accept().is_err(), "{steps:?}");
    }
}

/// The speech services are found by the ports in the environment.
async fn sound() {
    let model = Model::start(vec![raw(200, "{}")]).await;
    let port = model.at.rsplit(':').next().unwrap();
    let form = "--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\nS\r\n--B--\r\n";
    // Nobody answers at the other service's port.
    for (path, ports, kind, body, wanted) in [
        (
            "speech",
            [port, "1"],
            "application/json",
            r#"{"input": "hi"}"#,
            "RIFF",
        ),
        (
            "transcriptions",
            ["1", port],
            "multipart/form-data; boundary=B",
            form,
            r#"{"text":"heard"}"#,
        ),
    ] {
        let [piper, whisper] = ports;
        let env = [("MIOS_PORTS_PIPER", piper), ("MIOS_PORTS_WHISPER", whisper)];
        let app = model.app_with("", &env);
        let request = Request::post(format!("/v1/audio/{path}")).header("content-type", kind);
        let route = crate::routing::audio::router().with_state(app);
        let reply = route
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        assert_eq!(read(reply).await, (200, wanted.into()), "{path}");
    }
}

#[tokio::test]
async fn turns_against_loopback_models() {
    ownership().await;
    requests().await;
    failures().await;
    synthesis().await;
    the_lead_and_the_usage().await;
    corrections().await;
    namespaced_tools().await;
    responses().await;
    lanes().await;
    pictures().await;
    picture_addresses().await;
    sound().await;
}

#[test]
fn text_and_requests_are_read_as_python_reads_them() {
    let mut held = vec![b'a', 0xc3];
    for (label, more, wanted) in [
        ("half a character waits", &[][..], "a"),
        ("until its other half is there", &[0xa9], "\u{e9}"),
        ("what is no text is replaced", &[0xff, b'b'], "\u{fffd}b"),
    ] {
        held.extend(more);
        assert_eq!(take_text(&mut held), wanted, "{label}");
    }
    assert!(held.is_empty());
    assert_eq!(splitlines("a\r\nb\n\nc\u{2028}"), ["a", "b", "", "c"]);

    let now = Local::now();
    let day = now.format("%Y-%m-%d").to_string();
    assert_eq!(
        fill_date_tokens("on {{CURRENT_DATE}}".into(), &now),
        format!("on {day}")
    );
    assert!(clock_line(&now).contains(&format!("; year={}. Use {day} ", now.year())));

    for (choice, wanted) in [
        (json!("none"), false),
        (json!("None"), false),
        (json!(" none "), false),
        (json!(" None "), false),
        (json!("NONE"), false),
        (json!("nOnE"), false),
        (json!("\t\n NONE \r\n"), false),
        (json!("  none  "), false),
        (json!("auto"), true),
        (json!("AUTO"), true),
        (json!(" Auto "), true),
        (json!("required"), true),
        (json!(""), true),
        (json!("   "), true),
        (
            json!({"type": "function", "function": {"name": "none"}}),
            true,
        ),
        (Value::Null, true),
    ] {
        let mut body = turn("x", &["f"]);
        if !choice.is_null() {
            body["tool_choice"] = choice.clone();
        }
        assert_eq!(has_client_tools(&body), wanted, "{choice}");
    }
    let act = json!([{"name": "act"}]);
    let many: Vec<_> = (0..193).map(|n| format!("tool_{n}")).collect();
    let many: Vec<_> = many.iter().map(String::as_str).collect();
    for (body, wanted) in [
        (turn("193 tools", &many), true),
        (
            json!({"tools": [{}, {"type": "function"}, {"type": "function", "function": {"name": null}}]}),
            true,
        ),
        (json!(null), false),
        (json!([]), false),
        (json!("invalid"), false),
        (json!({"tools": []}), false),
        (json!({"tools": "all"}), false),
        (json!({"tools": 123}), false),
        (json!({"messages": []}), false),
        (json!({"tools": act, "tool_choice": "required"}), true),
        (
            json!({"tools": act, "tool_choice": {"type": "function", "function": {"name": "act"}}}),
            true,
        ),
    ] {
        assert_eq!(has_client_tools(&body), wanted, "{body}");
    }

    for (status, text, failed) in [
        (503, "", true),
        (200, "exited prematurely", true),
        (200, "upstream command Exited Prematurely", true),
        (200, "image inputs are not supported", true),
        (200, "a cat on a mat", false),
    ] {
        assert_eq!(
            vision_backend_failed(status, text),
            failed,
            "{status} {text}"
        );
    }
    for (content, wanted) in [
        (
            json!([{"type": "image_url", "image_url": {"url": "data:..."}}]),
            true,
        ),
        (json!("plain text"), false),
    ] {
        let messages = json!([{"role": "user", "content": content}]);
        assert_eq!(messages_have_image(&messages), wanted, "{content}");
    }
    let too_long = backend_error("The tool request exceeds the backend context budget");
    for (request, had_tools, wanted) in [
        (json!({"messages": []}), true, Err(too_long)),
        (json!({"messages": []}), false, Ok(())),
        (turn("x", &["f"]), true, Ok(())),
    ] {
        assert_eq!(keeps_tools(&request, had_tools), wanted, "{request}");
    }
}
