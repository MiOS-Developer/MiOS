// AI-hint: Tests of the mesh council and of turns with client tools, against loopback model servers.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/fanout.rs, usr/lib/mios/agent-pipe/test_mios_fanout.py
use super::{super::fanout_guards::tests::failed_history, *};
use axum::{
    body::Body,
    extract::State,
    routing::{get, post},
    Router,
};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

/// A loopback model server: what it was asked, and the replies the tool model has left.
#[derive(Default)]
struct Model {
    asked: Mutex<Vec<Value>>,
    replies: Mutex<VecDeque<(u16, String)>>,
    /// Lets a lane at `Step::Gate` go on.
    gate: watch::Sender<bool>,
    /// The replies that have ended, or whose reader is gone.
    closed: AtomicUsize,
    /// How long `/models` takes, in ms.
    listing: AtomicU64,
}

impl Model {
    fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }
    fn closed(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }
}

struct Closes(Arc<Model>);
impl Drop for Closes {
    fn drop(&mut self) {
        self.0.closed.fetch_add(1, Ordering::SeqCst);
    }
}

/// What a lane does next in its reply.
enum Step {
    Pause(u64),
    Say(&'static str, String),
    Gate,
    Hang,
    /// The rest of the wire; without a finish reason the reply is cut off.
    Wire(String),
}

fn sse(deltas: &[Value], finish: &str) -> String {
    let mut out: String = deltas
        .iter()
        .map(|delta| frame(&json!({"choices": [{"index": 0, "delta": delta}]})))
        .collect();
    out += &frame(&json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]}));
    out + sse_done()
}

