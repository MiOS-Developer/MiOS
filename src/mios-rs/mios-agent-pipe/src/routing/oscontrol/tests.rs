// AI-hint: Tests of the desktop actions: launches, closes, sessions, probes and the event stream, with stand-ins for the modules they call.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/oscontrol.rs
use super::*;
use std::collections::VecDeque;

/// What the tools answer, in order (the last answer repeats), and what this module asked for.
#[derive(Default)]
pub struct Desk {
    tools: Mutex<HashMap<String, VecDeque<Value>>>,
    calls: Mutex<Vec<(String, Value)>>,
    kept: Mutex<Vec<(&'static str, String)>>,
}
impl Part for Desk {
    fn build(_: &App) -> Self {
        Desk::default()
    }
}

pub mod fakes {
    use super::*;
    fn keep(app: &Arc<App>, kind: &'static str, text: String) {
        app.part::<Desk>().kept.lock().unwrap().push((kind, text));
    }
    pub async fn dispatch_mios_verb(
        app: &Arc<App>,
        tool: &str,
        args: &Value,
        _session: Option<&str>,
    ) -> Result<Value, String> {
        let desk = app.part::<Desk>();
        desk.calls.lock().unwrap().push((tool.into(), args.clone()));
        let mut tools = desk.tools.lock().unwrap();
        let answers = tools.get_mut(tool).ok_or("no such tool")?;
        let answer = if answers.len() > 1 {
            answers.pop_front().unwrap()
        } else {
            answers[0].clone()
        };
        match answer["raise"].as_str() {
            Some(why) => Err(why.into()),
            None => Ok(answer),
        }
    }
    pub fn db_create(app: &Arc<App>, _: &str, row: &Value, _: Create<'_>) -> String {
        keep(app, "row", py::dumps(row));
        "CREATE;".into()
    }
    pub fn db_fire_post(app: &Arc<App>, sql: String) {
        keep(app, "sql", sql);
    }
    pub fn store_knowledge(
        app: &Arc<App>,
        query: &str,
        answer: &str,
        _: Option<&str>,
        _: &[Value],
    ) {
        keep(app, "query", query.into());
        keep(app, "answer", answer.into());
    }
    pub fn scratchpad_note(app: &Arc<App>, _: &str, text: &str, _: &str, _: &str) {
        keep(app, "note", text.into());
    }
    pub async fn critic_then_maybe_flow(app: &Arc<App>, text: &str, _: &Value, _: Option<&str>) {
        keep(app, "critic", text.into());
    }
    pub async fn inline_satisfaction_check(
        app: &Arc<App>,
        _: Option<&str>,
        refined: &Value,
    ) -> Option<Value> {
        keep(app, "check", py::dumps(refined));
        None
    }
    pub async fn polish_response(
        app: &Arc<App>,
        text: &str,
        _: Option<&mut Value>,
        _: PolishOptions<'_>,
    ) -> Result<Option<String>, String> {
        keep(app, "polish", text.into());
        Ok(Some("Three jobs.".into()))
    }
    pub fn strip_think_tags(text: &str) -> String {
        text.into()
    }
    pub fn loads_lenient(text: &str) -> Option<Value> {
        serde_json::from_str(text).ok()
    }
    pub fn sse_chunk(chunk: Chunk, _: &str, _: &str) -> String {
        let end = chunk
            .finish_reason
            .map_or(String::new(), |r| format!("[{r}]"));
        format!("{}{end}", chunk.content.unwrap_or(""))
    }
    pub fn sse_status(
        _: &Arc<App>,
        _: &str,
        _: &str,
        _: &str,
        label: &str,
        _: bool,
        _: Option<&str>,
    ) -> String {
        format!("<{label}>")
    }
    pub fn sse_status_phase(
        _: &Arc<App>,
        _: &str,
        _: &str,
        phase: &str,
        _: bool,
        _: Option<&str>,
    ) -> String {
        format!("<{phase}>")
    }
}

fn target() -> Value {
    json!({"id": "pc", "platform": "linux", "session_id": "seat", "backend": "hyprland"})
}
fn desktop(target: &Value, titles: &[&str]) -> Value {
    let windows: Vec<Value> = titles
        .iter()
        .map(|t| json!({"id": t, "title": t}))
        .collect();
    let output = json!({"local": true, "execution_target": target, "windows": windows});
    json!({"success": true, "exit_code": 0, "output": output.to_string()})
}
fn receipt(code: i64, receipt: Value) -> Value {
    json!({"success": code == 0, "exit_code": code, "output": receipt.to_string(), "stderr": "said"})
}
fn app(verb: &str, answers: Vec<Value>, desktops: Vec<Value>) -> Arc<App> {
    let app = App::for_test(
        "",
        &[
            ("MIOS_OS_CONTROL_LAUNCH_VERIFY_S", "0"),
            ("MIOS_OS_CONTROL_RETRY_SETTLE_S", "0"),
            ("MIOS_OS_CONTROL_ENUM_RETRY_SETTLE_S", "0"),
        ],
    );
    let named = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
    app.preset(VerbSets {
        fastpath: BTreeSet::new(),
        os_control_action: named(&["open_app", "focus_window", "close_window"]),
        launch_triggers: BTreeSet::new(),
    });
    *app.part::<Desk>().tools.lock().unwrap() = HashMap::from([
        (verb.to_owned(), answers.into()),
        ("cu_window_list".to_owned(), desktops.into()),
    ]);
    app
}
fn turn(streaming: bool) -> OsTurn<'static> {
    OsTurn {
        streaming,
        chat_id: "c",
        model: "m",
        session_id: Some("session:1"),
        last_user_text: "do it",
        persona_system: "",
    }
}
fn asked(app: &Arc<App>, tool: &str) -> Vec<Value> {
    let desk = app.part::<Desk>();
    let calls = desk.calls.lock().unwrap();
    calls
        .iter()
        .filter(|call| call.0 == tool)
        .map(|call| call.1.clone())
        .collect()
}
fn kept(app: &Arc<App>, kind: &str) -> Vec<String> {
    let desk = app.part::<Desk>();
    let kept = desk.kept.lock().unwrap();
    kept.iter()
        .filter(|row| row.0 == kind)
        .map(|row| row.1.clone())
        .collect()
}
async fn body(reply: Response) -> String {
    let bytes = axum::body::to_bytes(reply.into_body(), 1 << 20).await;
    String::from_utf8(bytes.unwrap().to_vec()).unwrap()
}
/// The sentence and the evidence of an answer.
async fn answer(app: &Arc<App>, tool: &str, args: Value) -> (String, Value) {
    let reply = respond_os_control(app, tool, &args, None, turn(false)).await;
    let reply: Value = serde_json::from_str(&body(reply).await).unwrap();
    let text = reply["choices"][0]["message"]["content"].as_str().unwrap();
    let (said, rest) = text.split_once("\n\n<details").unwrap();
    let json = rest.split_once("```json\n").unwrap().1;
    let json = json.split_once("\n```").unwrap().0;
    (said.to_owned(), serde_json::from_str(json).unwrap())
}
const CALM: &[&str] = &["Terminal"];
const OPENED: &[&str] = &["Terminal", "OBS Studio"];

