// AI-hint: Computer use: POST /v1/computer-use looks at the desktop with the vision model, takes one step, and checks the screen again until the goal is reached, the step budget is spent or nothing changes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/cua.py, src/mios-rs/mios-agent-pipe/src/dispatch/mod.rs, usr/libexec/mios/mios-smart-resize
// The tests answer these calls themselves.
#[cfg(test)]
use self::tests::fakes::*;
#[cfg(not(test))]
use crate::{
    access::authn::load_backend_key, dispatch::dispatch_mios_verb_inner, kernel::httpclient::post,
    routing::vision::vision_backend_failed,
};
use crate::{
    app::{App, Part},
    http,
    kernel::{
        config::{cfg_num, dispatch_num, env_set, env_str, toml_section, Config},
        httpclient::DEFAULT_TIMEOUT,
    },
    py::{self, strip},
};
use axum::{
    body::Bytes, extract::State, http::StatusCode, response::IntoResponse, response::Response,
    Json, Router,
};
use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

/// Width and height in pixels, of the picture the model saw and of the real screen.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    tensor: (f64, f64),
    original: (f64, f64),
}

/// What click coordinates are scaled by.
pub struct Screen {
    /// `[computer_use].hidpi_scale_factor`
    hidpi_scale: f64,
    /// Of the last screenshot.
    geometry: Mutex<Geometry>,
}

impl Part for Screen {
    fn build(app: &App) -> Self {
        Screen {
            hidpi_scale: cfg_num(
                app,
                &toml_section(app, "computer_use"),
                "MIOS_HIDPI_SCALE_FACTOR",
                "hidpi_scale_factor",
                1.0,
            ),
            geometry: Mutex::new(Geometry {
                tensor: (1000.0, 1000.0),
                original: (1920.0, 1080.0),
            }),
        }
    }
}

impl Screen {
    fn geometry(&self) -> Geometry {
        *self.geometry.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn set_geometry(&self, geometry: Geometry) {
        *self.geometry.lock().unwrap_or_else(PoisonError::into_inner) = geometry;
    }
}

struct CuaSettings {
    enabled: bool,
    max_steps: i64,
    model: String,
    endpoint: String,
    key: String,
}

impl Part for CuaSettings {
    fn build(app: &App) -> Self {
        let enabled = env_set(app, "MIOS_CUA_ENABLE").unwrap_or_else(|| {
            let table = toml_section(app, "dispatch");
            table
                .get("cua_enable")
                .map_or_else(|| "false".into(), py::str)
        });
        CuaSettings {
            enabled: !matches!(
                enabled.trim().to_lowercase().as_str(),
                "false" | "0" | "no" | "off" | ""
            ),
            max_steps: dispatch_num(app, "MIOS_CUA_MAX_STEPS", "cua_max_steps", 12),
            model: env_str(app, "MIOS_AGENT_PIPE_VISION_MODEL", "qwen3-vl:4b"),
            endpoint: env_str(
                app,
                "MIOS_AGENT_PIPE_VISION_ENDPOINT",
                &app.part::<Config>().light_base,
            )
            .trim_end_matches('/')
            .to_owned(),
            key: load_backend_key(app),
        }
    }
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

// ---- the route -----------------------------------------------------------------------------------

/// POST /v1/computer-use
pub fn router() -> Router<Arc<App>> {
    Router::new().route("/v1/computer-use", axum::routing::post(computer_use))
}

async fn computer_use(State(app): State<Arc<App>>, body: Bytes) -> Response {
    if !app.part::<CuaSettings>().enabled {
        return Json(json!({
            "object": "mios.computer_use",
            "enabled": false,
            "detail": "computer-use loop is disabled ([dispatch].cua_enable / MIOS_CUA_ENABLE); \
                       enable it and load a GPU VLM to use it.",
        }))
        .into_response();
    }
    let body: Value = py::loads_bytes(&body).unwrap_or(Value::Null);
    let goal = py::str_or_empty(&body["goal"]);
    let goal = strip(&goal);
    if goal.is_empty() {
        let refusal = json!({"object": "mios.computer_use", "error": "missing 'goal'"});
        return (StatusCode::BAD_REQUEST, Json(refusal)).into_response();
    }
    let session_id = Some(&body["session_id"]).filter(|id| id.is_string() || py::truthy(id));
    let session_id = session_id.map(py::str);
    let mut answer = json!({"object": "mios.computer_use"});
    let platform = py::str_or_empty(&body["platform"]);
    match drive(
        &app,
        goal,
        &platform,
        &body["max_steps"],
        session_id.as_deref(),
    )
    .await
    {
        Ok(Trace {
            status,
            steps,
            platform,
        }) => {
            answer["enabled"] = true.into();
            answer["platform"] = platform.into();
            answer["goal"] = py::head(goal, 300).into();
            answer["status"] = status.into();
            answer["n_steps"] = steps.len().into();
            answer["steps"] = steps.into();
            answer["reached"] = (status == GOAL_REACHED).into();
        }
        Err(why) => answer["error"] = why.into(),
    }
    Json(answer).into_response()
}

// ---- actions and verdicts ------------------------------------------------------------------------

const GOAL_REACHED: &str = "goal_reached";
const MAX_STEPS: &str = "max_steps";
const STALLED: &str = "stalled";

/// The tool for an action on "windows" or "linux"; None when there is none, and then nothing is run.
fn resolve_verb(action: &str, platform: &str) -> Option<&'static str> {
    let (windows, linux) = match action {
        "screenshot" => ("windows_desktop_screenshot", "linux_desktop_screenshot"),
        "click" => ("windows_desktop_click", "linux_desktop_click"),
        "type" => ("windows_desktop_type_text", "linux_desktop_type_text"),
        "key" => ("windows_desktop_press_key", "linux_desktop_press_key"),
        "find_element" => (
            "windows_desktop_find_element_by_name",
            "linux_desktop_find_element_by_name",
        ),
        "click_element" => ("windows_desktop_click_element", "linux_desktop_click"),
        "list_windows" => ("windows_desktop_list_elements", "linux_desktop_window_list"),
        _ => return None,
    };
    match platform {
        "windows" => Some(windows),
        "linux" => Some(linux),
        _ => None,
    }
}

/// Whether the check says the goal is reached; anything unclear counts as no.
fn says_done(text: &str) -> bool {
    static VERDICT: LazyLock<Regex> = LazyLock::new(|| regex(r#"\{[^{}]*"done"[^{}]*\}"#));
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| regex(r"\bgoal[_ ]?reached\b|\bdone\s*[:=]\s*(yes|true)\b"));
    let verdict = VERDICT
        .find(text)
        .and_then(|found| serde_json::from_str::<Value>(found.as_str()).ok());
    if let Some(verdict) = verdict {
        return py::truthy(&verdict["done"]);
    }
    let low = text.to_lowercase();
    WORDS.is_match(&low) && !low.contains("not_done") && !low.contains("not done")
}

/// The end after a step, or None to go on: goal first, then the step budget, then two steps without a change.
fn ending(step: i64, max_steps: i64, done: bool, stalls: u32) -> Option<&'static str> {
    if done {
        Some(GOAL_REACHED)
    } else if step >= max_steps {
        Some(MAX_STEPS)
    } else if stalls >= 2 {
        Some(STALLED)
    } else {
        None
    }
}

// ---- seeing --------------------------------------------------------------------------------------

/// The path of a picture named in a tool's output.
fn png_path(result: &Value) -> Option<String> {
    static PATH: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"/[^\s"']+\.png|[A-Za-z]:[\\/][^\s"']+\.png"#));
    let printed = py::str_or_empty(&result["output"]);
    PATH.find(&printed).map(|found| found.as_str().to_owned())
}

