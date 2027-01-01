// AI-hint: Tests of agent calls against loopback model servers: failover, sharing, budgets, streaming, KV slots and slicing.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs

use super::*;
use crate::{
    lifecycle::verity::POLISH_SYSTEM, scheduler::preempt::PreemptScheduler,
    server::registries::ConvKey, streaming::StreamTag::*,
};
use axum::{body::Body, extract::Request, response::Response, Router};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::{sync::Semaphore, time::timeout};

const SOON: Duration = Duration::from_secs(5);

/// `METHOD /path?query`, headers and body.
type Asked = (String, HashMap<String, String>, String);

/// What a server was asked, and what it answers to each completion in turn.
#[derive(Default)]
pub(crate) struct Script {
    asked: Mutex<Vec<Asked>>,
    replies: Mutex<VecDeque<(u16, String)>>,
    /// Requests whose line ends like this wait for a permit.
    hold: Option<(&'static str, Arc<Semaphore>)>,
    pub(crate) no_slots: bool,
    /// A caller left while its request waited.
    gone: AtomicBool,
}

impl Script {
    pub(crate) fn new(replies: &[(u16, &str)]) -> Script {
        Script {
            replies: Mutex::new(replies.iter().map(|(s, b)| (*s, b.to_string())).collect()),
            ..Script::default()
        }
    }

    fn held(replies: &[(u16, &str)], line: &'static str) -> (Script, Arc<Semaphore>) {
        let hold = Arc::new(Semaphore::new(0));
        let script = Script {
            hold: Some((line, hold.clone())),
            ..Script::new(replies)
        };
        (script, hold)
    }

    pub(crate) async fn serve(self) -> (Arc<Script>, String) {
        let script = Arc::new(self);
        let shared = script.clone();
        let app = Router::new().fallback(move |request: Request| answer(shared.clone(), request));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (script, at)
    }

    pub(crate) fn lines(&self) -> Vec<String> {
        lock(&self.asked)
            .iter()
            .map(|asked| asked.0.clone())
            .collect()
    }

    /// The bodies of the completions.
    pub(crate) fn bodies(&self) -> Vec<Value> {
        self.sent(ASK)
    }

    pub(crate) fn sent(&self, line: &str) -> Vec<Value> {
        lock(&self.asked)
            .iter()
            .filter(|asked| asked.0.contains(line))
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
    if let Some((_, hold)) = script
        .hold
        .as_ref()
        .filter(|(held, _)| line.ends_with(held))
    {
        let mut open = Gone(script.clone(), false);
        hold.acquire().await.unwrap().forget();
        open.1 = true;
    }
    let (status, reply) = if line == ASK {
        lock(&script.replies)
            .pop_front()
            .unwrap_or((500, String::new()))
    } else if script.no_slots {
        (404, String::new())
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

pub(crate) async fn until(label: &str, done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(SOON, wait).await.expect(label);
}

pub(crate) const ASK: &str = "POST /v1/chat/completions";
pub(crate) const DONE: &str =
    r#"{"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}"#;
const PLAIN: &str = "[dispatch]\nkv_paging_enable = false\n";
const SLICED: &str = "[dispatch]\nrr_enable = true\nrr_slice_tokens = 5\nrr_quantum_s = 0.001\nglobal_concurrency = 1\nendpoint_concurrency = 1\n";

pub(crate) fn request() -> Value {
    json!({"messages": [{"role": "user", "content": "h\u{e9}"}], "max_tokens": 8})
}

/// `table` with the keys of `more`; a null takes one away.
fn with(mut table: Value, more: &Value) -> Value {
    for (key, value) in more.as_object().into_iter().flatten() {
        table[key] = value.clone();
    }
    table.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    table
}

/// A whole reply.
fn whole(message: Value, finish: Value) -> String {
    json!({"choices": [{"message": message, "finish_reason": finish}]}).to_string()
}

/// A streamed reply.
fn events(events: &[&str]) -> String {
    events
        .iter()
        .map(|data| format!("data: {data}\n\n"))
        .collect()
}

#[derive(Default)]
pub(crate) struct Seen(Mutex<Vec<StreamEvent>>);

impl StreamSink for Seen {
    fn put<'a>(&'a self, event: StreamEvent) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.put_nowait(event) })
    }
    fn put_nowait(&self, event: StreamEvent) {
        lock(&self.0).push(event);
    }
}