#[tokio::test]
async fn a_launch_is_only_claimed_when_its_window_is_seen() {
    let here = json!({"dispatched": true, "execution_target": target()});
    let mut elsewhere = here.clone();
    elsewhere["execution_target"]["session_id"] = "other".into();
    let unproven = "The launch command for OBS succeeded, but I couldn't verify its window. I can't confirm that it opened.";
    let waiting = "The launch request for OBS was dispatched, but its window has not appeared within the verification timeout. Do not retry automatically; check open windows shortly if it is still starting.";
    let open = "OBS is open; its window was verified.";
    for (result, after, said, status) in [
        (receipt(0, here.clone()), OPENED, open, "verified"),
        (receipt(69, here.clone()), OPENED, open, "verified"),
        (
            receipt(69, here.clone()),
            CALM,
            waiting,
            "dispatched_unconfirmed",
        ),
        (
            receipt(0, here.clone()),
            &["Terminal", "Other"],
            unproven,
            "failed",
        ),
        (receipt(0, elsewhere), OPENED, unproven, "failed"),
        (
            receipt(0, json!({"dispatched": true})),
            OPENED,
            unproven,
            "failed",
        ),
        (
            receipt(3, json!({})),
            OPENED,
            "I couldn't open OBS. The command failed (exit code 3).",
            "failed",
        ),
    ] {
        let desktops = vec![desktop(&target(), CALM), desktop(&target(), after)];
        let app = app("open_app", vec![result.clone()], desktops);
        let (text, evidence) = answer(&app, "open_app", json!({"name": "OBS"})).await;
        assert_eq!(text, said);
        assert_eq!(evidence["window_change"]["verified"], status == "verified");
        assert_eq!(evidence["tool_result"]["stderr"], "said");
        assert_eq!(
            asked(&app, "open_app").len(),
            1,
            "a launch is never repeated"
        );
        assert!(kept(&app, "polish").is_empty());
        if status == "failed" && said != unproven {
            // It never looked again, so no window counts as closed.
            let note = "open_app OBS -> no visible window change detected";
            assert_eq!(kept(&app, "note"), [note]);
        }
        let last = get_last_launch_attempt(&app, None).unwrap();
        assert_eq!(
            (&last["status"], &last["target_name"]),
            (&json!(status), &json!("OBS"))
        );
    }
}

