// AI-hint: The mios-computer-use command: routes desktop actions to the requested session, a remote executor, the local Wayland desktop or the Windows host, and offers the observe, mouse and keyboard tools with their OpenAI definitions.
// AI-related: usr/libexec/mios/mios-computer-use, usr/share/mios/mios.toml, src/mios-rs/mios-runtime/src/port/cu_base.rs, src/mios-rs/mios-runtime/src/port/cu_windows.rs
use super::{
    cu_base::{
        cfg, delegate_wsl_desktop, die, endpoint_up, env, executor_endpoint, have_wayland, is_wsl,
        png_size, route_remote, screen_size, which, INPUT_ACTIONS, PROG, WINDOW_CHANGES,
    },
    cu_ground::{atspi_query, cu_act, ground},
    cu_input::do_input,
    cu_screen::capture,
    cu_windows::{
        invocation_inventory, invocation_window_list, print_windows, requested_session_launch,
        select_session, session_target,
    },
};
use crate::support::{float_repr, quiet_pipe, run, Json, Outcome};
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-computer-use", main)];

const POINTER: &str = "wlr-virtual-pointer-unstable-v1";
const KEYBOARD: &str = "wlr-virtual-keyboard-v1";
const HEAVY_MODEL: &str = "Qwen/Qwen2.5-VL-7B-Instruct";

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn string(text: impl Into<String>) -> Json {
    Json::Str(text.into())
}

fn show(value: &Json, indented: bool) -> i32 {
    let text = if indented {
        value.pretty(2, false, true)
    } else {
        value.dumps(false, true)
    };
    println!("{text}");
    0
}

fn port(key: &str, missing: i64) -> i64 {
    cfg("ports", key)
        .and_then(|port| port.as_integer().or_else(|| port.as_str()?.parse().ok()))
        .unwrap_or(missing)
}

/// Whether Python would count `value` as true: it is there, and not null, false, zero or empty.
fn truthy(value: Option<&Json>) -> bool {
    value.is_some_and(|value| match value {
        Json::Null => false,
        Json::Bool(value) => *value,
        Json::Int(number) => *number != 0,
        Json::Float(number) => *number != 0.0,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
    })
}

/// Do `work` without the proxy variables that are not meant for a plain http request: `support::http`
/// sends one through whichever of them it finds first, and then an executor reads as down.
fn past_https_proxies<T>(endpoint: &str, work: impl FnOnce() -> T) -> T {
    let names = ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"];
    if !endpoint.starts_with("http://") {
        return work();
    }
    let held = names.map(|name| (name, std::env::var_os(name)));
    for name in names {
        // SAFETY: no other thread runs here; `run` joins the ones it starts.
        unsafe { std::env::remove_var(name) };
    }
    let done = work();
    for (name, value) in held {
        if let Some(value) = value {
            // SAFETY: as above.
            unsafe { std::env::set_var(name, value) };
        }
    }
    done
}

/// What the arbiter on this machine answers. `support::http` would hand a loopback request to
/// whichever proxy the environment names, https-only ones included, and lose the answer.
fn ask_arbiter(port: i64) -> Outcome<Json> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_millis(1500)))
        .build()
        .into();
    let url = format!("http://localhost:{port}/status");
    let mut reply = agent
        .get(&url)
        .header("Accept", "application/json")
        .call()?;
    let data = Json::parse(&reply.body_mut().read_to_string()?)?;
    match data {
        Json::Dict(_) => Ok(data),
        _ => Err("the arbiter did not answer with an object".into()),
    }
}

/// Whether the GPU arbiter has put the heavy lane to sleep, for a guest or a game.
fn arbiter_status() -> Json {
    let port = port("arbiter", 8760);
    let status = |state: &str, gaming: bool, source: &str| {
        let state = state.to_uppercase();
        let asleep = ["VM_ATTACHED", "DRAINING_SLEEP", "SLEEP", "GAMING"];
        let asleep = asleep.contains(&&*state) || gaming;
        dict([
            ("state", string(state)),
            ("sleep_mode", Json::Bool(asleep)),
            ("port", Json::Int(port)),
            ("source", string(source)),
        ])
    };
    if let Some(state) = env("MIOS_ARBITER_STATE") {
        return status(&state, false, "env_override");
    }
    match ask_arbiter(port) {
        Ok(data) => {
            let state = data.get("state").and_then(Json::as_str);
            let gaming = truthy(data.get("gaming_active"));
            status(state.unwrap_or("AI_EXCLUSIVE"), gaming, "arbiter_api")
        }
        Err(_) => status("AI_EXCLUSIVE", false, "default"),
    }
}

/// The endpoint and model that ground a query on a screenshot: the light lane while the arbiter
/// has the heavy one asleep.
fn grounding_lane() -> Json {
    let arbiter = arbiter_status();
    let model = |key| cfg("ai", key).and_then(toml::Value::as_str);
    let (port, model, lane) = if arbiter.get("sleep_mode") == Some(&Json::Bool(true)) {
        (
            port("llm_light", 8500),
            model("vision_light_model").unwrap_or("qwen3-vl:4b"),
            "light (arbiter sleep-mode fallback)",
        )
    } else {
        // The light lane's model tag means nothing to the heavy engine.
        let heavy = model("vision_heavy_model")
            .or_else(|| model("vision_grounding_model"))
            .filter(|name| !name.to_lowercase().contains("qwen3-vl"));
        (
            port("llm_heavy", 8520),
            heavy.unwrap_or(HEAVY_MODEL),
            "heavy (vLLM :8520)",
        )
    };
    let endpoint =
        env("MIOS_VISION_ENDPOINT").unwrap_or_else(|| format!("http://localhost:{port}/v1"));
    let model = env("MIOS_VISION_MODEL").unwrap_or_else(|| model.into());
    dict([
        ("endpoint", string(endpoint)),
        ("model", string(model)),
        ("lane", string(lane)),
        ("arbiter", arbiter),
    ])
}

