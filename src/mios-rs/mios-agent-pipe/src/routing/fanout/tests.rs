// AI-hint: Tests of the mesh council and of turns with client tools, against loopback model servers.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/fanout.rs, usr/lib/mios/agent-pipe/test_mios_fanout.py
use super::*;
use axum::{body::Body, extract::State, routing::post, Router};
use std::collections::VecDeque;

/// A loopback model server: what it was asked, and the replies the tool model has left.
#[derive(Default)]
struct Model {
    asked: Mutex<Vec<Value>>,
    replies: Mutex<VecDeque<(u16, String)>>,
}

fn sse(deltas: &[Value], finish: &str) -> String {
    let mut out: String = deltas
        .iter()
        .map(|delta| frame(&json!({"choices": [{"index": 0, "delta": delta}]})))
        .collect();
    out += &frame(&json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]}));
    out + sse_done()
}

async fn reply(State(state): State<Arc<Model>>, Json(body): Json<Value>) -> Response {
    state.asked.lock().unwrap().push(body.clone());
    let words = |words: Vec<(&'static str, &'static str, u64)>, end: String| {
        let said = stream::iter(words).then(|(channel, text, pause)| async move {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            frame(&json!({"choices": [{"index": 0, "delta": {channel: text}}]}))
        });
        let all = said.chain(stream::iter([end])).map(Ok::<_, String>);
        Response::new(Body::from_stream(all))
    };
    match body["model"].as_str().unwrap() {
        "good" => words(
            vec![("reasoning_content", "why ", 0), ("content", "fact.", 0)],
            sse(&[], "stop"),
        ),
        "talker" => {
            let mut said = vec![("reasoning_content", "on ", 100); 6];
            said.push(("content", "fact.", 0));
            words(said, sse(&[], "stop"))
        }
        "endless" => words(vec![("reasoning_content", "more ", 50); 200], String::new()),
        "broken" => words(vec![("content", "half", 0)], String::new()),
        "silent" => std::future::pending().await,
        _ => {
            let (status, text) = state.replies.lock().unwrap().pop_front().unwrap();
            (axum::http::StatusCode::from_u16(status).unwrap(), text).into_response()
        }
    }
}

async fn serve(replies: &[(u16, String)]) -> (String, Arc<Model>) {
    let state = Arc::new(Model::default());
    state
        .replies
        .lock()
        .unwrap()
        .extend(replies.iter().cloned());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/chat/completions", post(reply))
        .with_state(state.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (url, state)
}

fn council_toml(timeout: f64, settle: f64, quiet: f64, talk: f64) -> String {
    format!(
        "[dispatch]\ncouncil_max = 0\ncouncil_beside_answer = true\ncouncil_review_timeout_s = {timeout}\n\
         council_settle_s = {settle}\ncouncil_quiet_s = {quiet}\ncouncil_talk_max_s = {talk}\n\
         council_review_max_tokens = 64\ncouncil_thinking_max_tokens = 100\n"
    )
}

/// An App whose live lanes are these models, each on its own server.
async fn mesh(toml: &str, models: &[&str]) -> Arc<App> {
    let app = App::for_test(toml, &[]);
    for model in models {
        let (url, _) = serve(&[]).await;
        let cfg = json!({"endpoint": url, "model": model, "lane": "gpu", "sub_lane": model});
        app.part::<AgentRegistry>()
            .insert(&format!("node:{model}"), cfg);
    }
    app
}

/// Runs a council; returns (agent, kind, text or error) of every event and how long it took.
async fn events(app: &Arc<App>, answered: bool) -> (Vec<(String, String, String)>, f64) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let (tell, watch_answer) = watch::channel(answered);
    let turn = CouncilTurn {
        emit: Emit::Events(Arc::new(move |event| {
            let part = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
            let said = part("text") + &part("error");
            sink.lock()
                .unwrap()
                .push((part("agent"), part("kind"), said));
            Box::pin(ready(()))
        })),
        turn_id: "t".into(),
        caller_template: None,
        followup: false,
        answered: Some(watch_answer),
        writer: Some(("http://127.0.0.1:1/v1".into(), "writer".into())),
    };
    let start = Instant::now();
    tools_council(app, &json!([{"role": "user", "content": "q"}]), turn).await;
    drop(tell);
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    (seen, start.elapsed().as_secs_f64())
}