#[tokio::test]
async fn what_a_launch_leaves_behind() {
    let result = receipt(0, json!({"fired": true, "execution_target": target()}));
    let desktops = vec![desktop(&target(), CALM), desktop(&target(), OPENED)];
    let app = app("open_app", vec![result], desktops);
    let (_, evidence) = answer(&app, "open_app", json!({"name": "obs"})).await;
    assert_eq!(
        evidence["window_change"],
        json!({
            "verified": true, "execution_target": target(), "attempts": 1,
            "before_available": true, "after_available": true, "before_errors": [], "after_errors": [],
            "before_count": 1, "after_count": 2, "opened": ["OBS Studio"], "closed": [],
        })
    );
    assert_eq!(
        evidence["session_inventory"],
        json!({
            "sessions": [{"execution_target": target(), "available": true, "registration_id": null}],
            "errors": [],
        })
    );
    assert_eq!(
        kept(&app, "query"),
        ["open desktop windows after open_app obs"]
    );
    assert_eq!(
        kept(&app, "answer"),
        [
            "OS-control action `open_app` (target='obs').\nOpen windows BEFORE (1): [Terminal].\n\
          Open windows AFTER (2): [Terminal, OBS Studio].\nDelta: opened: OBS Studio."
        ]
    );
    assert_eq!(kept(&app, "note"), ["open_app obs -> opened: OBS Studio"]);
    assert_eq!(kept(&app, "sql"), ["CREATE, session = session:1;"]);
    assert!(kept(&app, "critic").is_empty());
}