impl Seen {
    pub(crate) fn events(&self) -> Vec<(StreamTag, String, Value)> {
        let seen = lock(&self.0);
        let seen = seen.iter().cloned();
        seen.map(|event| (event.tag, event.agent, event.data))
            .collect()
    }
}

/// One call to agent "a": its server's replies, and what comes of them. `Call::default()` has nothing special.
#[derive(Default)]
struct Call<'a> {
    label: &'a str,
    /// Without its own tool loop, and on a slow lane.
    slow: bool,
    replies: Vec<(u16, String)>,
    /// More of the agent's configuration.
    cfg: Value,
    body: Value,
    /// The agent that answers when it is not "a".
    by: Option<&'a str>,
    text: &'a str,
    /// What the last completion holds; null for what it must not hold.
    last: Value,
    /// What a streamed call tells.
    told: Vec<(StreamTag, Value)>,
}

const SLOW: &[(&str, &str)] = &[
    ("MIOS_SECONDARY_TOOL_LOOP", "false"),
    ("MIOS_CPU_LANE_HINTS", "127.0.0.1"),
    ("MIOS_DISPATCH_OFFLOAD_CPU", "true"),
    ("MIOS_CPU_LANE_MICRO_MODEL", "mios-secondary"),
];

impl Call<'_> {
    async fn setup(&self, toml: &str) -> (Arc<Script>, String, Arc<App>, Value) {
        let replies: Vec<_> = self.replies.iter().map(|(s, b)| (*s, b.as_str())).collect();
        let (server, at) = Script::new(&replies).serve().await;
        let app = App::for_test(toml, if self.slow { SLOW } else { &[] });
        let cfg = with(
            json!({"endpoint": at, "model": "m", "lane": "gpu"}),
            &self.cfg,
        );
        (server, at, app, cfg)
    }

    fn check(&self, server: &Script, text: &str, asked: usize) {
        let label = self.label;
        assert_eq!(text, self.text, "{label}");
        let sent = server.bodies();
        assert_eq!(sent.len(), asked, "{label}: {sent:?}");
        for (key, value) in self.last.as_object().into_iter().flatten() {
            let held = sent[asked - 1].get(key).unwrap_or(&Value::Null);
            assert_eq!(held, value, "{label}: {key}");
        }
        for asked in lock(&server.asked).iter() {
            assert_eq!(asked.1["x-mios-read-only"], "1", "{label}: may write");
        }
    }
}