fn call(id: &str, name: &str, arguments: &str) -> Value {
    json!({"index": 0, "id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
}

fn advice() -> String {
    "complete available advice ".repeat(100) + "TAIL-SENTINEL"
}

/// The lanes by the name of their model; None is the scripted tool model.
fn script(model: &str) -> Option<Vec<Step>> {
    let think = |text: &str| Step::Say("reasoning_content", text.to_owned());
    let say = |text: &str| Step::Say("content", text.to_owned());
    let end = || Step::Wire(sse(&[], "stop"));
    let every = |ms, text: &str, times: usize| -> Vec<Step> {
        let step = |n| {
            if n % 2 == 0 {
                Step::Pause(ms)
            } else {
                think(text)
            }
        };
        (0..2 * times).map(step).collect()
    };
    Some(match model {
        "good" => vec![think("why "), say("fact."), end()],
        "talker" | "talker-b" => {
            let mut steps = every(100, "on ", 25);
            steps.extend([say("fact."), end()]);
            steps
        }
        "endless" => every(50, "more ", 200),
        "broken" => vec![say("half")],
        "stuck" => vec![say("slow but useful"), Step::Hang],
        "first" => vec![say("A begins "), Step::Gate, say("A ends"), end()],
        "second" => vec![say(&advice()), end()],
        held if held.starts_with("held") => vec![
            think(&format!("{held} genuine reason")),
            say(&format!("{held} actual content")),
            Step::Gate,
            match held {
                "held-broken" => Step::Wire(frame(
                    &json!({"error": {"message": "private upstream details must not be public"}}),
                )),
                "held-call" => {
                    let read = call("frontend-read", "system_status", "{}");
                    Step::Wire(sse(&[json!({"tool_calls": [read]})], "tool_calls"))
                }
                _ => end(),
            },
        ],
        _ => return None,
    })
}

async fn reply(State(state): State<Arc<Model>>, Json(body): Json<Value>) -> Response {
    state.asked.lock().unwrap().push(body.clone());
    let closes = Closes(state.clone());
    if body.get("response_format").is_some() {
        let verdict = r#"{"gap": true, "addition": "and one more fact"}"#;
        return Json(json!({"choices": [{"message": {"content": verdict}}]})).into_response();
    }
    let model = body["model"].as_str().unwrap();
    if model == "silent" {
        std::future::pending::<()>().await;
    }
    let Some(steps) = script(model) else {
        let (status, text) = state.replies.lock().unwrap().pop_front().unwrap();
        return (axum::http::StatusCode::from_u16(status).unwrap(), text).into_response();
    };
    let gate = state.gate.subscribe();
    let said = stream::iter(steps).then(move |step| {
        let (mut gate, _held) = (gate.clone(), &closes);
        async move {
            Ok::<_, String>(match step {
                Step::Say(channel, text) => {
                    frame(&json!({"choices": [{"index": 0, "delta": {channel: text}}]}))
                }
                Step::Wire(text) => text,
                Step::Pause(ms) => {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    String::new()
                }
                Step::Gate => {
                    let _ = gate.wait_for(|open| *open).await;
                    String::new()
                }
                Step::Hang => std::future::pending().await,
            })
        }
    });
    Response::new(Body::from_stream(said))
}

async fn models(State(state): State<Arc<Model>>) -> Json<Value> {
    tokio::time::sleep(Duration::from_millis(state.listing.load(Ordering::SeqCst))).await;
    Json(json!({"data": [{"id": "good"}]}))
}

async fn serve_at(host: &str, replies: &[(u16, String)]) -> (String, Arc<Model>) {
    let state = Arc::new(Model::default());
    state.replies.lock().unwrap().extend(replies.to_vec());
    let listener = tokio::net::TcpListener::bind((host, 0)).await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/chat/completions", post(reply))
        .route("/v1/models", get(models))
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

/// Puts these models among the live lanes of `app`, each on its own server and on `lane`.
async fn join(app: &Arc<App>, host: &str, models: &[&str], more: Value) -> Vec<Arc<Model>> {
    let mut servers = Vec::new();
    for model in models {
        let (url, server) = serve_at(host, &[]).await;
        let mut cfg = json!({"endpoint": url, "model": model, "lane": "gpu", "sub_lane": model});
        merge(&mut cfg, &more);
        app.part::<AgentRegistry>()
            .insert(&format!("node:{model}"), cfg);
        servers.push(server);
    }
    // The first look at this machine runs a command, which would count as council time.
    super::super::participant_display::hardware(app, "", "");
    servers
}

fn merge(into: &mut Value, more: &Value) {
    let more = more.as_object().unwrap().clone();
    into.as_object_mut().unwrap().extend(more);
}

async fn mesh(toml: &str, models: &[&str]) -> (Arc<App>, Vec<Arc<Model>>) {
    let app = App::for_test(toml, &[]);
    let servers = join(&app, "127.0.0.1", models, json!({})).await;
    (app, servers)
}

fn turn(emit: Emit, followup: bool, answered: Option<watch::Receiver<bool>>) -> CouncilTurn {
    CouncilTurn {
        emit,
        turn_id: "t".into(),
        caller_template: None,
        followup,
        answered,
        writer: Some(("http://127.0.0.1:1/v1".into(), "writer".into())),
    }
}

type Seen = Vec<(String, String, String)>;

/// Runs a council on `messages`, `tell` hearing every piece of text; returns (agent, kind, text or error) of every
/// event and how long it took.
async fn hear(
    app: &Arc<App>,
    messages: &Value,
    followup: bool,
    answered: bool,
    tell: impl Fn(&str) + Send + Sync + 'static,
) -> (Seen, f64) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let (_answer, watch_answer) = watch::channel(answered);
    let emit = Emit::Events(Arc::new(move |event| {
        let part = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
        let said = part("text") + &part("error");
        tell(&said);
        let mut seen = sink.lock().unwrap();
        seen.push((part("agent"), part("kind"), said));
        Box::pin(ready(()))
    }));
    let start = Instant::now();
    tools_council(app, messages, turn(emit, followup, Some(watch_answer))).await;
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    (seen, start.elapsed().as_secs_f64())
}

fn question() -> Value {
    json!([{"role": "user", "content": "q"}])
}

async fn events(app: &Arc<App>, answered: bool) -> (Seen, f64) {
    hear(app, &question(), false, answered, |_| {}).await
}

fn of<'a>(seen: &'a Seen, agent: &str) -> Vec<(&'a str, &'a str)> {
    seen.iter()
        .filter(|(name, ..)| name == agent)
        .map(|(_, kind, said)| (kind.as_str(), said.as_str()))
        .collect()
}

fn names(lanes: Vec<(String, Value)>) -> Vec<String> {
    lanes.into_iter().map(|(name, _)| name).collect()
}

fn registry(toml: &str, agents: &Value) -> Arc<App> {
    let app = App::for_test(toml, &[]);
    for (name, cfg) in agents.as_object().unwrap() {
        app.part::<AgentRegistry>().insert(name, cfg.clone());
    }
    app
}

/// Who is asked to think along, and what with.
async fn lanes_are_chosen() {
    for (written, key) in [
        (" http://127.0.0.1:3/v1/ ", "http://localhost:3"),
        ("HTTP://Peer:1/v1", "http://peer:1"),
        ("http://peer:1/", "http://peer:1"),
        ("", ""),
    ] {
        assert_eq!(ep_key(written), key);
    }
    for (cfg, writes, out) in [
        (json!({}), true, false),
        (json!({"kind": "local-http", "fanout": true}), true, false),
        (
            json!({"model_kind": "Embedding", "kind": "chat"}),
            false,
            false,
        ),
        (json!({"fanout": false}), true, true),
        (json!({"fanout": "No"}), true, true),
    ] {
        assert_eq!(
            (text_capable(&cfg), opted_out(&cfg)),
            (writes, out),
            "{cfg}"
        );
    }
    for (toml, env, on) in [
        ("", vec![], true),
        ("[dispatch]\ncouncil_default = false", vec![], false),
        ("", vec![("MIOS_COUNCIL_DEFAULT", "No")], false),
    ] {
        let app = App::for_test(toml, &env);
        assert_eq!(app.part::<Settings>().council_default, on, "{toml} {env:?}");
    }

    // A forced council: everyone but the primary, other lanes first.
    let agents = json!({
        "primary": {"lane": "gpu", "endpoint": "http://e0"},
        "b": {"lane": "gpu", "endpoint": "http://e2"},
        "a": {"lane": "gpu", "endpoint": "http://e5"},
        "z": {"lane": "cpu", "endpoint": "http://e1"},
        "c": {"lane": "cpu", "endpoint": "http://e3", "fanout": false},
        "d": {"lane": "cpu", "endpoint": "http://e4", "research_only": true},
    });
    let app = registry("[dispatch]\nmax_dispatch_depth = 1", &agents);
    let all: HashSet<String> = agents.as_object().unwrap().keys().cloned().collect();
    let pick = |live: &HashSet<String>| names(pick_fanout_agents(&app, "primary", live));
    assert_eq!(
        pick(&all),
        ["z", "a", "b"],
        "opt-out and research-only stay out"
    );
    assert_eq!(
        pick(&HashSet::from(["a".into()])),
        ["a"],
        "only live agents"
    );
    ctx::scope(async {
        enrich::enter_dispatch_hop();
        assert!(pick(&all).is_empty(), "the dispatch depth is used up");
    })
    .await;

    let at = |port: u16, model: &str, more: Value| {
        let mut cfg = json!({"endpoint": format!("http://127.0.0.1:{port}/v1"), "model": model, "lane": "gpu"});
        merge(&mut cfg, &more);
        cfg
    };
    let few = json!({
        "node:b": at(1, "m", json!({})),
        "node:a": at(1, "n", json!({})),
        "node:same": at(1, "m", json!({})),
        "node:c": at(2, "m", json!({})),
        "node:off": at(3, "m", json!({"fanout": false})),
        "node:embed": at(4, "m", json!({"model_kind": "embedding"})),
        "node:down": at(5, "m", json!({})),
        "agent": at(6, "m", json!({})),
    });
    let peer = |port: u16, lane: &str| {
        json!({"endpoint": format!("http://100.64.0.126:{port}/v1"), "model": "m-cpu", "lane": "cpu",
               "sub_lane": lane, "blade": "mios-4ae60"})
    };
    let blades = json!({
        "node:local-light": at(8500, "m-cpu", json!({"lane": "cpu", "sub_lane": "x570-light"})),
        "node:local-cpu": at(8510, "m-cpu", json!({"lane": "cpu", "sub_lane": "x570-cpu"})),
        "node:local-heavy": at(8520, "m-heavy", json!({"sub_lane": "x570-gpu"})),
        "node:b550-light": peer(8500, "b550-light"),
        "node:b550-cpu": peer(8510, "b550-cpu"),
        "node:x-alias": at(8510, "friendly", json!({"lane": "cpu"})),
        "node:igpu": at(8540, "m-igpu", json!({"lane": "igpu", "fanout": false})),
        "hermes": at(8720, "h", json!({})),
    });
    let light = &[
        "node:b550-cpu",
        "node:b550-light",
        "node:local-cpu",
        "node:local-light",
    ][..];
    let writer = |port: u16, model: &str| (format!("http://localhost:{port}/v1"), model.to_owned());
    for (label, agents, live, most, writer, whole, expected) in [
        (
            "at most two",
            &few,
            None,
            2,
            writer(9, "m"),
            false,
            &["node:a", "node:b"][..],
        ),
        (
            "two models of one endpoint, each once",
            &few,
            None,
            0,
            writer(9, "m"),
            false,
            &["node:a", "node:b", "node:c"],
        ),
        (
            "the writer's model is out, the other model of its endpoint stays",
            &few,
            None,
            2,
            writer(1, "m"),
            false,
            &["node:a", "node:c"],
        ),
        (
            "the writer's endpoint is out",
            &few,
            None,
            2,
            writer(1, "m"),
            true,
            &["node:c"],
        ),
        (
            "every light lane of every Blade, a second name of one model once",
            &blades,
            None,
            6,
            writer(8520, "m-heavy"),
            false,
            light,
        ),
        (
            "live lanes only",
            &blades,
            Some("node:local-cpu"),
            6,
            writer(9, "m"),
            false,
            &["node:local-cpu"],
        ),
    ] {
        let app = registry(&format!("[dispatch]\ncouncil_max = {most}\ncpu_lane_micro_model = \"m-cpu\"\n[ports]\ncpu_node = 8510"), agents);
        let mut live: HashSet<String> = match live {
            Some(only) => HashSet::from([only.to_owned()]),
            None => agents.as_object().unwrap().keys().cloned().collect(),
        };
        live.remove("node:down");
        let members = council_members(&app, &live, &writer, whole);
        assert_eq!(names(members), expected, "{label}");
    }

    let limits = |review_timeout_s, talk_max_s| CouncilLimits {
        review_timeout_s,
        review_max_tokens: 64,
        settle_s: 0.0,
        thinking_max_tokens: 100,
        quiet_s: 0.0,
        talk_max_s,
    };
    // The configured time counts whole: no lower limit hides behind it.
    for (configured, talk, window, talk_window) in [
        (15.0, 0.0, 15.0, 15.0),
        (15.0, 600.0, 15.0, 600.0),
        (0.1, 0.0, 0.5, 0.5),
    ] {
        let (now, run) = (Instant::now(), Window::new(&limits(configured, talk)));
        for (end, seconds) in [(run.deadline, window), (run.talk_end, talk_window)] {
            let off = (end - now).as_secs_f64() - seconds;
            assert!((0.0..0.2).contains(&off), "{configured} {talk}: {off}");
        }
    }

    // A lane that thinks gets room for it.
    let turn = turn(Emit::Text(Arc::new(|_| {})), false, None);
    let prompt = [json!({"role": "user", "content": "q"})];
    let lookup = json!({"type": "function", "function": {"name": "web_search"}});
    let limits = limits(1.0, 0.0);
    let plain = council_payload(&json!({"model": "m"}), &prompt, &[], &limits, &turn);
    assert_eq!(
        plain,
        json!({"model": "m", "messages": prompt, "max_tokens": 164, "stream": true, "tool_choice": "none",
            "store": false, "chat_template_kwargs": {}})
    );
    let cfg = json!({"model": "m", "chat_template_kwargs": {"enable_thinking": false}});
    let quiet = council_payload(&cfg, &prompt, std::slice::from_ref(&lookup), &limits, &turn);
    assert_eq!(
        (
            &quiet["max_tokens"],
            &quiet["tools"],
            &quiet["tool_choice"],
            &quiet["_keep_thinking"]
        ),
        (&json!(64), &json!([lookup]), &json!("auto"), &json!(true))
    );
}

const TIMEOUT: (&str, &str) = ("error", "council_timeout");

async fn every_member_is_closed_with_its_reason() {
    let toml = council_toml(2.0, 0.3, 0.0, 0.0);
    let (app, _) = mesh(&toml, &["good", "silent", "broken", "stuck"]).await;
    let (seen, took) = events(&app, false).await;
    let start = ("start", "");
    for (agent, expected) in [
        (
            "node:good",
            &[
                start,
                ("reasoning", "why "),
                ("content", "fact."),
                ("done", ""),
            ][..],
        ),
        ("node:silent", &[start, TIMEOUT]),
        (
            "node:stuck",
            &[start, ("content", "slow but useful"), TIMEOUT],
        ),
        (
            "node:broken",
            &[start, ("content", "half"), ("error", "incomplete_stream")],
        ),
    ] {
        assert_eq!(of(&seen, agent), expected, "{agent}");
    }
    assert!((1.9..4.0).contains(&took), "{took}");
    let scored = app.part::<reputation::CouncilReputation>().scored();
    assert_eq!(
        scored,
        ["node:good"],
        "only a whole answer counts for its member"
    );
}

/// A receiver that stopped reading holds neither the council nor its lanes.
async fn a_stopped_receiver_does_not_hold_the_council() {
    let (app, servers) = mesh(&council_toml(0.5, 0.1, 0.0, 0.0), &["good", "silent"]).await;
    let (_answer, answered) = watch::channel(false);
    let emit = Emit::Events(crate::routing::sse::stopped_sink());
    let asked = question();
    let council = tools_council(&app, &asked, turn(emit, false, Some(answered)));
    let ended = tokio::time::timeout(Duration::from_secs(2), council).await;
    assert!(ended.is_ok(), "the council waits for the receiver");
    let wait = async {
        while servers
            .iter()
            .any(|lane| lane.closed() < lane.asked().len())
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let closed = tokio::time::timeout(Duration::from_secs(5), wait).await;
    assert!(closed.is_ok(), "a lane stays open");
}

/// Asking which lanes are live counts, and every member is still closed by the council itself.
async fn a_slow_look_at_the_lanes_costs_council_time() {
    let app = App::for_test(&council_toml(2.5, 0.3, 0.0, 0.0), &[]);
    let gated = json!({"health_gate": true});
    let servers = join(&app, "127.0.0.1", &["good", "silent"], gated).await;
    servers[0].listing.store(1000, Ordering::SeqCst);
    let (seen, took) = events(&app, false).await;
    assert_eq!(of(&seen, "node:good").last(), Some(&("done", "")));
    assert!(of(&seen, "node:good").contains(&("content", "fact.")));
    assert_eq!(of(&seen, "node:silent"), [("start", ""), TIMEOUT]);
    assert!((2.4..3.4).contains(&took), "{took}");
}

async fn a_lane_that_talks_is_not_cut_off() {
    let toml = council_toml(2.0, 0.1, 1.0, 20.0);
    let (app, servers) = mesh(&toml, &["talker", "silent"]).await;
    let (silent, closed) = (servers[1].clone(), Arc::new(AtomicUsize::new(9)));
    let at_the_end = closed.clone();
    let look = move |said: &str| {
        if said == "fact." {
            at_the_end.store(silent.closed(), Ordering::SeqCst);
        }
    };
    let (seen, took) = hear(&app, &question(), false, false, look).await;
    let closed = closed.load(Ordering::SeqCst);
    assert_eq!(
        closed, 1,
        "the silent lane is stopped while the other talks"
    );
    let talked = of(&seen, "node:talker");
    let thought: String = talked
        .iter()
        .filter(|(k, _)| *k == "reasoning")
        .map(|(_, t)| *t)
        .collect();
    assert_eq!(thought, "on ".repeat(25));
    assert_eq!(
        talked[talked.len() - 2..],
        [("content", "fact."), ("done", "")]
    );
    assert_eq!(of(&seen, "node:silent").last(), Some(&TIMEOUT));
    assert!(took < 10.0, "{took}");
}

async fn talking_ends_at_council_talk_max_s() {
    let (app, _) = mesh(&council_toml(2.0, 0.1, 1.0, 3.0), &["endless"]).await;
    let (seen, took) = events(&app, false).await;
    assert_eq!(of(&seen, "node:endless").last(), Some(&TIMEOUT));
    assert!((2.9..5.0).contains(&took), "{took}");
}

async fn nobody_waits_for_a_silent_lane_once_the_answer_is_there() {
    let (app, _) = mesh(&council_toml(10.0, 0.2, 0.0, 0.0), &["silent"]).await;
    let (seen, took) = events(&app, true).await;
    assert_eq!(of(&seen, "node:silent").last(), Some(&TIMEOUT));
    assert!((0.1..2.0).contains(&took), "{took}");
    // Without a question or without a lane to ask there is no council.
    let answered = json!([{"role": "assistant", "content": "x"}]);
    let (seen, _) = hear(&app, &answered, false, false, |_| {}).await;
    assert!(seen.is_empty());
    assert!(events(&mesh("", &[]).await.0, false).await.0.is_empty());
}

/// The second lane is heard whole while the first is still talking: only its last word lets the first go on.
async fn lanes_talk_at_the_same_time() {
    let toml = council_toml(30.0, 1.0, 0.0, 0.0)
        .replace("review_max_tokens = 64", "review_max_tokens = 512")
        .replace("thinking_max_tokens = 100", "thinking_max_tokens = 0");
    let (app, servers) = mesh(&toml, &["first", "second"]).await;
    let first = servers[0].clone();
    let release = move |said: &str| {
        if said.contains("TAIL-SENTINEL") {
            first.gate.send_replace(true);
        }
    };
    // A later leg of the turn has the same time, and is told which calls failed.
    let history = json!(failed_history(1));
    let (seen, took) = hear(&app, &history, true, false, release).await;
    let start = ("start", "");
    assert_eq!(
        of(&seen, "node:first"),
        [
            start,
            ("content", "A begins "),
            ("content", "A ends"),
            ("done", "")
        ]
    );
    assert_eq!(
        of(&seen, "node:second"),
        [start, ("content", &advice()), ("done", "")]
    );
    assert!(took < 20.0, "{took}");
    for server in servers {
        let asked = &server.asked()[0];
        assert_eq!(
            (
                &asked["max_tokens"],
                &asked["tool_choice"],
                &asked["chat_template_kwargs"]
            ),
            (
                &json!(512),
                &json!("none"),
                &json!({"enable_thinking": true})
            )
        );
        assert!(asked.get("tools").is_none(), "{asked}");
        let told = py::str(&asked["messages"][0]["content"]);
        assert!(
            told.contains("ALREADY FAILED") && told.contains("query-0"),
            "{told}"
        );
    }
}

/// As text each lane has one heading, however the lanes take turns, and one that never began is named at the end.
async fn readable_text_has_one_heading_for_each_lane() {
    let toml = council_toml(4.5, 0.1, 0.0, 0.0)
        + "lane_concurrency = 1\n[observability]\ndebug_headings = \"on\"\n";
    let app = App::for_test(&toml, &[]);
    let mut blade = json!({"lane": "cpu", "blade": "mios-4ae60"});
    join(
        &app,
        "127.0.0.2",
        &["silent", "talker", "talker-b"],
        blade.clone(),
    )
    .await;
    blade["sub_lane"] = json!("silent");
    join(&app, "127.0.0.2", &["waiting"], blade).await;
    let text = Arc::new(Mutex::new(String::new()));
    let sink = text.clone();
    let emit = Emit::Text(Arc::new(move |said| sink.lock().unwrap().push_str(&said)));
    tools_council(&app, &question(), turn(emit, false, None)).await;
    let text = text.lock().unwrap().clone();
    let labels = [
        ("silent", "silent"),
        ("talker", "talker"),
        ("talker-b", "talker-b"),
        ("silent", "waiting"),
    ];
    let labels = labels
        .map(|(lane, name)| format!("CPU · mios-4ae60 · {lane} · council · {name} · node:{name}"));
    let opening = format!(
        "Mesh council: 4 node(s) in parallel -- {}\n",
        labels.join(", ")
    );
    assert!(text.starts_with(&opening), "{text}");
    let [silent, talker, second, waiting] = labels;
    assert!(
        text.ends_with(&format!("\n\n_No reply within 4.5s: {waiting}_")),
        "{text}"
    );
    for (label, times) in [(talker, 1), (second, 1), (silent, 0), (waiting, 0)] {
        let heading = format!("\n\n**{label}**\n");
        assert_eq!(text.matches(&heading).count(), times, "{text}");
    }
    assert!(
        text.matches("on ").count() >= 50 && text.matches("fact.").count() == 2,
        "{text}"
    );
}

/// Lanes that share a permit are asked in the order of their names.
fn a_shared_permit_goes_round_by_name() {
    // The council itself must run on the worker: there the newest task would run first.
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    let runtime = runtime.worker_threads(1).enable_all().build().unwrap();
    let run = runtime.spawn(async {
        let toml = council_toml(30.0, 5.0, 0.0, 0.0) + "lane_concurrency = 1\n";
        events(&mesh(&toml, &["good", "talker", "broken"]).await.0, false)
            .await
            .0
    });
    let seen = runtime.block_on(run).unwrap();
    let started = seen.iter().filter(|(_, kind, _)| kind == "start");
    let started: Vec<&str> = started.map(|(name, ..)| name.as_str()).collect();
    assert_eq!(started, ["node:broken", "node:good", "node:talker"]);
}

#[tokio::test]
async fn the_council_asks_every_other_lane_and_closes_each_in_time() {
    lanes_are_chosen().await;
    // It ends with the last answer.
    let (app, _) = mesh(&council_toml(10.0, 1.0, 0.0, 0.0), &["good"]).await;
    let mut least = f64::MAX;
    for _ in 0..10 {
        least = least.min(events(&app, false).await.1);
        if least < 0.15 {
            break;
        }
    }
    assert!(least < 0.15, "{least}");
    let shared = tokio::task::spawn_blocking(a_shared_permit_goes_round_by_name);
    tokio::join!(
        every_member_is_closed_with_its_reason(),
        a_stopped_receiver_does_not_hold_the_council(),
        a_slow_look_at_the_lanes_costs_council_time(),
        a_lane_that_talks_is_not_cut_off(),
        talking_ends_at_council_talk_max_s(),
        nobody_waits_for_a_silent_lane_once_the_answer_is_there(),
        lanes_talk_at_the_same_time(),
        readable_text_has_one_heading_for_each_lane(),
    );
    shared.await.unwrap();
}

// ---- turns with client tools -------------------------------------------------------------------

fn tools(name: &str) -> Value {
    json!([{"type": "function", "function": {"name": name}}])
}

fn searching(messages: Value) -> Value {
    json!({"messages": messages, "tools": tools("web_search")})
}

fn search(query: &str) -> (u16, String) {
    let call = call("s", "web_search", &format!("{{\"query\": \"{query}\"}}"));
    (200, sse(&[json!({"tool_calls": [call]})], "tool_calls"))
}

fn text(content: &str) -> (u16, String) {
    (200, sse(&[json!({"content": content})], "stop"))
}

fn overflow() -> (u16, String) {
    let why = "request (25892 tokens) exceeds the available context size (24576 tokens)";
    (400, json!({"error": {"message": why}}).to_string())
}

/// The tool backend's stream after `failures` failed searches with these replies, and what the backend was asked.
async fn answer(
    replies: &[(u16, String)],
    failures: usize,
) -> (String, Option<String>, Vec<Value>) {
    let (url, server) = serve_at("127.0.0.1", replies).await;
    let app = App::for_test("[agent_pipe]\nmax_consecutive_failures = 3", &[]);
    let mut body = searching(json!(failed_history(failures)));
    body["num_ctx"] = json!(1);
    let (out, error) = run_reply(app, body, (url, "tool-model".into()), 5.0).await;
    (out, error, server.asked())
}

async fn run_reply(
    app: Arc<App>,
    body: Value,
    lane: Lane,
    first_word: f64,
) -> (String, Option<String>) {
    let frames = fallible(move |out| async move {
        let reply = Reply {
            app: &app,
            chat_id: "c",
            model: "MiOS AI",
            out: &out,
            first_word: seconds(first_word),
        };
        reply.run(&body, lane).await
    });
    let (mut said, mut error) = (String::new(), None);
    for frame in frames.collect::<Vec<_>>().await {
        assert_eq!(error, None, "a failure is the last item");
        match frame {
            Ok(frame) => said += &frame,
            Err(why) => error = Some(why),
        }
    }
    (said, error)
}

async fn the_backends_stream() {
    let half = frame(&json!({"choices": [{"index": 0, "delta": {"content": "half"}}]}));
    let incomplete = Some("upstream_incomplete");
    // (label, replies, failed searches before, requests, in the stream, not in it, failure)
    type Row<'a> = (
        &'a str,
        Vec<(u16, String)>,
        usize,
        usize,
        &'a [&'a str],
        &'a [&'a str],
        Option<&'a str>,
    );
    let rows: Vec<Row> = vec![
        (
            "a repeated failed call gets one attempt without tools",
            vec![search("query-0"), text("Hello friend!")],
            1,
            2,
            &["Hello friend!", "repeated_tool_blocked"],
            &["\"tool_calls\""],
            None,
        ),
        (
            "and no second one",
            vec![search("query-0"), search("query-0")],
            1,
            2,
            &["blocked before execution"],
            &["\"tool_calls\""],
            None,
        ),
        (
            "too many failures: no tools from the start",
            vec![text("Hello friend!")],
            3,
            1,
            &["Hello friend!"],
            &["repeated_tool_blocked"],
            None,
        ),
        (
            "a new call goes out",
            vec![search("new")],
            1,
            1,
            &[
                r#""arguments": "{\"query\": \"new\"}"}, "index": 0}"#,
                r#""finish_reason": "tool_calls""#,
            ],
            &["blocked"],
            None,
        ),
        (
            "a context overflow is repaired",
            vec![overflow(), text("Opened.")],
            1,
            2,
            &["Opened.", "context_overflow"],
            &[],
            None,
        ),
        (
            "once",
            vec![overflow(), overflow()],
            1,
            2,
            &[],
            &["[DONE]"],
            incomplete,
        ),
        (
            "a broken stream is never asked for again",
            vec![(200, half)],
            1,
            1,
            &["half"],
            &["[DONE]"],
            incomplete,
        ),
        (
            "nothing said",
            vec![(200, sse(&[], "stop"))],
            1,
            1,
            &[],
            &["[DONE]"],
            Some("empty_final"),
        ),
    ];
    for (label, replies, failures, requests, with, without, failure) in rows {
        let (out, error, asked) = answer(&replies, failures).await;
        assert_eq!(
            (asked.len(), error.as_deref()),
            (requests, failure),
            "{label}: {out}"
        );
        assert_eq!(
            out.ends_with("data: [DONE]\n\n"),
            failure.is_none(),
            "{label}: {out}"
        );
        for part in with {
            assert!(out.contains(part), "{label}: {part} in {out}");
        }
        for part in without {
            assert!(!out.contains(part), "{label}: no {part} in {out}");
        }
        let first = &asked[0];
        assert!(first.get("num_ctx").is_none(), "{label}");
        assert_eq!(
            first.get("tools").is_none(),
            failures == 3,
            "{label}: {first}"
        );
        if failures == 1 {
            assert_eq!(first["parallel_tool_calls"], false, "{label}");
        }
        if label.starts_with("a repeated") || failures == 3 {
            // The context budget drops an empty tool list with its choice; the order to answer without tools goes
            // to the system messages, before the question.
            let last = asked.last().unwrap();
            assert!(last.get("tools").is_none() && last.get("tool_choice").is_none());
            let order = &last["messages"][1];
            assert_eq!(order["role"], "system", "{label}");
            assert!(
                py::str(&order["content"]).starts_with(
                    "A repeated failed or unavailable tool call was blocked before execution."
                ),
                "{label}: {order}"
            );
            assert_eq!(last["messages"][2], failed_history(0)[0], "{label}");
        }
    }
}