#[tokio::test]
async fn a_requested_session_binds_the_launch() {
    let result = receipt(0, json!({"fired": true, "execution_target": target()}));
    let desktops = || vec![desktop(&target(), CALM), desktop(&target(), OPENED)];
    let ready = app("open_app", vec![result.clone()], desktops());
    let args = json!({"name": "OBS", "session": "seat"});
    let (text, _) = answer(&ready, "open_app", args.clone()).await;
    assert_eq!(text, "OBS is open; its window was verified.");
    assert_eq!(
        asked(&ready, "open_app"),
        [json!({"name": "OBS", "session": "pc"})]
    );

    let gone = app("open_app", vec![result], desktops());
    let away = json!({"name": "OBS", "session": "offline"});
    let (_, evidence) = answer(&gone, "open_app", away).await;
    assert!(asked(&gone, "open_app").is_empty());
    assert_eq!(
        evidence["tool_result"]["stderr"],
        "Requested desktop execution session is unavailable or ambiguous"
    );

    let mut other = target();
    other["session_id"] = "changed".into();
    let result = receipt(0, json!({"fired": true, "execution_target": other}));
    let moved = app("open_app", vec![result], desktops());
    let (_, evidence) = answer(&moved, "open_app", args).await;
    assert_eq!(evidence["tool_result"]["success"], false);

    let focus = app("focus_window", vec![receipt(0, json!({}))], desktops());
    let args = json!({"title": "OBS", "session": "seat"});
    answer(&focus, "focus_window", args).await;
    assert!(asked(&focus, "focus_window").is_empty());
}

#[tokio::test]
async fn a_close_is_retried_until_the_window_is_gone_and_a_refusal_is_not() {
    let done = receipt(0, json!({"ok": true, "execution_target": target()}));
    let (full, calm) = (desktop(&target(), OPENED), desktop(&target(), CALM));
    let args = json!({"title": "OBS"});
    let desktops = vec![full.clone(), full.clone(), full.clone(), calm];
    let slow = app("close_window", vec![done.clone()], desktops);
    let (text, evidence) = answer(&slow, "close_window", args.clone()).await;
    assert_eq!(text, "Verified: close window took effect for OBS.");
    assert_eq!(evidence["window_change"]["attempts"], 2);
    assert_eq!(evidence["window_change"]["closed"], json!(["OBS Studio"]));

    let stuck = app("close_window", vec![done], vec![full.clone()]);
    let (text, _) = answer(&stuck, "close_window", args.clone()).await;
    assert_eq!(
        text,
        "I couldn't verify that close window took effect for OBS."
    );
    assert_eq!(asked(&stuck, "close_window").len(), 2);

    let denied = app("focus_window", vec![receipt(126, json!({}))], vec![full]);
    let (text, _) = answer(&denied, "focus_window", args).await;
    assert_eq!(
        text,
        "I couldn't focus window. The command failed (exit code 126)."
    );
    assert_eq!(asked(&denied, "focus_window").len(), 1);
    assert_eq!(get_last_launch_attempt(&denied, None), None);
}

#[tokio::test]
async fn a_verb_that_changes_nothing_is_put_into_words() {
    let result = json!({"success": true, "exit_code": 0, "output": " 3 jobs \n", "stderr": ""});
    let app = app("schedule_list", vec![result], vec![]);
    let (text, evidence) = answer(&app, "schedule_list", json!({})).await;
    assert_eq!(text, "Three jobs.");
    assert_eq!(evidence.get("window_change"), None);
    assert!(asked(&app, "cu_window_list").is_empty());
    assert!(kept(&app, "polish")[0].ends_with("follow-ups.\n\nexit_code=0\nstdout:\n3 jobs\n"));
    assert_eq!(
        kept(&app, "check"),
        [
            r#"{"intent": "dispatch", "intended_outcome": "perform the schedule_list action the operator asked for", "refined_text": "do it"}"#
        ]
    );
    tokio::task::yield_now().await;
    assert_eq!(kept(&app, "critic"), ["do it"]);
}

