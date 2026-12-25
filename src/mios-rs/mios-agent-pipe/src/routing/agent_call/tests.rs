// AI-hint: Tests of agent calls against loopback model servers: failover, sharing, budgets, streaming, KV slots and slicing.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs

use super::{kv::*, *};
use crate::server::registries::ConvKey;
use axum::{body::Body, extract::Request, response::Response, Router};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// `METHOD /path?query`, headers and body.
type Asked = (String, HashMap<String, String>, String);

/// What a server was asked, and what it answers to each completion in turn.
#[derive(Default)]
struct Script {
    asked: Mutex<Vec<Asked>>,
    replies: Mutex<VecDeque<(u16, String)>>,
    /// Completions wait for a permit here when set.
    hold: Option<Arc<tokio::sync::Semaphore>>,
    gone: AtomicBool,
}

impl Script {
    fn new(replies: &[(u16, &str)]) -> Script {
        Script {
            replies: Mutex::new(replies.iter().map(|(s, b)| (*s, b.to_string())).collect()),
            ..Script::default()
        }
    }

    async fn serve(self) -> (Arc<Script>, String) {
        let script = Arc::new(self);
        let shared = script.clone();
        let app = Router::new().fallback(move |request: Request| answer(shared.clone(), request));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (script, at)
    }

    fn lines(&self) -> Vec<String> {
        lock(&self.asked)
            .iter()
            .map(|asked| asked.0.clone())
            .collect()
    }

    fn bodies(&self) -> Vec<Value> {
        lock(&self.asked)
            .iter()
            .filter(|asked| asked.0.ends_with("/chat/completions"))
            .map(|asked| serde_json::from_str(&asked.2).unwrap())
            .collect()
    }
}

async fn answer(script: Arc<Script>, request: Request) -> Response {
    struct Gone(Arc<Script>, bool);
    impl Drop for Gone {
        fn drop(&mut self) {
            self.0.gone.fetch_or(!self.1, Ordering::SeqCst);
        }
    }
    let line = format!("{} {}", request.method(), request.uri());
    let headers = request
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()))
        .collect();
    let body = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    lock(&script.asked).push((line.clone(), headers, body));
    let (status, reply) = if line.ends_with("/chat/completions") {
        if let Some(hold) = &script.hold {
            let mut open = Gone(script.clone(), false);
            hold.acquire().await.unwrap().forget();
            open.1 = true;
        }
        lock(&script.replies)
            .pop_front()
            .unwrap_or((500, String::new()))
    } else if line.starts_with("GET") {
        (200, r#"[{"id": 0}]"#.to_owned())
    } else {
        (200, "{}".to_owned())
    };
    if status == 0 {
        // The connection breaks in the middle of the answer.
        let cut = Err::<String, _>(std::io::Error::other("cut"));
        return Response::new(Body::from_stream(futures_util::stream::iter([cut])));
    }
    Response::builder()
        .status(status)
        .body(Body::from(reply))
        .unwrap()
}

async fn until(done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .unwrap();
}

const DONE: &str = r#"{"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}"#;
const PLAIN: &str = "[dispatch]\nkv_paging_enable = false\n";

fn request() -> Value {
    json!({"messages": [{"role": "user", "content": "h\u{e9}"}], "max_tokens": 8})
}