/// The client gets a search with this year in place of one the model made up.
async fn a_streamed_search_has_the_current_year() {
    let (url, _server) = serve_at("127.0.0.1", &[search("JDM cars 2024")]).await;
    let body = searching(json!([{"role": "user", "content": "the latest JDM cars"}]));
    let app = App::for_test("", &[]);
    let (out, error) = run_reply(app, body, (url, "tool-model".into()), 5.0).await;
    let this_year = chrono::Local::now().format("JDM cars %Y").to_string();
    assert!(error.is_none() && out.contains(&this_year), "{out}");
}

/// A lane still reading a long prompt says nothing, not even a header; after the first heartbeat the next lane answers.
async fn a_silent_backend_gives_way() {
    let ((silent, slow), (card, fast)) = (
        serve_at("127.0.0.1", &[]).await,
        serve_at("127.0.0.1", &[]).await,
    );
    let app = App::for_test("", &backend_env(&card, "good"));
    let body = searching(question());
    let reply = run_reply(app, body, (silent, "silent".into()), 0.2);
    let (out, error) = tokio::time::timeout(Duration::from_secs(30), reply)
        .await
        .expect("the silent backend gives way");
    assert_eq!(error, None, "{out}");
    assert!(
        out.contains("no_first_word") && out.contains("\"fact.\""),
        "{out}"
    );
    assert_eq!((slow.asked().len(), fast.asked().len()), (1, 1));
    assert_eq!(
        (slow.closed(), &fast.asked()[0]["model"]),
        (1, &json!("good"))
    );
}

