// AI-hint: Runs image turns and client-tool turns against a loopback model.
// AI-related: usr/lib/mios/agent-pipe/test_mios_vision.py, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use super::*;
use axum::{routing::any, Router};
use std::{
    collections::VecDeque,
    sync::{Mutex, PoisonError},
};

/// A model that gives these replies in order, then the last one for ever, and keeps every request.
struct Model {
    at: String,
    asked: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    async fn start(replies: Vec<(u16, String)>) -> Model {
        let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (seen, replies) = (asked.clone(), Arc::new(Mutex::new(VecDeque::from(replies))));
        let chat = move |body: String| {
            seen.lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap());
            let mut replies = replies.lock().unwrap();
            let (status, text) = match replies.len() {
                1 => replies[0].clone(),
                _ => replies.pop_front().unwrap(),
            };
            async move { (StatusCode::from_u16(status).unwrap(), text) }
        };
        let models = json!({"data": [{"id": "small", "meta": {"n_ctx": 65536}}]}).to_string();
        let app = Router::new()
            .route("/v1/chat/completions", any(chat))
            .route("/v1/models", any(|| async { models }))
            .route(
                "/moving.gif",
                any(|| async { ([("content-type", "image/gif")], moving_gif()) }),
            )
            .route("/page", any(|| async { "no picture here" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Model { at, asked }
    }

    fn app(&self) -> Arc<App> {
        App::for_test(
            "[ports]\nagent_pipe = 8640\n[verbs.system_status]\ndescription = \"State of the host\"\n",
            &[
                ("MIOS_AGENT_PIPE_TOOL_BACKEND", &format!("{}/v1", self.at)),
                ("MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "small"),
                ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", "http://127.0.0.1:1/v1"),
                ("MIOS_AGENT_PIPE_VISION_ENDPOINT", &self.at),
                ("MIOS_AGENT_PIPE_VISION_MODEL", "seer"),
                ("MIOS_AGENT_PIPE_BACKEND_KEY", "k"),
            ],
        )
    }

    fn asked(&self) -> Vec<Value> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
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

fn says(message: Value) -> (u16, String) {
    (200, json!({"choices": [{"message": message}]}).to_string())
}

fn calls(name: &str, arguments: Value) -> Value {
    json!({"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": name, "arguments": arguments.to_string()}}]})
}

fn turn(text: &str, tools: &[&str]) -> Value {
    let tools: Vec<Value> = tools
        .iter()
        .map(|name| json!({"type": "function", "function": {"name": name}}))
        .collect();
    json!({"messages": [{"role": "user", "content": text}], "tools": tools})
}

async fn read(response: Response) -> (u16, String) {
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn answer(app: &Arc<App>, body: &Value, streaming: bool) -> (u16, String) {
    ctx::scope(async {
        read(client_tools_complete(app, body, streaming, "chat", "public").await).await
    })
    .await
}

fn frames(text: &str) -> Vec<Value> {
    assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
    text.lines()
        .filter_map(|line| serde_json::from_str(line.strip_prefix("data: ")?).ok())
        .collect()
}

#[tokio::test]
async fn a_call_of_the_callers_tool_goes_back_even_when_the_host_has_that_verb() {
    let call = calls("system_status", json!({"detail": true}));
    let model = Model::start(vec![says(call.clone())]).await;
    let (app, body) = (model.app(), turn("read status", &["system_status"]));
    let (status, text) = answer(&app, &body, false).await;
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (status, &reply["model"], &reply["id"]),
        (200, &json!("public"), &json!("chat"))
    );
    assert_eq!(reply["choices"][0]["message"], call);
    assert_eq!(reply["choices"][0]["finish_reason"], "tool_calls");
    assert!(reply["usage"]["total_tokens"].as_i64().unwrap() >= 2);

    let events = frames(&answer(&app, &body, true).await.1);
    assert_eq!(
        events[0]["choices"][0]["delta"],
        json!({"role": "assistant"})
    );
    let sent = &events[1]["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(
        (&sent["id"], &sent["function"]),
        (&json!("c1"), &call["tool_calls"][0]["function"])
    );
    assert_eq!(events[2]["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(events[3]["choices"], json!([]));

    let asked = model.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(
        (&asked[0]["model"], &asked[0]["temperature"]),
        (&json!("small"), &json!(0.15))
    );
    let lead = asked[0]["messages"][0]["content"].as_str().unwrap();
    assert!(
        lead.starts_with("[Live host clock: ") && lead.contains(IDENTITY),
        "{lead}"
    );
}

#[tokio::test]
async fn a_failed_or_empty_inference_is_an_error_and_never_a_turn_without_tools() {
    let body = turn("hey there", &["caller_tool"]);
    let model = Model::start(vec![(502, "{}".into())]).await;
    for streaming in [false, true] {
        let (status, text) = answer(&model.app(), &body, streaming).await;
        let error: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            (status, &error["error"]["code"]),
            (502, &json!("inference_unavailable"))
        );
    }
    let asked = model.asked();
    assert!(!asked.is_empty() && asked.iter().all(|request| py::truthy(&request["tools"])));

    let empty = Model::start(vec![says(json!({"role": "assistant", "content": ""}))]).await;
    assert_eq!(answer(&empty.app(), &body, false).await.0, 502);
    assert_eq!(empty.asked().len(), 1);
}

#[tokio::test]
async fn a_shell_call_that_opens_an_address_is_sent_back_once_corrected() {
    let uri = "customproto://launch/999";
    let model = Model::start(vec![
        says(calls("run_command", json!({"command": uri}))),
        says(calls("open_app", json!({"name": uri}))),
    ])
    .await;
    let body = turn(&format!("Open {uri}"), &["open_app", "run_command"]);
    let (_, text) = answer(&model.app(), &body, false).await;
    let reply: Value = serde_json::from_str(&text).unwrap();
    let call = &reply["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(call["function"]["name"], "open_app");
    let asked = model.asked();
    assert_eq!(asked.len(), 2);
    // Fitting the request to the context may move system messages, so only their presence is checked.
    let told = |role: &str| {
        rows(&asked[1]["messages"])
            .iter()
            .filter(|m| has_role(m, &[role]))
            .find(|m| text_of(m, "content").contains("Guardrail rejected `run_command`"))
            .cloned()
    };
    assert_eq!(told("tool").unwrap()["tool_call_id"], "c1");
    assert!(told("system").is_some());
}

#[tokio::test]
async fn a_skipped_search_is_asked_for_by_name() {
    let model = Model::start(vec![
        says(json!({"role": "assistant", "content": "I know this already."})),
        says(calls("web_search", json!({"query": "x"}))),
    ])
    .await;
    let mut body = turn("Search the web for x", &["web_search", "caller_tool"]);
    body["max_tokens"] = json!(900);
    let (_, text) = answer(&model.app(), &body, false).await;
    assert!(text.contains("web_search"), "{text}");
    let asked = model.asked();
    assert_eq!(asked[0]["max_tokens"], 900);
    assert_eq!(
        (&asked[1]["max_tokens"], rows(&asked[1]["tools"]).len()),
        (&json!(256), 1)
    );
    assert_eq!(asked[1]["tool_choice"]["function"]["name"], "web_search");
}

#[tokio::test]
async fn an_invented_web_answer_is_written_again_from_the_results() {
    let true_text = "Retrieved source: Crimson Desert (https://news.example/crimson-desert).";
    let mut second: Value = serde_json::from_str(&says(json!({"content": true_text})).1).unwrap();
    second["usage"] = json!({"prompt_tokens": 50, "completion_tokens": 15});
    let fake =
        "1. Cyber Maneuver 2026 by Orbital Labs\n2. Star Wars Galaxy of Realism by LucasArts";
    let model = Model::start(vec![
        says(json!({"content": fake})),
        (200, second.to_string()),
    ])
    .await;
    let page = json!({"results": [{"title": "Crimson Desert Launches", "url": "https://news.example/crimson-desert"}]});
    let mut body = turn("search the web for realistic games", &["web_search"]);
    let messages = body["messages"].as_array_mut().unwrap();
    messages.push(calls("web_search", json!({})));
    messages.push(json!({"role": "tool", "tool_call_id": "c1", "content": page.to_string()}));
    let names = HashSet::from(["web_search".to_owned()]);
    let app = model.app();
    let (message, usage) = ctx::scope(client_tools_loop(&app, &body, &names, "chat"))
        .await
        .unwrap();
    assert_eq!(message, json!({"content": true_text}));
    assert_eq!(usage["total_tokens"], 65);
    let asked = model.asked();
    assert_eq!(
        (asked.len(), asked[1].get("tools"), &asked[1]["temperature"]),
        (2, None, &json!(0.0))
    );
    let lead = asked[0]["messages"][0]["content"].as_str().unwrap();
    assert!(lead.ends_with(SYNTHESIS_RULE), "{lead}");
}

#[tokio::test]
async fn the_vision_model_sees_remote_pictures_inline_and_its_failure_is_said() {
    let stream = "data: {\"x\": \"\u{e9}\"}\n\ndata: [DONE]\n\n".to_owned();
    let model = Model::start(vec![
        (200, r#"{"seen": true}"#.into()),
        (200, stream.clone()),
        (200, "{\"error\": \"Failed to load model\"}".into()),
        (503, "down".into()),
    ])
    .await;
    let app = model.app();
    let body = |path: &str| {
        let url = format!("{}/{path}", model.at);
        json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": url}}]}]})
    };
    let ask = |path: &str, streaming: bool| {
        let (app, body) = (app.clone(), body(path));
        ctx::scope(
            async move { read(vision_complete(&app, &body, streaming, "chat", "m").await).await },
        )
    };
    assert_eq!(
        ask("moving.gif", false).await,
        (200, r#"{"seen":true}"#.into())
    );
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

    assert_eq!(ask("moving.gif", true).await, (200, stream));
    assert!(ask("moving.gif", false)
        .await
        .1
        .contains("vision model isn't loaded"));
    assert!(ask("moving.gif", true)
        .await
        .1
        .contains("vision model isn't loaded"));
    let count = model.asked().len();
    assert!(ask("page", false)
        .await
        .1
        .contains("I couldn't open that image"));
    assert_eq!(model.asked().len(), count);
}

#[test]
fn a_character_split_between_two_pieces_is_kept_whole() {
    let mut held = vec![b'a', 0xc3];
    assert_eq!(take_text(&mut held), "a");
    held.push(0xa9);
    assert_eq!((take_text(&mut held).as_str(), held.len()), ("\u{e9}", 0));
    held.extend([0xff, b'b']);
    assert_eq!(take_text(&mut held), "\u{fffd}b");
}

#[test]
fn date_tokens_and_tool_choice_are_read_as_python_reads_them() {
    let now = Local::now();
    let day = now.format("%Y-%m-%d").to_string();
    assert_eq!(
        fill_date_tokens("on {{CURRENT_DATE}}".into(), &now),
        format!("on {day}")
    );
    assert!(clock_line(&now).contains(&format!("; year={}. Use {day} ", now.year())));
    let mut body = turn("x", &["f"]);
    assert!(has_client_tools(&body));
    body["tool_choice"] = " None ".into();
    assert!(!has_client_tools(&body));
    assert!(!has_client_tools(&json!({"tools": []})));
    assert!(vision_backend_failed(
        200,
        "upstream command Exited Prematurely"
    ));
    assert!(vision_backend_failed(503, "") && !vision_backend_failed(200, "a cat on a mat"));
    assert_eq!(splitlines("a\r\nb\n\nc\u{2028}"), ["a", "b", "", "c"]);
}

#[tokio::test]
async fn an_unavailable_vision_model_answers_like_any_completion() {
    let reply = message_response(UNAVAILABLE, false, "c1", "m");
    let body = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    let start = r#"{"id":"c1","object":"chat.completion","created":"#;
    assert!(body.starts_with(start), "{body}");
    let end = format!(
        r#","model":"m","choices":[{{"index":0,"message":{{"role":"assistant","content":"{UNAVAILABLE}"}},"finish_reason":"stop"}}]}}"#
    );
    assert!(body.ends_with(&end), "{body}");
}