#[tokio::test]
async fn a_call_forwards_the_request_without_private_fields_or_leave_to_write() {
    // A server written in Python may say NaN.
    let reply = "{\"ms\":NaN,\"choices\":[{\"message\":{\"content\":\"> build \u{b7} coder\\n<think>x</think>the real answer\"}}]}";
    let (server, at) = Script::new(&[(200, reply)]).serve().await;
    let app = App::for_test(&format!("{PLAIN}llm_num_predict_cap = 77\n"), &[]);
    let cfg = json!({"endpoint": at, "model": "m"});
    let body = json!({"messages": [{"role": "user", "content": "h\u{e9}"}], "options": {}, "think": true,
            "_allow_write": true, "num_ctx": 1, "temperature": 0.5});
    let headers = [("x-mios-read-only".to_owned(), "0".to_owned())];
    let answer = call_agent_complete(&app, "helper", &cfg, &body, &headers, true).await;
    assert_eq!(answer.unwrap(), ("helper".into(), "the real answer".into()));
    let asked = lock(&server.asked);
    assert_eq!(asked[0].0, "POST /v1/chat/completions");
    assert_eq!(asked[0].1["x-mios-read-only"], "1");
    // The order the Python writes them in, but for `priority`.
    assert!(
            asked[0].2.starts_with(
                r#"{"messages": [{"role": "user", "content": "h\u00e9"}], "temperature": 0.5, "stream": false, "max_tokens": 77, "chat_template_kwargs": {"enable_thinking": false}"#
            ),
            "{}",
            asked[0].2
        );
    assert!(asked[0].2.contains(r#""model": "m""#));
}

#[tokio::test]
async fn a_failed_or_unfinished_answer_goes_to_the_next_agent() {
    let cut = r#"{"choices":[{"message":{"content":"cut"},"finish_reason":"length"}]}"#;
    let calls = r#"{"choices":[{"message":{"tool_calls":[{"id":"1"}]},"finish_reason":"stop"}]}"#;
    let bad = [
        (500, "{}"),
        (200, cut),
        (200, calls),
        (200, r#"{"choices":[null]}"#),
    ];
    let (server, at) = Script::new(&bad).serve().await;
    let (_, spare) = Script::new(&[(200, DONE)]).serve().await;
    let app = App::for_test(PLAIN, &[]);
    let agents = app.part::<AgentRegistry>();
    for name in ["b", "c", "d"] {
        agents.insert(name, json!({"endpoint": at, "model": name}));
    }
    agents.insert("spare", json!({"endpoint": spare, "model": "s"}));
    let cfg = json!({"endpoint": at, "model": "a", "health_gate": true,
            "failover_agents": ["unknown", "b", "c", "d", "spare"]});
    let answer = call_agent_complete(&app, "a", &cfg, &request(), &[], true).await;
    assert_eq!(answer.unwrap(), ("spare".into(), "done".into()));
    assert_eq!(server.bodies().len(), 4);
    // Only a transport failure or an unreadable reply takes an agent out of routing.
    let live = app.part::<NodeLive>();
    assert!(live.get("a").is_none());
    let gone = json!({"endpoint": "http://127.0.0.1:1/v1", "model": "a", "health_gate": true});
    let answer = call_agent_complete(&app, "a", &gone, &request(), &[], true).await;
    assert_eq!(answer.unwrap(), ("a".into(), String::new()));
    assert!(!live.get("a").unwrap().1);
}

#[tokio::test]
async fn a_limited_caller_never_reaches_hermes_and_the_others_hear_of_the_limit() {
    for (without, others, hermes_asked) in [
        (None, None, 2),
        (Some(""), None, 2),
        (Some("desktop"), Some("desktop"), 0),
    ] {
        let (hermes, hermes_at) = Script::new(&[]).serve().await;
        let (other, other_at) = Script::new(&[]).serve().await;
        let app = App::for_test(PLAIN, &[("MIOS_AGENTS_HERMES_ENDPOINT", &hermes_at)]);
        let hermes_cfg = json!({"endpoint": hermes_at, "model": "h"});
        app.part::<AgentRegistry>()
            .insert("hermes", hermes_cfg.clone());
        let cfg = json!({"endpoint": other_at, "model": "m", "failover_agents": ["hermes"]});
        ctx::scope(async {
            without.map(|without| ctx::set(Without(without.into())));
            // As the stand-in of an agent that failed, then asked for itself.
            let _ = call_agent_complete(&app, "secondary", &cfg, &request(), &[], true).await;
            let q: Arc<dyn StreamSink> = Arc::new(Seen(Mutex::default()));
            call_agent_stream_inner(&app, "hermes", &hermes_cfg, &request(), &[], q, true).await;
        })
        .await;
        assert_eq!(hermes.lines().len(), hermes_asked, "{without:?}");
        let asked = lock(&other.asked);
        assert_eq!(asked.len(), 1, "{without:?}");
        let told = asked[0].1.get("mios-without").map(String::as_str);
        assert_eq!(told, others, "{without:?}");
    }
}

#[tokio::test]
async fn equal_calls_share_one_request_that_ends_with_its_last_caller() {
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    let mut script = Script::new(&[(200, DONE), (200, DONE)]);
    script.hold = Some(hold.clone());
    let (server, at) = script.serve().await;
    let app = App::for_test(PLAIN, &[]);
    let start = |app: &Arc<App>| {
        let (app, cfg) = (app.clone(), json!({"endpoint": at, "model": "m"}));
        ctx::spawn(async move { call_agent_complete(&app, "a", &cfg, &request(), &[], true).await })
    };
    let subscribers = |app: &Arc<App>| {
        let calls = app.part::<Calls>();
        let calls = lock(&calls.in_flight);
        calls.values().map(|call| call.subscribers).sum::<usize>()
    };
    let (first, second) = (start(&app), start(&app));
    until(|| subscribers(&app) == 2).await;
    first.abort();
    until(|| subscribers(&app) == 1).await;
    hold.add_permits(1);
    assert_eq!(second.await.unwrap().unwrap().1, "done");
    assert_eq!((server.lines().len(), subscribers(&app)), (1, 0));

    let only = start(&app);
    until(|| server.lines().len() == 2).await;
    assert!(!server.gone.load(Ordering::SeqCst));
    only.abort();
    until(|| subscribers(&app) == 0).await;
    until(|| server.gone.load(Ordering::SeqCst)).await;
    hold.add_permits(1);
    assert_eq!(start(&app).await.unwrap().unwrap().1, "done");
}

#[tokio::test]
async fn nesting_and_spent_budgets_are_limited() {
    let (server, at) = Script::new(&[(200, DONE), (200, DONE), (200, DONE)])
        .serve()
        .await;
    let toml = format!("{PLAIN}[budget]\nmax_dispatch_depth = 1\nconversation_token_ceil = 1\nautonomous_token_ceil = 1\n");
    let app = App::for_test(&toml, &[]);
    let cfg = json!({"endpoint": at, "model": "m"});
    let turns: Vec<Value> = (0..7)
        .map(|n| json!({"role": if n == 1 { "system" } else { "user" }, "content": n.to_string()}))
        .collect();
    let body = json!({"messages": turns, "max_tokens": 8});
    ctx::scope(async {
        ctx::set(CallDepth(1));
        let refused = call_agent_complete(&app, "a", &cfg, &body, &[], true).await;
        assert_eq!(refused.unwrap_err(), "Max dispatch depth exceeded (1/1)");
        ctx::set(CallDepth(0));
        for _ in 0..2 {
            call_agent_complete(&app, "a", &cfg, &body, &[], true)
                .await
                .unwrap();
        }
        // Another conversation, but the same schedule pays.
        ctx::set(ConvKey(String::new()));
        ctx::set(Autonomous(true));
        app.part::<Calls>().autonomous.add("nightly", 2);
        ctx::set(AutonomousSource(Some("nightly".into())));
        call_agent_complete(&app, "a", &cfg, &body, &[], true)
            .await
            .unwrap();
    })
    .await;
    let sent: Vec<String> = server
        .bodies()
        .iter()
        .map(|body| {
            list(&body["messages"])
                .iter()
                .map(|m| py::str(&m["content"]))
                .collect()
        })
        .collect();
    assert_eq!(sent, ["0123456", "13456", "13456"]);
}

struct Seen(Mutex<Vec<StreamEvent>>);
impl StreamSink for Seen {
    fn put<'a>(&'a self, event: StreamEvent) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.put_nowait(event) })
    }
    fn put_nowait(&self, event: StreamEvent) {
        lock(&self.0).push(event);
    }
}