#[tokio::test]
async fn the_stream_tells_each_step_and_never_claims_a_broken_action() {
    let result = receipt(0, json!({"fired": true, "execution_target": target()}));
    let desktops = vec![desktop(&target(), CALM), desktop(&target(), OPENED)];
    let good = app("open_app", vec![result], desktops.clone());
    let args = json!({"name": "OBS"});
    let reply = respond_os_control(&good, "open_app", &args, None, turn(true)).await;
    assert_eq!(
        reply.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    let text = body(reply).await;
    let steps = "<prompt><route><opening obs><checking it opened><centering it><result ready>";
    assert!(
        text.starts_with(&format!("{steps}OBS is open; its window was verified.")),
        "{text}"
    );
    assert!(text.ends_with("</details><tool_done>[stop]data: [DONE]\n\n"));

    let broken = app(
        "open_app",
        vec![json!({"raise": "secret detail"})],
        desktops,
    );
    let reply = respond_os_control(&broken, "open_app", &args, None, turn(true)).await;
    let text = body(reply).await;
    assert!(text.contains("I couldn't complete or verify the OS-control action."));
    assert!(!text.contains("secret detail"));
    let reply = respond_os_control(&broken, "open_app", &args, None, turn(false)).await;
    assert_eq!(reply.status(), 500);
}

#[tokio::test]
async fn an_action_outlives_its_caller() {
    let result = receipt(0, json!({"fired": true, "execution_target": target()}));
    let start = || {
        app(
            "open_app",
            vec![result.clone()],
            vec![desktop(&target(), CALM)],
        )
    };
    let recorded = |app: Arc<App>| async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            while kept(&app, "sql").is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    };
    let args = json!({"name": "OBS"});
    let streamed = start();
    let reply = respond_os_control(&streamed, "open_app", &args, None, turn(true)).await;
    let mut pieces = reply.into_body().into_data_stream();
    for _ in 0..3 {
        pieces.next().await;
    }
    drop(pieces);
    recorded(streamed).await;

    let whole = start();
    let mut reply = respond_os_control(&whole, "open_app", &args, None, turn(false));
    assert!(futures_util::poll!(&mut reply).is_pending());
    drop(reply);
    recorded(whole).await;
}