/// The picture as a data URL, None when there is none, and a text that changes when the screen does.
struct Look {
    image: Option<String>,
    mark: String,
}

impl Look {
    fn differs(&self, other: &Look) -> bool {
        strip(&self.mark) != strip(&other.mark)
    }
}

async fn look(app: &Arc<App>, platform: &str, session: Option<&str>) -> Result<Look, String> {
    let blind = |mark| Look { image: None, mark };
    let Some(verb) = resolve_verb("screenshot", platform) else {
        return Ok(blind(String::new()));
    };
    let result = dispatch_mios_verb_inner(app, verb, &json!({}), session).await?;
    let Some(path) = png_path(&result) else {
        return Ok(blind(py::str_or_empty(&result["output"])));
    };
    let Ok(raw) = tokio::fs::read(&path).await else {
        return Ok(blind(path));
    };
    let picture = fit(app, "/usr/libexec/mios/mios-smart-resize", raw).await;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&picture);
    Ok(Look {
        image: Some(format!("data:image/png;base64,{encoded}")),
        mark: format!("{:x}", Sha256::digest(&picture)),
    })
}

/// The picture in a size the model takes, with the sizes kept for later clicks. When the resizer cannot
/// be used the picture stays as it is and only the screen's size is read from it.
async fn fit(app: &Arc<App>, resizer: &str, raw: Vec<u8>) -> Vec<u8> {
    let screen = app.part::<Screen>();
    let mut geometry = screen.geometry();
    let (picture, sizes) = match run_resizer(resizer, &raw).await {
        Ok(done) if done.status.success() => {
            let sizes = serde_json::from_slice::<Value>(&done.stderr).ok();
            (done.stdout, sizes.filter(Value::is_object))
        }
        // It ran and refused the picture.
        Ok(_) => return raw,
        Err(_) => (raw, None),
    };
    if let Some(sizes) = sizes {
        let read = |key: &str, now: f64| sizes[key].as_f64().unwrap_or(now);
        geometry.tensor.0 = read("W_tensor", geometry.tensor.0);
        geometry.tensor.1 = read("H_tensor", geometry.tensor.1);
        geometry.original.0 = read("W_orig", geometry.original.0);
        geometry.original.1 = read("H_orig", geometry.original.1);
    } else if picture.len() >= 24 && &picture[12..16] == b"IHDR" {
        let number = |at: usize| {
            let bytes = &picture[at..at + 4];
            bytes.iter().fold(0.0, |n, b| n * 256.0 + f64::from(*b))
        };
        geometry.original = (number(16), number(20));
    }
    screen.set_geometry(geometry);
    picture
}