#[tokio::test]
async fn a_streamed_call_reports_its_pieces_and_its_end() {
    let sse = [
        r#"{"choices":[{"delta":{"content":"Hello"}}]}"#,
        r#"{"choices":[{"delta":{"reasoning_content":" pondering"}}]}"#,
        r#"{"choices":[{"delta":{"content":" <think>x</think>world"}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "[DONE]",
    ]
    .map(|data| format!("data: {data}\n\n"))
    .concat();
    let (server, at) = Script::new(&[(200, &sse), (500, "secret")]).serve().await;
    let app = App::for_test(PLAIN, &[]);
    let cfg = json!({"endpoint": at, "model": "m", "lane": "gpu"});
    let run = || async {
        let seen = Arc::new(Seen(Mutex::default()));
        let answer =
            call_agent_stream_inner(&app, "s", &cfg, &request(), &[], seen.clone(), true).await;
        let events = lock(&seen.0)
            .iter()
            .map(|e| (e.tag, e.data["kind"].clone(), e.data["lane"].clone()))
            .collect::<Vec<_>>();
        let last = lock(&seen.0).last().unwrap().data.clone();
        (answer, events, last)
    };
    let (answer, events, last) = run().await;
    assert_eq!(answer, ("s".into(), "Hello world".into()));
    use StreamTag::{End, Fragment, Start};
    let kinds: Vec<_> = events
        .iter()
        .map(|e| (e.0, e.1.as_str().unwrap()))
        .collect();
    assert_eq!(
        kinds,
        [
            (Start, "start"),
            (Fragment, "content"),
            (Fragment, "reasoning"),
            (Fragment, "content"),
            (End, "done")
        ]
    );
    assert!(events.iter().all(|event| event.2 == "gpu"));
    assert_eq!(last["finish_reason"], "stop");
    let sent = &server.bodies()[0];
    assert_eq!(
        (&sent["stream"], &sent["max_tokens"]),
        (&json!(true), &json!(8))
    );
    assert_eq!(
        sent["chat_template_kwargs"],
        json!({"enable_thinking": true})
    );

    let (answer, events, last) = run().await;
    assert_eq!(answer, ("s".into(), String::new()));
    assert_eq!(events.len(), 2);
    let told =
        json!({"kind": "error", "model": "m", "error": "upstream_http_error", "lane": "gpu"});
    assert_eq!(last, told);
}