fn of<'a>(seen: &'a [(String, String, String)], agent: &str) -> Vec<(&'a str, &'a str)> {
    seen.iter()
        .filter(|(name, ..)| name == agent)
        .map(|(_, kind, said)| (kind.as_str(), said.as_str()))
        .collect()
}

#[test]
fn lanes_are_compared_and_chosen_as_python_does() {
    for (written, key) in [
        (" http://127.0.0.1:3/v1/ ", "http://localhost:3"),
        ("HTTP://Peer:1/v1", "http://peer:1"),
        ("http://peer:1/", "http://peer:1"),
        ("", ""),
    ] {
        assert_eq!(ep_key(written), key);
    }
    assert!(text_capable(&json!({"kind": "local-http"})) && text_capable(&json!({})));
    assert!(!text_capable(
        &json!({"model_kind": "Embedding", "kind": "chat"})
    ));
    assert!(opted_out(&json!({"fanout": false})) && opted_out(&json!({"fanout": "No"})));
    assert!(!opted_out(&json!({"fanout": true})) && !opted_out(&json!({})));
    let on = |toml: &str, env: &[(&str, &str)]| {
        App::for_test(toml, env).part::<Settings>().council_default
    };
    assert!(on("", &[]) && !on("[dispatch]\ncouncil_default = false", &[]));
    assert!(!on("", &[("MIOS_COUNCIL_DEFAULT", "No")]));
}

#[test]
fn a_first_leg_with_plain_tools_gets_a_council() {
    let app = App::for_test("", &[]);
    let body = |extra: Value| {
        let mut body = json!({"messages": [{"role": "user", "content": "q"}],
            "tools": [{"type": "function", "function": {"name": "f"}}]});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        council_applies(&app, &body)
    };
    assert!(body(json!({})) && body(json!({"tool_choice": "auto"})));
    assert!(!body(json!({"tool_choice": " None "})));
    assert!(!body(json!({"tools": [{"type": "namespace"}]})));
    assert!(!body(
        json!({"messages": [{"role": "assistant", "content": "x"}]})
    ));
}

#[test]
fn a_lane_that_thinks_gets_room_for_it() {
    let limits = CouncilLimits {
        review_timeout_s: 1.0,
        review_max_tokens: 64,
        settle_s: 0.0,
        thinking_max_tokens: 100,
        quiet_s: 0.0,
        talk_max_s: 0.0,
    };
    let turn = CouncilTurn {
        emit: Emit::Text(Arc::new(|_| {})),
        turn_id: String::new(),
        caller_template: None,
        followup: false,
        answered: None,
        writer: None,
    };
    let prompt = [json!({"role": "user", "content": "q"})];
    let lookup = json!({"type": "function", "function": {"name": "web_search"}});
    let plain = council_payload(&json!({"model": "m"}), &prompt, &[], &limits, &turn);
    assert_eq!(
        plain,
        json!({"model": "m", "messages": prompt, "max_tokens": 164, "stream": true, "tool_choice": "none",
            "store": false, "chat_template_kwargs": {}})
    );
    let cfg = json!({"model": "m", "chat_template_kwargs": {"enable_thinking": false}});
    let quiet = council_payload(&cfg, &prompt, std::slice::from_ref(&lookup), &limits, &turn);
    assert_eq!(quiet["max_tokens"], 64);
    assert_eq!(
        (
            &quiet["tools"],
            &quiet["tool_choice"],
            &quiet["_keep_thinking"]
        ),
        (&json!([lookup]), &json!("auto"), &json!(true))
    );
}

#[tokio::test]
async fn a_failure_is_the_last_item_of_a_stream() {
    let frames = fallible(|out| async move {
        out.send("a").await;
        Err("gone".to_owned())
    });
    assert_eq!(
        frames.collect::<Vec<_>>().await,
        [Ok("a".into()), Err("gone".into())]
    );
    let frames = fallible(|out| async move {
        out.send("a").await;
        Ok(())
    });
    assert_eq!(frames.collect::<Vec<_>>().await, [Ok("a".to_owned())]);
}