fn backend_env<'a>(url: &'a str, model: &'a str) -> [(&'a str, &'a str); 6] {
    [
        ("MIOS_AGENT_PIPE_TOOL_BACKEND", url),
        ("MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", model),
        ("MIOS_AGENT_PIPE_BACKEND", url),
        ("MIOS_AGENT_PIPE_BACKEND_MODEL", model),
        ("MIOS_IDENTITY_HOSTNAME", "here"),
        ("MIOS_GPU_STATE_FILE", "/nonexistent"),
    ]
}

/// An App with a tool backend and these lanes beside it.
struct Desk {
    app: Arc<App>,
    url: String,
    backend: Arc<Model>,
    lanes: Vec<Arc<Model>>,
}

async fn desk(more: &str, model: &str, replies: &[(u16, String)], lanes: &[&str]) -> Desk {
    let (url, backend) = serve_at("127.0.0.1", replies).await;
    // Lanes get as long after the answer as before it: waiting for a silent one shows.
    let toml = council_toml(30.0, 30.0, 0.0, 0.0) + more;
    let app = App::for_test(&toml, &backend_env(&url, model));
    let lanes = join(&app, "127.0.0.1", lanes, json!({})).await;
    Desk {
        app,
        url,
        backend,
        lanes,
    }
}