#[tokio::test]
async fn a_conversation_is_paged_into_its_slot_and_saved_after_success_only() {
    let (server, at) = Script::new(&[(200, DONE), (200, DONE), (0, ""), (200, "x")])
        .serve()
        .await;
    let app = App::for_test("", &[]);
    let cfg = json!({"endpoint": at, "model": "gemma:2b", "api": "llamacpp"});
    for conv in ["one", "two", "one", "one"] {
        ctx::scope(async {
            ctx::set(ConvKey(conv.into()));
            call_agent_complete(&app, "a", &cfg, &request(), &[], true)
                .await
                .unwrap();
        })
        .await;
    }
    const SLOT: &str = "POST /upstream/gemma:2b/slots/0?action=";
    const ASK: &str = "POST /v1/chat/completions";
    assert_eq!(
        server.lines(),
        [
            "GET /upstream/gemma:2b/slots".to_owned(),
            ASK.into(),
            format!("{SLOT}save"),
            // "two" was never saved, so it is not restored
            format!("{SLOT}save"),
            ASK.into(),
            format!("{SLOT}save"),
            format!("{SLOT}save"),
            format!("{SLOT}restore&swa_full=true&--swa-full=true"),
            // the answer broke off, so nothing is saved
            ASK.into(),
            // an unreadable answer still leaves the slot in order
            ASK.into(),
            format!("{SLOT}save"),
        ]
    );
    assert_eq!(
        lock(&server.asked)[7].2,
        json!({"filename": "mios-kv-one.bin", "swa_full": true, "--swa-full": true}).to_string()
    );
    let residents = app.part::<KvResident>();
    assert_eq!(
        (residents.slots(), residents.conversations()),
        (1, vec!["one".to_owned()])
    );
}