async fn run_resizer(program: &str, raw: &[u8]) -> std::io::Result<std::process::Output> {
    let mut child = tokio::process::Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdin = child.stdin.take();
    let feed = async {
        if let Some(mut stdin) = stdin {
            // It may answer without reading everything.
            let _ = stdin.write_all(raw).await;
        }
    };
    let (_, output) = tokio::join!(feed, child.wait_with_output());
    output
}

/// The JSON object the vision model answers with; {} without a picture, a model or a usable answer.
async fn ask(app: &Arc<App>, system: &str, user_text: &str, image: Option<&str>) -> Value {
    let settings = app.part::<CuaSettings>();
    let Some(image) = image.filter(|_| !settings.model.trim().is_empty()) else {
        return json!({});
    };
    let body = json!({
        "model": settings.model,
        "stream": false,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": [
                {"type": "text", "text": user_text},
                {"type": "image_url", "image_url": {"url": image}},
            ]},
        ],
    });
    let url = format!("{}/v1/chat/completions", settings.endpoint);
    let mut request = http::Request::new("POST", url)
        .header("content-type", "application/json")
        .body(py::dumps(&body))
        .timeout(DEFAULT_TIMEOUT);
    if !settings.key.is_empty() {
        request = request.header("authorization", format!("Bearer {}", settings.key));
    }
    let answer = async {
        let reply = post(app, request).await.ok()?;
        let status = reply.status;
        let body = reply.bytes().await.ok()?;
        if vision_backend_failed(status, &String::from_utf8_lossy(&body)) {
            return None;
        }
        let reply = py::loads_bytes(&body).ok()?;
        let said = py::str_or_empty(&reply["choices"][0]["message"]["content"]);
        py::loads(said.get(said.find('{')?..=said.rfind('}')?)?).ok()
    };
    answer.await.unwrap_or_else(|| json!({}))
}

// ---- acting --------------------------------------------------------------------------------------

/// Whether the point is in an element's bounds: [left, top, right, bottom], [left, top, width, height] or a table.
fn bounds_contain(bounds: &Value, x: f64, y: f64) -> bool {
    let within = |left: f64, top: f64, right: f64, bottom: f64| {
        (left..=right).contains(&x) && (top..=bottom).contains(&y)
    };
    if let Some(sides) = bounds.as_array().filter(|sides| sides.len() == 4) {
        let sides: Vec<f64> = sides.iter().filter_map(Value::as_f64).collect();
        let [left, top, right, bottom] = sides[..] else {
            return false;
        };
        return if right > left && bottom > top {
            within(left, top, right, bottom)
        } else {
            within(left, top, left + right, top + bottom)
        };
    }
    // `bounds.get(key) or bounds.get(other)`: a zero gives way to the other name.
    let either = |key: &str, other: &str| {
        let first = &bounds[key];
        if py::truthy(first) {
            first.as_f64()
        } else {
            bounds[other].as_f64()
        }
    };
    let (Some(left), Some(top)) = (either("left", "x"), either("top", "y")) else {
        return false;
    };
    if let (Some(right), Some(bottom)) = (bounds["right"].as_f64(), bounds["bottom"].as_f64()) {
        return within(left, top, right, bottom);
    }
    match (either("width", "w"), either("height", "h")) {
        (Some(width), Some(height)) => within(left, top, left + width, top + height),
        _ => false,
    }
}