#[tokio::test]
async fn members_are_live_text_models_once_each() {
    let app = App::for_test("[dispatch]\ncouncil_max = 2", &[]);
    let registry = app.part::<AgentRegistry>();
    for (name, port, model, extra) in [
        ("node:b", 1, "m", json!({})),
        ("node:a", 1, "n", json!({})),
        ("node:same", 1, "m", json!({})),
        ("node:c", 2, "m", json!({})),
        ("node:off", 3, "m", json!({"fanout": false})),
        ("node:embed", 4, "m", json!({"model_kind": "embedding"})),
        ("node:down", 5, "m", json!({})),
        ("agent", 6, "m", json!({})),
    ] {
        let mut cfg = json!({"endpoint": format!("http://127.0.0.1:{port}/v1"), "model": model, "lane": "gpu"});
        cfg.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        registry.insert(name, cfg);
    }
    let mut live: HashSet<String> = registry.all().keys().cloned().collect();
    live.remove("node:down");
    let names = |port: u16, whole| {
        let writer = (format!("http://localhost:{port}/v1"), "m".to_owned());
        let members = council_members(&app, &live, &writer, whole);
        members
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(9, false), ["node:a", "node:b"]);
    assert_eq!(names(1, false), ["node:a", "node:c"]);
    assert_eq!(names(1, true), ["node:c"]);
}