#[tokio::test]
async fn a_parallel_node_starts_from_a_copy_of_its_parents_slot() {
    let (server, at) = Script::new(&[(200, DONE)]).serve().await;
    let app = App::for_test("", &[("MIOS_KV_FORK", "1")]);
    let cfg = json!({"endpoint": at, "model": "", "api": "llamacpp"});
    ctx::scope(async {
        ctx::set(KvForkParent("chat".into()));
        call_agent_complete(&app, "node", &cfg, &request(), &[], true)
            .await
            .unwrap();
        assert_eq!(conv_key(), "default");
    })
    .await;
    let slots: Vec<_> = lock(&server.asked)
        .iter()
        .filter(|asked| asked.0.contains("action"))
        .map(|asked| {
            let body: Value = serde_json::from_str(&asked.2).unwrap();
            (asked.0[13..].to_owned(), py::str(&body["filename"]))
        })
        .collect();
    let child = "mios-kv-chat_fork_node.bin";
    assert_eq!(
        slots,
        [
            ("restore", "mios-kv-chat.bin"),
            ("save", child),
            ("save", child)
        ]
        .map(|(action, file)| (format!("?action={action}"), file.to_owned()))
    );
}

const SLICED: &str = "[dispatch]\nrr_enable = true\nrr_slice_tokens = 5\nrr_quantum_s = 0.001\nglobal_concurrency = 1\nendpoint_concurrency = 1\n";

#[tokio::test]
async fn a_sliced_answer_goes_on_from_what_it_has_and_falls_back_to_one_request() {
    let part = r#"{"choices":[{"message":{"content":"a"},"finish_reason":"length"}]}"#;
    let (server, at) = Script::new(&[(200, part), (500, ""), (200, DONE)])
        .serve()
        .await;
    let app = App::for_test(SLICED, &[]);
    let cfg = json!({"endpoint": at, "model": "m", "api": "llamacpp"});
    let answer = call_agent_complete(&app, "a", &cfg, &request(), &[], true).await;
    assert_eq!(answer.unwrap().1, "adone");
    let sent = server.bodies();
    let limits: Vec<_> = sent.iter().map(|body| body["max_tokens"].clone()).collect();
    assert_eq!(limits, [5, 3, 8]);
    assert_eq!(
        sent[1]["messages"][1],
        json!({"role": "assistant", "content": "a"})
    );
    assert_eq!(
        (&sent[2]["messages"], &sent[2]["id_slot"]),
        (&request()["messages"], &json!(0))
    );
}

#[tokio::test]
async fn a_sliced_answer_gives_way_without_keeping_the_endpoint() {
    let part = r#"{"choices":[{"message":{"content":"a"},"finish_reason":"length"}]}"#;
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    let mut script = Script::new(&[(200, part), (200, DONE)]);
    script.hold = Some(hold.clone());
    let (server, at) = script.serve().await;
    let app = App::for_test(SLICED, &[]);
    let cfg = json!({"endpoint": at, "model": "m", "api": "llamacpp"});
    let low = {
        let (app, cfg) = (app.clone(), cfg.clone());
        ctx::spawn(
            async move { call_agent_complete(&app, "low", &cfg, &request(), &[], true).await },
        )
    };
    until(|| !server.bodies().is_empty()).await;
    let gate = app.part::<PriorityGate>();
    let mut urgent = gate.acquire(100.0, None);
    assert!((&mut urgent).now_or_never().is_none());
    hold.add_permits(1);
    let limit = Duration::from_secs(5);
    let turn = tokio::time::timeout(limit, urgent).await.unwrap();
    assert_eq!(endpoint_sem(&app, &at).available(), 1);
    let scheduler = app.part::<PreemptScheduler>();
    assert_eq!(scheduler.stats()["suspended"], 1);
    drop(turn);
    hold.add_permits(1);
    let answer = tokio::time::timeout(limit, low).await.unwrap().unwrap();
    assert_eq!(answer.unwrap().1, "adone");
    assert_eq!(scheduler.stats()["suspended"], 0);
    let actions: Vec<_> = server
        .lines()
        .iter()
        .filter_map(|line| Some(line.split_once("action=")?.1.to_owned()))
        .collect();
    assert_eq!(actions, ["save", "restore"]);
}