/// Wait until two looks at the element list agree, at most three seconds.
async fn wait_until_stable(
    app: &Arc<App>,
    platform: &str,
    session: Option<&str>,
) -> Result<(), String> {
    let Some(verb) = resolve_verb("list_windows", platform) else {
        return Ok(());
    };
    let mut last = None;
    for _ in 0..10 {
        let mut result = dispatch_mios_verb_inner(app, verb, &json!({}), session).await?;
        let seen = result["output"].take();
        if last.as_ref() == Some(&seen) {
            break;
        }
        last = Some(seen);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    Ok(())
}

/// Click the named element under the point the model gave, or else the point itself on the real screen.
async fn click(
    app: &Arc<App>,
    verb: &str,
    args: &Map<String, Value>,
    platform: &str,
    session: Option<&str>,
) -> Result<Value, String> {
    let screen = app.part::<Screen>();
    let Geometry { tensor, original } = screen.geometry();
    let zoom = if screen.hidpi_scale == 0.0 {
        1.0
    } else {
        screen.hidpi_scale
    };
    let model = app.part::<CuaSettings>().model.to_lowercase();
    // These models give coordinates in thousandths, whatever the size of the picture.
    let tensor = if model.contains("qwen3") || model.contains("qwen-3") {
        (1000.0, 1000.0)
    } else {
        tensor
    };
    let place = |key: &str, of: f64, size: f64| {
        let raw = args.get(key).map_or(Some(0.0), py::float);
        raw.map(|raw| (raw / of * size * zoom).round_ties_even())
            .filter(|at| at.is_finite())
            .ok_or_else(|| format!("the click has no usable {key} coordinate"))
    };
    let x = place("x", tensor.0, original.0)?;
    let y = place("y", tensor.1, original.1)?;
    if let Some(list) = resolve_verb("list_windows", platform) {
        let result = dispatch_mios_verb_inner(app, list, &json!({}), session).await?;
        let listed = result["output"]
            .as_str()
            .and_then(|text| py::loads(text).ok())
            .unwrap_or(Value::Null);
        let rows = [&listed, &listed["elements"], &listed["data"]]
            .into_iter()
            .filter(|rows| py::truthy(rows))
            .find_map(Value::as_array);
        // The last one is the innermost.
        let element = rows
            .into_iter()
            .flatten()
            .rfind(|element| bounds_contain(&element["bounds"], x, y));
        let name = element.and_then(|element| {
            ["name", "automation_id"]
                .into_iter()
                .map(|key| &element[key])
                .find(|name| py::truthy(name))
        });
        if let (Some(name), Some(by_name)) = (name, resolve_verb("click_element", platform)) {
            let result =
                dispatch_mios_verb_inner(app, by_name, &json!({"name": name}), session).await?;
            if py::truthy(&result["success"]) {
                return Ok(result);
            }
        }
    }
    let mut args = args.clone();
    args.insert("x".into(), (x as i64).into());
    args.insert("y".into(), (y as i64).into());
    dispatch_mios_verb_inner(app, verb, &args.into(), session).await
}

struct Trace {
    platform: &'static str,
    status: &'static str,
    steps: Vec<Value>,
}

/// Look, take the one step the model names, and check, until there is an ending. Err: a tool broke, or three
/// clicks changed nothing and a person must help.
async fn drive(
    app: &Arc<App>,
    goal: &str,
    platform: &str,
    max_steps: &Value,
    session: Option<&str>,
) -> Result<Trace, String> {
    let platform = if strip(platform).eq_ignore_ascii_case("linux") {
        "linux"
    } else {
        "windows"
    };
    let budget = if py::truthy(max_steps) {
        py::int(max_steps).ok_or("max_steps is not a number")?
    } else {
        app.part::<CuaSettings>().max_steps
    };
    let plan_system = format!(
        "You drive the {platform} desktop to accomplish a GOAL. Look at \
         the screenshot. Reply ONLY with a JSON object: either \
         {{\"action\":\"click|type|key|click_element\",\"args\":{{...}},\"why\":\"...\"}} \
         for the NEXT single step, or {{\"done\":true}} if the GOAL is already \
         satisfied on screen. Use pixel coords for click {{x,y}}; text for \
         type {{text}}; a key name for key {{key}}; an element name for \
         click_element {{name}}. One step at a time."
    );
    let verify_system = format!(
        "You verify a {platform} desktop GOAL. Look at the screenshot and \
         reply ONLY JSON {{\"done\":true|false,\"reason\":\"...\"}} -- done=true \
         ONLY if the GOAL is clearly satisfied on screen right now."
    );
    let question = format!("GOAL: {goal}");
    let mut steps = Vec::new();
    let mut record = |action: &str, verb: Option<&str>, ok: bool, changed: bool| {
        steps.push(json!({"action": action, "verb": verb, "ok": ok, "changed": changed}));
    };
    let action_of = |plan: &Value| strip(&py::str_or_empty(&plan["action"])).to_lowercase();
    let args_of = |plan: &Value| match &plan["args"] {
        Value::Object(args) => Ok(args.clone()),
        args if !py::truthy(args) => Ok(Map::new()),
        // `dict(args)` also takes a list of [name, value] pairs.
        args => {
            let pair = |row: &Value| match row.as_array()?.as_slice() {
                [Value::String(name), value] => Some((name.clone(), value.clone())),
                _ => None,
            };
            let pairs = args
                .as_array()
                .and_then(|rows| rows.iter().map(pair).collect());
            pairs.ok_or_else(|| "the model's args are not an object".to_owned())
        }
    };
    let (mut step, mut stalls) = (0, 0);
    let status = loop {
        step += 1;
        let before = look(app, platform, session).await?;
        let Some(image) = before.image.as_deref() else {
            record(
                "screenshot",
                resolve_verb("screenshot", platform),
                false,
                false,
            );
            break STALLED;
        };
        let mut plan = ask(app, &plan_system, &question, Some(image)).await;
        if py::truthy(&plan["done"]) {
            let verdict = ask(app, &verify_system, &question, Some(image)).await;
            record("verify", None, true, false);
            break if says_done(&py::dumps(&verdict)) {
                GOAL_REACHED
            } else {
                MAX_STEPS
            };
        }
        let action = action_of(&plan);
        let Some(verb) = resolve_verb(&action, platform) else {
            stalls += 1;
            match ending(step, budget, false, stalls) {
                Some(status) => break status,
                None => continue,
            }
        };
        let mut misses = 0;
        let (result, after, changed) = loop {
            let args = args_of(&plan)?;
            let result = if action == "click" {
                let result = click(app, verb, &args, platform, session).await?;
                wait_until_stable(app, platform, session).await?;
                result
            } else {
                dispatch_mios_verb_inner(app, verb, &args.into(), session).await?
            };
            let after = look(app, platform, session).await?;
            let changed = before.differs(&after);
            if action != "click" || (py::truthy(&result["success"]) && changed) {
                break (result, after, changed);
            }
            misses += 1;
            if misses == 3 {
                return Err(
                    "HITL escalation: 3 click retries exhausted without state change".into(),
                );
            }
            let image = after.image.as_deref().or(Some(image));
            plan = ask(app, &plan_system, &question, image).await;
            if py::truthy(&plan["done"]) || action_of(&plan) != "click" {
                break (result, after, changed);
            }
        };
        stalls = if changed { 0 } else { stalls + 1 };
        record(&action, Some(verb), py::truthy(&result["success"]), changed);
        let image = after.image.as_deref().or(Some(image));
        let verdict = ask(app, &verify_system, &question, image).await;
        if let Some(status) = ending(step, budget, says_done(&py::dumps(&verdict)), stalls) {
            break status;
        }
    };
    Ok(Trace {
        platform,
        status,
        steps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// What the tools and the model answer, in order (the last answer repeats), and what they were asked.
    #[derive(Default)]
    pub struct Desk {
        tools: Mutex<Vec<(String, VecDeque<Value>)>>,
        plans: Mutex<VecDeque<Value>>,
        verdicts: Mutex<VecDeque<Value>>,
        calls: Mutex<Vec<(String, Value)>>,
        sessions: Mutex<Vec<Option<String>>>,
        asked: Mutex<Vec<http::Request>>,
    }
    impl Part for Desk {
        fn build(_: &App) -> Self {
            Desk::default()
        }
    }
    fn next(answers: &mut VecDeque<Value>) -> Value {
        if answers.len() > 1 {
            answers.pop_front().unwrap()
        } else {
            answers.front().cloned().unwrap_or(Value::Null)
        }
    }

    pub mod fakes {
        use super::*;
        pub async fn dispatch_mios_verb_inner(
            app: &Arc<App>,
            tool: &str,
            args: &Value,
            session: Option<&str>,
        ) -> Result<Value, String> {
            let desk = app.part::<Desk>();
            desk.calls.lock().unwrap().push((tool.into(), args.clone()));
            desk.sessions
                .lock()
                .unwrap()
                .push(session.map(str::to_owned));
            let mut tools = desk.tools.lock().unwrap();
            let found = tools.iter_mut().find(|row| row.0 == tool);
            let answer = found.map_or(json!({"success": true}), |row| next(&mut row.1));
            match answer["raise"].as_str() {
                Some(why) => Err(why.into()),
                None => Ok(answer),
            }
        }
        pub async fn post(
            app: &Arc<App>,
            request: http::Request,
        ) -> Result<http::Response, http::Error> {
            let desk = app.part::<Desk>();
            let verify = String::from_utf8_lossy(&request.body).contains("You verify");
            desk.asked.lock().unwrap().push(request);
            let answers = if verify { &desk.verdicts } else { &desk.plans };
            let answer = next(&mut answers.lock().unwrap());
            let said = answer
                .as_str()
                .map_or_else(|| answer.to_string(), str::to_owned);
            let content = format!("Sure: {said} ok");
            let reply = json!({"choices": [{"message": {"content": content}}]});
            Ok(http::Response::from_parts(
                answer["status"].as_u64().unwrap_or(200) as u16,
                Vec::new(),
                format!("\u{feff}{reply}").into_bytes(),
            ))
        }
        pub fn vision_backend_failed(status: u16, _text: &str) -> bool {
            status != 200
        }
        pub fn load_backend_key(_: &App) -> String {
            "secret".into()
        }
    }

    fn app(tools: Value, plans: Value, verdicts: Value) -> Arc<App> {
        app_with("qwen3-vl", tools, plans, verdicts)
    }
    fn app_with(model: &str, tools: Value, plans: Value, verdicts: Value) -> Arc<App> {
        let app = App::for_test(
            "[dispatch]\ncua_enable = true\ncua_max_steps = 4\n",
            &[
                ("MIOS_AGENT_PIPE_VISION_MODEL", model),
                ("MIOS_AGENT_PIPE_VISION_ENDPOINT", "http://vision/"),
            ],
        );
        let list = |v: &Value| v.as_array().unwrap().iter().cloned().collect();
        let desk = app.part::<Desk>();
        *desk.tools.lock().unwrap() = tools
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, answers)| (name.clone(), list(answers)))
            .collect();
        *desk.plans.lock().unwrap() = list(&plans);
        *desk.verdicts.lock().unwrap() = list(&verdicts);
        app
    }
    fn calls(app: &Arc<App>) -> Vec<(String, Value)> {
        app.part::<Desk>().calls.lock().unwrap().clone()
    }
    async fn ask_route(app: &Arc<App>, body: &str) -> (u16, Value) {
        use tower::ServiceExt;
        let request = axum::http::Request::post("/v1/computer-use")
            .body(axum::body::Body::from(body.to_owned()))
            .unwrap();
        let reply = router().with_state(app.clone()).oneshot(request).await;
        let reply = reply.unwrap();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), 1 << 20).await;
        (status, serde_json::from_slice(&bytes.unwrap()).unwrap())
    }
    /// The start of a PNG of this size; `mark` makes it a different picture.
    fn png(dir: &tempfile::TempDir, mark: u8, width: u32, height: u32) -> Value {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.push(mark);
        let path = dir.path().join(format!("{mark}.png"));
        std::fs::write(&path, bytes).unwrap();
        json!({"success": true, "output": format!("saved to {} ok", path.display())})
    }

    #[tokio::test]
    async fn answers_pictures_and_points_are_read_as_python_reads_them() {
        for (action, windows, linux) in [
            (
                "screenshot",
                "windows_desktop_screenshot",
                "linux_desktop_screenshot",
            ),
            ("click", "windows_desktop_click", "linux_desktop_click"),
            (
                "type",
                "windows_desktop_type_text",
                "linux_desktop_type_text",
            ),
            (
                "key",
                "windows_desktop_press_key",
                "linux_desktop_press_key",
            ),
            (
                "find_element",
                "windows_desktop_find_element_by_name",
                "linux_desktop_find_element_by_name",
            ),
            (
                "click_element",
                "windows_desktop_click_element",
                "linux_desktop_click",
            ),
            (
                "list_windows",
                "windows_desktop_list_elements",
                "linux_desktop_window_list",
            ),
        ] {
            let verbs = ["windows", "linux", "macos", ""].map(|on| resolve_verb(action, on));
            assert_eq!(verbs, [Some(windows), Some(linux), None, None], "{action}");
        }
        for (action, platform) in [("teleport", "windows"), ("", "")] {
            assert_eq!(resolve_verb(action, platform), None, "{action:?}");
        }
        for (text, done) in [
            (r#"{"done": true, "reason": "ok"}"#, true),
            (r#"{"done": false}"#, false),
            (r#"I checked. {"done": true, "reason": "open"} done."#, true),
            ("GOAL_REACHED", true),
            ("status done: yes", true),
            ("uhhh maybe?", false),
            ("", false),
            ("the task is NOT_DONE yet, done soon", false),
            ("the task is NOT_DONE yet, done: yes", false),
            (r#"{"done": true, "why": {}}"#, false),
        ] {
            assert_eq!(says_done(text), done, "{text}");
        }
        for (step, done, stalls, end) in [
            (9, true, 5, Some(GOAL_REACHED)),
            (10, true, 9, Some(GOAL_REACHED)),
            (10, false, 0, Some(MAX_STEPS)),
            (3, false, 2, Some(STALLED)),
            (2, false, 1, None),
        ] {
            assert_eq!(ending(step, 10, done, stalls), end, "{step} {done}");
        }
        for (result, path) in [
            (
                json!({"output": "saved to /tmp/shot.png ok"}),
                Some("/tmp/shot.png"),
            ),
            (
                json!({"output": r"wrote C:\Users\m\a.png done"}),
                Some(r"C:\Users\m\a.png"),
            ),
            (json!({"output": "nothing here"}), None),
            (json!({}), None),
            (Value::Null, None),
        ] {
            assert_eq!(png_path(&result).as_deref(), path, "{result}");
        }
        for (bounds, holds) in [
            (json!([900, 400, 1000, 450]), true),
            (json!([900, 400, 100, 50]), true),
            (json!([900, 400, 1000, 410]), false),
            (json!([900, 400, 1000, 450, "x"]), false),
            (json!({"left": 900, "y": 400, "w": 100, "h": 50}), true),
            // Python's `or` loses a zero.
            (
                json!({"left": 0, "top": 1, "right": 2000, "bottom": 2000}),
                false,
            ),
            (
                json!({"left": 0, "x": 0, "top": 1, "right": 2000, "bottom": 2000}),
                true,
            ),
            (Value::Null, false),
        ] {
            assert_eq!(bounds_contain(&bounds, 983.0, 415.0), holds, "{bounds}");
        }

        let dir = tempfile::tempdir().unwrap();
        let blank = json!({"success": true, "output": "screenshot taken but no path here"});
        let (one, two) = (png(&dir, 1, 800, 600), png(&dir, 2, 800, 600));
        let shots = json!({"windows_desktop_screenshot": [one, one, two, blank]});
        let app = app(shots, json!([]), json!([]));
        // Until something measures a picture, a model's thousandths on a full HD screen.
        let start = Geometry {
            tensor: (1000.0, 1000.0),
            original: (1920.0, 1080.0),
        };
        assert_eq!(app.part::<Screen>().geometry(), start);
        let mut looks = Vec::new();
        for platform in ["windows", "windows", "windows", "windows", "macos"] {
            looks.push(look(&app, platform, None).await.unwrap());
        }
        assert!(looks[0].image.is_some() && !looks[0].differs(&looks[1]));
        assert!(looks[1].differs(&looks[2]));
        for (at, mark) in [(3, "screenshot taken but no path here"), (4, "")] {
            assert_eq!(
                (&looks[at].image, looks[at].mark.as_str()),
                (&None, mark),
                "{at}"
            );
        }

        // The resizer sets the scale, and without it the picture's own size is read.
        let raw = std::fs::read(dir.path().join("1.png")).unwrap();
        let run = |name: &str, script: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join(name);
            if !script.is_empty() {
                std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
                std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
            }
            path.display().to_string()
        };
        let sizes = r#"cat >/dev/null; printf small; echo '{"W_tensor": 28, "H_tensor": 56, "W_orig": 80}' >&2"#;
        app.part::<Screen>().set_geometry(start);
        for (resizer, given, kept, tensor, original) in [
            (
                run("none", ""),
                raw.clone(),
                raw.clone(),
                (1000.0, 1000.0),
                (800.0, 600.0),
            ),
            (
                run("ok", sizes),
                vec![7; 1 << 20],
                b"small".to_vec(),
                (28.0, 56.0),
                (80.0, 600.0),
            ),
            (
                run("refuses", "echo no >&2; exit 1"),
                raw.clone(),
                raw,
                (28.0, 56.0),
                (80.0, 600.0),
            ),
        ] {
            assert!(fit(&app, &resizer, given).await == kept, "{resizer}");
            let now = app.part::<Screen>().geometry();
            assert_eq!(now, Geometry { tensor, original }, "{resizer}");
        }
    }

    #[tokio::test]
    async fn a_goal_is_worked_on_until_an_honest_ending() {
        // A click goes to the element under the point, or else to the point on the real screen.
        let verb = "windows_desktop_click";
        let elements = json!({"elements": [
            {"name": "Window", "bounds": [200, 200, 1900, 1000]},
            {"name": "Save", "bounds": [900, 400, 1000, 450]},
        ]});
        let listed = json!({"windows_desktop_list_elements": [{"success": true, "output": elements.to_string()}]});
        let by_name = ("windows_desktop_click_element", json!({"name": "Save"}));
        for (model, tools, x, y, clicked) in [
            ("qwen3-vl", &listed, 512, 384, by_name),
            (
                "qwen3-vl",
                &listed,
                100,
                100,
                (verb, json!({"x": 192, "y": 108})),
            ),
            (
                "qwen3-vl",
                &json!({}),
                512,
                384,
                (verb, json!({"x": 983, "y": 415})),
            ),
            (
                "qwen2.5-vl",
                &json!({}),
                512,
                384,
                (verb, json!({"x": 768, "y": 576})),
            ),
        ] {
            let app = app_with(model, tools.clone(), json!([]), json!([]));
            app.part::<Screen>().set_geometry(Geometry {
                tensor: (1280.0, 720.0),
                original: (1920.0, 1080.0),
            });
            let args = json!({"x": x, "y": y}).as_object().cloned().unwrap();
            click(&app, verb, &args, "windows", None).await.unwrap();
            let list = ("windows_desktop_list_elements".to_owned(), json!({}));
            let clicked = (clicked.0.to_owned(), clicked.1);
            assert_eq!(calls(&app), [list, clicked], "{model} {x}");
            let bad = json!({"x": "left"}).as_object().cloned().unwrap();
            let refused = click(&app, verb, &bad, "windows", None).await;
            assert!(refused.is_err(), "{model} {x}");
        }

        let off = App::for_test("", &[]);
        let (status, body) = ask_route(&off, r#"{"goal": "x"}"#).await;
        assert_eq!((status, &body["enabled"]), (200, &json!(false)));
        assert!(body.get("error").is_none() && calls(&off).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let shot = |mark| png(&dir, mark, 1920, 1080);
        let linux = |marks: &[u8]| {
            let shots: Vec<_> = marks.iter().map(|mark| shot(*mark)).collect();
            json!({"linux_desktop_screenshot": shots})
        };
        let windows = |answer: Value| json!({"windows_desktop_screenshot": [answer]});
        let click_at = |x| json!({"action": "click", "args": {"x": x, "y": 1}});
        let step = |action: &str, verb: &str, changed: bool| json!({"action": action, "verb": verb, "ok": true, "changed": changed});
        let ended = |platform: &str, goal: &str, status: &str, steps: Value| {
            json!({
                "object": "mios.computer_use", "enabled": true, "platform": platform, "goal": goal,
                "status": status, "n_steps": steps.as_array().unwrap().len(), "steps": steps,
                "reached": status == "goal_reached",
            })
        };
        let failed = |why: &str| json!({"object": "mios.computer_use", "error": why});
        let (press, tap) = ("linux_desktop_press_key", "linux_desktop_click");
        for (label, request, tools, plans, verdicts, status, answer) in [
            (
                "no JSON",
                "not json",
                json!({}),
                json!([]),
                json!([]),
                400,
                failed("missing 'goal'"),
            ),
            (
                "a blank goal",
                r#"{"goal": "   "}"#,
                json!({}),
                json!([]),
                json!([]),
                400,
                failed("missing 'goal'"),
            ),
            (
                "a goal of separators",
                r#"{"goal": "\u001c"}"#,
                json!({}),
                json!([]),
                json!([]),
                400,
                failed("missing 'goal'"),
            ),
            (
                "one key press, then two steps without a usable plan",
                r#"{"goal": "open settings", "platform": " Linux"}"#,
                linux(&[1, 2, 3]),
                json!([{"action": "key", "args": {"key": "super"}}, {"action": "nap"}]),
                json!([{"done": false}, {"done": true}]),
                200,
                ended(
                    "linux",
                    "open settings",
                    "stalled",
                    json!([step("key", press, true)]),
                ),
            ),
            (
                "three steps to the goal, the last without a change",
                r#"{"goal": "open settings and toggle wifi", "platform": "linux", "max_steps": 9}"#,
                linux(&[1, 2, 2, 3, 3]),
                json!([{"action": "key"}, click_at(1), {"action": "type"}]),
                json!([{"done": false}, {"done": false}, {"done": true}]),
                200,
                ended(
                    "linux",
                    "open settings and toggle wifi",
                    "goal_reached",
                    json!([
                        step("key", press, true),
                        step("click", tap, true),
                        step("type", "linux_desktop_type_text", false)
                    ]),
                ),
            ),
            (
                "the budget spent",
                r#"{"goal": "x", "platform": "linux", "max_steps": 1}"#,
                linux(&[1, 2]),
                json!([{"action": "key"}]),
                json!([{"done": false}]),
                200,
                ended("linux", "x", "max_steps", json!([step("key", press, true)])),
            ),
            (
                "already done",
                r#"{"goal": "x"}"#,
                windows(shot(1)),
                json!([{"done": true}]),
                json!([{"done": true}]),
                200,
                ended(
                    "windows",
                    "x",
                    "goal_reached",
                    json!([{"action": "verify", "verb": null, "ok": true, "changed": false}]),
                ),
            ),
            (
                "nothing to see",
                r#"{"goal": "x"}"#,
                windows(json!({"success": true, "output": "no path"})),
                json!([]),
                json!([]),
                200,
                ended(
                    "windows",
                    "x",
                    "stalled",
                    json!([{"action": "screenshot", "verb": "windows_desktop_screenshot", "ok": false, "changed": false}]),
                ),
            ),
            (
                "clicks without effect need a person",
                r#"{"goal": "x", "max_steps": 5}"#,
                windows(shot(1)),
                json!([click_at(1)]),
                json!([{}]),
                200,
                failed("HITL escalation: 3 click retries exhausted without state change"),
            ),
            (
                "a broken tool",
                r#"{"goal": "x"}"#,
                windows(json!({"raise": "boom"})),
                json!([]),
                json!([]),
                200,
                failed("boom"),
            ),
        ] {
            let app = app(tools, plans, verdicts);
            assert_eq!(ask_route(&app, request).await, (status, answer), "{label}");
            let clicks = calls(&app).iter().filter(|call| call.0 == verb).count();
            let stuck = label.starts_with("clicks without");
            assert_eq!(clicks, if stuck { 3 } else { 0 }, "{label}");
            for asked in app.part::<Desk>().asked.lock().unwrap().iter() {
                assert_eq!(asked.url, "http://vision/v1/chat/completions", "{label}");
                let key = ("authorization".into(), "Bearer secret".into());
                assert!(asked.headers.contains(&key), "{label}");
            }
        }

        // The byte order mark, separators as space, an empty session, pairs as arguments and NaN are Python's.
        let app = app(
            linux(&[1, 2]),
            json!([{"action": "\u{1c}type", "args": [["text", "hi"]]}]),
            json!(["{\"done\": true, \"sure\": NaN}"]),
        );
        let body = "\u{feff}{\"goal\": \"\\u001cg\\u001f\", \"platform\": \"linux\\u001f\", \"session_id\": \"\"}";
        let steps = json!([step("type", "linux_desktop_type_text", true)]);
        let answer = ended("linux", "g", "goal_reached", steps);
        assert_eq!(ask_route(&app, body).await, (200, answer));
        let typed = ("linux_desktop_type_text".into(), json!({"text": "hi"}));
        assert_eq!(calls(&app)[1], typed);
        let sessions = app.part::<Desk>().sessions.lock().unwrap().clone();
        assert_eq!(sessions[1].as_deref(), Some(""));
    }
}