/// Width and height from the second line of a PPM file.
fn ppm_size(path: &Path) -> Option<(i64, i64)> {
    let mut head = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(64).read_to_end(&mut head).ok()?;
    let line = head.split(|byte| *byte == b'\n').nth(1)?;
    let mut sides = std::str::from_utf8(line).ok()?.split_ascii_whitespace();
    let size = (sides.next()?.parse().ok()?, sides.next()?.parse().ok()?);
    sides.next().is_none().then_some(size)
}

/// Capture the desktop into the RAM-backed directory. Without a working grim an earlier capture
/// stands, or a black picture takes its place; `capture_backend` says so.
fn screen_observe(dir: Option<&str>, format: &str, strict: bool) -> Outcome<Json> {
    let dir = dir
        .filter(|dir| !dir.is_empty())
        .map(str::to_owned)
        .or_else(|| env("MIOS_VISION_TMPFS"))
        .unwrap_or_else(|| "/run/user/1000/mios-vision".into());
    let mut dir: PathBuf = Path::new(&dir)
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    let here = dir.as_os_str().is_empty();
    if here {
        dir = ".".into();
    }
    if strict && !dir.is_dir() {
        return Err(format!(
            "Tmpfs perception directory '{}' does not exist. High-speed perception requires RAM tmpfs.",
            dir.display()
        )
        .into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let name = format!("capture.{format}");
    let path = if here { name.into() } else { dir.join(name) };
    let shown = path.to_str().ok_or("unusable capture directory")?;
    let ppm = format.eq_ignore_ascii_case("ppm");

    let started = Instant::now();
    let backend = if which("grim").is_some() {
        let kind: &[&str] = if ppm { &["-t", "ppm"] } else { &[] };
        let argv = [&["grim"], kind, &[shown]].concat();
        let done = run(&argv, None, Some(Duration::from_secs(5)))?;
        if done.timed_out {
            return Err("grim timed out after 5 seconds".into());
        }
        if done.code == 0 {
            "grim_tmpfs"
        } else {
            "fallback"
        }
    } else {
        "simulation"
    };
    if !path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
        let picture = if ppm {
            let (width, height) = screen_size();
            let head = format!("P6\n{width} {height}\n255\n");
            let mut picture = vec![0; head.len() + usize::try_from(width * height * 3)?];
            picture[..head.len()].copy_from_slice(head.as_bytes());
            picture
        } else {
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x07\x80\0\0\x048\x08\x02\0\0\0\x12\x34\x56\x78\0\0\0\0IEND\xaeB`\x82"
                .to_vec()
        };
        std::fs::write(&path, picture).map_err(|e| format!("cannot write {shown}: {e}"))?;
    }
    let latency = (started.elapsed().as_secs_f64() * 1e6).round() / 1e3;
    let (width, height) = if ppm {
        ppm_size(&path).unwrap_or((1920, 1080))
    } else {
        png_size(&path)
    };
    Ok(dict([
        ("status", string("ok")),
        ("image_path", string(shown)),
        ("width", Json::Int(width)),
        ("height", Json::Int(height)),
        ("latency_ms", Json::Float(latency)),
        ("format", string(format)),
        ("capture_backend", string(backend)),
    ]))
}

fn monitors() -> Vec<Json> {
    let list = |text: &str| match Json::parse(text) {
        Ok(Json::List(rows)) => Some(rows),
        _ => None,
    };
    env("HYPR_MONITORS_JSON")
        .and_then(|text| list(&text))
        .or_else(|| {
            let argv = ["hyprctl", "monitors", "-j"];
            let done = run(&argv, None, Some(Duration::from_secs(3))).ok()?;
            list(std::str::from_utf8(&done.stdout).ok()?)
                .filter(|_| done.code == 0 && !done.timed_out)
        })
        .unwrap_or_default()
}

/// The pixel, on the canvas all monitors share, at (x, y) of a 0-1000 grid over one monitor:
/// the one numbered `display`, else the focused one, else the first.
fn to_pixels(x: f64, y: f64, display: i64, monitors: &[Json]) -> Outcome<(i64, i64)> {
    let focused = || monitors.iter().find(|row| truthy(row.get("focused")));
    let monitor = monitors
        .iter()
        .find(|row| row.get("id") == Some(&Json::Int(display)))
        .or_else(focused)
        .or(monitors.first());
    let number = |key: &str, missing: f64| match monitor.and_then(|row| row.get(key)) {
        None => Ok(missing),
        Some(Json::Int(n)) => Ok(*n as f64),
        Some(Json::Float(n)) => Ok(*n),
        Some(_) => Err(format!("monitor {key} is not a number")),
    };
    let scale = match number("scale", 1.0)? {
        0.0 => 1.0,
        scale => scale,
    };
    let place = |at: f64, side: f64, offset: f64| {
        (offset + at / 1000.0 * (side / scale)).round_ties_even() as i64
    };
    Ok((
        place(x, number("width", 1920.0)?, number("x", 0.0)?),
        place(y, number("height", 1080.0)?, number("y", 0.0)?),
    ))
}

/// One virtual input event, when there is a Wayland desktop and wlrctl to send it.
fn wlrctl(words: &[&str]) {
    if have_wayland() {
        let argv = [&["wlrctl"], words].concat();
        let _ = run(&argv, None, Some(Duration::from_secs(2)));
    }
}

fn mouse_action(
    action: &str,
    x: Option<f64>,
    y: Option<f64>,
    button: &str,
    display: i64,
) -> Outcome<Json> {
    let (px, py) = match (x, y) {
        (None, None) => (0, 0),
        (Some(x), Some(y)) => {
            let grid = 0.0..=1000.0;
            if !grid.contains(&x) || !grid.contains(&y) {
                let shown = |at: f64| match at.is_finite() {
                    true => float_repr(at),
                    false => format!("{at:?}").to_lowercase(),
                };
                return Err(format!(
                    "Coordinates out of bounds: ({}, {}). Expected range [0, 1000].",
                    shown(x),
                    shown(y)
                )
                .into());
            }
            to_pixels(x, y, display, &monitors())?
        }
        _ => return Err("Both x and y must be provided for spatial mouse actions.".into()),
    };
    let (clicks, pressed) = match action {
        "click" | "press_and_release" => (1, button),
        "double_click" => (2, button),
        "triple_click" => (3, button),
        "right_click" => (1, "right"),
        "middle_click" => (1, "middle"),
        _ => (0, button),
    };
    let known = ["right", "middle"].contains(&pressed);
    let pressed = if known { pressed } else { "left" };
    let (to_x, to_y) = (px.to_string(), py.to_string());
    let go = ["pointer", "move", &to_x, &to_y];
    if ["move", "hover"].contains(&action) {
        wlrctl(&go);
    }
    for _ in 0..clicks {
        wlrctl(&go);
        wlrctl(&["pointer", "click", pressed]);
    }
    let given = |at: Option<f64>| at.map_or(Json::Null, Json::Float);
    Ok(dict([
        ("status", string("ok")),
        ("action", string(action)),
        ("normalized_x", given(x)),
        ("normalized_y", given(y)),
        ("physical_x", Json::Int(px)),
        ("physical_y", Json::Int(py)),
        ("button", string(button)),
        ("protocol", string(POINTER)),
    ]))
}

fn keyboard_action(
    action: &str,
    text: Option<&str>,
    key: Option<&str>,
    combo: Option<&str>,
    keys: &[&str],
) -> Json {
    let set = |word: Option<&str>| word.is_some_and(|word| !word.is_empty());
    match (action, text, key, combo) {
        ("type", Some(text), ..) if set(Some(text)) => wlrctl(&["keyboard", "type", text]),
        ("press" | "key", _, Some(key), _) | ("combo", _, _, Some(key)) if set(Some(key)) => {
            wlrctl(&["keyboard", "key", key])
        }
        _ => keys
            .iter()
            .for_each(|key| wlrctl(&["keyboard", "key", key])),
    }
    let given = |word: Option<&str>| word.map_or(Json::Null, string);
    let listed = match keys {
        [] => Json::Null,
        keys => Json::List(keys.iter().copied().map(string).collect()),
    };
    dict([
        ("status", string("ok")),
        ("action", string(action)),
        ("text", given(text)),
        ("key", given(key)),
        ("combo", given(combo)),
        ("keys", listed),
        ("protocol", string(KEYBOARD)),
    ])
}

/// Strict function definitions for the three tools above.
const DEFINITIONS: &str = r#"[
{"type":"function","function":{"name":"screen_observe",
"description":"Capture the Wayland desktop to RAM tmpfs (/run/user/1000/mios-vision/) via grim with sub-2ms latency. Returns image path, dimensions, and perception latency.",
"parameters":{"type":"object","properties":{
"display_id":{"type":"integer","description":"Target display monitor index (default: 0)","default":0},
"format":{"type":"string","enum":["ppm","png","jpeg"],"description":"Image format to capture (ppm for raw sub-2ms, png for compressed)","default":"ppm"}
},"required":[],"additionalProperties":false},"strict":true}},
{"type":"function","function":{"name":"mouse_action",
"description":"Perform mouse interactions on the Wayland display using native virtual pointer injection with 0-1000 normalized coordinates mapped across multi-monitor canvases.",
"parameters":{"type":"object","properties":{
"action":{"type":"string","enum":["move","click","double_click","triple_click","right_click","middle_click","press","release","drag","scroll"],"description":"Type of mouse interaction to perform"},
"x":{"type":"number","description":"Normalized X coordinate in range [0, 1000]"},
"y":{"type":"number","description":"Normalized Y coordinate in range [0, 1000]"},
"button":{"type":"string","enum":["left","right","middle"],"description":"Mouse button to click or press (default: left)","default":"left"},
"delta_x":{"type":"integer","description":"Horizontal scroll delta","default":0},
"delta_y":{"type":"integer","description":"Vertical scroll delta","default":0},
"display_id":{"type":"integer","description":"Target display monitor index (default: 0)","default":0}
},"required":["action"],"additionalProperties":false},"strict":true}},
{"type":"function","function":{"name":"keyboard_action",
"description":"Send synthetic keystrokes or keyboard modifier combos to the focused Wayland window via native virtual keyboard protocol.",
"parameters":{"type":"object","properties":{
"action":{"type":"string","enum":["type","press","key_down","key_up","combo"],"description":"Keyboard action to execute"},
"text":{"type":"string","description":"Text to type into the focused surface"},
"key":{"type":"string","description":"Single key name to press (e.g. Enter, Tab, Escape, F5)"},
"combo":{"type":"string","description":"Key modifier chord (e.g. Ctrl+S, Alt+Tab, Ctrl+Shift+T)"},
"keys":{"type":"array","items":{"type":"string"},"description":"List of key names to dispatch in sequence"}
},"required":["action"],"additionalProperties":false},"strict":true}}
]"#;

fn number<T: std::str::FromStr>(text: &str) -> Outcome<T> {
    let number = text.trim().parse();
    Ok(number.map_err(|_| format!("{text:?} is not a valid number"))?)
}

fn handle_observe(mut rest: &[&str]) -> Outcome<Json> {
    let (mut format, mut strict, mut dir) = ("ppm", true, None);
    while let [word, tail @ ..] = rest {
        rest = match (*word, tail) {
            // grim always captures the whole canvas, so the display is only checked.
            ("--display-id" | "-d", [value, tail @ ..]) => {
                number::<i64>(value)?;
                tail
            }
            ("--format" | "-f", [value, tail @ ..]) => {
                format = value;
                tail
            }
            ("--tmpfs-dir" | "-t", [value, tail @ ..]) => {
                dir = Some(*value);
                tail
            }
            ("--no-strict-tmpfs" | "--strict-tmpfs", _) => {
                strict = *word == "--strict-tmpfs";
                tail
            }
            _ => tail,
        };
    }
    screen_observe(dir, format, strict)
}

/// The leading action name, if there is one, and the words after it.
fn action_first<'a, 'b>(args: &'b [&'a str], missing: &'a str) -> (&'a str, &'b [&'a str]) {
    match args {
        [action, rest @ ..] if !action.starts_with('-') => (action, rest),
        _ => (missing, args),
    }
}

fn handle_mouse(args: &[&str]) -> Outcome<Json> {
    let (mut action, mut rest) = action_first(args, "click");
    let (mut x, mut y, mut button, mut display) = (None, None, "left", 0);
    while let [word, tail @ ..] = rest {
        rest = match (*word, tail) {
            ("--action" | "-a", [value, tail @ ..]) => {
                action = value;
                tail
            }
            ("--x" | "-x", [value, tail @ ..]) => {
                x = Some(number(value)?);
                tail
            }
            ("--y" | "-y", [value, tail @ ..]) => {
                y = Some(number(value)?);
                tail
            }
            ("--button" | "-b", [value, tail @ ..]) => {
                button = value;
                tail
            }
            ("--display-id" | "-d", [value, tail @ ..]) => {
                display = number(value)?;
                tail
            }
            // Scrolling is accepted but sends nothing: the virtual pointer tool has no wheel here.
            ("--delta-x" | "-dx" | "--delta-y" | "-dy", [value, tail @ ..]) => {
                number::<i64>(value)?;
                tail
            }
            (_, [second, after @ ..]) if x.is_none() && y.is_none() => {
                x = number(word).ok();
                y = x.and_then(|_| number(second).ok());
                match after {
                    _ if y.is_none() => tail,
                    [name, after @ ..] if !name.starts_with('-') => {
                        button = name;
                        after
                    }
                    _ => after,
                }
            }
            _ => tail,
        };
    }
    mouse_action(action, x, y, button, display)
}

fn handle_keyboard(args: &[&str]) -> Json {
    let (mut action, mut rest) = action_first(args, "type");
    let (mut text, mut key, mut combo, mut keys) = (None, None, None, vec![]);
    while let [word, tail @ ..] = rest {
        rest = match (*word, tail) {
            ("--action" | "-a", [value, tail @ ..]) => {
                action = value;
                tail
            }
            ("--text" | "-t", [value, tail @ ..]) => {
                text = Some(*value);
                tail
            }
            ("--key" | "-k", [value, tail @ ..]) => {
                key = Some(*value);
                tail
            }
            ("--combo" | "-c", [value, tail @ ..]) => {
                combo = Some(*value);
                tail
            }
            ("--keys", [value, tail @ ..]) => {
                let names = value.split(',').map(str::trim);
                keys = names.filter(|name| !name.is_empty()).collect();
                tail
            }
            _ => {
                if !word.starts_with('-') {
                    match action {
                        "type" => text = text.or(Some(*word)),
                        "press" | "key" => key = key.or(Some(*word)),
                        "combo" => combo = combo.or(Some(*word)),
                        _ => {}
                    }
                }
                tail
            }
        };
    }
    keyboard_action(action, text, key, combo, &keys)
}

/// `-5` and `-.5` are words, as argparse reads them; `-5.`, `-1e3` and `-inf` are options.
fn negative_number(word: &str) -> bool {
    word.parse::<f64>().is_ok()
        && word.ends_with(|c: char| c.is_ascii_digit())
        && !word.contains(|c: char| c.is_ascii_alphabetic())
}

/// Options count only before the subcommand; everything after it is the subcommand's.
struct Call<'a> {
    tools: bool,
    json: bool,
    sub: &'a str,
    rest: &'a [String],
}

fn parse(mut args: &[String]) -> Result<Call<'_>, String> {
    let (mut tools, mut json, mut ended) = (false, false, false);
    while let [word, tail @ ..] = args {
        let named = |option: &str| word.len() > 2 && option.starts_with(word.as_str());
        match word.as_str() {
            "--" => ended = true,
            _ if named("--openai-tools") => tools = true,
            _ if named("--json") => json = true,
            word if word.len() > 1
                && word.starts_with('-')
                && !word.contains(' ')
                && !negative_number(word) =>
            {
                return Err(format!("unrecognized arguments: {word}"))
            }
            _ => break,
        }
        args = tail;
        if ended {
            break;
        }
    }
    let (sub, rest) = match args {
        [sub, rest @ ..] => (sub.as_str(), rest),
        [] => ("help", args),
    };
    // One `--` protects arguments that look like options, as in `type -- -5`.
    let rest = match rest {
        [mark, words @ ..] if mark == "--" && !ended => words,
        _ => rest,
    };
    Ok(Call {
        tools,
        json,
        sub,
        rest,
    })
}

fn dispatch(call: &Call) -> Outcome<i32> {
    let sub = call.sub;
    let as_json = call.json || call.rest.iter().any(|word| word == "--json");
    let mut args: Vec<String> = call.rest.to_vec();
    args.retain(|word| word != "--json");
    if call.tools || ["--openai-tools", "openai-tools"].contains(&sub) {
        return Ok(show(&Json::parse(DEFINITIONS)?, true));
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut local_only = words.contains(&"--local-session");
    match sub {
        "window-list" => return invocation_window_list(as_json, local_only),
        "session-launch" => {
            let (name, rest) = args
                .split_first()
                .ok_or("Session launch requires an application name")?;
            return requested_session_launch(name, rest);
        }
        "session-select" => return select_session(words.first().unwrap_or(&"")),
        "screen_observe" | "screen-observe" => return Ok(show(&handle_observe(&words)?, as_json)),
        "mouse_action" | "mouse-action" => return Ok(show(&handle_mouse(&words)?, as_json)),
        "keyboard_action" | "keyboard-action" => {
            return Ok(show(&handle_keyboard(&words), as_json))
        }
        "ground-lane" | "resolve-grounding-lane" => return Ok(show(&grounding_lane(), as_json)),
        _ => {}
    }

    if let Some(at) = args.iter().position(|word| word == "--local-session") {
        args.remove(at);
    }
    let session = env("HYPRLAND_INSTANCE_SIGNATURE");
    if sub == "cu_act" || INPUT_ACTIONS.contains(&sub) || WINDOW_CHANGES.contains(&sub) {
        let requested = env("MIOS_EXECUTION_SESSION").unwrap_or_default();
        let requested = requested.trim();
        if !requested.is_empty() {
            if session.as_deref() != Some(requested) {
                return Err("Input is not bound to the requested desktop session".into());
            }
            local_only = true;
        }
    }
    if !local_only {
        let endpoint = executor_endpoint();
        if !endpoint.is_empty() {
            if !past_https_proxies(&endpoint, || endpoint_up(&endpoint)) {
                return Err(format!(
                    "computer-use executor {endpoint} configured but unreachable (no blind local fallback)"
                )
                .into());
            }
            let route = || {
                route_remote(
                    &endpoint,
                    sub,
                    &args,
                    |windows, _| print_windows(windows),
                    |query, button| cu_act(query, button, as_json),
                )
            };
            // cu_act runs here, against services that may need the proxies.
            return if sub == "cu_act" {
                route()
            } else {
                past_https_proxies(&endpoint, route)
            };
        }
        if is_wsl() && (session.is_none() || !have_wayland()) {
            return delegate_wsl_desktop(sub, &args, as_json, invocation_inventory, session_target);
        }
    }
    if !have_wayland() {
        return Err(if local_only {
            "No local Wayland input backend; refusing executor fallback"
        } else {
            "no desktop backend: no WAYLAND_DISPLAY, no configured executor, not WSL2"
        }
        .into());
    }
    let first = |what: &str| args.first().ok_or_else(|| format!("{sub} needs {what}"));
    match sub {
        "screenshot" => capture(first("<out-path>")?).map(|()| 0),
        "atspi-query" => atspi_query(first("a query")?, as_json),
        "cu_act" => {
            let button = args.get(1).map_or("left", String::as_str);
            cu_act(first("a query")?, button, as_json)
        }
        "ground" => ground(first("a query")?),
        _ if INPUT_ACTIONS.contains(&sub) => do_input(sub, &args),
        _ if WINDOW_CHANGES.contains(&sub) => Err(format!(
            "{sub} not yet implemented for Wayland (compositor-specific; use window-list + focus via wmctrl/hyprctl)"
        )
        .into()),
        _ => Err(format!("unknown subcommand: {sub}").into()),
    }
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    match parse(args) {
        Ok(call) => dispatch(&call).unwrap_or_else(|error| die(&error.to_string())),
        Err(error) => {
            eprintln!(
                "usage: {PROG} [--openai-tools] [--json] [subcommand] ...\n{PROG}: error: {error}"
            );
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITORS: &str = r#"[{"id":0,"width":2560,"height":1440,"x":0,"y":0,"scale":1.5,"focused":true},
        {"id":1,"width":1920,"height":1080,"x":1707,"y":-10,"scale":1}]"#;

    #[test]
    fn grid_points_land_on_the_chosen_monitor() {
        let Json::List(rows) = Json::parse(MONITORS).unwrap() else {
            unreachable!()
        };
        let at = |x, y, display, rows: &[Json]| to_pixels(x, y, display, rows).unwrap();
        assert_eq!(at(333.3, 250.0, 1, &rows), (2347, 260));
        assert_eq!(at(1000.0, 1000.0, 7, &rows), (1707, 960));
        assert_eq!(at(0.5, 2.5, 0, &rows), (1, 2));
        assert_eq!(at(500.0, 500.0, 0, &[]), (960, 540));
        let Json::List(two) = Json::parse(
            r#"[{"id":0,"width":1920,"height":1080,"x":0,"y":0,"scale":1.0,"focused":false},
                {"id":1,"width":2560,"height":1440,"x":1920,"y":0,"scale":1.25,"focused":true}]"#,
        )
        .unwrap() else {
            unreachable!()
        };
        assert_eq!(at(500.0, 500.0, 1, &two), (2944, 576));
        assert_eq!(at(0.0, 0.0, 0, &two), (0, 0));
        assert_eq!(at(1000.0, 1000.0, 0, &two), (1920, 1080));
        let Json::List(rows) = Json::parse(r#"[{"width":7},{"focused":1,"width":100}]"#).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(at(500.0, 0.0, 0, &rows), (50, 0));
        let broken = [Json::parse(r#"{"height":null}"#).unwrap()];
        assert!(to_pixels(1.0, 1.0, 0, &broken).is_err());
    }

    #[test]
    fn bad_mouse_calls_are_refused() {
        let error = |args: &[&str]| handle_mouse(args).unwrap_err().to_string();
        assert_eq!(
            error(&["move", "-x", "-5", "-y", "10"]),
            "Coordinates out of bounds: (-5.0, 10.0). Expected range [0, 1000]."
        );
        assert!(error(&["move", "1e-7", "inf"]).contains("(1e-07, inf)"));
        for (x, y) in [
            ("-100", "1500"),
            ("1001", "500"),
            ("500", "-1"),
            ("-50", "-50"),
            ("1500", "2000"),
        ] {
            let said = error(&["click", "--x", x, "--y", y]);
            let wanted =
                format!("Coordinates out of bounds: ({x}.0, {y}.0). Expected range [0, 1000].");
            assert_eq!(said, wanted);
        }
        let half = "Both x and y must be provided for spatial mouse actions.";
        assert_eq!(error(&["move", "--x", "5"]), half);
        assert_eq!(error(&["click", "--x", "500"]), half);
        assert_eq!(error(&["move", "1", "zz", "5", "6"]), half);
        assert!(error(&["move", "--x", "nan", "--y", "1"]).contains("out of bounds"));
        assert!(handle_mouse(&["move", "-d", "x"]).is_err());
    }

    #[test]
    fn keyboard_words_fill_the_action_they_follow() {
        let line = |args: &[&str]| handle_keyboard(args).dumps(false, true);
        assert_eq!(
            line(&["type", "hé", "there"]),
            r#"{"status": "ok", "action": "type", "text": "h\u00e9", "key": null, "combo": null, "keys": null, "protocol": "wlr-virtual-keyboard-v1"}"#
        );
        assert_eq!(
            line(&["combo", "--combo", "Ctrl+Shift+T"]),
            r#"{"status": "ok", "action": "combo", "text": null, "key": null, "combo": "Ctrl+Shift+T", "keys": null, "protocol": "wlr-virtual-keyboard-v1"}"#
        );
        assert_eq!(
            line(&["--action", "x", "--keys", " a, b,,"]),
            r#"{"status": "ok", "action": "x", "text": null, "key": null, "combo": null, "keys": ["a", "b"], "protocol": "wlr-virtual-keyboard-v1"}"#
        );
    }

    #[test]
    fn a_missing_perception_directory_is_refused_and_an_old_capture_is_measured() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none");
        let refused = handle_observe(&["-t", missing.to_str().unwrap()]).unwrap_err();
        let refused = refused.to_string();
        assert!(refused.starts_with("Tmpfs perception directory '"));
        assert!(refused.contains("' does not exist"));
        assert!(!missing.exists());
        let ppm = dir.path().join("capture.ppm");
        std::fs::write(&ppm, "P6\n12 34\n255\n").unwrap();
        assert_eq!(ppm_size(&ppm), Some((12, 34)));
        std::fs::write(&ppm, "P6\n12 34 5\n255\n").unwrap();
        assert_eq!(ppm_size(&ppm), None);
    }

    /// Runs one test again in a process with these variables; true in that process.
    fn alone(test: &str, vars: &[(&str, &str)]) -> bool {
        if std::env::var_os("CU_TEST_CHILD").is_some() {
            return true;
        }
        let name = format!("port::mios_computer_use::tests::{test}");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([&*name, "--exact"])
            .env("CU_TEST_CHILD", "1")
            .envs(vars.iter().copied())
            .status();
        assert!(status.unwrap().success());
        false
    }

    #[test]
    fn https_proxies_are_only_hidden_from_plain_http() {
        let vars = [("HTTPS_PROXY", "http://p:1")];
        if !alone("https_proxies_are_only_hidden_from_plain_http", &vars) {
            return;
        }
        let seen = |endpoint| past_https_proxies(endpoint, || env("HTTPS_PROXY").is_some());
        assert!(!seen("http://host:1"));
        assert!(seen("https://host:1"));
        assert!(env("HTTPS_PROXY").is_some());
    }

    #[test]
    fn actions_reach_the_compositor_tool() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("wlrctl");
        std::fs::write(&tool, "#!/bin/sh\necho \"$*\" >> \"$0.log\"\n").unwrap();
        std::fs::set_permissions(&tool, PermissionsExt::from_mode(0o755)).unwrap();
        let vars = [
            ("PATH", dir.path().to_str().unwrap()),
            ("WAYLAND_DISPLAY", "w"),
            ("HYPR_MONITORS_JSON", MONITORS),
            ("MIOS_ARBITER_STATE", "sleep"),
        ];
        if !alone("actions_reach_the_compositor_tool", &vars) {
            let sent = std::fs::read_to_string(dir.path().join("wlrctl.log")).unwrap();
            let double = "pointer move 2 2\npointer click right\n".repeat(2);
            let rest = "pointer move 1707 -10\nkeyboard type hi\nkeyboard key a\nkeyboard key b\n";
            assert_eq!(sent, double + rest);
            return;
        }
        handle_mouse(&["double_click", "1", "2", "right"]).unwrap();
        handle_mouse(&["move", "0", "0", "-d", "1"]).unwrap();
        handle_mouse(&["scroll", "1", "1"]).unwrap();
        handle_keyboard(&["type", "hi"]);
        handle_keyboard(&["combo", "--keys", "a,b"]);
        let lane = grounding_lane();
        let name = lane.get("lane").and_then(Json::as_str);
        assert_eq!(name, Some("light (arbiter sleep-mode fallback)"));
    }

    #[test]
    fn options_end_at_the_subcommand() {
        let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
        let read = |text: &str| {
            let args = words(text);
            parse(&args).map(|call| {
                (
                    call.tools,
                    call.json,
                    call.sub.to_owned(),
                    call.rest.join(" "),
                )
            })
        };
        let call = |tools, json, sub: &str, rest: &str| Ok((tools, json, sub.into(), rest.into()));
        assert_eq!(
            read("--js click 1 --openai-tools"),
            call(false, true, "click", "1 --openai-tools")
        );
        assert_eq!(
            read("type -- -x -- y"),
            call(false, false, "type", "-x -- y")
        );
        assert_eq!(read("-- type -- hi"), call(false, false, "type", "-- hi"));
        assert_eq!(read("--openai-tools"), call(true, false, "help", ""));
        assert_eq!(read("--help"), Err("unrecognized arguments: --help".into()));
        assert_eq!(read("-.5"), call(false, false, "-.5", ""));
        assert_eq!(read("-1e3"), Err("unrecognized arguments: -1e3".into()));
    }

    #[test]
    fn definitions_are_strict_functions() {
        let Json::List(tools) = Json::parse(DEFINITIONS).unwrap() else {
            unreachable!()
        };
        let names: Vec<_> = tools
            .iter()
            .filter_map(|tool| tool.get("function")?.get("name")?.as_str())
            .collect();
        assert_eq!(names, ["screen_observe", "mouse_action", "keyboard_action"]);
        for tool in &tools {
            assert_eq!(tool.get("type").and_then(Json::as_str), Some("function"));
            let function = tool.get("function").unwrap();
            assert!(function.get("description").and_then(Json::as_str).is_some());
            assert_eq!(function.get("strict"), Some(&Json::Bool(true)));
            let kind = function.get("parameters").unwrap().get("type");
            assert_eq!(kind.and_then(Json::as_str), Some("object"));
        }
    }

    /// Not a test of its own: `tool` runs it in a process with its own environment.
    #[test]
    fn child() {
        if let Some(call) = env("CU_TOOL_CALL") {
            let words: Vec<String> = call.split(' ').map(str::to_owned).collect();
            std::process::exit(main(&words));
        }
    }

    /// The whole command with only the stubs in `dir` on PATH: its status, output and error.
    fn tool(dir: &Path, call: &str, vars: &[(&str, &str)]) -> (i32, String, String) {
        let vendor =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "port::mios_computer_use::tests::child",
                "--exact",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", dir)
            .env("HOME", dir)
            .env("MIOS_VENDOR_TOML", vendor)
            .env("CU_TOOL_CALL", call)
            .envs(vars.iter().copied())
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let said = text(done.stdout).replacen("\nrunning 1 test\n", "", 1);
        (done.status.code().unwrap(), said, text(done.stderr))
    }

    #[test]
    fn the_tools_answer_on_the_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let say = |call: &str, vars: &[(&str, &str)]| {
            let (code, said, error) = tool(dir.path(), call, vars);
            assert_eq!((code, &*error), (0, ""), "{call}");
            Json::parse(&said).unwrap()
        };
        let Json::List(tools) = say("--openai-tools", &[]) else {
            panic!("not a list");
        };
        assert_eq!(tools.len(), 3);
        assert_eq!(
            say("mouse_action click --x 500 --y 500", &[]).dumps(false, true),
            r#"{"status": "ok", "action": "click", "normalized_x": 500.0, "normalized_y": 500.0, "physical_x": 960, "physical_y": 540, "button": "left", "protocol": "wlr-virtual-pointer-unstable-v1"}"#
        );

        // The best of three new captures: one slow start on a busy machine is not the tool's.
        let capture = |_| {
            let ram = tempfile::tempdir_in("/dev/shm").or_else(|_| tempfile::tempdir());
            let ram = ram.unwrap();
            let seen = say(
                &format!("screen_observe --tmpfs-dir {}", ram.path().display()),
                &[],
            );
            let Some(Json::Float(latency)) = seen.get("latency_ms").cloned() else {
                panic!("{seen:?}");
            };
            let picture = std::fs::read(seen.get("image_path").unwrap().as_str().unwrap());
            (latency, picture.unwrap(), seen)
        };
        let captures = (0..3).map(capture);
        let (latency, picture, seen) = captures.min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
        let field = |key| seen.get(key).unwrap();
        assert_eq!(field("status").as_str(), Some("ok"));
        assert_eq!(field("format").as_str(), Some("ppm"));
        assert!(matches!(
            (field("width"), field("height")),
            (Json::Int(1..), Json::Int(1..))
        ));
        assert!(latency < 50.0, "{seen:?}");
        assert!(picture.starts_with(b"P6\n"));

        for (state, port, lane, asleep) in [
            ("AI_EXCLUSIVE", ":8520/", "heavy", false),
            ("VM_ATTACHED", ":8500/", "light", true),
            ("DRAINING_SLEEP", ":8500/", "light", true),
            ("SLEEP", ":8500/", "light", true),
        ] {
            let found = say("ground-lane", &[("MIOS_ARBITER_STATE", state)]);
            let text = |key| found.get(key).and_then(Json::as_str).unwrap();
            assert!(text("endpoint").contains(port), "{state}: {found:?}");
            assert!(text("lane").contains(lane), "{state}: {found:?}");
            assert!(asleep || text("model").contains("Qwen2.5-VL"), "{found:?}");
            let arbiter = found.get("arbiter").unwrap();
            assert_eq!(arbiter.get("state").and_then(Json::as_str), Some(state));
            assert_eq!(arbiter.get("sleep_mode"), Some(&Json::Bool(asleep)));
        }

        for (call, reason) in [
            (
                "mouse_action click --x -100 --y 1500",
                "Expected range [0, 1000]",
            ),
            (
                "screen_observe --tmpfs-dir /nonexistent/ram",
                "' does not exist",
            ),
        ] {
            let (code, said, error) = tool(dir.path(), call, &[]);
            assert_eq!((code, &*said), (1, ""), "{call}");
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn input_reaches_only_the_desktop_it_was_meant_for() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("mios-gen", "[ -n \"$INVENTORY\" ] && echo \"$INVENTORY\""),
            ("mios-pc-control", "echo \"windows $*\"; exit 7"),
            // Never the one that is asked: the compositor's own is at a fixed path.
            (
                "hyprctl",
                r#"[ "$3" = cursorpos ] && echo '1, 2' || echo '[{"x":0,"y":0,"width":9,"height":9,"scale":1,"transform":0}]'"#,
            ),
        ] {
            let stub = dir.path().join(name);
            std::fs::write(&stub, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&stub, PermissionsExt::from_mode(0o755)).unwrap();
        }
        let runtime = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(runtime.join("hypr/own_1")).unwrap();
        let socket = runtime.join("hypr/own_1/.socket.sock");
        let _socket = std::os::unix::net::UnixListener::bind(socket).unwrap();
        let runtime = ("XDG_RUNTIME_DIR", runtime.to_str().unwrap());
        let own = ("HYPRLAND_INSTANCE_SIGNATURE", "own_1");
        let device = ("MIOS_CU_INPUT_BACKEND", "uinput");
        let executor = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        executor.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", executor.local_addr().unwrap());
        let endpoint = ("MIOS_CU_EXECUTOR_ENDPOINT", endpoint.as_str());
        let linux = r#"{"ok":true,"registered_endpoints":[],"sessions":[{"available":true,"execution_target":{"id":"/s","platform":"linux","session_id":"operator","backend":"hyprland"}}]}"#;
        let empty = r#"{"ok":true,"registered_endpoints":[],"sessions":[]}"#;
        let wsl = ("WSL_DISTRO_NAME", "d");
        let shown = ("WAYLAND_DISPLAY", "wayland-0");
        // A backend that does not exist: its error says that the local desktop got the input.
        let local = ("MIOS_CU_INPUT_BACKEND", "none");
        let bound = [
            ("MIOS_EXECUTION_SESSION", "operator"),
            ("HYPRLAND_INSTANCE_SIGNATURE", "operator"),
        ];
        let no_local = "No local Wayland input backend; refusing executor fallback";
        for (call, vars, code, said, reason) in [
            (
                "type fixture",
                &[wsl, ("INVENTORY", linux)][..],
                1,
                "",
                "refusing Windows fallback",
            ),
            (
                "type fixture",
                &[wsl],
                1,
                "",
                "Desktop discovery unavailable",
            ),
            (
                "type fixture",
                &[wsl, ("INVENTORY", empty)],
                7,
                "windows type fixture\n",
                "",
            ),
            ("type fixture --local-session", &[wsl], 1, "", no_local),
            (
                "type fixture --local-session",
                &[wsl, endpoint],
                1,
                "",
                no_local,
            ),
            (
                "type fixture",
                &[wsl, shown, endpoint, local, bound[0], bound[1]],
                1,
                "",
                "unknown input_backend 'none'",
            ),
            (
                "mouse-move 1 2",
                &[shown, runtime, own, device],
                1,
                "",
                "Hyprland pointer command unavailable",
            ),
            (
                "screenshot /tmp/test.png",
                &[wsl, shown],
                7,
                "windows screenshot /tmp/test.png\n",
                "",
            ),
        ] {
            let got = tool(dir.path(), call, vars);
            assert_eq!((got.0, &*got.1), (code, said), "{call} {vars:?}: {}", got.2);
            assert!(got.2.contains(reason), "{call} {vars:?}: {}", got.2);
        }
        let called = executor.accept().map_err(|e| e.kind());
        assert_eq!(called.err(), Some(std::io::ErrorKind::WouldBlock));
    }
}