#[tokio::test]
async fn a_tool_loop_answer_is_final_and_its_failure_goes_to_the_next_agent() {
    let raw = r#"{"choices":[{"message":{"content":"grounded"},"finish_reason":"stop"}]}"#;
    let (server, at) = Script::new(&[(200, raw), (500, "")]).serve().await;
    let (_, spare) = Script::new(&[(200, DONE)]).serve().await;
    let app = App::for_test(PLAIN, &[]);
    let next = json!({"endpoint": spare, "model": "s"});
    app.part::<AgentRegistry>().insert("spare", next);
    let cfg = json!({"endpoint": at, "model": "m", "failover_agents": ["spare"]});
    let mut body = request();
    body["tools"] = json!([{"type": "function", "function": {"name": "lookup", "parameters": {}}}]);
    for (name, text) in [("a", "grounded"), ("spare", "done")] {
        let answer = call_agent_complete(&app, "a", &cfg, &body, &[], true).await;
        assert_eq!(answer.unwrap(), (name.into(), text.into()));
    }
    let asked = lock(&server.asked);
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|asked| asked.1["x-mios-read-only"] == "1"));
}

#[tokio::test]
async fn a_heavy_call_is_admitted_as_a_light_one_when_the_card_is_full() {
    let bin = tempfile::tempdir().unwrap();
    card(bin.path(), "95, 100");
    let (server, at) = Script::new(&[(200, DONE)]).serve().await;
    let app = App::for_test(SLICED, &[("PATH", bin.path().to_str().unwrap())]);
    let cfg = json!({"endpoint": "http://127.0.0.1:1/v1", "model": "mios-heavy", "api": "llamacpp",
        "engines": {"cpu": {"endpoint": at, "model": "small", "api": "llamacpp"}}});
    let answer = call_agent_complete(&app, "a", &cfg, &request(), &[], true).await;
    assert_eq!(answer.unwrap().1, "done");
    assert_eq!(server.bodies()[0]["model"], "small");
}

/// A stand-in for the graphics card's tool.
fn card(bin: &Path, said: &str) {
    use std::os::unix::fs::PermissionsExt;
    let tool = bin.join("nvidia-smi");
    std::fs::write(&tool, format!("#!/bin/sh\nprintf '{said}'\n")).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn host_load_is_read_from_the_kernel_and_the_card() {
    let before = cpu_times("cpu  100 0 50 800 50 0 0 0 7 0\ncpu0 1\n");
    assert_eq!(before, Some((1000, 150)));
    assert_eq!(cpu_times("intr 1"), None);
    let bin = tempfile::tempdir().unwrap();
    let path = bin.path().to_str().unwrap();
    for (said, used) in [
        ("12000, 16000", 75.0),
        ("1, 2\n1, 2", 0.0),
        ("[N/A], 2", 0.0),
    ] {
        card(bin.path(), said);
        let app = App::for_test("", &[("PATH", path)]);
        assert_eq!(gpu_vram_usage(&app).await, used, "{said}");
    }
}

#[tokio::test]
async fn a_served_name_is_traced_to_its_model_family() {
    let map = "logToStdout: \"proxy\"\nmodels:\n  # note: x\n  \"lfm2:700m\":\n    aliases:\n      - qwen3:1.7b\n    cmd: >\n      /app/server --model /m/lfm2.gguf\n      # qwen in a command\n    ttl: 300\n\n  Micro:   # small\n    aliases: [\"Tiny\", mini]\n    cmd: serve /m/QWEN2.gguf\n  granite:\n    aliases:\n    - brain # main\n    cmd: |\n      serve\n        --model granite.gguf\ngroups:\n  all:\n    cmd: gemma\n";
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("map.yaml");
    std::fs::write(&file, map).unwrap();
    let app = App::for_test("", &[("MIOS_LLM_LIGHT_YAML", file.to_str().unwrap())]);
    let names = [
        "",
        "gemma9",
        "lfm2:700m",
        "TINY",
        "mini",
        "brain",
        "granite",
        "all",
    ];
    let mut found = Vec::new();
    for name in names {
        found.push(is_gemma_or_qwen(&app, name).await);
    }
    assert_eq!(found, [false, true, true, true, true, false, false, false]);
}