/// An executor on loopback: its window list, and the bodies sent to /window/center.
async fn executor(windows: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    let moved = Arc::new(Mutex::new(Vec::new()));
    let held = moved.clone();
    let app = axum::Router::new()
        .route(
            "/windows",
            axum::routing::get(move || async move { Json(windows) }),
        )
        .route(
            "/window/center",
            axum::routing::post(move |Json(body): Json<Value>| async move {
                held.lock().unwrap().push(body);
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, moved)
}

#[tokio::test]
async fn probes_are_merged_and_the_largest_window_is_centred() {
    let node = json!({"id": "node", "platform": "windows", "session_id": "2", "backend": "win32"});
    let rows = json!([
        {"hwnd": 1, "title": "OBS tip", "w": 100, "h": 100},
        {"hwnd": 2, "title": "OBS", "w": 800, "h": 600},
        {"hwnd": 3, "title": "OBS small", "w": 300, "h": 300},
    ]);
    let listed = json!({"ok": true, "execution_target": node, "windows": rows});
    let (url, moved) = executor(listed).await;
    let text = format!(
        "[os_control.nodes.console]\nendpoint = \"{url}\"\n\
         [os_control.nodes.gone]\nendpoint = \"http://127.0.0.1:1\"\n\
         [os_control.nodes.lost]\nendpoint = \"{url}/nothing\""
    );
    let app = App::for_test(&text, &[("MIOS_OS_CONTROL_ENUM_RETRY_SETTLE_S", "0")]);
    let tools = HashMap::from([("cu_window_list".into(), [desktop(&target(), CALM)].into())]);
    *app.part::<Desk>().tools.lock().unwrap() = tools;
    let snapshot = enumerate_windows(&app).await;
    assert_eq!(
        (&snapshot["ok"], &snapshot["count"]),
        (&json!(true), &json!(4))
    );
    assert_eq!(
        snapshot["sources"],
        json!({"computer-use": true, "console": true, "gone": false, "lost": false})
    );
    assert_eq!(
        snapshot["session_aliases"],
        json!({"os_control.nodes.console": "node", "console": "node"})
    );
    let errors = snapshot["errors"].as_array().unwrap();
    assert!(errors[0].as_str().unwrap().starts_with("gone: "));
    assert_eq!(errors[1], "lost: HTTP 404");
    assert_eq!(center_windows(&app, windows(&snapshot)).await, ["OBS"]);
    assert_eq!(*moved.lock().unwrap(), [json!({"hwnd": 2})]);
}

#[tokio::test]
async fn a_failed_or_contradicting_probe_is_not_an_empty_desktop() {
    let mut other = target();
    other["session_id"] = "different".into();
    for (extra, ok, error) in [
        (json!({"operator_context": target()}), true, ""),
        (
            json!({"operator_context": other}),
            false,
            "computer-use: native probe target differs from its operator context",
        ),
        (
            json!({"exit_code": 1, "stderr": "Wayland unavailable"}),
            false,
            "computer-use: Wayland unavailable",
        ),
    ] {
        let mut probe = desktop(&target(), &[]);
        for (key, value) in extra.as_object().unwrap() {
            probe[key] = value.clone();
        }
        let app = app("x", vec![], vec![probe]);
        let snapshot = enumerate_windows(&app).await;
        assert_eq!(snapshot["ok"], ok);
        assert_eq!(snapshot["errors"][0].as_str().unwrap_or(""), error);
        let probes = if ok { 1 } else { 3 };
        assert_eq!(asked(&app, "cu_window_list").len(), probes);
    }
    let same_name = |id: &str| {
        let mut of = target();
        of["id"] = id.into();
        Ok(
            json!({"execution_target": of, "targets": {id: of}, "target_aliases": ["tv"], "windows": []}),
        )
    };
    let merged = merge_probes(vec![
        ("a".into(), same_name("1")),
        ("b".into(), same_name("2")),
        (
            "c".into(),
            Ok(json!({"targets": {"1": {"id": "1"}}, "windows": [{"id": 1}]})),
        ),
    ]);
    assert_eq!(merged["session_aliases"], json!({"tv": null}));
    assert_eq!(
        merged["errors"],
        json!(["Conflicting execution session identities"])
    );
    assert_eq!(merged["count"], 0);
}

#[tokio::test]
async fn launches_are_remembered_per_conversation_until_they_expire() {
    use crate::server::registries::ConvKey;
    let app = App::for_test("", &[("MIOS_LAST_WINDOW_CAP", "2")]);
    ctx::scope(async {
        ctx::set(ConvKey("chat".into()));
        let args = json!({"app": "Shell"});
        record_launch_attempt(&app, "open_app", &args, "failed", 1, None, Some("ignored"));
        assert_eq!(
            get_last_launch_attempt(&app, None).unwrap()["verb"],
            "open_app"
        );
        assert_eq!(get_last_launch_attempt(&app, Some("other")), None);
        for chat in ["two", "three"] {
            ctx::set(ConvKey(chat.into()));
            record_launch_attempt(&app, "open_app", &args, "failed", 1, None, None);
        }
        assert_eq!(get_last_launch_attempt(&app, Some("chat")), None);
        let attempts = app.part::<LaunchAttempts>();
        let old = json!(py::now() - 601.0);
        attempts
            .by_conversation
            .lock()
            .unwrap()
            .get_mut("three")
            .unwrap()["timestamp"] = old;
        assert_eq!(get_last_launch_attempt(&app, None), None);
    })
    .await;
}

#[test]
fn verbs_are_listed_one_per_line() {
    let catalog = json!({
        "open_app": {"sig": "app", "desc": "Launch an app"},
        "schedule": {"sig": "when, task", "desc": "Schedule a task\nlater"},
    });
    let verbs = ["schedule", "open_app", "zz"].map(str::to_owned).into();
    assert_eq!(
        render(&verbs, &catalog),
        "  open_app(app) -- Launch an app\n  schedule(when, task) -- Schedule a task later\n  zz() -- "
    );
    assert_eq!(render(&BTreeSet::new(), &catalog), "");
}