impl Desk {
    async fn complete(&self, body: &Value, streaming: bool, id: &str) -> String {
        let reply = tools_council_complete(&self.app, body, streaming, id, "MiOS AI").await;
        let body = axum::body::to_bytes(reply.into_body(), 1 << 20).await;
        String::from_utf8(body.unwrap().to_vec()).unwrap()
    }
}

async fn whole_answers() {
    let q = json!({"role": "user", "content": "q"});
    let whole = |message: Value| (200, json!({"choices": [{"message": message}]}).to_string());
    let said = || whole(json!({"role": "assistant", "content": "answer"}));
    let lookup = json!({"role": "assistant", "content": "", "tool_calls": [call("fc_1", "list_attached_knowledge", "{}")]});
    let found = json!({"role": "tool", "tool_call_id": "fc_1", "name": "list_attached_knowledge",
        "content": "<attached_knowledge/>"});
    let off = "council_default = false\n";
    for (label, more, messages, council) in [
        ("a question", "", json!([q]), true),
        ("switched off", off, json!([q]), false),
        (
            "a tool result goes on",
            "",
            json!([q, {"role": "tool", "content": "r"}]),
            false,
        ),
        (
            "grounding after the question",
            "",
            json!([q, {"role": "system", "content": "web grounding"}]),
            true,
        ),
        (
            "the client's own lookup",
            "",
            json!([q, lookup, found]),
            true,
        ),
    ] {
        let desk = desk(more, "scripted", &[said()], &["good"]).await;
        let out = desk.complete(&searching(messages), false, "c1").await;
        let message = &py::loads(&out).unwrap()["choices"][0]["message"];
        assert_eq!(message["content"], "answer", "{label}: {out}");
        let thoughts = py::str_or_empty(&message["reasoning_content"]);
        assert_eq!(thoughts.contains("fact."), council, "{label}: {out}");
        assert_eq!(desk.lanes[0].asked().len(), usize::from(council), "{label}");
    }

    // A tool call goes out at once, with an id, whoever still thinks.
    let mut bare = call("", "web_search", "{}");
    bare.as_object_mut().unwrap().shift_remove("id");
    let message = json!({"role": "assistant", "content": "", "tool_calls": [bare]});
    let desk_ = desk("", "scripted", &[whole(message)], &["silent"]).await;
    let start = Instant::now();
    let out = desk_.complete(&searching(json!([q])), false, "c2").await;
    let choice = &py::loads(&out).unwrap()["choices"][0];
    assert_eq!(
        choice["message"]["tool_calls"][0]["id"], "call_c2_0",
        "{out}"
    );
    let took = start.elapsed();
    assert!(
        took < Duration::from_secs(15),
        "a tool call waits for nobody: {took:?}"
    );

    // A repeated failed call is never handed to the client.
    let again = call("retry", "web_search", r#"{"query":"query-0"}"#);
    let again = whole(json!({"role": "assistant", "content": "", "tool_calls": [again]}));
    let desk = desk("", "scripted", &[again.clone(), again], &[]).await;
    let body = searching(json!(failed_history(1)));
    let out = desk.complete(&body, false, "buffered").await;
    let message = &py::loads(&out).unwrap()["choices"][0]["message"];
    assert_eq!(message["content"], GUARD_NOTICE, "{out}");
    assert!(rows(&message["tool_calls"]).is_empty(), "{out}");
    let asked = desk.backend.asked();
    assert_eq!(asked.len(), 2);
    assert!(asked[0].get("tools").is_some() && asked[1].get("tools").is_none());
    let told = asked[0]["messages"].to_string();
    assert!(
        told.contains("ALREADY FAILED"),
        "the failed call is named: {told}"
    );
}

async fn streamed_answers() {
    // A later leg: the lanes review the tool's result while an overflow is repaired.
    let desk_ = desk(
        "",
        "scripted",
        &[overflow(), text("Browser opened.")],
        &["good", "talker"],
    )
    .await;
    let opened = json!([
        {"role": "user", "content": "Launch a web browser"},
        {"role": "assistant", "content": "", "tool_calls": [call("c1", "open_app", r#"{"name":"browser"}"#)]},
        {"role": "tool", "tool_call_id": "c1", "name": "open_app", "content": r#"{"ok": true, "app": "msedge"}"#}]);
    let body = json!({"messages": opened, "tools": tools("open_app")});
    let out = desk_.complete(&body, true, "leg2").await;
    for part in [
        "\"stage\": \"council\"",
        "node:good",
        "node:talker",
        "Browser opened.",
    ] {
        assert!(out.contains(part), "{part} in {out}");
    }
    assert_eq!(
        desk_
            .backend
            .asked()
            .iter()
            .filter(|r| r["stream"] == true)
            .count(),
        2
    );
    assert_eq!(probe_backend_ctx(&desk_.app, &desk_.url).await, 24576);

    // An interrupted tool call is neither shown nor asked for again.
    let cut = call("x", "web_search", r#"{"query":"new valid query"}"#);
    let cut = frame(&json!({"choices": [{"index": 0, "delta": {"tool_calls": [cut]}}]}));
    let desk_ = desk("", "scripted", &[(200, cut)], &[]).await;
    let body = searching(json!(failed_history(1)));
    let out = desk_.complete(&body, true, "cut").await;
    assert_eq!(desk_.backend.asked().len(), 1);
    assert!(
        !out.contains("\"arguments\"") && out.contains("stream ended"),
        "{out}"
    );
    assert!(out.ends_with("data: [DONE]\n\n"), "{out}");

    // A client that leaves stops every lane, also while the tool model's whole message is awaited.
    let desk = desk("", "silent", &[], &["held-a"]).await;
    let body = searching(question());
    let mut wire = Wire::open(&desk.app, &body, "gone").await;
    wire.until(|wire| wire.thoughts() > 0).await;
    wire.while_reading(until(|| desk.backend.asked().len() == 1))
        .await;
    assert_eq!((desk.lanes[0].closed(), desk.backend.closed()), (0, 0));
    drop(wire);
    until(|| desk.lanes[0].closed() == 1 && desk.backend.closed() == 1).await;
}

async fn until(done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap();
}

/// A streamed turn as its client reads it.
struct Wire {
    body: axum::body::BodyDataStream,
    text: String,
}

impl Wire {
    async fn open(app: &Arc<App>, body: &Value, id: &str) -> Wire {
        let reply = tools_council_complete(app, body, true, id, "mios-ai").await;
        Wire {
            body: reply.into_body().into_data_stream(),
            text: String::new(),
        }
    }
    fn events(&self) -> Vec<Value> {
        let lines = self
            .text
            .lines()
            .filter_map(|line| line.strip_prefix("data: "));
        lines
            .filter(|line| *line != "[DONE]")
            .map(|line| py::loads(line).unwrap())
            .collect()
    }
    /// The words of the other lanes, by lane and channel.
    fn spoken(&self) -> std::collections::BTreeSet<(String, String)> {
        let events = self.events();
        let parts = events.iter().map(|event| &event["mios_participant"]);
        parts
            .filter(|part| part["stage"] == "council")
            .filter(|part| part["kind"] == "content" || part["kind"] == "reasoning")
            .map(|part| (py::str(&part["agent"]), py::str(&part["kind"])))
            .collect()
    }
    fn thoughts(&self) -> usize {
        self.spoken().len()
    }
    /// What the choices of all chunks have at this place.
    fn choices(&self, at: &str) -> Vec<Value> {
        let events = self.events();
        let found = events
            .iter()
            .filter_map(|event| event["choices"][0].pointer(at));
        found.filter(|value| py::truthy(value)).cloned().collect()
    }
    /// Read on; false at the end.
    async fn next(&mut self) -> bool {
        let Some(piece) = self.body.next().await else {
            return false;
        };
        self.text
            .push_str(std::str::from_utf8(&piece.unwrap()).unwrap());
        true
    }
    /// Read on until `other` is done: a turn stands still while nobody reads it.
    async fn while_reading(&mut self, other: impl Future<Output = ()>) {
        tokio::select! {
            () = other => {}
            () = async { while self.next().await {} } => panic!("the stream ended early"),
        }
    }
    async fn until(&mut self, done: impl Fn(&Wire) -> bool) {
        let read = async {
            while !done(self) {
                assert!(self.next().await, "{}", self.text);
            }
        };
        let read = tokio::time::timeout(Duration::from_secs(20), read).await;
        assert!(read.is_ok(), "nothing more after {}", self.text);
    }
}

/// A client with many tools: the answer starts at once, the other lanes think along, and what it lacks follows it.
async fn a_harness_turn(mode: &str) {
    let second = if mode == "partial-error" {
        "held-broken"
    } else {
        "held-b"
    };
    let last = if mode == "tool-call" {
        "held-call"
    } else {
        "held-final"
    };
    let desk = desk("", last, &[], &["held-a", second]).await;
    let name = |n| {
        if n == 0 {
            "system_status".to_owned()
        } else {
            format!("tool_{n}")
        }
    };
    let tools: Vec<Value> = (0..16).map(|n| tools(&name(n))[0].clone()).collect();
    let mut body = json!({"messages": [{"role": "user", "content": "Check actual state."}], "tools": tools, "max_tokens": 19});
    if mode == "opt-out" {
        body["chat_template_kwargs"] = json!({"enable_thinking": false});
    }
    let answering = format!("{last} actual content");
    let servers = [&desk.backend, &desk.lanes[0], &desk.lanes[1]];
    let mut wire = Wire::open(&desk.app, &body, mode).await;
    wire.until(|wire| wire.choices("/delta/content").contains(&json!(answering)))
        .await;
    let all_asked = until(|| servers.iter().all(|server| server.asked().len() == 1));
    wire.while_reading(all_asked).await;
    assert!(servers.iter().all(|server| server.closed() == 0), "{mode}");
    assert!(!wire.text.contains("[DONE]"), "{mode}");
    if mode == "disconnect" {
        drop(wire);
        return until(|| servers.iter().all(|server| server.closed() == 1)).await;
    }
    for lane in &desk.lanes {
        lane.gate.send_replace(true);
    }
    let before = wire.spoken();
    // Read on while the lanes end: nothing of theirs may come between two words of the answer.
    wire.while_reading(async {
        until(|| desk.lanes.iter().all(|lane| lane.closed() == 1)).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    })
    .await;
    assert_eq!(wire.spoken(), before, "{mode}");
    assert!(
        wire.choices("/finish_reason").is_empty(),
        "{mode}: {}",
        wire.text
    );
    desk.backend.gate.send_replace(true);
    let rest = async { while wire.next().await {} };
    tokio::time::timeout(Duration::from_secs(20), rest)
        .await
        .unwrap();

    let asked = desk.backend.asked();
    assert_eq!(
        (&asked[0]["tools"], &asked[0]["max_tokens"]),
        (&json!(tools), &json!(19)),
        "{mode}"
    );
    assert!(
        !asked[0]["messages"].to_string().contains("actual content"),
        "{mode}"
    );
    for server in servers {
        let thinks = &server.asked()[0]["chat_template_kwargs"]["enable_thinking"];
        assert_eq!(*thinks, mode != "opt-out", "{mode}");
    }
    assert_eq!(wire.text.matches("data: [DONE]").count(), 1, "{mode}");
    let said: String = wire.choices("/delta/content").iter().map(py::str).collect();
    let calls = wire.choices("/delta/tool_calls/0/id");
    let finish = wire.choices("/finish_reason");
    if mode == "tool-call" {
        assert_eq!(
            (calls, finish),
            (vec![json!("frontend-read")], vec![json!("tool_calls")])
        );
        assert_eq!(asked.len(), 1, "nothing is added to a tool call");
    } else {
        assert_eq!((calls, finish), (vec![], vec![json!("stop")]), "{mode}");
        assert_eq!(said, format!("{answering}\n\nand one more fact"), "{mode}");
        assert_eq!(asked.len(), 2, "{mode}");
        let given = asked[1]["messages"].as_array().unwrap().last().unwrap();
        let given = py::loads(given["content"].as_str().unwrap()).unwrap();
        let mut others: Vec<String> = rows(&given["others"]).iter().map(py::str).collect();
        others.sort();
        let both = ["held-a actual content", "held-b actual content"];
        let whole = if mode == "partial-error" {
            &both[..1]
        } else {
            &both[..]
        };
        assert_eq!(others, whole, "{mode}");
        let channels = ["held-a", second].map(|lane| {
            ["content", "reasoning"].map(|channel| (format!("node:{lane}"), channel.to_owned()))
        });
        assert_eq!(
            wire.spoken(),
            channels.into_iter().flatten().collect(),
            "{mode}"
        );
    }
    let named = |event: &Value| event.get("model").is_none_or(|model| model == "mios-ai");
    assert!(wire.events().iter().all(named), "{mode}: {}", wire.text);
    assert!(!wire.text.contains("private upstream details"), "{mode}");
}

#[tokio::test]
async fn a_turn_with_client_tools_streams_one_answer_and_never_repeats_a_failed_call() {
    let app = App::for_test("", &[]);
    for (label, extra, council) in [
        ("a question", json!({}), true),
        ("any tool", json!({"tool_choice": "auto"}), true),
        ("no tool", json!({"tool_choice": " None "}), false),
        (
            "other kinds of tools",
            json!({"tools": [{"type": "namespace"}]}),
            false,
        ),
        (
            "no question",
            json!({"messages": [{"role": "assistant", "content": "x"}]}),
            false,
        ),
    ] {
        let mut body = searching(question());
        merge(&mut body, &extra);
        assert_eq!(council_applies(&app, &body), council, "{label}");
    }
    for failure in [None, Some("gone")] {
        let frames = fallible(move |out| async move {
            out.send("a").await;
            failure.map_or(Ok(()), |why| Err(why.to_owned()))
        });
        let mut expected = vec![Ok("a".to_owned())];
        expected.extend(failure.map(|why| Err(why.to_owned())));
        assert_eq!(frames.collect::<Vec<_>>().await, expected);
    }
    tokio::join!(
        the_backends_stream(),
        a_streamed_search_has_the_current_year(),
        a_silent_backend_gives_way(),
        whole_answers(),
        streamed_answers(),
        a_harness_turn("normal"),
        a_harness_turn("partial-error"),
        a_harness_turn("disconnect"),
        a_harness_turn("tool-call"),
        a_harness_turn("opt-out"),
    );
}