#[tokio::test]
async fn every_member_is_closed_with_its_reason() {
    let app = mesh(
        &council_toml(0.5, 0.3, 0.0, 0.0),
        &["good", "silent", "broken"],
    )
    .await;
    let (seen, took) = events(&app, false).await;
    assert_eq!(
        of(&seen, "node:good"),
        [
            ("start", ""),
            ("reasoning", "why "),
            ("content", "fact."),
            ("done", "")
        ]
    );
    assert_eq!(
        of(&seen, "node:silent").last(),
        Some(&("error", "council_timeout"))
    );
    assert_eq!(of(&seen, "node:broken")[1], ("content", "half"));
    assert_eq!(of(&seen, "node:broken").last().unwrap().0, "error");
    assert!((0.4..0.8).contains(&took), "{took}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn lanes_that_share_a_permit_are_asked_in_the_order_of_their_names() {
    let toml = council_toml(5.0, 5.0, 0.0, 0.0) + "lane_concurrency = 1\n";
    let app = mesh(&toml, &["good", "talker", "broken"]).await;
    // The council itself must run on the worker: there the newest task would run first.
    let seen = tokio::spawn(async move { events(&app, false).await.0 });
    let seen = seen.await.unwrap();
    let started = seen.iter().filter(|(_, kind, _)| kind == "start");
    let started: Vec<&str> = started.map(|(name, ..)| name.as_str()).collect();
    assert_eq!(started, ["node:broken", "node:good", "node:talker"]);
}

#[tokio::test]
async fn a_lane_that_talks_is_not_cut_off_but_a_silent_one_is() {
    let app = mesh(&council_toml(0.5, 0.1, 0.25, 5.0), &["talker", "silent"]).await;
    let (seen, took) = events(&app, false).await;
    assert_eq!(
        of(&seen, "node:talker")
            .iter()
            .filter(|(kind, _)| *kind == "reasoning")
            .count(),
        6
    );
    assert_eq!(of(&seen, "node:talker").last(), Some(&("done", "")));
    assert_eq!(
        of(&seen, "node:silent").last(),
        Some(&("error", "council_timeout"))
    );
    assert!(took < 1.5, "{took}");

    // Its time ends at council_talk_max_s all the same.
    let app = mesh(&council_toml(0.5, 0.1, 0.25, 0.8), &["endless"]).await;
    let (seen, took) = events(&app, false).await;
    assert_eq!(
        of(&seen, "node:endless").last(),
        Some(&("error", "council_timeout"))
    );
    assert!((0.7..1.5).contains(&took), "{took}");
}

#[tokio::test]
async fn nobody_waits_for_a_silent_lane_once_the_answer_is_there() {
    let app = mesh(&council_toml(10.0, 0.2, 0.0, 0.0), &["silent"]).await;
    let (seen, took) = events(&app, true).await;
    assert_eq!(
        of(&seen, "node:silent").last(),
        Some(&("error", "council_timeout"))
    );
    assert!((0.1..2.0).contains(&took), "{took}");
    // Without a lane to ask, or without a question, there is no council.
    assert!(events(&mesh("", &[]).await, false).await.0.is_empty());
}

/// The tool backend's stream for `body` with these replies, and what the backend was asked.
async fn answer(
    replies: &[(u16, String)],
    body: Value,
) -> (Vec<Result<String, String>>, Vec<Value>) {
    let (url, server) = serve(replies).await;
    let app = App::for_test("[agent_pipe]\nmax_consecutive_failures = 3", &[]);
    let frames = fallible(move |out| async move {
        let reply = Reply {
            app: &app,
            chat_id: "c",
            model: "MiOS AI",
            out: &out,
            first_word: Duration::from_secs(5),
        };
        reply.run(&body, (url, "tool-model".into())).await
    });
    let frames = frames.collect().await;
    let asked = server.asked.lock().unwrap().clone();
    (frames, asked)
}

fn search(query: &str) -> (u16, String) {
    let call = json!({"index": 0, "id": "s", "type": "function",
        "function": {"name": "web_search", "arguments": format!("{{\"query\": \"{query}\"}}")}});
    (200, sse(&[json!({"tool_calls": [call]})], "tool_calls"))
}

/// A question whose search for "old" has failed.
fn failed_body() -> Value {
    json!({"messages": [
        {"role": "user", "content": "Hello"},
        {"role": "assistant", "tool_calls": [{"id": "1", "type": "function",
            "function": {"name": "web_search", "arguments": "{\"query\":\"old\"}"}}]},
        {"role": "tool", "tool_call_id": "1", "name": "web_search", "content": "{\"success\":false}"}],
        "tools": [{"type": "function", "function": {"name": "web_search"}}], "num_ctx": 1})
}

fn joined(frames: &[Result<String, String>]) -> String {
    frames.iter().filter_map(|f| f.as_deref().ok()).collect()
}

#[tokio::test]
async fn a_repeated_failed_call_gets_one_attempt_without_tools() {
    let text = (200, sse(&[json!({"content": "Hello friend!"})], "stop"));
    let (frames, asked) = answer(&[search("old"), text], failed_body()).await;
    let out = joined(&frames);
    assert!(
        out.contains("Hello friend!") && !out.contains("\"tool_calls\""),
        "{out}"
    );
    assert!(out.contains("repeated_tool_blocked") && out.ends_with("data: [DONE]\n\n"));
    assert_eq!(asked.len(), 2);
    // The context budget drops an empty tool list with its choice; the order to answer without tools goes
    // to the system messages, before the question.
    assert!(asked[1].get("tools").is_none() && asked[1].get("tool_choice").is_none());
    let order = &asked[1]["messages"][1];
    assert_eq!(order["role"], "system");
    assert!(
        py::str(&order["content"]).starts_with(
            "A repeated failed or unavailable tool call was blocked before execution."
        ),
        "{order}"
    );
    assert_eq!(
        asked[1]["messages"][2],
        json!({"role": "user", "content": "Hello"})
    );
    assert!(asked[0].get("num_ctx").is_none() && asked[0]["parallel_tool_calls"] == false);

    let (frames, asked) = answer(&[search("old"), search("old")], failed_body()).await;
    assert_eq!(asked.len(), 2);
    assert!(joined(&frames).contains("blocked before execution"));

    let (frames, _) = answer(&[search("new")], failed_body()).await;
    let out = joined(&frames);
    assert!(
        out.contains(r#""arguments": "{\"query\": \"new\"}"}, "index": 0}"#),
        "{out}"
    );
    assert!(out.contains(r#""finish_reason": "tool_calls""#));
}

#[tokio::test]
async fn a_context_overflow_is_repaired_once_and_a_broken_stream_never_replayed() {
    let overflow = json!({"error": {"message":
        "request (25892 tokens) exceeds the available context size (24576 tokens)"}});
    let overflow = (400, overflow.to_string());
    let text = (200, sse(&[json!({"content": "Opened."})], "stop"));
    let (frames, asked) = answer(&[overflow.clone(), text], failed_body()).await;
    assert!(joined(&frames).contains("Opened.") && joined(&frames).contains("context_overflow"));
    assert_eq!(asked.len(), 2);
    let (frames, asked) = answer(&[overflow.clone(), overflow], failed_body()).await;
    assert_eq!(
        (frames.last(), asked.len()),
        (Some(&Err("upstream_incomplete".into())), 2)
    );

    let half = frame(&json!({"choices": [{"index": 0, "delta": {"content": "half"}}]}));
    let (frames, asked) = answer(&[(200, half)], failed_body()).await;
    assert_eq!(
        (frames.last(), asked.len()),
        (Some(&Err("upstream_incomplete".into())), 1)
    );
    assert!(!joined(&frames).contains("[DONE]"));

    let (frames, _) = answer(&[(200, sse(&[], "stop"))], failed_body()).await;
    assert_eq!(frames.last(), Some(&Err("empty_final".into())));
}