/// The stand-in for a graphics card's tool.
fn card(bin: &Path, said: &str) {
    use std::os::unix::fs::PermissionsExt;
    let tool = bin.join("nvidia-smi");
    std::fs::write(&tool, format!("#!/bin/sh\nprintf '{said}'\n")).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn an_answer_is_finished_and_paid_for_whole_or_in_pieces() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    // One verb that writes: no helper agent gets it, whatever a request says.
    let tool =
        json!([{"type": "function", "function": {"name": "arbitrary_write", "parameters": {}}}]);
    let call = json!([{"id": "1", "type": "function",
        "function": {"name": "arbitrary_write", "arguments": "{}"}}]);
    let evidence = json!({"role": "tool", "tool_call_id": "1", "name": "arbitrary_write",
        "content": "(skipped arbitrary_write: not a read-only tool)"});
    let settings = format!(
        "{PLAIN}llm_num_predict_cap = 77\n[verbs.arbitrary_write]\nsection = 's'\npermission = 'write'\n"
    );
    let nowhere = json!({"engines": {"cpu": {"endpoint": "/"}}});
    let reply = |message, finish| (200, whole(message, finish));
    let says = |text: &str| reply(json!({ "content": text }), json!("stop"));
    let calls = || reply(json!({ "tool_calls": call }), json!("tool_calls"));
    let raw = r#"<tool_call>{"name":"arbitrary_read","arguments":{"query":"facts"}}</tool_call>"#;
    let example = format!("The literal syntax is `{raw}`.");
    let entity = json!({"name": "ordinary-entity", "input": {"value": 42}}).to_string();
    let found = "The verified source reports an observed result.";
    let with_tools = json!({"messages": hi, "tools": tool, "tool_choice": "auto", "max_tokens": 8,
        "parallel_tool_calls": true, "_allow_write": true});
    let private = json!({"max_tokens": null, "options": {}, "think": true, "num_ctx": 1});
    let talk = json!([hi[0], {"role": "assistant", "content": "", "tool_calls": call}, evidence]);
    let recovery = |talk: &Value| {
        let mut messages = vec![json!({"role": "system", "content": POLISH_SYSTEM})];
        messages.extend_from_slice(list(talk));
        messages.push(json!({"role": "assistant", "content": raw}));
        messages.push(json!({"role": "user", "content":
            "The previous completion was an unfinished tool request. No additional \
             action was executed. Produce only the final answer from the actual \
             tool evidence already provided. Do not request or replay tools. If \
             the evidence cannot answer the request, state what remains incomplete."}));
        json!({"tools": null, "tool_choice": null, "max_tokens": 8, "model": "m", "messages": messages})
    };
    let after = |label, replies, text| Call {
        label,
        replies,
        text,
        body: with_tools.clone(),
        ..Call::default()
    };
    // The last request has the evidence and no tools.
    let after_tools = |label, reply, text| Call {
        last: json!({"tools": null, "tool_choice": null, "parallel_tool_calls": null,
            "max_tokens": 8, "messages": talk}),
        ..after(label, vec![calls(), reply], text)
    };
    let recovered = |label, replies, text, talk| Call {
        last: recovery(talk),
        ..after(label, replies, text)
    };
    let chrome = json!({"choices": [{"message":
        {"content": "> build \u{b7} coder\n<think>x</think>the real answer"}}]});
    let next = json!({"failover_agents": ["spare"]});
    let more = "tool_calls";
    for case in [
        Call {
            slow: true,
            body: with(with_tools.clone(), &private),
            last: json!({"model": "mios-secondary", "messages": hi, "tools": tool,
                "tool_choice": "auto", "stream": false, "max_tokens": 512,
                "chat_template_kwargs": {"enable_thinking": false},
                "options": null, "think": null, "num_ctx": null, "_allow_write": null}),
            ..after(
                "tools go with the request, private fields do not",
                // A server written in Python may say NaN.
                vec![(200, chrome.to_string().replacen('{', "{\"ms\":NaN,", 1))],
                "the real answer",
            )
        },
        Call {
            slow: true,
            ..after("an error", vec![(500, r#"{"error": "boom"}"#.into())], "")
        },
        Call {
            slow: true,
            cfg: nowhere.clone(),
            ..after("an agent without an address", vec![], "")
        },
        Call {
            by: Some("spare"),
            body: request(),
            cfg: json!({"health_gate": true, "failover_agents": ["unknown", "b", "c", "d", "spare"]}),
            last: json!({"model": "d"}),
            ..after(
                "failed and unfinished answers go to the next agent",
                vec![
                    (500, "{}".into()),
                    reply(json!({"content": "cut"}), json!("length")),
                    reply(json!({"tool_calls": [{"id": "1"}]}), json!("stop")),
                    (200, r#"{"choices":[null]}"#.into()),
                ],
                "done",
            )
        },
        Call {
            cfg: next.clone(),
            last: json!({"max_tokens": 8, "tools": tool}),
            ..after(
                "an answer from the tool loop is final",
                vec![says("Completed grounded child answer.")],
                "Completed grounded child answer.",
            )
        },
        after("a failed tool loop", vec![(500, String::new())], ""),
        Call {
            cfg: next,
            by: Some("spare"),
            ..after(
                "a failed tool loop goes to the next agent",
                vec![(500, String::new())],
                "done",
            )
        },
        after_tools(
            "the evidence is summed up",
            says("Final grounded synthesis."),
            "Final grounded synthesis.",
        ),
        after_tools(
            "a last answer that is cut off",
            reply(json!({"content": "Final"}), json!("length")),
            "",
        ),
        after_tools(
            "a last answer without an end",
            reply(json!({"content": "Final"}), Value::Null),
            "",
        ),
        after_tools(
            "a last answer that wants more tools",
            reply(json!({"content": "Final", "tool_calls": call}), json!(more)),
            "",
        ),
        after_tools("a quoted example is an answer", says(&example), &example),
        after_tools("data is an answer", says(&entity), &entity),
        recovered(
            "a tool request as last answer is asked again once",
            vec![calls(), says(raw), says(found)],
            found,
            &talk,
        ),
        recovered(
            "a second tool request is a failure",
            vec![calls(), says(raw), says(raw)],
            "",
            &talk,
        ),
        recovered(
            "a tool request as answer of the loop is asked again once",
            vec![says(raw), says(found)],
            found,
            &hi,
        ),
    ] {
        let label = case.label;
        let (server, at, app, cfg) = case.setup(&settings).await;
        let (_, spare) = Script::new(&[(200, DONE)]).serve().await;
        let agents = app.part::<AgentRegistry>();
        for name in ["b", "c", "d"] {
            agents.insert(name, json!({"endpoint": at, "model": name}));
        }
        agents.insert("spare", json!({"endpoint": spare, "model": "s"}));
        let headers = [("x-mios-read-only".to_owned(), "0".to_owned())];
        let answer = call_agent_complete(&app, "a", &cfg, &case.body, &headers, true).await;
        let (name, text) = answer.expect(label);
        assert_eq!(name, case.by.unwrap_or("a"), "{label}");
        case.check(&server, &text, case.replies.len());
        // Only a transport failure or an unreadable reply takes an agent out of routing.
        assert!(app.part::<NodeLive>().get("a").is_none(), "{label}");
    }

    let app = App::for_test(PLAIN, &[]);
    let gone = json!({"endpoint": "http://127.0.0.1:1/v1", "model": "a", "health_gate": true});
    let answer = call_agent_complete(&app, "a", &gone, &request(), &[], true).await;
    assert_eq!(answer.unwrap(), ("a".into(), String::new()));
    assert!(!app.part::<NodeLive>().get("a").unwrap().1);

    // The order the Python writes them in, but for `priority`.
    let (server, at) = Script::new(&[(200, DONE)]).serve().await;
    let app = App::for_test(&settings, &[]);
    let cfg = json!({"endpoint": at, "model": "m"});
    let body = json!({"messages": [{"role": "user", "content": "h\u{e9}"}], "options": {}, "think": true,
            "_allow_write": true, "num_ctx": 1, "temperature": 0.5});
    let answer = call_agent_complete(&app, "helper", &cfg, &body, &[], true).await;
    assert_eq!(answer.unwrap(), ("helper".into(), "done".into()));
    let sent = lock(&server.asked)[0].2.clone();
    let start = r#"{"messages": [{"role": "user", "content": "h\u00e9"}], "temperature": 0.5, "stream": false, "max_tokens": 77, "chat_template_kwargs": {"enable_thinking": false}"#;
    assert!(sent.starts_with(start), "{sent}");
    assert!(sent.contains(r#""model": "m""#), "{sent}");

    // ---- streamed
    let hello = events(&[
        r#"{"choices":[{"delta":{"content":"Hello"}}]}"#,
        r#"{"choices":[{"delta":{"reasoning_content":" pondering"}}]}"#,
        r#"{"choices":[{"delta":{"content":" <think>x</think>world"}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        "[DONE]",
        r#"{"choices":[{"delta":{"content":" AFTER-DONE"}}]}"#,
    ]);
    let actual = events(&[
        r#"{"choices":[{"delta":{"content":"Actual answer.","reasoning_content":"Actual upstream reasoning."},"finish_reason":"stop"}]}"#,
        "[DONE]",
    ]);
    let no_thoughts = actual.replace(r#","reasoning_content":"Actual upstream reasoning.""#, "");
    let piece = |kind: &str, text: &str| (Fragment, json!({"kind": kind, "text": text}));
    let done = (End, json!({"kind": "done", "finish_reason": "stop"}));
    let failed = |why: &str| vec![(End, json!({"kind": "error", "error": why}))];
    let told = vec![
        piece("content", "Hello"),
        piece("reasoning", " pondering"),
        piece("content", " <think>x</think>world"),
        done.clone(),
    ];
    let told_actual = vec![
        piece("reasoning", "Actual upstream reasoning."),
        piece("content", "Actual answer."),
        done,
    ];
    let looks_good = events(&[r#"{"choices":[{"delta":{"content":"x"}}]}"#]);
    let mut cases = vec![
        Call {
            body: request(),
            last: json!({"stream": true, "max_tokens": 8, "model": "m",
                "chat_template_kwargs": {"enable_thinking": true}}),
            told: told.clone(),
            ..after(
                "its pieces and its end",
                vec![(200, hello.clone())],
                "Hello world",
            )
        },
        Call {
            slow: true,
            body: with(with_tools.clone(), &private),
            last: json!({"stream": true, "max_tokens": 512, "model": "mios-secondary", "tools": tool,
                "chat_template_kwargs": {"enable_thinking": true}, "options": null, "think": null}),
            told,
            ..after(
                "without private fields, short on a slow lane",
                vec![(200, hello.clone())],
                "Hello world",
            )
        },
        Call {
            body: request(),
            told: failed("upstream_http_error"),
            ..after("a refusal", vec![(500, "secret".into())], "")
        },
        Call {
            slow: true,
            told: failed("upstream_http_error"),
            ..after(
                "a refusal that looks like an answer",
                vec![(500, looks_good)],
                "",
            )
        },
        Call {
            slow: true,
            cfg: nowhere,
            told: failed("endpoint_unavailable"),
            ..after("an agent without an address", vec![], "")
        },
    ];
    let unknown = (400, r#"{"error":"unsupported native profile"}"#.to_owned());
    let good = (200, actual);
    let refused = failed("upstream_http_error");
    for (label, caller, own, thinks, reply, text, told) in [
        (
            "nobody asks for thinking",
            None,
            None,
            true,
            &good,
            "Actual answer.",
            &told_actual,
        ),
        (
            "the caller wants none",
            Some(false),
            None,
            false,
            &good,
            "Actual answer.",
            &told_actual,
        ),
        (
            "the agent has none",
            Some(true),
            Some(false),
            false,
            &good,
            "Actual answer.",
            &told_actual,
        ),
        (
            "only the agent wants it",
            Some(false),
            Some(true),
            false,
            &good,
            "Actual answer.",
            &told_actual,
        ),
        (
            "both want it",
            Some(true),
            Some(true),
            true,
            &good,
            "Actual answer.",
            &told_actual,
        ),
        (
            "an unknown option",
            None,
            None,
            true,
            &unknown,
            "",
            &refused,
        ),
        (
            "no thinking is made up",
            None,
            None,
            true,
            &(200, no_thoughts),
            "Actual answer.",
            &told_actual[1..].to_vec(),
        ),
    ] {
        let mut body = json!({"model": "actual-model", "messages": [], "max_tokens": 37});
        let mut last = json!({"model": "actual-model", "max_tokens": 37, "stream": true,
            "chat_template_kwargs": {"enable_thinking": thinks}});
        if let Some(caller) = caller {
            body["chat_template_kwargs"] =
                json!({"enable_thinking": caller, "operator_option": "retained"});
            last["chat_template_kwargs"]["operator_option"] = json!("retained");
        }
        let own = own.map(|own| json!({ "enable_thinking": own }));
        cases.push(Call {
            cfg: json!({"model": "actual-model", "chat_template_kwargs": own}),
            body,
            last,
            told: told.clone(),
            ..after(label, vec![reply.clone()], text)
        });
    }
    for case in cases {
        let (server, _, app, cfg) = case.setup(PLAIN).await;
        let seen = Arc::new(Seen::default());
        let q = seen.clone();
        let answer = call_agent_stream_inner(&app, "s", &cfg, &case.body, &[], q, true).await;
        assert_eq!(answer.0, "s", "{}", case.label);
        case.check(&server, &answer.1, case.replies.len());
        let asked = !case.replies.is_empty();
        let model = if case.slow && asked {
            json!("mios-secondary")
        } else {
            cfg["model"].clone()
        };
        let start = (Start, json!({"kind": "start"}));
        let told: Vec<_> = asked
            .then_some(start)
            .into_iter()
            .chain(case.told)
            .map(|(tag, mut data)| {
                (data["model"], data["lane"]) = (model.clone(), json!("gpu"));
                (tag, "s".to_owned(), data)
            })
            .collect();
        assert_eq!(seen.events(), told, "{}", case.label);
    }
    // The tool loop of a streamed call gets no verb that writes either.
    let called =
        json!({"choices": [{"delta": {"tool_calls": call}, "finish_reason": "tool_calls"}]});
    let called = events(&[&called.to_string(), "[DONE]"]);
    let (server, at) = Script::new(&[(200, &called), (200, &hello)]).serve().await;
    let app = App::for_test(&settings, &[]);
    let cfg = json!({"endpoint": at, "model": "m"});
    let seen = Arc::new(Seen::default());
    let answer = call_agent_stream_inner(&app, "s", &cfg, &with_tools, &[], seen, true).await;
    let looped = Call {
        last: json!({ "messages": talk }),
        ..after("a streamed tool loop", vec![], "Hello world")
    };
    looped.check(&server, &answer.1, 2);

    // ---- nesting and spent budgets
    let (server, at) = Script::new(&[(200, DONE); 3]).serve().await;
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
            let answer = call_agent_complete(&app, "a", &cfg, &body, &[], true).await;
            answer.unwrap();
        }
        // Another conversation, but the same schedule pays.
        ctx::set(ConvKey(String::new()));
        ctx::set(Autonomous(true));
        app.part::<Calls>().autonomous.add("nightly", 2);
        ctx::set(AutonomousSource(Some("nightly".into())));
        let answer = call_agent_complete(&app, "a", &cfg, &body, &[], true).await;
        answer.unwrap();
    })
    .await;
    let sent: Vec<String> = server
        .bodies()
        .iter()
        .map(|body| {
            let messages = list(&body["messages"]).iter();
            messages.map(|m| py::str(&m["content"])).collect()
        })
        .collect();
    assert_eq!(sent, ["0123456", "13456", "13456"]);

    // ---- a limited caller never reaches Hermes, and the other agents hear of the limit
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
            let q: Arc<dyn StreamSink> = Arc::new(Seen::default());
            call_agent_stream_inner(&app, "hermes", &hermes_cfg, &request(), &[], q, true).await;
        })
        .await;
        assert_eq!(hermes.lines().len(), hermes_asked, "{without:?}");
        let asked = lock(&other.asked);
        assert_eq!(asked.len(), 1, "{without:?}");
        let told = asked[0].1.get("mios-without").map(String::as_str);
        assert_eq!(told, others, "{without:?}");
    }

    // ---- the cost of a call goes to its lane
    for (enable, dispatches) in [("true", 1), ("false", 0)] {
        let reply = whole(json!({"content": "y".repeat(20)}), json!("stop"));
        let (_, at) = Script::new(&[(200, &reply)]).serve().await;
        let toml = format!("{PLAIN}[cost]\nenable = {enable}\n");
        let app = App::for_test(&toml, &[("MIOS_TOKENIZER_BACKEND", "heuristic")]);
        let cfg = json!({"endpoint": at, "model": "m", "lane": "synthlane"});
        let body = json!({"messages": [{"role": "user", "content": "x".repeat(40)}]});
        let answer = call_agent_complete(&app, "a", &cfg, &body, &[], true).await;
        assert_eq!(answer.unwrap().1, "y".repeat(20));
        let spent = app.part::<CostLedger>().snapshot();
        let tokens =
            count_messages(&app, list(&body["messages"]), None) + count_text(&app, &"y".repeat(20));
        assert_eq!(spent["dispatches"], dispatches, "accounting: {enable}");
        assert_eq!(spent["tokens"], dispatches * tokens, "accounting: {enable}");
        let lane = &spent["by_lane"]["synthlane"]["n"];
        assert_eq!(
            lane.as_i64().unwrap_or(0),
            dispatches,
            "accounting: {enable}"
        );
    }
}

#[tokio::test]
async fn calls_are_shared_give_way_and_end_with_their_callers() {
    let subscribers = |app: &Arc<App>| {
        let calls = app.part::<Calls>();
        let calls = lock(&calls.in_flight);
        calls.values().map(|call| call.subscribers).sum::<usize>()
    };
    let start = |app: &Arc<App>, name: &'static str, cfg: &Value, body: Value| {
        let (app, cfg) = (app.clone(), cfg.clone());
        ctx::spawn(async move { call_agent_complete(&app, name, &cfg, &body, &[], true).await })
    };

    // ---- equal calls share one request, which ends with its last caller
    for (label, leaving) in [
        ("nobody leaves", &[][..]),
        ("the first leaves", &[0]),
        ("the second leaves", &[1]),
        ("both leave", &[0, 1]),
    ] {
        let (script, hold) = Script::held(&[(200, DONE), (200, DONE)], ASK);
        let (server, at) = script.serve().await;
        let app = App::for_test(PLAIN, &[]);
        let cfg = json!({"endpoint": at, "model": "m"});
        let mut callers = Vec::new();
        for joined in 1..=2 {
            callers.push(start(&app, "a", &cfg, request()));
            until(label, || subscribers(&app) == joined).await;
        }
        until(label, || !server.lines().is_empty()).await;
        assert_eq!(endpoint_sem(&app, &at).available(), 1, "{label}");
        for one in leaving {
            callers[*one].abort();
        }
        until(label, || subscribers(&app) == 2 - leaving.len()).await;
        let all_left = leaving.len() == 2;
        if all_left {
            until(label, || server.gone.load(Ordering::SeqCst)).await;
        } else {
            assert!(!server.gone.load(Ordering::SeqCst), "{label}");
        }
        hold.add_permits(1);
        for (one, caller) in callers.into_iter().enumerate() {
            let answer = timeout(SOON, caller).await.expect(label);
            if leaving.contains(&one) {
                assert!(answer.unwrap_err().is_cancelled(), "{label}");
            } else {
                assert_eq!(answer.unwrap().unwrap().1, "done", "{label}");
            }
        }
        if all_left {
            let again = start(&app, "a", &cfg, request());
            let again = timeout(SOON, again).await.expect(label);
            assert_eq!(again.unwrap().unwrap().1, "done", "{label}");
        }
        assert_eq!(server.lines().len(), 1 + usize::from(all_left), "{label}");
        assert_eq!(subscribers(&app), 0, "{label}");
        until(label, || endpoint_sem(&app, &at).available() == 2).await;
    }

    // ---- equal calls of two callers are never shared: each sends its own authorization and gets its own answer
    let said = |text: &str| whole(json!({ "content": text }), json!("stop"));
    let (one, two) = (said("response 1"), said("response 2"));
    let (script, hold) = Script::held(&[(200, &one), (200, &two)], ASK);
    let (server, at) = script.serve().await;
    let app = App::for_test(PLAIN, &[]);
    let cfg = json!({"endpoint": at, "model": "m"});
    let mut callers = vec![start(&app, "a", &cfg, request())];
    until("the first caller", || server.lines().len() == 1).await;
    callers.push(ctx::spawn({
        let (app, cfg) = (app.clone(), cfg.clone());
        async move {
            let headers = [("Authorization".to_owned(), "fixture".to_owned())];
            call_agent_complete(&app, "a", &cfg, &request(), &headers, true).await
        }
    }));
    until("the second caller", || server.lines().len() == 2).await;
    let sent = lock(&server.asked)
        .iter()
        .map(|asked| asked.1.get("authorization").cloned())
        .collect::<Vec<_>>();
    assert_eq!(sent, [None, Some("fixture".to_owned())]);
    for (caller, wanted) in callers.into_iter().zip(["response 1", "response 2"]) {
        hold.add_permits(1);
        let answer = timeout(SOON, caller).await.expect(wanted).unwrap();
        assert_eq!(answer.unwrap().1, wanted);
    }

    // ---- a call that is given up closes its connection, and only a running snapshot was ever begun
    let raw = r#"{"choices":[{"message":{"content":"<tool_call>{\"name\":\"read\",\"arguments\":{}}</tool_call>"},"finish_reason":"stop"}]}"#;
    for (label, line, before, times_out) in [
        ("its caller leaves", ASK, 0, false),
        ("its time is up", ASK, 0, true),
        ("its caller leaves in a snapshot", "action=save", 0, false),
        ("its time is up in a snapshot", "action=save", 0, true),
        ("its caller leaves in the second try", ASK, 1, false),
    ] {
        let (tools, saves) = (before == 1, usize::from(line != ASK));
        let first = if tools { raw } else { DONE };
        let (script, hold) = Script::held(&[(200, first), (200, DONE)], line);
        hold.add_permits(before);
        let (server, at) = script.serve().await;
        let app = App::for_test("", &[]);
        let cfg = json!({"endpoint": at, "model": "m", "api": "llamacpp"});
        let mut body = request();
        if tools {
            body["tools"] =
                json!([{"type": "function", "function": {"name": "lookup", "parameters": {}}}]);
        }
        let (call,) = ctx::scope(async {
            ctx::set(ConvKey("review".into()));
            let (app, cfg) = (app.clone(), cfg.clone());
            let limit = SOON / if times_out { 10 } else { 1 };
            let call = ctx::spawn(async move {
                let call = call_agent_complete(&app, "a", &cfg, &body, &[], true);
                timeout(limit, call).await
            });
            (call,)
        })
        .await;
        let waiting = || {
            server
                .lines()
                .iter()
                .filter(|asked| asked.ends_with(line))
                .count()
        };
        until(label, || waiting() == before + 1).await;
        assert_eq!(endpoint_sem(&app, &at).available(), 1, "{label}");
        if times_out {
            assert!(call.await.unwrap().is_err(), "{label}");
        } else {
            call.abort();
            assert!(call.await.unwrap_err().is_cancelled(), "{label}");
        }
        until(label, || server.gone.load(Ordering::SeqCst)).await;
        until(label, || endpoint_sem(&app, &at).available() == 2).await;
        assert_eq!(subscribers(&app), 0, "{label}");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(waiting(), before + 1, "{label}: nothing is asked again");
        assert_eq!(server.sent("action=save").len(), saves, "{label}");
    }

    // ---- an answer in slices goes on from what it has, and falls back to one request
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
    let gate = app.part::<PriorityGate>();
    assert_eq!(gate.stats()["in_flight"], 0);

    // ---- it gives way to a more urgent call without keeping the endpoint
    let (script, hold) = Script::held(&[(200, part), (200, DONE)], ASK);
    let (server, at) = script.serve().await;
    let app = App::for_test(SLICED, &[]);
    let cfg = json!({"endpoint": at, "model": "m", "api": "llamacpp"});
    let low = start(&app, "low", &cfg, request());
    until("the first slice", || !server.bodies().is_empty()).await;
    let gate = app.part::<PriorityGate>();
    let mut urgent = gate.acquire(100.0, None);
    assert!((&mut urgent).now_or_never().is_none());
    hold.add_permits(1);
    let turn = timeout(SOON, urgent).await.expect("the urgent call");
    assert_eq!(endpoint_sem(&app, &at).available(), 1);
    let scheduler = app.part::<PreemptScheduler>();
    assert_eq!(scheduler.stats()["suspended"], 1);
    drop(turn);
    hold.add_permits(1);
    let answer = timeout(SOON, low).await.expect("the low call").unwrap();
    assert_eq!(answer.unwrap().1, "adone");
    assert_eq!(scheduler.stats()["suspended"], 0);
    let actions: Vec<_> = server
        .lines()
        .iter()
        .filter_map(|line| Some(line.split_once("action=")?.1.to_owned()))
        .collect();
    assert_eq!(actions, ["save", "restore"]);

    // ---- a sliced call and a whole one share one place without a deadlock
    let more = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
    let (script, hold) = Script::held(&[(200, more); 5], ASK);
    let (server, at) = script.serve().await;
    let app = App::for_test(
        &format!("{SLICED}lane_concurrency = 1\n"),
        &[("MIOS_SECONDARY_TOOL_LOOP", "false")],
    );
    let agent = |lane| json!({"endpoint": at, "model": "m", "api": "llamacpp", "lane": lane});
    let mut body = request();
    body["max_tokens"] = json!(20);
    let low = start(&app, "low", &agent("mobile"), body.clone());
    until("the low call", || !server.bodies().is_empty()).await;
    body["tools"] = json!([{"type": "function"}]);
    let high = start(&app, "high", &agent("gpu"), body);
    let gate = app.part::<PriorityGate>();
    until("the high call", || gate.stats()["queued"] == 1).await;
    hold.add_permits(5);
    for (label, call, text) in [("low", low, "okokokok"), ("high", high, "ok")] {
        let answer = timeout(SOON, call).await.expect(label).unwrap();
        assert_eq!(answer.unwrap(), (label.into(), text.into()));
    }
    let whole = server
        .bodies()
        .iter()
        .position(|body| !body["tools"].is_null());
    assert_eq!(whole, Some(1), "the high call goes in after one slice");

    // ---- a heavy call is admitted as a light one when the card is full
    let bin = tempfile::tempdir().unwrap();
    let path = bin.path().to_str().unwrap();
    card(bin.path(), "95, 100");
    let (server, at) = Script::new(&[(200, DONE)]).serve().await;
    let app = App::for_test(SLICED, &[("PATH", path)]);
    let cfg = json!({"endpoint": "http://127.0.0.1:1/v1", "model": "mios-heavy", "api": "llamacpp",
        "engines": {"cpu": {"endpoint": at, "model": "small", "api": "llamacpp"}}});
    let answer = call_agent_complete(&app, "a", &cfg, &request(), &[], true).await;
    assert_eq!(answer.unwrap().1, "done");
    assert_eq!(server.bodies()[0]["model"], "small");
    for (said, used) in [
        ("12000, 16000", 75.0),
        ("1, 2\n1, 2", 0.0),
        ("[N/A], 2", 0.0),
    ] {
        card(bin.path(), said);
        let app = App::for_test("", &[("PATH", path)]);
        assert_eq!(gpu_vram_usage(&app).await, used, "{said}");
    }
    let before = cpu_times("cpu  100 0 50 800 50 0 0 0 7 0\ncpu0 1\n");
    assert_eq!(before, Some((1000, 150)));
    assert_eq!(cpu_times("intr 1"), None);
}
