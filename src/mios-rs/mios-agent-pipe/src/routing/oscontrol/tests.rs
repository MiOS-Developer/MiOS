// AI-hint: Tests of the desktop actions: launches, closes, sessions, probes and the event stream, with stand-ins for the modules they call.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/oscontrol.rs
use super::*;
use crate::{routing::routing::deterministic_action_route, server::registries::ConvKey};
use std::{cell::Cell, collections::VecDeque};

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

thread_local! {
    /// Whether the test on this thread runs beside Windows, where its programs are mounted.
    static BESIDE_WINDOWS: Cell<bool> = const { Cell::new(false) };
}

pub mod fakes {
    use super::*;
    pub struct Path;
    impl Path {
        pub fn new(_: &str) -> Path {
            Path
        }
        pub fn exists(&self) -> bool {
            BESIDE_WINDOWS.get()
        }
    }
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
const AT_ONCE: [(&str, &str); 3] = [
    ("MIOS_OS_CONTROL_LAUNCH_VERIFY_S", "0"),
    ("MIOS_OS_CONTROL_RETRY_SETTLE_S", "0"),
    ("MIOS_OS_CONTROL_ENUM_RETRY_SETTLE_S", "0"),
];
fn app(verb: &str, answers: Vec<Value>, desktops: Vec<Value>) -> Arc<App> {
    let app = App::for_test("", &AT_ONCE);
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
/// The answer to one action and what it left behind: the evidence, with the sentence as `said`, the arguments sent as
/// `sent`, the number of looks at the desktop as `looks`, and the launch kept for the conversation as `last`.
async fn answer(app: &Arc<App>, tool: &str, args: &Value) -> Value {
    let reply = respond_os_control(app, tool, args, None, turn(false)).await;
    let reply: Value = serde_json::from_str(&body(reply).await).unwrap();
    let text = reply["choices"][0]["message"]["content"].as_str().unwrap();
    let mut seen = evidence(text);
    seen["said"] = text.split_once("\n\n<details").unwrap().0.into();
    seen["sent"] = asked(app, tool).into();
    seen["looks"] = asked(app, "cu_window_list").len().into();
    seen["last"] = get_last_launch_attempt(app, None).into();
    for kind in ["note", "query", "answer", "sql", "polish", "check"] {
        seen[kind] = kept(app, kind).into();
    }
    seen
}
fn evidence(text: &str) -> Value {
    let json = text.split_once("```json\n").unwrap().1;
    serde_json::from_str(json.split_once("\n```").unwrap().0).unwrap()
}
/// `base` with the fields of `more` set.
fn with(mut base: Value, more: Value) -> Value {
    for (key, value) in more.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}
/// A receipt that names this desktop.
fn here(more: Value) -> Value {
    with(json!({"execution_target": target()}), more)
}
/// `target()` with one part changed.
fn other(more: Value) -> Value {
    with(target(), more)
}
const CALM: &[&str] = &["Terminal"];
const OPENED: &[&str] = &["Terminal", "OBS Studio"];

#[tokio::test]
async fn an_action_claims_only_what_was_seen() {
    let calm = || desktop(&target(), CALM);
    let opened = || desktop(&target(), OPENED);
    let obs = json!({"name": "OBS"});
    let open = "OBS is open; its window was verified.";
    let unproven = "The launch command for OBS succeeded, but I couldn't verify its window. I can't confirm that it opened.";
    let waiting = "The launch request for OBS was dispatched, but its window has not appeared within the verification timeout. Do not retry automatically; check open windows shortly if it is still starting.";
    let failed = |code: i64| format!("I couldn't open OBS. The command failed (exit code {code}).");
    let accepted = json!({"dispatched": true, "confirmed": false});
    let waits = json!({"status": "dispatched_unconfirmed", "dispatched": true, "fired": true, "confirmed": false, "launched": false});
    let with_text = |mut result: Value, before: &str| {
        result["output"] = format!("{before}{}", result["output"].as_str().unwrap()).into();
        result
    };
    // (label, arguments, result, windows after it, answer, how it is remembered, looks, more of the evidence)
    let mut launches = vec![
        (
            "its window came",
            json!({"name": "obs"}),
            receipt(0, here(json!({"fired": true}))),
            opened(),
            "obs is open; its window was verified.".into(),
            "verified",
            2,
            json!({
                "/window_change": {
                    "verified": true, "execution_target": target(), "attempts": 1,
                    "before_available": true, "after_available": true, "before_errors": [], "after_errors": [],
                    "before_count": 1, "after_count": 2, "opened": ["OBS Studio"], "closed": [],
                },
                "/session_inventory": {
                    "sessions": [{"execution_target": target(), "available": true, "registration_id": null}],
                    "errors": [],
                },
                "/query": ["open desktop windows after open_app obs"],
                "/answer": ["OS-control action `open_app` (target='obs').\nOpen windows BEFORE (1): [Terminal].\n\
                             Open windows AFTER (2): [Terminal, OBS Studio].\nDelta: opened: OBS Studio."],
                "/note": ["open_app obs -> opened: OBS Studio"],
                "/sql": ["CREATE, session = session:1;"],
                "/last/window_match": "OBS Studio",
            }),
        ),
        (
            "it ran already",
            obs.clone(),
            receipt(
                0,
                here(json!({"success": true, "target": "OBS", "already_running": true})),
            ),
            opened(),
            open.into(),
            "verified",
            2,
            json!({}),
        ),
        (
            "an unconfirmed dispatch, and then its window",
            obs.clone(),
            with_text(
                receipt(69, here(waits.clone())),
                "Mios-launch: Windows precedence\n",
            ),
            opened(),
            open.into(),
            "verified",
            2,
            json!({"/window_change/execution_target": target()}),
        ),
        (
            "an unconfirmed dispatch without a window",
            obs.clone(),
            receipt(69, here(waits.clone())),
            calm(),
            waiting.into(),
            "dispatched_unconfirmed",
            2,
            json!({"/window_change/after_available": true, "/window_change/after_errors": []}),
        ),
        (
            "an unconfirmed dispatch to another session",
            obs.clone(),
            receipt(
                69,
                json!({"status": "dispatched_unconfirmed", "dispatched": true, "fired": true,
                "execution_target": other(json!({"id": "other-node", "session_id": "other"}))}),
            ),
            opened(),
            waiting.into(),
            "dispatched_unconfirmed",
            2,
            json!({"/window_change/after_available": false}),
        ),
        (
            "a window of another program",
            obs.clone(),
            receipt(0, here(accepted.clone())),
            desktop(&target(), &["Terminal", "Unrelated application"]),
            unproven.into(),
            "failed",
            2,
            json!({"/window_change/opened": ["Unrelated application"]}),
        ),
        (
            "another session under the same id",
            obs.clone(),
            receipt(
                0,
                json!({"dispatched": true, "execution_target": other(json!({"session_id": "other"}))}),
            ),
            opened(),
            unproven.into(),
            "failed",
            2,
            json!({}),
        ),
        (
            "another machine",
            obs.clone(),
            receipt(
                0,
                json!({"execution_target": other(json!({"id": "windows", "platform": "windows"}))}),
            ),
            opened(),
            unproven.into(),
            "failed",
            2,
            json!({"/window_change/after_count": 0}),
        ),
        (
            "no destination",
            obs.clone(),
            receipt(0, accepted.clone()),
            opened(),
            unproven.into(),
            "failed",
            2,
            json!({}),
        ),
        (
            "a command that failed",
            obs.clone(),
            with(
                receipt(1, here(accepted)),
                json!({"stderr": "MiOS launch: obsstudio"}),
            ),
            opened(),
            failed(1),
            "failed",
            1,
            // It never looked again, so no window counts as closed.
            json!({"/note": ["open_app OBS -> no visible window change detected"]}),
        ),
        (
            "a command that failed without a receipt",
            obs.clone(),
            json!({"success": false, "exit_code": 3, "output": "", "stderr": "launch call failed"}),
            opened(),
            failed(3),
            "failed",
            1,
            json!({
                "/window_change/before_available": true, "/window_change/before_errors": [],
                "/window_change/after_available": false, "/window_change/after_errors": [],
                "/note": ["open_app OBS -> no visible window change detected"],
            }),
        ),
        (
            "typographic dashes",
            json!({"name": "dark\u{2011}theme editor"}),
            receipt(0, here(json!({}))),
            desktop(&target(), &["Terminal", "Dark-Theme Editor"]),
            "dark-theme editor is open; its window was verified.".into(),
            "verified",
            2,
            json!({"/sent": [{"name": "dark-theme editor"}]}),
        ),
        (
            "a session that is there",
            json!({"name": "OBS", "session": "seat"}),
            receipt(0, here(json!({"fired": true}))),
            opened(),
            open.into(),
            "verified",
            2,
            json!({"/sent": [{"name": "OBS", "session": "pc"}]}),
        ),
        (
            "a session that is gone",
            json!({"name": "OBS", "session": "offline"}),
            receipt(0, here(json!({"fired": true}))),
            opened(),
            failed(1),
            "failed",
            1,
            json!({"/sent": [], "/tool_result": {"success": false, "exit_code": 1, "output": "",
                "stderr": "Requested desktop execution session is unavailable or ambiguous"}}),
        ),
        (
            "a receipt of another session than the one asked for",
            json!({"name": "OBS", "session": "seat"}),
            receipt(
                0,
                json!({"fired": true, "execution_target": other(json!({"session_id": "changed"}))}),
            ),
            opened(),
            failed(1),
            "failed",
            1,
            json!({
                "/sent": [{"name": "OBS", "session": "pc"}],
                "/tool_result/success": false,
                "/tool_result/exit_code": 1,
                "/tool_result/stderr": "Dispatch receipt does not match the requested execution session",
            }),
        ),
    ];
    for unattested in [
        here(json!({"status": "not_dispatched", "dispatched": false})),
        here(json!({"status": "unknown", "dispatched": null})),
        json!({"status": "dispatched_unconfirmed", "dispatched": true, "fired": true}),
    ] {
        let result = receipt(69, unattested);
        launches.push((
            "69 unattested",
            obs.clone(),
            result,
            opened(),
            failed(69),
            "failed",
            1,
            json!({}),
        ));
    }
    for contradiction in [
        json!({"fired": false, "launched": true}),
        json!({"dispatched": false, "launched": true}),
        json!({"status": "not_dispatched"}),
        json!({"error": "failed dispatch"}),
    ] {
        let result = receipt(0, here(contradiction));
        launches.push((
            "0 contradicted",
            obs.clone(),
            result,
            opened(),
            failed(0),
            "failed",
            1,
            json!({}),
        ));
    }
    let mut rows: Vec<_> = launches
        .into_iter()
        .map(|(label, args, result, after, said, status, looks, more)| {
            let want = json!({
                "/said": said, "/looks": looks, "/last/status": status, "/last/verb": "open_app",
                "/last/target_name": args["name"].as_str().unwrap().replace('\u{2011}', "-"),
                "/window_change/verified": status == "verified",
            });
            let more = with(want, more);
            (label, "open_app", args, result, vec![calm(), after], more)
        })
        .collect();

    let title = json!({"title": "OBS"});
    let done = receipt(0, here(json!({"ok": true})));
    let blind = json!({"success": false, "exit_code": 1, "output": "", "stderr": "blind"});
    rows.extend([
        (
            "a desktop that cannot be seen",
            "open_app",
            obs.clone(),
            receipt(0, here(json!({}))),
            vec![blind],
            // Each look is tried three times.
            json!({"/said": unproven, "/looks": 6, "/window_change/verified": false, "/window_change/after_available": false}),
        ),
        (
            "a close that takes a second try",
            "close_window",
            title.clone(),
            done.clone(),
            vec![opened(), opened(), opened(), calm()],
            json!({
                "/said": "Verified: close window took effect for OBS.", "/sent": [title, title], "/looks": 4,
                "/window_change/verified": true, "/window_change/attempts": 2, "/window_change/closed": ["OBS Studio"],
                "/last": null,
            }),
        ),
        (
            "a close without effect",
            "close_window",
            title.clone(),
            done,
            vec![opened()],
            json!({
                "/said": "I couldn't verify that close window took effect for OBS.", "/sent": [title, title],
                "/looks": 4, "/window_change/verified": false,
            }),
        ),
        (
            "a refusal is not tried again and starts nothing",
            "focus_window",
            title.clone(),
            with(receipt(126, json!({})), json!({"stderr": "human approval required"})),
            vec![opened()],
            json!({"/said": "I couldn't focus window. The command failed (exit code 126).", "/looks": 2, "/last": null}),
        ),
        (
            "only a launch can name its session",
            "focus_window",
            json!({"title": "OBS", "session": "seat"}),
            receipt(0, json!({})),
            vec![opened()],
            json!({"/sent": [], "/tool_result": {"success": false, "exit_code": 1, "output": "",
                "stderr": "This action does not support explicit desktop session routing"}}),
        ),
    ]);
    for (label, tool, args, result, desktops, more) in rows {
        let app = app(tool, vec![result.clone()], desktops);
        let seen = answer(&app, tool, &args).await;
        // The command ran once, its result is told as it was, and no model had a say.
        let mut want = json!({"/sent": [args], "/polish": [], "/check": []});
        for key in ["success", "exit_code", "output", "stderr"] {
            want[format!("/tool_result/{key}")] = result[key].clone();
        }
        if more.get("/tool_result").is_some() {
            want = json!({"/polish": [], "/check": []});
        }
        for (at, value) in with(want, more).as_object().unwrap() {
            assert_eq!(seen.pointer(at), Some(value), "{label}: {at}");
        }
        tokio::task::yield_now().await;
        assert!(kept(&app, "critic").is_empty(), "{label}");
    }

    // A verb that changes nothing is put into words.
    let result = json!({"success": true, "exit_code": 0, "output": " 3 jobs \n", "stderr": ""});
    let plain = app("schedule_list", vec![result], vec![]);
    let seen = answer(&plain, "schedule_list", &json!({})).await;
    assert_eq!(seen["said"], "Three jobs.");
    assert_eq!(
        (seen.get("window_change"), &seen["looks"]),
        (None, &json!(0))
    );
    let request = seen["polish"][0].as_str().unwrap();
    assert!(request.ends_with("follow-ups.\n\nexit_code=0\nstdout:\n3 jobs\n"));
    let check = r#"{"intent": "dispatch", "intended_outcome": "perform the schedule_list action the operator asked for", "refined_text": "do it"}"#;
    assert_eq!(seen["check"], json!([check]));
    tokio::task::yield_now().await;
    assert_eq!(kept(&plain, "critic"), ["do it"]);

    // The stream tells each step. It centres only a window that is the launch's own.
    let fired = receipt(0, here(json!({"fired": true})));
    let broken = json!({"raise": "secret detail"});
    let look = "<prompt><route><opening obs>";
    for (result, after, steps, said) in [
        (
            fired.clone(),
            opened(),
            "<checking it opened><centering it><result ready>",
            open.to_owned(),
        ),
        (
            fired.clone(),
            desktop(&target(), &["Terminal", "Unrelated application"]),
            "<checking it opened><result ready>",
            unproven.to_owned(),
        ),
        (receipt(1, json!({})), opened(), "<result ready>", failed(1)),
        (
            broken.clone(),
            opened(),
            "",
            "I couldn't complete or verify the OS-control action.".into(),
        ),
    ] {
        let app = app("open_app", vec![result.clone()], vec![calm(), after]);
        let reply = respond_os_control(&app, "open_app", &obs, None, turn(true)).await;
        assert_eq!(
            reply.headers()["content-type"],
            "text/event-stream; charset=utf-8",
            "{result}"
        );
        let text = body(reply).await;
        assert!(text.starts_with(&format!("{look}{steps}{said}")), "{text}");
        // Only the broken action has no block of evidence to close.
        let block = if result == broken { "" } else { "</details>" };
        let end = format!("{block}<tool_done>[stop]data: [DONE]\n\n");
        assert!(text.ends_with(&end), "{text}");
        for never in ["secret detail", "action completed"] {
            assert!(!text.contains(never), "{never}: {text}");
        }
        if result != broken {
            let verified = json!(said == open);
            assert_eq!(
                evidence(&text)["window_change"]["verified"],
                verified,
                "{text}"
            );
        }
    }
    let app_of = |result: &Value| app("open_app", vec![result.clone()], vec![calm()]);
    let reply = respond_os_control(&app_of(&broken), "open_app", &obs, None, turn(false)).await;
    assert_eq!(reply.status(), 500);

    // An action outlives its caller.
    for streaming in [true, false] {
        let left = app_of(&fired);
        let mut reply = respond_os_control(&left, "open_app", &obs, None, turn(streaming));
        if streaming {
            let mut pieces = reply.await.into_body().into_data_stream();
            for _ in 0..3 {
                pieces.next().await;
            }
        } else {
            assert!(futures_util::poll!(&mut reply).is_pending());
            drop(reply);
        }
        let recorded = async {
            while kept(&left, "sql").is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let recorded = tokio::time::timeout(Duration::from_secs(5), recorded).await;
        assert!(recorded.is_ok(), "streaming: {streaming}");
    }
}

/// An executor on loopback: its window list, and the bodies sent to /window/center.
async fn executor(windows: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    let moved = Arc::new(Mutex::new(Vec::new()));
    let held = moved.clone();
    let list = axum::routing::get(move || async move { Json(windows) });
    let center = axum::routing::post(move |Json(body): Json<Value>| async move {
        held.lock().unwrap().push(body);
    });
    let app = axum::Router::new()
        .route("/windows", list)
        .route("/window/center", center);
    (serve(app).await, moved)
}
async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

#[tokio::test]
async fn windows_launches_and_commands_are_matched_to_their_own() {
    // What the windows before and after say of a command.
    let shell = json!({"hwnd": 1, "title": "Program Manager", "proc": "explorer", "_execution_target_id": "pc"});
    let sample = json!({"hwnd": 42, "title": "Sample App - Home", "proc": "msrdc", "_execution_target_id": "pc"});
    let desk =
        |windows: Value| json!({"ok": true, "targets": {"pc": target()}, "windows": windows});
    let without = desk(json!([shell]));
    let present = desk(json!([shell, sample]));
    let blind = json!({"ok": false, "count": 0, "windows": []});
    let fired = receipt(0, here(json!({})));
    let tab = json!({"success": true, "target": "browser", "url": "https://example.com", "summary": "tab-opened-existing"});
    let (app_name, app_title) = (json!({"app": "sample app"}), json!({"title": "Sample App"}));
    let site = json!({"url": "https://example.com"});
    let says_no = json!({"success": false, "exit_code": 1, "output": fired["output"]});
    let mixed = json!({"success": true, "exit_code": 1, "output": fired["output"]});
    for (label, tool, args, result, before, after, verified) in [
        (
            "opened", "open_app", &app_name, &fired, &without, &present, true,
        ),
        (
            "no window",
            "open_app",
            &app_name,
            &fired,
            &without,
            &without,
            false,
        ),
        (
            "blind", "open_app", &app_name, &fired, &blind, &blind, false,
        ),
        (
            "closed",
            "close_window",
            &app_title,
            &fired,
            &present,
            &without,
            true,
        ),
        (
            "still there",
            "close_window",
            &app_title,
            &fired,
            &present,
            &present,
            false,
        ),
        (
            "a tab's receipt",
            "open_url",
            &site,
            &receipt(0, tab),
            &without,
            &without,
            false,
        ),
        (
            "failed", "open_app", &app_name, &says_no, &without, &present, false,
        ),
        (
            "both", "open_app", &app_name, &mixed, &without, &present, false,
        ),
    ] {
        let found = verify_os_action(tool, args, result, before, after);
        assert_eq!(found, verified, "{label}");
    }

    // One probe of the desktop.
    let listed = |more: Value| with(json!({"success": true, "exit_code": 0, "stderr": ""}), more);
    let untold = r#"{"local": true, "windows": [{"id": "obs", "title": "OBS"}]}"#;
    let pc = json!({"pc": target()});
    for (label, probe, ok, count, targets, error) in [
        (
            "empty",
            listed(json!({"output": r#"{"windows":[]}"#})),
            true,
            0,
            json!({}),
            "",
        ),
        (
            "the same operator",
            with(
                desktop(&target(), &[]),
                json!({"operator_context": target()}),
            ),
            true,
            0,
            pc.clone(),
            "",
        ),
        (
            "an operator for a local probe that names no session",
            listed(json!({"output": untold, "operator_context": target()})),
            true,
            1,
            pc,
            "",
        ),
        (
            "no operator for a forwarded probe",
            listed(
                json!({"output": untold.replace("true", "false"), "operator_context": target()}),
            ),
            true,
            1,
            json!({}),
            "",
        ),
        (
            "another operator",
            with(
                desktop(&target(), &[]),
                json!({"operator_context": other(json!({"session_id": "different"}))}),
            ),
            false,
            0,
            json!({}),
            "computer-use: native probe target differs from its operator context",
        ),
        (
            "a failure",
            with(
                desktop(&target(), &[]),
                json!({"success": false, "exit_code": 1, "stderr": "Wayland unavailable"}),
            ),
            false,
            0,
            json!({}),
            "computer-use: Wayland unavailable",
        ),
        (
            "a success that its exit code denies",
            with(
                desktop(&target(), &[]),
                json!({"success": true, "exit_code": 1, "stderr": "Wayland unavailable"}),
            ),
            false,
            0,
            json!({}),
            "computer-use: Wayland unavailable",
        ),
    ] {
        let app = app("x", vec![], vec![probe]);
        let found = enumerate_windows(&app).await;
        assert_eq!(
            (&found["ok"], &found["count"]),
            (&json!(ok), &json!(count)),
            "{label}"
        );
        assert_eq!(found["targets"], targets, "{label}");
        assert_eq!(found["errors"][0].as_str().unwrap_or(""), error, "{label}");
        let mine = target_snapshot(&found, Some(&target()));
        assert_eq!(mine["ok"], targets != json!({}), "{label}");
        let calls = app.part::<Desk>().calls.lock().unwrap().len();
        assert_eq!(calls, if ok { 1 } else { 3 }, "{label}");
    }

    // Several probes are one desktop, and the largest window is centred.
    let node = json!({"id": "node", "platform": "windows", "session_id": "2", "backend": "win32"});
    let listed = json!({"ok": true, "execution_target": node, "windows": [
        {"hwnd": 1, "title": "OBS tip", "w": 100, "h": 100},
        {"hwnd": 2, "title": "OBS", "w": 800, "h": 600},
        {"hwnd": 3, "title": "OBS small", "w": 300, "h": 300},
    ]});
    let (url, moved) = executor(listed).await;
    let text = format!(
        "[os_control.nodes.console]\nendpoint = \"{url}\"\n\
         [os_control.nodes.gone]\nendpoint = \"http://127.0.0.1:1\"\n\
         [os_control.nodes.lost]\nendpoint = \"{url}/nothing\""
    );
    let tools = |app: &Arc<App>, rows: &[(&str, Value)]| {
        let rows = rows
            .iter()
            .map(|row| (row.0.to_owned(), [row.1.clone()].into()));
        *app.part::<Desk>().tools.lock().unwrap() = rows.collect();
    };
    let app = App::for_test(&text, &AT_ONCE);
    tools(&app, &[("cu_window_list", desktop(&target(), CALM))]);
    let snapshot = enumerate_windows(&app).await;
    assert_eq!(
        (&snapshot["ok"], &snapshot["count"]),
        (&json!(true), &json!(4))
    );
    let sources = json!({"computer-use": true, "console": true, "gone": false, "lost": false});
    assert_eq!(snapshot["sources"], sources);
    let aliases = json!({"os_control.nodes.console": "node", "console": "node"});
    assert_eq!(snapshot["session_aliases"], aliases);
    let errors = snapshot["errors"].as_array().unwrap();
    assert!(errors[0].as_str().unwrap().starts_with("gone: "));
    assert_eq!(errors[1], "lost: HTTP 404");
    assert_eq!(center_windows(&app, windows(&snapshot)).await, ["OBS"]);
    assert_eq!(*moved.lock().unwrap(), [json!({"hwnd": 2})]);

    let same_name = |id: &str| {
        let of = other(json!({"id": id}));
        Ok(
            json!({"execution_target": of, "targets": {id: of}, "target_aliases": ["tv"], "windows": []}),
        )
    };
    let conflict = Ok(json!({"targets": {"1": {"id": "1"}}, "windows": [{"id": 1}]}));
    let merged = merge_probes(vec![
        ("a".into(), same_name("1")),
        ("b".into(), same_name("2")),
        ("c".into(), conflict),
    ]);
    assert_eq!(merged["session_aliases"], json!({"tv": null}));
    assert_eq!(
        merged["errors"],
        json!(["Conflicting execution session identities"])
    );
    assert_eq!(merged["count"], 0);

    // Beside Windows its own executor lists the windows; the tools do it when there is none or a Linux desktop runs.
    let (url, _) =
        executor(json!({"ok": true, "windows": [{"hwnd": 101, "title": "RemoteWin"}]})).await;
    let own = format!("[os_control]\nexecutor_endpoint = \"{url}\"");
    let seat = ("HYPRLAND_INSTANCE_SIGNATURE", "hypr-1");
    let told = |windows: Value| {
        let output =
            json!({"ok": true, "local": true, "execution_target": target(), "windows": windows});
        json!({"success": true, "exit_code": 0, "output": output.to_string()})
    };
    let linux = told(
        json!([{"id": "42", "pid": 100, "title": "Editor"}, {"id": "77", "pid": 200, "title": "Shell"}]),
    );
    let wsl = told(json!([{"hwnd": 42, "pid": 100, "title": "Editor"}]));
    BESIDE_WINDOWS.set(true);
    for (config, env, count, sources) in [
        (
            own.as_str(),
            &AT_ONCE[..],
            1,
            json!({"local-executor": true}),
        ),
        (
            &own,
            &[AT_ONCE[2], seat],
            3,
            json!({"computer-use": true, "local-executor": true}),
        ),
        // The window that both tools list counts once.
        ("", &AT_ONCE, 2, json!({"computer-use": true, "wsl": true})),
    ] {
        let app = App::for_test(config, env);
        tools(
            &app,
            &[
                ("cu_window_list", linux.clone()),
                ("list_windows", wsl.clone()),
            ],
        );
        let found = enumerate_windows(&app).await;
        assert_eq!(
            (&found["sources"], &found["count"]),
            (&sources, &json!(count)),
            "{config} {env:?}"
        );
        let calls = app.part::<Desk>().calls.lock().unwrap().len();
        assert_eq!(
            calls,
            sources.as_object().unwrap().len() - usize::from(!config.is_empty()),
            "{config} {env:?}"
        );
    }
    BESIDE_WINDOWS.set(false);

    // Launches are remembered per conversation until they expire, and never without one.
    let env = [
        ("MIOS_LAST_WINDOW_CAP", "2"),
        ("MIOS_LAST_LAUNCH_TTL_S", "60"),
    ];
    let app = App::for_test("", &env);
    ctx::scope(async {
        let args = json!({"app": "Shell"});
        let record = |chat| record_launch_attempt(&app, "open_app", &args, "failed", 1, None, chat);
        let held = || {
            app.part::<LaunchAttempts>()
                .by_conversation
                .lock()
                .unwrap()
                .len()
        };
        ctx::set(ConvKey(String::new()));
        record(None);
        assert_eq!((held(), get_last_launch_attempt(&app, None)), (0, None));
        ctx::set(ConvKey("chat".into()));
        for key in [None, Some("chat")] {
            assert_eq!(get_last_launch_attempt(&app, key), None, "{key:?}");
        }
        record(Some("ignored"));
        for key in [None, Some("chat")] {
            let last = get_last_launch_attempt(&app, key).unwrap();
            assert_eq!(
                (&last["verb"], &last["target_name"]),
                (&json!("open_app"), &json!("Shell")),
                "{key:?}"
            );
        }
        for key in ["other", "ignored"] {
            assert_eq!(get_last_launch_attempt(&app, Some(key)), None, "{key}");
        }
        for chat in ["two", "three"] {
            ctx::set(ConvKey(chat.into()));
            record(None);
        }
        assert_eq!(get_last_launch_attempt(&app, Some("chat")), None);
        let attempts = app.part::<LaunchAttempts>();
        let old = json!(py::now() - 61.0);
        attempts
            .by_conversation
            .lock()
            .unwrap()
            .get_mut("three")
            .unwrap()["timestamp"] = old;
        assert_eq!(get_last_launch_attempt(&app, None), None);
    })
    .await;
    assert_eq!(App::for_test("", &[]).part::<LaunchAttempts>().ttl_s, 600.0);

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

    // Which commands start a program without a model, with the shipped phrases and with only one of them.
    let shipped = std::fs::read_to_string(repository().join("usr/share/mios/mios.toml")).unwrap();
    let mut shipped: toml::Table = shipped.parse().unwrap();
    shipped.retain(|name, _| name == "routing");
    let shipped = shipped.to_string();
    let bare = "[routing]\nlaunch_filler_phrases = ['on my desktop']";
    for (config, text, name) in [
        (shipped.as_str(), "open notepad", Some("notepad")),
        (&shipped, "open notepad for me", Some("notepad")),
        (
            &shipped,
            "open spotify on my desktop for me",
            Some("spotify"),
        ),
        (&shipped, "launch discord please", Some("discord")),
        (&shipped, "open file explorer", Some("file explorer")),
        (&shipped, "open file in editor", None),
        (&shipped, "open the calculator and minimize it", None),
        (&shipped, "open https://example.com", None),
        (&shipped, "what is open today", None),
        (&shipped, "open", None),
        (bare, "open OBS on xbox", None),
        (bare, "open OBS", Some("OBS")),
        (bare, "open OBS on my desktop", Some("OBS")),
    ] {
        let app = App::for_test(config, &[]);
        let list = |words: &[&str]| words.iter().map(|word| word.to_string()).collect();
        app.preset(VerbSets {
            fastpath: list(&["open_app"]),
            os_control_action: BTreeSet::new(),
            launch_triggers: list(&["open", "launch"]),
        });
        let found = deterministic_action_route(&app, text);
        let wanted = name.map(|name| {
            json!({"intent": "dispatch", "tool": "open_app", "args": {"name": name}, "_deterministic": true})
        });
        assert_eq!(found, wanted, "{text}");
    }
}

fn repository() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

mod client;
