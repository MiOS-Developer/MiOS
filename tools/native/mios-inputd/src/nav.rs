// AI-hint: Controller navigation grammar (steps I2, I3): [keybindings.global.controller.nav] profiles with inherits, [tap, hold] values, the repeat table, flick thresholds, the key:/pointer:/tmux: projections and their validation, explicit console action adapters sharing desktop ownership gestures, the verified foreground-app layer ([nav.apps.<name>], camera profiles) and the Linux console byte translation of a key: stroke.
// AI-related: usr/share/mios/mios.toml [keybindings.global.controller.nav], tools/native/mios-inputd/src/router.rs, docs/design/mios-global-bindings-final.md (section 3)
// AI-functions: NavConfig::from_value, NavConfig::profile_name, NavConfig::app_profile, NavConfig::text, MapGestures::new, pad_label, parse_key_chord, stroke, keysym, vt_bytes, validate_tmux
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// One nav input: a controller button (BTN_* / BTN_DPAD_*), a stick direction (LS_* / RS_*), or the toggle chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Input {
    Button(u16),
    Stick { right: bool, dir: Dir },
    ToggleChord,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}
impl Dir {
    pub fn word(self) -> &'static str {
        match self {
            Dir::Up => "up",
            Dir::Down => "down",
            Dir::Left => "left",
            Dir::Right => "right",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "UP" | "up" => Dir::Up,
            "DOWN" | "down" => Dir::Down,
            "LEFT" | "left" => Dir::Left,
            "RIGHT" | "right" => Dir::Right,
            _ => return None,
        })
    }
}
impl Input {
    pub fn parse(name: &str) -> Result<Self, String> {
        if name == "TOGGLE_CHORD" {
            return Ok(Input::ToggleChord);
        }
        for (prefix, right) in [("LS_", false), ("RS_", true)] {
            if let Some(d) = name.strip_prefix(prefix) {
                return Dir::parse(d)
                    .map(|dir| Input::Stick { right, dir })
                    .ok_or_else(|| format!("unknown stick direction {name}"));
            }
        }
        crate::config::button_code(name).map(Input::Button)
    }
    pub fn name(self) -> String {
        match self {
            Input::ToggleChord => "TOGGLE_CHORD".into(),
            Input::Stick { right, dir } => format!(
                "{}_{}",
                if right { "RS" } else { "LS" },
                dir.word().to_ascii_uppercase()
            ),
            Input::Button(c) => BUTTON_NAMES
                .iter()
                .find(|(_, v)| *v == c)
                .map_or_else(|| format!("0x{c:x}"), |(n, _)| (*n).into()),
        }
    }
}
const BUTTON_NAMES: [(&str, u16); 17] = [
    ("BTN_SOUTH", 0x130),
    ("BTN_EAST", 0x131),
    ("BTN_NORTH", 0x133),
    ("BTN_WEST", 0x134),
    ("BTN_TL", 0x136),
    ("BTN_TR", 0x137),
    ("BTN_TL2", 0x138),
    ("BTN_TR2", 0x139),
    ("BTN_SELECT", 0x13a),
    ("BTN_START", 0x13b),
    ("BTN_MODE", 0x13c),
    ("BTN_THUMBL", 0x13d),
    ("BTN_THUMBR", 0x13e),
    ("BTN_DPAD_UP", 0x220),
    ("BTN_DPAD_DOWN", 0x221),
    ("BTN_DPAD_LEFT", 0x222),
    ("BTN_DPAD_RIGHT", 0x223),
];
/// The evdev code of a positional button name (BTN_SOUTH .. BTN_DPAD_RIGHT).
pub fn button_code(name: &str) -> Option<u16> {
    BUTTON_NAMES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}
pub const BTN_DPAD_UP: u16 = 0x220;
pub const BTN_DPAD_DOWN: u16 = 0x221;
pub const BTN_DPAD_LEFT: u16 = 0x222;
pub const BTN_DPAD_RIGHT: u16 = 0x223;

/// A nav value: a string fires on press (it repeats when the input has a [nav.repeat] entry); `[tap, hold]` resolves
/// on release before capture_hold_ms or once at it. "none" is a real value that does nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Value {
    Press(String),
    TapHold(String, String),
}
impl Value {
    fn parse(v: &toml::Value, what: &str) -> Result<Self, String> {
        match v {
            toml::Value::String(s) => Ok(Value::Press(s.clone())),
            toml::Value::Array(a) if a.len() == 2 => {
                let s = |i: usize| {
                    a[i].as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| format!("{what}: [tap, hold] takes two strings"))
                };
                Ok(Value::TapHold(s(0)?, s(1)?))
            }
            _ => Err(format!(
                "{what}: a nav value is \"ns:action\", \"none\" or [\"tap\", \"hold\"]"
            )),
        }
    }
    pub fn actions(&self) -> Vec<&str> {
        match self {
            Value::Press(a) => vec![a],
            Value::TapHold(t, h) => vec![t, h],
        }
    }
}
pub type Profile = BTreeMap<Input, Value>;

/// One verified foreground app (`[nav.apps.<name>]`, protocol P1): while the focused terminal's foreground process
/// (or an explicit route's pane) runs one of `exe`, its base context selects `contexts[base]` instead of the base
/// profile. A camera app gets axis-separable, repeating stick flicks and its own repeat table (P5).
#[derive(Clone, Debug, Default, Serialize)]
pub struct NavApp {
    /// System binaries (root-owned): absolute canonical paths, compared to `/proc/<pid>/exe` of the foreground
    /// group leader. A listed symlink, or a path below a symlinked directory, never matches.
    pub exe: Vec<String>,
    /// Per-user candidates registered in the layered TOML (normally the user tier): the same exact canonical match,
    /// but owned by the bridge's own uid. Absent = none. Never a basename or pattern.
    pub user_exe: Vec<String>,
    pub camera: bool,
    /// App-owned Start pause/options key, delivered only through PID/start-scoped private IPC.
    pub start_action: Option<String>,
    /// Base context ("terminal" or "console") -> profile name (or its `_tmux` / `_plain` pair).
    pub contexts: BTreeMap<String, String>,
    /// input -> (delay_ms, rate_ms); camera apps only. The only place a right-stick flick may repeat.
    pub repeat: BTreeMap<Input, (u64, u64)>,
}

/// task3773: qualification of a deliberate right-stick out-and-return focus gesture.
///
/// UNITS: every magnitude threshold is a fraction of the POST-DEADZONE normalized radial
/// magnitude that `radial()` reports -- the same scale as `flick_on`/`flick_off`. `radial()`
/// zeroes per-axis noise below `stick_deadzone/2`, drops magnitudes at or below
/// `stick_deadzone`, and rescales the remainder so 1.0 is a FULL physical deflection of the
/// evdev-calibrated axis (min/max normalization in the kernel), not the raw report. A
/// `neutral_pct` of 0.15 therefore means 15% of full post-deadzone travel, which on the
/// vendor 0.12 deadzone corresponds to roughly 25.2% of raw physical travel
/// (0.12 + 0.15 * 0.88). The milliseconds are wall-clock tick time.
///
/// A gesture qualifies only when the table is present and the resolved right-stick binding
/// is a window/pane focus action (`tmux:focus *` or `hypr:movefocus *`); an absent table
/// keeps the legacy magnitude-flick policy exactly. All seven fields are required together:
/// there are no hidden per-field defaults, so a partial operator override fails loudly
/// instead of silently mixing units with vendor guesses.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct FocusGesture {
    /// Magnitude strictly below this counts as neutral (0.0 < n <= 0.5).
    pub neutral_pct: f64,
    /// Continuous neutral dwell required before a gesture may start (1..=2000 ms).
    pub neutral_ms: u64,
    /// Peak magnitude the gesture must reach (neutral_pct < p <= 1.0).
    pub rise_pct: f64,
    /// Time allowed from leaving neutral to reaching the peak (1..=2000 ms).
    pub rise_ms: u64,
    /// Half-angle of the cone around a cardinal axis (1..=45 degrees).
    pub direction_deg: u64,
    /// Time allowed from the peak back to neutral (1..=2000 ms).
    pub return_ms: u64,
    /// After a focus fires, this long must pass before the next gesture may arm (0..=5000 ms).
    pub cooldown_ms: u64,
}

/// The resolved nav projection. `profiles` already has every `inherits` chain applied.
#[derive(Clone, Debug, Default, Serialize)]
pub struct NavConfig {
    pub enabled: bool,
    /// Start uses pointer:cursor/none outside verified apps; a verified app may separately declare its private-IPC
    /// pause/options key as [nav.apps.<name>].start_action, outside the shared capture/cursor profile contract.
    pub start_options: bool,
    pub flick_on: f64,
    pub flick_off: f64,
    /// Context -> profile name, or "vpad" (forward the pad to the virtual gamepad, the behaviour before nav).
    pub contexts: BTreeMap<String, String>,
    pub repeat: BTreeMap<Input, (u64, u64)>,
    /// Sockets (tmux -L names) whose clients count as a MiOS tmux client for the `<name>_tmux` profile.
    pub tmux_sockets: Vec<String>,
    /// task3773: right-stick focus-gesture qualification; None keeps the legacy magnitude flicks.
    pub focus_gesture: Option<FocusGesture>,
    /// Desktop action -> explicit native console projection. Missing actions are consumed, never run on the host.
    /// A nonempty table enables the shared capture/cursor contract on console profiles too.
    pub console_actions: BTreeMap<String, String>,
    pub profiles: BTreeMap<String, Profile>,
    /// P1: re-verify the focused terminal's foreground app at most this often (0 without `apps`).
    pub app_poll_ms: u64,
    /// P1: the bound of one tmux or /proc verification, and of the one-shot `context` query (0 without `apps`).
    pub app_query_timeout_ms: u64,
    pub apps: BTreeMap<String, NavApp>,
    /// Why the app layer was rejected (it is then empty); the base navigation is unaffected.
    pub app_error: Option<String>,
    /// Profiles reachable only through app contexts; base/shared profiles are never removed.
    #[serde(skip)]
    app_only_profiles: BTreeSet<String>,
    /// The ownership gestures the router applies, for `text()` (config.rs fills it from the controller tables).
    #[serde(skip)]
    pub gestures: MapGestures,
}
/// The capture, attach/detach and zoom gestures as pad labels, so the map text states the live ownership contract
/// (global_capture_toggle, window_zoom_chord) instead of inferring it from start_options.
#[derive(Clone, Debug, PartialEq)]
pub struct MapGestures {
    /// The capture button (the Hypr3D fullscreen_button).
    pub capture: String,
    /// The toggle chord, joined with "+".
    pub toggle: String,
    /// global_capture_toggle: a tapped toggle chord attaches or detaches; otherwise its hold releases a capture.
    pub capture_toggle: bool,
    /// window_zoom_chord joined with "+"; empty when zoom is off.
    pub zoom: String,
}
impl Default for MapGestures {
    fn default() -> Self {
        MapGestures {
            capture: "North".into(),
            toggle: "L3+R3".into(),
            capture_toggle: false,
            zoom: String::new(),
        }
    }
}
impl MapGestures {
    pub fn new(capture: &str, toggle: &[String], capture_toggle: bool, zoom: &[String]) -> Self {
        let join = |buttons: &[String]| {
            buttons
                .iter()
                .map(|b| pad_label(b))
                .collect::<Vec<_>>()
                .join("+")
        };
        MapGestures {
            capture: pad_label(capture),
            toggle: join(toggle),
            capture_toggle,
            zoom: join(zoom),
        }
    }
}
/// The face/shoulder label the docs and the popup use for an evdev button name; other names stay as written.
pub fn pad_label(name: &str) -> String {
    match name {
        "BTN_SOUTH" | "BTN_A" | "BTN_GAMEPAD" => "South",
        "BTN_EAST" | "BTN_B" => "East",
        "BTN_NORTH" | "BTN_X" => "North",
        "BTN_WEST" | "BTN_Y" => "West",
        "BTN_TL" => "LB",
        "BTN_TR" => "RB",
        "BTN_TL2" => "LT",
        "BTN_TR2" => "RT",
        "BTN_SELECT" => "Select",
        "BTN_START" => "Start",
        "BTN_MODE" => "Guide",
        "BTN_THUMBL" => "L3",
        "BTN_THUMBR" => "R3",
        other => other,
    }
    .into()
}
/// "a", "a and b", "a, b, and c".
fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}
const RESERVED: [&str; 12] = [
    "enabled",
    "start_options",
    "flick_on",
    "flick_off",
    "contexts",
    "repeat",
    "tmux_sockets",
    "apps",
    "app_poll_ms",
    "app_query_timeout_ms",
    "focus_gesture",
    "console_actions",
];
/// The base contexts an app layer may refine (P2): a terminal window (captured or not) and the Linux console.
pub const APP_CONTEXTS: [&str; 2] = ["terminal", "console"];
/// Inputs the ownership contract or the room owns; console profiles reserve them when console_actions is enabled.
const CONTRACT: [&str; 5] = ["BTN_NORTH", "BTN_TL", "BTN_TR", "BTN_START", "TOGGLE_CHORD"];

/// `[delay_ms, rate_ms]` of one repeat row (the bounds of [nav.repeat] and every app repeat table).
fn repeat_pair(pair: &toml::Value, what: &str) -> Result<(u64, u64), String> {
    let a = pair
        .as_array()
        .filter(|a| a.len() == 2)
        .ok_or_else(|| format!("{what} is [delay_ms, rate_ms]"))?;
    let n = |i: usize| {
        a[i].as_integer()
            .filter(|v| *v > 0)
            .map(|v| v as u64)
            .ok_or_else(|| format!("{what}: positive integers"))
    };
    let (delay, rate) = (n(0)?, n(1)?);
    if !(50..=5000).contains(&delay) || !(16..=5000).contains(&rate) {
        return Err(format!("{what}: delay 50..=5000 ms, rate 16..=5000 ms"));
    }
    Ok((delay, rate))
}
/// P2: an app's exe is absolute, with no empty, `.` or `..` component (the canonical /proc exe is compared to it).
fn exe_path_ok(p: &str) -> bool {
    p.len() <= 4096
        && !p.chars().any(char::is_control)
        && p.strip_prefix('/').is_some_and(|rest| {
            rest.split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
        })
}
/// The structure of one `[nav.apps.<name>]` table (P2); its profiles are checked once every profile is resolved.
fn parse_app(name: &str, body: &toml::Value) -> Result<NavApp, String> {
    if name.is_empty()
        || name.len() > 32
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(format!(
            "nav.apps: app name {name:?} must be [a-z0-9_]{{1,32}}"
        ));
    }
    let what = format!("nav.apps.{name}");
    let t = body
        .as_table()
        .ok_or_else(|| format!("{what} must be a table"))?;
    if let Some(k) = t
        .keys()
        .find(|k| {
            !["exe", "user_exe", "camera", "contexts", "repeat", "start_action"]
                .contains(&k.as_str())
        })
    {
        return Err(format!(
            "{what}.{k}: unknown key (exe, user_exe, camera, contexts, repeat, start_action)"
        ));
    }
    let paths = |key: &str, min: usize| -> Result<Vec<String>, String> {
        let Some(v) = t.get(key) else {
            return if min == 0 {
                Ok(vec![])
            } else {
                Err(format!("{what}.{key}: 1 to 8 absolute paths"))
            };
        };
        v.as_array()
            .filter(|a| (min..=8).contains(&a.len()))
            .ok_or_else(|| format!("{what}.{key}: {min} to 8 absolute paths"))?
            .iter()
            .map(|e| {
                e.as_str()
                    .filter(|p| exe_path_ok(p))
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        format!("{what}.{key}: {e} is not an absolute path without empty, . or .. components")
                    })
            })
            .collect()
    };
    let (exe, user_exe) = (paths("exe", 1)?, paths("user_exe", 0)?);
    let camera = t
        .get("camera")
        .and_then(toml::Value::as_bool)
        .ok_or_else(|| format!("{what}.camera must be a boolean"))?;
    let start_action = match t.get("start_action") {
        None => None,
        Some(value) => {
            let action = value
                .as_str()
                .filter(|action| ["key:o", "key:F1", "key:p"].contains(action))
                .ok_or_else(|| format!("{what}.start_action must be key:o, key:F1 or key:p"))?;
            Some(action.to_owned())
        }
    };
    let mut contexts = BTreeMap::new();
    for (context, profile) in t
        .get("contexts")
        .and_then(toml::Value::as_table)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| format!("{what}.contexts: base context -> profile (terminal, console)"))?
    {
        if !APP_CONTEXTS.contains(&context.as_str()) {
            return Err(format!(
                "{what}.contexts.{context}: an app refines only the terminal or console context"
            ));
        }
        let p = profile
            .as_str()
            .ok_or_else(|| format!("{what}.contexts.{context} must name a profile"))?;
        contexts.insert(context.clone(), p.to_owned());
    }
    let mut repeat = BTreeMap::new();
    if let Some(r) = t.get("repeat") {
        if !camera {
            return Err(format!(
                "{what}.repeat: only a camera app (camera = true) has its own repeat table"
            ));
        }
        for (input, pair) in r
            .as_table()
            .ok_or_else(|| format!("{what}.repeat must be a table"))?
        {
            let i = Input::parse(input).map_err(|e| format!("{what}.repeat.{input}: {e}"))?;
            if i == Input::ToggleChord {
                return Err(format!(
                    "{what}.repeat.{input}: the toggle chord never repeats"
                ));
            }
            repeat.insert(i, repeat_pair(pair, &format!("{what}.repeat.{input}"))?);
        }
    }
    Ok(NavApp {
        exe,
        user_exe,
        camera,
        start_action,
        contexts,
        repeat,
    })
}

/// What validation needs from the rest of the SSOT.
pub struct Ctx<'a> {
    pub namespaces: &'a [String],
    pub tmux_prefix_keys: &'a BTreeSet<String>,
    pub contexts: &'a [&'a str],
    pub deadzone: f64,
}

/// Follow declared profile roots and inheritance without trusting any action grammar.
/// A base reference always wins when a profile is shared with an app.
fn profile_closure(t: &toml::value::Table, roots: Vec<String>) -> BTreeSet<String> {
    let mut pending = Vec::new();
    for root in roots {
        if t.contains_key(&root) && !RESERVED.contains(&root.as_str()) {
            pending.push(root);
        } else {
            pending.push(format!("{root}_plain"));
            pending.push(format!("{root}_tmux"));
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(parent) = t
            .get(&name)
            .and_then(|body| body.get("inherits"))
            .and_then(toml::Value::as_str)
        {
            pending.push(parent.to_owned());
        }
    }
    seen
}

impl NavConfig {
    pub fn from_value(v: Option<&toml::Value>, ctx: &Ctx) -> Result<Self, String> {
        let Some(v) = v else {
            return Ok(Self::default());
        };
        let t = v
            .as_table()
            .ok_or("[keybindings.global.controller.nav] must be a table")?;
        let num = |k: &str, d: f64| -> Result<f64, String> {
            match t.get(k) {
                None => Ok(d),
                Some(toml::Value::Float(f)) => Ok(*f),
                Some(toml::Value::Integer(i)) => Ok(*i as f64),
                _ => Err(format!("nav.{k} must be a number")),
            }
        };
        let mut cfg = NavConfig {
            enabled: t.get("enabled").map_or(Ok(false), |v| {
                v.as_bool().ok_or("nav.enabled must be a boolean")
            })?,
            start_options: t.get("start_options").map_or(Ok(false), |v| {
                v.as_bool().ok_or("nav.start_options must be a boolean")
            })?,
            flick_on: num("flick_on", 0.6)?,
            flick_off: num("flick_off", 0.3)?,
            ..Self::default()
        };
        if !(cfg.flick_on.is_finite()
            && cfg.flick_off.is_finite()
            && cfg.flick_off >= 0.0
            && cfg.flick_off < cfg.flick_on
            && cfg.flick_on <= 1.0)
        {
            return Err("nav: 0 <= flick_off < flick_on <= 1".into());
        }
        if let Some(actions) = t.get("console_actions") {
            for (label, value) in actions
                .as_table()
                .ok_or("nav.console_actions must be a table")?
            {
                let what = format!("nav.console_actions.{label}");
                // Labels are canonical lowercase words, not punctuation-bearing
                // action verbs: global environment flattening stays injective.
                if !label.starts_with(|c: char| c.is_ascii_lowercase())
                    || !label.split('_').all(|word| {
                        !word.is_empty()
                            && word
                                .bytes()
                                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    })
                {
                    return Err(format!("{what}: label must use lowercase snake_case"));
                }
                let record = value
                    .as_table()
                    .ok_or_else(|| format!("{what}: action/native record is required"))?;
                if record
                    .keys()
                    .any(|key| !["action", "native"].contains(&key.as_str()))
                {
                    return Err(format!(
                        "{what}: unknown record field; only action and native are accepted"
                    ));
                }
                let source = record
                    .get("action")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| format!("{what}: one desktop action string is required"))?;
                let action = record
                    .get("native")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| format!("{what}: one native action string is required"))?;
                crate::config::validate_action_in(source, ctx.namespaces)
                    .map_err(|e| format!("{what}: {e}"))?;
                if source.trim() != source || action.trim() != action || !console_capable(action) {
                    return Err(format!("{what}: native projection uses key:, tmux:, native volume/media, mios:graphical-vt, pointer:cursor or none"));
                }
                // An adapter is one discrete action, not an analog wheel or a tap/hold policy of its own.
                validate_value(action, Input::Button(0x13c), ctx)
                    .map_err(|e| format!("{what}: {e}"))?;
                if cfg
                    .console_actions
                    .insert(source.into(), action.into())
                    .is_some()
                {
                    return Err(format!("{what}: duplicate desktop action {source}"));
                }
            }
        }
        if let Some(g) = t.get("focus_gesture") {
            let what = "controller.nav.focus_gesture";
            let table = g.as_table().ok_or(format!("{what}: must be a table"))?;
            let pct = |k: &str| -> Result<f64, String> {
                table
                    .get(k)
                    .and_then(toml::Value::as_float)
                    .or_else(|| {
                        table
                            .get(k)
                            .and_then(toml::Value::as_integer)
                            .map(|v| v as f64)
                    })
                    .ok_or(format!("{what}.{k}: a percentage 0 < x <= 1 is required"))
            };
            let ms = |k: &str| -> Result<u64, String> {
                table
                    .get(k)
                    .and_then(toml::Value::as_integer)
                    .and_then(|v| u64::try_from(v).ok())
                    .ok_or(format!(
                        "{what}.{k}: a whole number of milliseconds is required"
                    ))
            };
            let gesture = FocusGesture {
                neutral_pct: pct("neutral_pct")?,
                neutral_ms: ms("neutral_ms")?,
                rise_pct: pct("rise_pct")?,
                rise_ms: ms("rise_ms")?,
                direction_deg: ms("direction_deg").map_err(|_| {
                    format!("{what}.direction_deg: a whole number of degrees is required")
                })?,
                return_ms: ms("return_ms")?,
                cooldown_ms: ms("cooldown_ms")?,
            };
            let reason = |field: &str, rule: &str| format!("{what}.{field}: {rule}");
            if !(gesture.neutral_pct.is_finite()
                && gesture.neutral_pct > 0.0
                && gesture.neutral_pct <= 0.5)
            {
                return Err(reason("neutral_pct", "0 < x <= 0.5"));
            }
            if !(gesture.rise_pct.is_finite()
                && gesture.rise_pct > gesture.neutral_pct
                && gesture.rise_pct <= 1.0)
            {
                return Err(reason("rise_pct", "neutral_pct < x <= 1"));
            }
            if !(1..=2000).contains(&gesture.neutral_ms) {
                return Err(reason("neutral_ms", "1..=2000 ms"));
            }
            if !(1..=2000).contains(&gesture.rise_ms) {
                return Err(reason("rise_ms", "1..=2000 ms"));
            }
            if !(1..=45).contains(&gesture.direction_deg) {
                return Err(reason("direction_deg", "1..=45 degrees"));
            }
            if !(1..=2000).contains(&gesture.return_ms) {
                return Err(reason("return_ms", "1..=2000 ms"));
            }
            if gesture.cooldown_ms > 5000 {
                return Err(reason("cooldown_ms", "0..=5000 ms"));
            }
            cfg.focus_gesture = Some(gesture);
        }
        if let Some(c) = t.get("contexts") {
            for (context, profile) in c.as_table().ok_or("nav.contexts must be a table")? {
                let p = profile
                    .as_str()
                    .ok_or_else(|| format!("nav.contexts.{context} must name a profile"))?;
                if !ctx.contexts.contains(&context.as_str())
                    || ["app-capture", "desktop-3d", "controller"].contains(&context.as_str())
                {
                    return Err(format!(
                        "nav.contexts: {context} is not an uncaptured window context"
                    ));
                }
                cfg.contexts.insert(context.clone(), p.into());
            }
        }
        if let Some(r) = t.get("repeat") {
            for (input, pair) in r.as_table().ok_or("nav.repeat must be a table")? {
                let i = Input::parse(input)?;
                if matches!(i, Input::Stick { right: true, .. }) {
                    // P2: the one relaxation of the RS rule lives in a camera app's own table.
                    return Err(format!(
                        "nav.repeat.{input}: right-stick flicks repeat only inside a camera app ([nav.apps.<name>].repeat); they never repeat from [nav.repeat]"
                    ));
                }
                if i == Input::ToggleChord {
                    return Err(format!(
                        "nav.repeat.{input}: the toggle chord never repeats"
                    ));
                }
                cfg.repeat
                    .insert(i, repeat_pair(pair, &format!("nav.repeat.{input}"))?);
            }
        }
        if let Some(s) = t.get("tmux_sockets") {
            for name in s.as_array().ok_or("nav.tmux_sockets must be an array")? {
                let n = name
                    .as_str()
                    .filter(|n| {
                        !n.is_empty()
                            && n.len() <= 64
                            && n.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    })
                    .ok_or("nav.tmux_sockets: socket names are [A-Za-z0-9_-]{1,64}")?;
                cfg.tmux_sockets.push(n.into());
            }
        }
        // Classify ownership before parsing actions: an app-only typo must never stop base input.
        let base_roots = cfg.contexts.values().cloned().collect();
        let base_profiles = profile_closure(t, base_roots);
        let app_roots = t
            .get("apps")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|apps| apps.values())
            .filter_map(|app| app.get("contexts").and_then(toml::Value::as_table))
            .flat_map(|contexts| contexts.values())
            .filter_map(toml::Value::as_str)
            .map(str::to_owned)
            .collect();
        let app_profiles = profile_closure(t, app_roots);
        let app_only: BTreeSet<_> = app_profiles.difference(&base_profiles).cloned().collect();
        cfg.app_only_profiles = app_only.clone();
        let mut app_profile_error = None;
        let mut dropped = BTreeMap::new();
        let mut raw: BTreeMap<String, (Option<String>, Profile)> = BTreeMap::new();
        for (name, body) in t {
            if RESERVED.contains(&name.as_str()) {
                continue;
            }
            let parsed = (|| -> Result<(Option<String>, Profile), String> {
                if name == "vpad"
                    || name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                {
                    return Err(format!(
                        "nav profile name {name:?} must be [a-z0-9_] and not \"vpad\""
                    ));
                }
                let body = body
                    .as_table()
                    .ok_or_else(|| format!("nav.{name} must be a table"))?;
                let mut inherits = None;
                let mut map = Profile::new();
                for (input, value) in body {
                    if input == "inherits" {
                        inherits = Some(
                            value
                                .as_str()
                                .ok_or_else(|| format!("nav.{name}.inherits names a profile"))?
                                .to_owned(),
                        );
                        continue;
                    }
                    let what = format!("nav.{name}.{input}");
                    let i = Input::parse(input).map_err(|e| format!("{what}: {e}"))?;
                    let v = Value::parse(value, &what)?;
                    for a in v.actions() {
                        validate_value(a, i, ctx).map_err(|e| format!("{what}: {e}"))?;
                    }
                    if i == Input::Button(0x13c) && matches!(v, Value::TapHold(..)) {
                        return Err(format!("{what}: Guide hold is the system layer modifier; BTN_MODE takes one tap action"));
                    }
                    if matches!(i, Input::Stick { .. }) && matches!(v, Value::TapHold(..)) {
                        return Err(format!(
                            "{what}: a stick direction takes one action (a flick has no hold)"
                        ));
                    }
                    if matches!(v, Value::TapHold(..))
                        && v.actions()
                            .iter()
                            .any(|a| a.starts_with("pointer:") && *a != CURSOR)
                    {
                        return Err(format!(
                            "{what}: pointer: is analog and cannot be a tap or hold"
                        ));
                    }
                    if i == Input::ToggleChord && matches!(v, Value::TapHold(..)) {
                        return Err(format!("{what}: the toggle chord takes one action (its hold is the capture release)"));
                    }
                    map.insert(i, v);
                }
                Ok((inherits, map))
            })();
            let (inherits, map) = match parsed {
                Ok(profile) => profile,
                Err(error) if app_only.contains(name) => {
                    dropped.insert(name.clone(), error.clone());
                    app_profile_error.get_or_insert(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            raw.insert(name.clone(), (inherits, map));
        }
        for name in raw.keys() {
            let resolved = (|| -> Result<Profile, String> {
                let mut chain = vec![name.clone()];
                let mut merged = Profile::new();
                let mut cur = name.clone();
                loop {
                    let (parent, map) = &raw[&cur];
                    for (k, v) in map {
                        merged.entry(*k).or_insert_with(|| v.clone());
                    }
                    match parent {
                        None => break,
                        Some(p) if !raw.contains_key(p) => {
                            if let Some(error) = dropped.get(p) {
                                return Err(format!("nav.{cur}.inherits: {p} is invalid: {error}"));
                            }
                            return Err(format!("nav.{cur}.inherits: unknown profile {p}"));
                        }
                        Some(p) if chain.contains(p) || chain.len() > 8 => {
                            return Err(format!("nav.{name}: inherits cycle through {p}"))
                        }
                        Some(p) => {
                            chain.push(p.clone());
                            cur = p.clone();
                        }
                    }
                }
                Ok(merged)
            })();
            match resolved {
                Ok(profile) => {
                    cfg.profiles.insert(name.clone(), profile);
                }
                Err(error) if app_only.contains(name) => {
                    app_profile_error.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        // Backward compatibility: an invalid app layer is reported and dropped; the base navigation stays live.
        let app_result = match app_profile_error {
            Some(error) => Err(error),
            None => cfg.load_apps(t),
        };
        if let Err(error) = app_result {
            cfg.app_failed(error);
        }
        for (context, p) in &cfg.contexts {
            if p == "vpad" {
                if context == "console" || context == "shell" {
                    return Err(format!(
                        "nav.contexts.{context}: no virtual-pad consumer; name a profile"
                    ));
                }
                continue;
            }
            cfg.context_profiles(context, p, &format!("nav.contexts.{context}"), false)?;
        }
        let _ = ctx.deadzone;
        Ok(cfg)
    }
    /// P1/P2: the app layer (`app_poll_ms`, `app_query_timeout_ms`, `[apps.<name>]`), checked against the resolved
    /// profiles. No private defaults (Law 7): an app table needs both timing values.
    fn load_apps(&mut self, t: &toml::value::Table) -> Result<(), String> {
        let ms = |k: &str, range: std::ops::RangeInclusive<u64>| -> Result<Option<u64>, String> {
            match t.get(k) {
                None => Ok(None),
                Some(v) => v
                    .as_integer()
                    .and_then(|i| u64::try_from(i).ok())
                    .filter(|i| range.contains(i))
                    .map(Some)
                    .ok_or_else(|| {
                        format!(
                            "nav.{k}: an integer in {}..={} ms",
                            range.start(),
                            range.end()
                        )
                    }),
            }
        };
        let (poll, query) = (
            ms("app_poll_ms", 50..=2000)?,
            ms("app_query_timeout_ms", 20..=1000)?,
        );
        if let (Some(p), Some(q)) = (poll, query) {
            if q > p {
                return Err("nav.app_query_timeout_ms must not exceed nav.app_poll_ms".into());
            }
        }
        let mut apps = BTreeMap::new();
        if let Some(a) = t.get("apps") {
            for (name, body) in a.as_table().ok_or("nav.apps must be a table")? {
                apps.insert(name.clone(), parse_app(name, body)?);
            }
        }
        if apps.is_empty() {
            return Ok(());
        }
        if !self.start_options && apps.values().any(|app| app.start_action.is_some()) {
            return Err("nav.apps.*.start_action requires nav.start_options".into());
        }
        let (Some(poll), Some(query)) = (poll, query) else {
            return Err("nav.apps needs nav.app_poll_ms and nav.app_query_timeout_ms".into());
        };
        for (app, a) in &apps {
            for (context, p) in &a.contexts {
                // P2: an app profile obeys exactly the rules of the base context it refines.
                let names = self.context_profiles(
                    context,
                    p,
                    &format!("nav.apps.{app}.contexts.{context}"),
                    true,
                )?;
                if !a.camera {
                    continue;
                }
                for n in names {
                    for (input, value) in &self.profiles[&n] {
                        if !matches!(input, Input::Stick { .. }) {
                            continue;
                        }
                        for action in value.actions() {
                            if action != "none" && !action.starts_with("key:") {
                                return Err(format!(
                                    "nav.{n}.{}: a camera app's stick rows are key: or none (nav.apps.{app}.camera), not {action}",
                                    input.name()
                                ));
                            }
                        }
                    }
                }
            }
        }
        (self.app_poll_ms, self.app_query_timeout_ms, self.apps) = (poll, query, apps);
        Ok(())
    }
    /// Drop the app layer and keep the reason (reported by `check`, `map` and the bridge log). The base navigation,
    /// which an older binary already validated, keeps working: an app row can never disable a controller.
    pub fn app_failed(&mut self, error: String) {
        self.apps.clear();
        self.app_poll_ms = 0;
        self.app_query_timeout_ms = 0;
        self.app_error = Some(error);
        self.profiles
            .retain(|name, _| !self.app_only_profiles.contains(name));
    }
    /// Resolve app-only verbs with the same pure resolver used by bridge startup.
    /// Shared/base actions remain visible to the existing fatal bridge validation.
    pub fn unresolved_app_action(&self, supported: impl Fn(&str) -> bool) -> Option<String> {
        if self.apps.is_empty() {
            return None;
        }
        for name in &self.app_only_profiles {
            let Some(profile) = self.profiles.get(name) else {
                continue;
            };
            for (input, value) in profile {
                for action in value.actions() {
                    if !supported(action) {
                        return Some(format!("nav.{name}.{}: {action} unresolved", input.name()));
                    }
                }
            }
        }
        None
    }
    /// The per-context rules for the profile(s) one context name selects; returns those profile names.
    fn context_profiles(
        &self,
        context: &str,
        p: &str,
        what: &str,
        app: bool,
    ) -> Result<Vec<String>, String> {
        let names = self.candidates(p);
        if names.is_empty() {
            return Err(format!(
                "{what}: no profile {p} (or {p}_tmux and {p}_plain)"
            ));
        }
        // Start outside a verified app is the host cursor toggle (pointer:cursor) or nothing. An app profile may keep
        // that shared toggle only where its base context has it; otherwise Start there is the app's own pause/options.
        let base_cursor = !app || self.base_start_is_cursor(context);
        for n in &names {
            for (input, value) in &self.profiles[n] {
                let name = input.name();
                if self.start_options
                    && name == "BTN_START"
                    && value.actions().iter().any(|action| {
                        *action != "none"
                            && !(*action == CURSOR && base_cursor)
                            && (!app || !["key:o", "key:F1", "key:p"].contains(action))
                    })
                {
                    return Err(format!("nav.{n}.BTN_START: Start pause/options requires none or pointer:cursor outside a verified app, or an app-owned menu/pause key"));
                }
                if self.start_options
                    && app
                    && name == "BTN_SELECT"
                    && value.actions().iter().any(|action| {
                        action.starts_with("key:") && !["key:o", "key:F1"].contains(action)
                    })
                {
                    return Err(format!("nav.{n}.BTN_SELECT: app view/menu keys require the app-owned menu endpoint"));
                }
                if context == "shell" {
                    // A focused shell layer owns the keyboard; no window capture or host command behind it.
                    for action in value.actions() {
                        if action != "none" && !action.starts_with("key:") {
                            return Err(format!(
                                "nav.{n}.{name}: shell navigation uses key: or none"
                            ));
                        }
                    }
                } else if context == "console" {
                    // I3 (C-23): no compositor, shell or room on a VT: only projections that reach a VT.
                    for a in value.actions() {
                        if !console_capable(a) {
                            return Err(format!("nav.{n}.{name}: {a} cannot reach a VT (console rows use key:, tmux:, native volume/media, mios:graphical-vt, pointer:cursor or none)"));
                        }
                    }
                    if !self.console_actions.is_empty() && self.contract_conflict(&name, value) {
                        return Err(format!("nav.{n}.{name}: owned by the shared capture contract (nav.console_actions)"));
                    }
                } else if self.contract_conflict(&name, value) {
                    return Err(format!("nav.{n}.{name}: owned by the capture contract or the room wherever a compositor runs ({context})"));
                }
            }
        }
        Ok(names)
    }
    fn contract_input(&self, name: &str) -> bool {
        CONTRACT.contains(&name) && !(self.start_options && name == "BTN_START")
    }
    /// A profile row that would take a contract input away from the ownership contract. Start mapped to the cursor
    /// toggle is the contract's own Start meaning (the legacy cursor_mode_button), so it never conflicts.
    fn contract_conflict(&self, name: &str, value: &Value) -> bool {
        self.contract_input(name)
            && value != &Value::Press("none".into())
            && !(name == "BTN_START" && value == &Value::Press(CURSOR.into()))
    }
    /// Every profile the base `context` selects maps Start to the host cursor toggle (pointer:cursor).
    fn base_start_is_cursor(&self, context: &str) -> bool {
        let Some(p) = self.contexts.get(context) else {
            return false;
        };
        let names = self.candidates(p);
        !names.is_empty()
            && names.iter().all(|n| {
                self.profiles
                    .get(n)
                    .and_then(|p| p.get(&Input::Button(0x13b)))
                    .is_some_and(|v| v == &Value::Press(CURSOR.into()))
            })
    }
    /// The profiles a context name can select: the profile itself, or its `_tmux` / `_plain` pair.
    fn candidates(&self, p: &str) -> Vec<String> {
        if self.profiles.contains_key(p) {
            return vec![p.into()];
        }
        let (t, plain) = (format!("{p}_tmux"), format!("{p}_plain"));
        if self.profiles.contains_key(&t) && self.profiles.contains_key(&plain) {
            vec![t, plain]
        } else {
            vec![]
        }
    }
    /// The profile for an uncaptured context: None = no nav (vpad forwarding or an unlisted context).
    pub fn profile_name(&self, context: &str, tmux: bool) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let p = self.contexts.get(context)?;
        if p == "vpad" {
            return None;
        }
        Some(self.resolve(p, tmux))
    }
    /// A profile name, or the `_tmux` / `_plain` half of its pair.
    fn resolve(&self, p: &str, tmux: bool) -> String {
        if self.profiles.contains_key(p) {
            return p.to_owned();
        }
        format!("{p}_{}", if tmux { "tmux" } else { "plain" })
    }
    /// P4: the profile a verified foreground `app` selects in the base `context`. None when the app does not refine
    /// that context, or when the base context itself has no navigation (nav disabled, unmapped or "vpad").
    pub fn app_profile(&self, app: &str, context: &str, tmux: bool) -> Option<String> {
        self.profile_name(context, tmux)?;
        let p = self.apps.get(app)?.contexts.get(context)?;
        Some(self.resolve(p, tmux))
    }
    /// Every profile action and native console adapter, for the bridge's unresolved-action check.
    pub fn actions(&self) -> BTreeSet<String> {
        self.profiles
            .values()
            .flat_map(|p| {
                p.values()
                    .flat_map(|v| v.actions().into_iter().map(str::to_owned))
            })
            .chain(self.console_actions.values().cloned())
            .collect()
    }
    /// The resolved controller map as text (`mios-inputd map --text`, the tmux:keymap popup): context -> profile, then
    /// each profile's inputs with their tap/hold actions.
    pub fn text(&self, hold_ms: u64) -> String {
        let g = &self.gestures;
        let release = if g.capture_toggle {
            format!(
                "{} tapped together attaches or detaches it (detaching returns the pointer)",
                g.toggle
            )
        } else {
            format!("a held {} releases it", g.toggle)
        };
        let zoom = if g.zoom.is_empty() {
            String::new()
        } else {
            format!("; {} zooms it", g.zoom)
        };
        let ownership = format!(
            "{} captures the focused window, {release}{zoom}.",
            g.capture
        );
        let mut out = if self.start_options {
            format!("MiOS controller map. A hold is {hold_ms} ms. Select: view/navigation; Start: cursor mode (the right stick moves the pointer), or a verified app's own pause/options. App controls use private IPC, never terminal keys.\n{ownership}\n\n")
        } else {
            format!("MiOS controller map (uncaptured). A hold is {hold_ms} ms; {ownership}\n\n")
        };
        for (context, p) in &self.contexts {
            out += &format!(
                "  {context:<16} {}\n",
                if self.profiles.contains_key(p) || p == "vpad" {
                    p.clone()
                } else {
                    format!("{p}_tmux (tmux client) / {p}_plain")
                }
            );
        }
        if !self.console_actions.is_empty() {
            let mut shared = if self.start_options {
                vec![format!("{} capture", g.capture)]
            } else {
                vec![
                    "Start cursor".into(),
                    format!("{} capture/hold fullscreen", g.capture),
                    "Guide+Select half-capture".into(),
                ]
            };
            shared.push(if g.capture_toggle {
                format!("{} attach/detach", g.toggle)
            } else {
                format!("held {} release", g.toggle)
            });
            if !g.zoom.is_empty() {
                shared.push(format!("{} focused-window zoom", g.zoom));
            }
            if self.start_options {
                shared.push("distinct view/options controls".into());
            }
            out += &format!(
                "\nConsole shares {}.\nNative console actions (unmapped actions are consumed):\n",
                join_and(&shared)
            );
            for (source, action) in &self.console_actions {
                out += &format!("  {source} -> {action}\n");
            }
        }
        if let Some(e) = &self.app_error {
            out += &format!("\nForeground apps disabled (the base profiles apply): {e}\n");
        }
        if !self.apps.is_empty() {
            out += &format!(
                "\nForeground apps (verified every {} ms, one query at most {} ms; the base profile applies otherwise):\n",
                self.app_poll_ms, self.app_query_timeout_ms
            );
        }
        for (name, app) in &self.apps {
            out += &format!(
                "  {name:<16} exe {}{}{}\n",
                app.exe.join(" "),
                if app.user_exe.is_empty() {
                    String::new()
                } else {
                    format!("  user_exe {}", app.user_exe.join(" "))
                },
                if app.camera { "  camera" } else { "" }
            );
            for (context, p) in &app.contexts {
                out += &format!(
                    "    {context:<14} {}\n",
                    if self.profiles.contains_key(p) {
                        p.clone()
                    } else {
                        format!("{p}_tmux (tmux client) / {p}_plain")
                    }
                );
            }
            if !app.repeat.is_empty() {
                let rows: Vec<String> = app
                    .repeat
                    .iter()
                    .map(|(i, (d, r))| format!("{} {d}/{r}", i.name()))
                    .collect();
                out += &format!("    {:<14} {}\n", "repeat ms", rows.join(", "));
            }
        }
        for (name, profile) in &self.profiles {
            out += &format!("\n[{name}]\n");
            for (input, value) in profile {
                let v = match value {
                    Value::Press(a) => a.clone(),
                    Value::TapHold(t, h) => format!("tap {t}  hold {h}"),
                };
                out += &format!("  {:<15} {v}\n", input.name());
            }
        }
        out
    }
}
/// I3: the nav value that toggles cursor mode (the sticks drive the virtual pointer, RT/LT click). A button value only.
pub const CURSOR: &str = "pointer:cursor";
/// The projections a VT can receive: the uinput keyboard (the kernel console reads it), tmux verbs for the client on
/// the active VT, native audio/media session actions, the graphical-VT switch, cursor mode and "none".
pub fn console_capable(action: &str) -> bool {
    action == "none"
        || action == "mios:graphical-vt"
        || action == CURSOR
        || [
            "mios:volume up",
            "mios:volume down",
            "mios:media previous",
            "mios:media next",
        ]
        .contains(&action)
        || action.starts_with("key:")
        || action.starts_with("tmux:")
}

fn validate_value(action: &str, input: Input, ctx: &Ctx) -> Result<(), String> {
    if action.is_empty() {
        return Err("\"\" is not a value: use \"none\" to unbind".into());
    }
    if action == "none" {
        return Ok(());
    }
    crate::config::validate_action_in(action, ctx.namespaces)?;
    let (ns, verb) = action.split_once(':').unwrap();
    match ns {
        "key" => {
            parse_key_chord(verb)?;
        }
        "pointer" if action == CURSOR => {
            if !matches!(input, Input::Button(_)) {
                return Err("pointer:cursor toggles cursor mode; only a button can fire it".into());
            }
        }
        "pointer" => {
            if !["wheel-up", "wheel-down", "hwheel-left", "hwheel-right"].contains(&verb) {
                return Err(format!("unknown pointer verb {verb} (wheel-up, wheel-down, hwheel-left, hwheel-right, cursor)"));
            }
            if !matches!(input, Input::Stick { .. }) {
                return Err("pointer: is the analog wheel; only LS_*/RS_* can drive it".into());
            }
        }
        "tmux" => validate_tmux(verb, ctx.tmux_prefix_keys)?,
        _ => {}
    }
    Ok(())
}
pub fn validate_tmux(verb: &str, prefix_keys: &BTreeSet<String>) -> Result<(), String> {
    let words: Vec<_> = verb.split_whitespace().collect();
    match words.as_slice() {
        ["key", k] if prefix_keys.contains(*k) => Ok(()),
        ["key", k] => Err(format!("tmux:key {k}: not a prefix-table key the SSOT binds ({})", prefix_keys.iter().cloned().collect::<Vec<_>>().join(" "))),
        ["focus", d] if Dir::parse(d).is_some() && d.chars().all(|c| c.is_ascii_lowercase()) => {
            for k in ["h", "j", "k", "l"] {
                if !prefix_keys.contains(k) {
                    return Err(format!("tmux:focus needs the SSOT prefix key {k} (select-pane)"));
                }
            }
            Ok(())
        }
        ["page-up"] | ["page-down"] | ["session-prev"] | ["session-next"] | ["menu"] | ["keymap"] => Ok(()),
        ["desktop", action]
            if [
                "center", "maximize", "restore", "float", "tile", "toggle-float", "new",
                "monitor", "minimize", "close", "context", "snap-left", "snap-right",
                "snap-top", "snap-bottom",
            ]
            .contains(action) => Ok(()),
        _ => Err(format!("unknown tmux verb {verb} (key <k>, focus <dir>, page-up, page-down, session-prev, session-next, menu, keymap, desktop <action>)")),
    }
}

/// One `key:` chord, pinned to the US layout: modifiers then one key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyChord {
    pub mods: Vec<u16>,
    pub key: u16,
}
const MODS: [(&str, u16, &str); 4] = [
    ("CTRL", 29, "CTRL"),
    ("SHIFT", 42, "SHIFT"),
    ("ALT", 56, "ALT"),
    ("SUPER", 125, "SUPER"),
];
/// (name, evdev code, xkb keysym) for the keys a nav value may press. Names are case-insensitive; a single
/// letter or digit is its own name.
const KEYS: [(&str, u16, &str); 38] = [
    ("ENTER", 28, "Return"),
    ("RETURN", 28, "Return"),
    ("ESC", 1, "Escape"),
    ("ESCAPE", 1, "Escape"),
    ("TAB", 15, "Tab"),
    ("SPACE", 57, "space"),
    ("BACKSPACE", 14, "BackSpace"),
    ("DELETE", 111, "Delete"),
    ("INSERT", 110, "Insert"),
    ("HOME", 102, "Home"),
    ("END", 107, "End"),
    ("PAGEUP", 104, "Prior"),
    ("PAGEDOWN", 109, "Next"),
    ("UP", 103, "Up"),
    ("DOWN", 108, "Down"),
    ("LEFT", 105, "Left"),
    ("RIGHT", 106, "Right"),
    ("COMPOSE", 127, "Menu"),
    ("MENU", 127, "Menu"),
    ("MINUS", 12, "minus"),
    ("EQUAL", 13, "equal"),
    ("F1", 59, "F1"),
    ("F2", 60, "F2"),
    ("F3", 61, "F3"),
    ("F4", 62, "F4"),
    ("F5", 63, "F5"),
    ("F6", 64, "F6"),
    ("F7", 65, "F7"),
    ("F8", 66, "F8"),
    ("F9", 67, "F9"),
    ("F10", 68, "F10"),
    ("F11", 87, "F11"),
    ("F12", 88, "F12"),
    ("0", 11, "0"),
    ("1", 2, "1"),
    ("2", 3, "2"),
    ("3", 4, "3"),
    ("4", 5, "4"),
];
const DIGITS_5_9: [(char, u16); 5] = [('5', 6), ('6', 7), ('7', 8), ('8', 9), ('9', 10)];
const LETTERS: &str = "qwertyuiop asdfghjkl zxcvbnm";
fn letter_code(c: char) -> Option<u16> {
    // evdev rows: Q..P = 16..25, A..L = 30..38, Z..M = 44..50.
    let c = c.to_ascii_lowercase();
    for (row, base) in LETTERS.split(' ').zip([16u16, 30, 44]) {
        if let Some(i) = row.find(c) {
            return Some(base + i as u16);
        }
    }
    None
}
pub fn parse_key_chord(text: &str) -> Result<KeyChord, String> {
    let parts: Vec<_> = text.split('+').collect();
    let (last, mods) = parts.split_last().ok_or("empty key chord")?;
    let mut codes = vec![];
    for m in mods {
        let up = m.to_ascii_uppercase();
        let code = MODS
            .iter()
            .find(|(n, _, _)| *n == up)
            .map(|(_, c, _)| *c)
            .ok_or_else(|| format!("unknown modifier {m} in key:{text}"))?;
        if codes.contains(&code) {
            return Err(format!("modifier {m} repeated in key:{text}"));
        }
        codes.push(code);
    }
    let key = key_code(last).ok_or_else(|| format!("unknown key {last:?} in key:{text}"))?;
    Ok(KeyChord { mods: codes, key })
}
fn key_code(name: &str) -> Option<u16> {
    let up = name.to_ascii_uppercase();
    if let Some((_, c, _)) = KEYS.iter().find(|(n, _, _)| *n == up) {
        return Some(*c);
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => letter_code(c),
        (Some(c), None) => DIGITS_5_9.iter().find(|(d, _)| *d == c).map(|(_, k)| *k),
        _ => None,
    }
}
/// Every key code the virtual keyboard must advertise.
pub fn keyboard_codes() -> Vec<u16> {
    let mut v: BTreeSet<u16> = KEYS
        .iter()
        .map(|(_, c, _)| *c)
        .chain(MODS.iter().map(|(_, c, _)| *c))
        .chain(DIGITS_5_9.iter().map(|(_, c)| *c))
        .collect();
    for c in LETTERS.chars().filter(|c| *c != ' ') {
        v.insert(letter_code(c).unwrap());
    }
    v.into_iter().collect()
}
/// The xkb keysym and the Hyprland modifier mask for a chord: the compositor projection (a nested session's window).
pub fn keysym(chord: &KeyChord) -> (String, String) {
    let mods = chord
        .mods
        .iter()
        .filter_map(|c| MODS.iter().find(|(_, m, _)| m == c).map(|(_, _, n)| *n))
        .collect::<Vec<_>>()
        .join(" ");
    let sym = KEYS
        .iter()
        .find(|(_, c, _)| *c == chord.key)
        .map(|(_, _, s)| (*s).to_owned())
        .or_else(|| {
            DIGITS_5_9
                .iter()
                .find(|(_, k)| *k == chord.key)
                .map(|(d, _)| d.to_string())
        })
        .or_else(|| {
            LETTERS
                .chars()
                .find(|c| *c != ' ' && letter_code(*c) == Some(chord.key))
                .map(|c| c.to_string())
        })
        .unwrap_or_default();
    (sym, mods)
}
/// What the Linux console's default `us` keymap delivers to the tty for one stroke (VC_META escape prefix, normal
/// cursor-key mode): the fixture tier projects these bytes into a pty that stands in for a VT. Returns None for a
/// stroke the console turns into no bytes (Ctrl+Alt+F<n> switches the VT; bare modifiers).
pub fn vt_bytes(chord: &KeyChord) -> Option<Vec<u8>> {
    let has = |c: u16| chord.mods.contains(&c);
    let (ctrl, shift, alt) = (has(29), has(42), has(56));
    let named: Option<&[u8]> = match chord.key {
        28 => Some(b"\r"),
        1 => Some(b"\x1b"),
        15 => Some(b"\t"),
        14 => Some(b"\x7f"),
        57 => Some(b" "),
        103 => Some(b"\x1b[A"),
        108 => Some(b"\x1b[B"),
        106 => Some(b"\x1b[C"),
        105 => Some(b"\x1b[D"),
        102 => Some(b"\x1b[1~"),
        110 => Some(b"\x1b[2~"),
        111 => Some(b"\x1b[3~"),
        107 => Some(b"\x1b[4~"),
        104 => Some(b"\x1b[5~"),
        109 => Some(b"\x1b[6~"),
        // The keysyms are words (minus, equal); the `us` console keymap delivers the characters.
        12 => Some(if shift { b"_" } else { b"-" }),
        13 => Some(if shift { b"+" } else { b"=" }),
        _ => None,
    };
    let fkey = (59..=68).chain([87, 88]).position(|k| k == chord.key);
    if let Some(n) = fkey {
        if ctrl && alt {
            return None; // Console_<n>: a VT switch, no bytes
        }
        const F: [&[u8]; 12] = [
            b"\x1b[[A",
            b"\x1b[[B",
            b"\x1b[[C",
            b"\x1b[[D",
            b"\x1b[[E",
            b"\x1b[17~",
            b"\x1b[18~",
            b"\x1b[19~",
            b"\x1b[20~",
            b"\x1b[21~",
            b"\x1b[23~",
            b"\x1b[24~",
        ];
        return Some(F[n].to_vec());
    }
    let mut out = match named {
        Some(b) => b.to_vec(),
        None => {
            let (sym, _) = keysym(chord);
            let c = sym.chars().next().filter(|_| sym.chars().count() == 1)?;
            let c = if shift { c.to_ascii_uppercase() } else { c };
            if ctrl && c.is_ascii_alphabetic() {
                vec![(c.to_ascii_lowercase() as u8) & 0x1f]
            } else {
                vec![c as u8]
            }
        }
    };
    if ctrl && chord.key == 1 {
        out = b"\x1b".to_vec();
    }
    // keycode 15: shift and alt both map to Meta_Tab (ESC TAB) in the installed `us` keymaps (kbd xkb and legacy
    // i386/qwerty), which is kcbt (back-tab) in the linux terminfo; ctrl leaves plain Tab.
    if chord.key == 15 && (shift || alt) {
        return Some(b"\x1b\t".to_vec());
    }
    if alt {
        out.insert(0, 0x1b);
    }
    Some(out)
}
/// One atomic stroke (modifiers down, key down, SYN, key up, modifiers up, SYN). A stroke never leaves a key held, so
/// no context change can strand a pressed virtual key (INV-6).
pub fn stroke(chord: &KeyChord) -> Vec<crate::router::Event> {
    use crate::router::{Event, EV_KEY, EV_SYN, SYN_REPORT};
    let mut v: Vec<_> = chord
        .mods
        .iter()
        .map(|m| Event::new(EV_KEY, *m, 1))
        .collect();
    v.push(Event::new(EV_KEY, chord.key, 1));
    v.push(Event::new(EV_SYN, SYN_REPORT, 0));
    v.push(Event::new(EV_KEY, chord.key, 0));
    v.extend(chord.mods.iter().rev().map(|m| Event::new(EV_KEY, *m, 0)));
    v.push(Event::new(EV_SYN, SYN_REPORT, 0));
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn shell_rows_use_only_keyboard_actions_but_may_claim_contract_buttons() {
        let namespaces = vec!["key".into(), "quickshell".into(), "input".into()];
        let keys = BTreeSet::new();
        let ctx = super::Ctx {
            namespaces: &namespaces,
            tmux_prefix_keys: &keys,
            contexts: &["shell"],
            deadzone: 0.15,
        };
        let parse = |body: &str| {
            let value: toml::Value =
                format!("enabled=true\n[contexts]\nshell='shell'\n[shell]\n{body}")
                    .parse()
                    .unwrap();
            super::NavConfig::from_value(Some(&value), &ctx)
        };
        assert!(
            parse("BTN_NORTH='key:COMPOSE'\nBTN_START='key:ENTER'\nTOGGLE_CHORD='key:ESC'").is_ok()
        );
        assert!(parse("BTN_NORTH='quickshell:drawer-toggle'")
            .unwrap_err()
            .contains("shell navigation"));
        let value: toml::Value = "enabled=true\n[contexts]\nshell='vpad'".parse().unwrap();
        assert!(super::NavConfig::from_value(Some(&value), &ctx)
            .unwrap_err()
            .contains("no virtual-pad consumer"));
    }

    use super::*;
    #[test]
    fn key_chords_parse_to_us_codes() {
        assert_eq!(
            parse_key_chord("SHIFT+ENTER").unwrap(),
            KeyChord {
                mods: vec![42],
                key: 28
            }
        );
        assert_eq!(
            parse_key_chord("CTRL+SHIFT+TAB").unwrap(),
            KeyChord {
                mods: vec![29, 42],
                key: 15
            }
        );
        assert_eq!(parse_key_chord("CTRL+t").unwrap().key, 20);
        assert_eq!(parse_key_chord("CTRL+0").unwrap().key, 11);
        assert_eq!(parse_key_chord("COMPOSE").unwrap().key, 127);
        assert_eq!(
            parse_key_chord("ALT+LEFT").unwrap(),
            KeyChord {
                mods: vec![56],
                key: 105
            }
        );
        for bad in ["", "CTRL+", "HYPER+a", "CTRL+CTRL+a", "ab", "SHIFT+PAGEUPP"] {
            assert!(parse_key_chord(bad).is_err(), "{bad}");
        }
        assert_eq!(
            keysym(&parse_key_chord("CTRL+SHIFT+TAB").unwrap()),
            ("Tab".into(), "CTRL SHIFT".into())
        );
        assert_eq!(keysym(&parse_key_chord("CTRL+t").unwrap()).0, "t");
        let codes = keyboard_codes();
        for c in [1u16, 11, 15, 20, 28, 29, 42, 56, 103, 104, 109, 125, 127] {
            assert!(codes.contains(&c), "{c}");
        }
    }
    fn console_edit(table: &str, input: &str, value: toml::Value) -> Result<(), String> {
        crate::config::tests::try_fixture_nav_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"][table]
                .as_table_mut()
                .unwrap()
                .insert(input.into(), value);
        })
        .map(|_| ())
    }
    #[test]
    fn console_rows_use_vt_capable_projections_only() {
        let (cfg, _) = crate::config::tests::fixture_nav();
        assert_eq!(
            cfg.controller.nav.profile_name("console", true).as_deref(),
            Some("console_tmux")
        );
        assert!(
            cfg.controller.nav.profiles["console_tmux"]
                .values()
                .flat_map(|v| v.actions())
                .all(console_capable),
            "inherited rows too"
        );
        let e =
            console_edit("console_plain", "BTN_SOUTH", "hypr:movefocus left".into()).unwrap_err();
        assert!(e.contains("cannot reach a VT"), "{e}");
        let e = console_edit(
            "console_tmux",
            "BTN_MODE",
            "quickshell:drawer-toggle".into(),
        )
        .unwrap_err();
        assert!(e.contains("cannot reach a VT"), "{e}");
        let e = console_edit("console_plain", "BTN_NORTH", "key:ENTER".into()).unwrap_err();
        assert!(e.contains("shared capture contract"), "{e}");
        let e = console_edit("desktop", "TOGGLE_CHORD", "mios:graphical-vt".into()).unwrap_err();
        assert!(
            e.contains("capture contract"),
            "the desktop toggle chord stays the room's: {e}"
        );
        let e = console_edit(
            "console_plain",
            "TOGGLE_CHORD",
            toml::Value::Array(vec!["none".into(), "mios:graphical-vt".into()]),
        )
        .unwrap_err();
        assert!(e.contains("toggle chord takes one action"), "{e}");
        let e = console_edit("console_plain", "RS_UP", "pointer:cursor".into()).unwrap_err();
        assert!(e.contains("only a button"), "{e}");
        let e = console_edit("contexts", "console", "vpad".into()).unwrap_err();
        assert!(e.contains("no virtual-pad consumer"), "{e}");
    }
    #[test]
    fn console_policy_shares_contract_without_changing_menu_or_camera_rows() {
        let (cfg, _) = crate::config::tests::fixture_nav();
        let nav = &cfg.controller.nav;
        assert!(cfg
            .controller
            .cursor_mode_contexts
            .iter()
            .any(|c| c == "console"));
        for name in [
            "console_tmux",
            "console_plain",
            "mon_console_tmux",
            "mon_console_plain",
        ] {
            for input in CONTRACT {
                if !nav.contract_input(input) {
                    continue;
                }
                assert!(
                    !nav.profiles[name].contains_key(&Input::parse(input).unwrap()),
                    "{name}.{input} must stay with the shared ownership state machine"
                );
            }
        }
        assert_eq!(
            nav.profiles["console_tmux"][&Input::parse("BTN_WEST").unwrap()],
            Value::TapHold("key:TAB".into(), "key:SHIFT+TAB".into())
        );
        let camera_left = Input::Stick {
            right: true,
            dir: Dir::Left,
        };
        assert_eq!(
            nav.profiles["mon_console_tmux"][&camera_left], nav.profiles["mon_tmux"][&camera_left],
            "camera gestures retain the verified app profile"
        );
        let vendor: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let controller = &vendor["keybindings"]["global"]["controller"];
        for source in controller["system_layer"]
            .as_table()
            .unwrap()
            .values()
            .filter_map(toml::Value::as_str)
            .chain(controller["guide_double_press_action"].as_str())
        {
            assert!(
                nav.console_actions.contains_key(source),
                "unmapped vendor action {source}"
            );
        }
        assert_eq!(
            nav.console_actions["hypr:togglefloating"],
            "tmux:desktop toggle-float"
        );
        assert_eq!(
            nav.console_actions["exec:mios-terminal"],
            "tmux:desktop new"
        );
        assert_eq!(
            nav.console_actions["mios:system-monitor"],
            "tmux:desktop monitor"
        );
        assert_eq!(nav.console_actions["quickshell:lock"], "none");
        for action in [
            "mios:volume up",
            "mios:volume down",
            "mios:media previous",
            "mios:media next",
        ] {
            assert_eq!(nav.console_actions[action], action);
            assert!(console_capable(action), "native session service {action}");
        }
        assert!(
            nav.actions().contains("tmux:desktop toggle-float"),
            "startup validates adapters too"
        );
        assert!(nav
            .text(500)
            .contains("hypr:killactive -> tmux:desktop close"));
    }
    fn console_adapter_edit(field: &str, value: toml::Value) -> Result<(), String> {
        crate::config::tests::try_fixture_nav_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["console_actions"]["close_window"]
                .as_table_mut()
                .expect("close_window adapter fixture is a record")
                .insert(field.to_owned(), value);
        })
        .map(|_| ())
    }

    #[test]
    fn console_adapter_records_reject_duplicate_semantics_labels_and_unknown_fields() {
        let duplicate = crate::config::tests::try_fixture_nav_with(|v| {
            let records = v["keybindings"]["global"]["controller"]["nav"]["console_actions"]
                .as_table_mut()
                .unwrap();
            records.insert("duplicate_close".into(), records["close_window"].clone());
        })
        .unwrap_err();
        assert!(
            duplicate.contains("duplicate desktop action"),
            "{duplicate}"
        );
        for label in [
            "hypr:workspace e-1",
            "hypr:workspace e+1",
            "Close",
            "_close",
            "close_",
            "close__window",
        ] {
            let error = crate::config::tests::try_fixture_nav_with(|v| {
                let records = v["keybindings"]["global"]["controller"]["nav"]["console_actions"]
                    .as_table_mut()
                    .unwrap();
                let record = records.remove("close_window").unwrap();
                records.insert(label.into(), record);
            })
            .unwrap_err();
            assert!(error.contains("lowercase snake_case"), "{label}: {error}");
        }
        let error = console_adapter_edit("typo", "none".into()).unwrap_err();
        assert!(error.contains("unknown record field"), "{error}");
        for field in ["action", "native"] {
            let error = crate::config::tests::try_fixture_nav_with(|v| {
                v["keybindings"]["global"]["controller"]["nav"]["console_actions"]["close_window"]
                    .as_table_mut()
                    .unwrap()
                    .remove(field);
            })
            .unwrap_err();
            assert!(
                error.contains("action string is required"),
                "{field}: {error}"
            );
        }
        let error = crate::config::tests::try_fixture_nav_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["console_actions"]["close_window"] =
                "none".into();
        })
        .unwrap_err();
        assert!(error.contains("action/native record"), "{error}");
    }

    #[test]
    fn console_adapters_reject_compositor_commands_and_malformed_native_verbs() {
        for action in [
            "hypr:killactive",
            "exec:mios-terminal",
            "quickshell:drawer-toggle",
            "mios:system-monitor",
            "mios:volume toggle",
            "mios:media play",
            "pointer:wheel-up",
            "tmux:desktop typo",
            "tmux:desktop close --pane %1",
            "tmux:key unbound",
            "key:BOGUS",
            " none",
        ] {
            let error = console_adapter_edit("native", action.into()).unwrap_err();
            assert!(error.contains("nav.console_actions"), "{action}: {error}");
        }
        for value in [
            toml::Value::Integer(1),
            toml::Value::Array(vec!["none".into(), "tmux:menu".into()]),
        ] {
            let error = console_adapter_edit("native", value).unwrap_err();
            assert!(error.contains("one native action string"), "{error}");
        }
        for source in [
            "none",
            "input:window off",
            "unknown:action",
            "hypr:killactive\n",
        ] {
            let error = console_adapter_edit("action", source.into()).unwrap_err();
            assert!(error.contains("nav.console_actions"), "{source:?}: {error}");
        }
        let error = crate::config::tests::try_fixture_nav_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["console_actions"] = "none".into();
        })
        .unwrap_err();
        assert!(
            error.contains("nav.console_actions must be a table"),
            "{error}"
        );
    }
    #[test]
    fn console_legacy_contract_requires_an_absent_or_empty_adapter_table() {
        for empty_table in [false, true] {
            let result = crate::config::tests::try_fixture_nav_with(|v| {
                let nav = v["keybindings"]["global"]["controller"]["nav"]
                    .as_table_mut()
                    .unwrap();
                if empty_table {
                    nav.insert(
                        "console_actions".into(),
                        toml::Value::Table(Default::default()),
                    );
                } else {
                    nav.remove("console_actions");
                }
                nav.get_mut("console_plain")
                    .unwrap()
                    .as_table_mut()
                    .unwrap()
                    .insert("BTN_NORTH".into(), "key:ENTER".into());
            });
            assert!(
                result.is_ok(),
                "legacy adapter table empty={empty_table}: {result:?}"
            );
        }
        for input in CONTRACT {
            let error = console_edit("console_tmux", input, "key:ENTER".into()).unwrap_err();
            assert!(
                error.contains(if input == "BTN_START" {
                    "Start pause/options"
                } else {
                    "shared capture contract"
                }),
                "{input}: {error}"
            );
        }
        // The shipped base console maps Start to cursor mode, so an app profile may keep that shared toggle ...
        let (kept, _) = crate::config::tests::try_fixture_nav_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["mon_console_tmux"]
                .as_table_mut()
                .unwrap()
                .insert("BTN_START".into(), "pointer:cursor".into());
        })
        .unwrap();
        assert!(
            kept.controller.nav.app_error.is_none() && !kept.controller.nav.apps.is_empty(),
            "an app profile keeps the base context's Start cursor toggle: {:?}",
            kept.controller.nav.app_error
        );
        // ... but where the base context's Start is inert, the same row would steal shared Start.
        let (cfg, _) = crate::config::tests::try_fixture_nav_with(|v| {
            let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
            for base in ["console_tmux", "console_plain"] {
                nav[base]
                    .as_table_mut()
                    .unwrap()
                    .insert("BTN_START".into(), "none".into());
            }
            nav["mon_console_tmux"]
                .as_table_mut()
                .unwrap()
                .insert("BTN_START".into(), "pointer:cursor".into());
        })
        .unwrap();
        assert!(
            cfg.controller.nav.apps.is_empty(),
            "an app profile cannot steal shared Start"
        );
        assert!(cfg
            .controller
            .nav
            .app_error
            .as_deref()
            .unwrap()
            .contains("Start pause/options"));
        assert!(
            cfg.controller.nav.profile_name("console", true).is_some(),
            "invalid app keeps base navigation"
        );
    }
    #[test]
    fn map_text_lists_contexts_and_both_halves() {
        let (cfg, _) = crate::config::tests::fixture_nav();
        let t = cfg.controller.nav.text(500);
        assert!(
            t.contains("console          console_tmux (tmux client) / console_plain"),
            "{t}"
        );
        assert!(
            t.contains("[console_tmux]")
                && t.contains("BTN_WEST        tap key:TAB  hold key:SHIFT+TAB"),
            "{t}"
        );
    }
    #[test]
    fn app_layer_tables_parse_and_select_camera_profiles() {
        let (cfg, _) = crate::config::tests::fixture_mon();
        let nav = &cfg.controller.nav;
        assert_eq!((nav.app_poll_ms, nav.app_query_timeout_ms), (250, 150));
        let mon = &nav.apps["mon"];
        assert!(mon.camera);
        assert_eq!(mon.exe, ["/usr/bin/mios-mons"]);
        let rs_up = Input::Stick {
            right: true,
            dir: Dir::Up,
        };
        assert_eq!(mon.repeat[&rs_up], (200, 70), "P2: RS repeats here only");
        assert_eq!(mon.repeat[&Input::Button(0x139)], (250, 90));
        for (context, tmux, want) in [
            ("terminal", true, "mon_tmux"),
            ("terminal", false, "mon_plain"),
            ("console", true, "mon_console_tmux"),
            ("console", false, "mon_console_plain"),
        ] {
            assert_eq!(nav.app_profile("mon", context, tmux).as_deref(), Some(want));
        }
        assert_eq!(nav.app_profile("mon", "desktop-2d", false), None);
        assert_eq!(nav.app_profile("unknown", "terminal", true), None);
        let p = &nav.profiles["mon_tmux"];
        assert_eq!(
            p[&Input::Stick {
                right: false,
                dir: Dir::Left
            }],
            Value::Press("key:ALT+4".into())
        );
        assert_eq!(p[&rs_up], Value::Press("key:ALT+3".into()));
        assert_eq!(p[&Input::Button(0x13e)], Value::Press("key:ALT+5".into()));
        assert_eq!(
            p[&Input::Button(BTN_DPAD_UP)],
            Value::Press("key:UP".into()),
            "the D-pad is inherited"
        );
        assert_eq!(
            p[&Input::Button(0x13c)],
            Value::Press("tmux:menu".into()),
            "Guide is inherited"
        );
        assert_eq!(
            p.get(&Input::Button(0x13b)),
            Some(&Value::Press(CURSOR.into())),
            "the camera-only P1 fixture inherits the base Start action (cursor mode)"
        );
        let (current, _) = crate::config::tests::fixture_nav();
        assert!(current.controller.nav.start_options);
        assert!(!current.controller.nav.contract_input("BTN_START"));
        for profile in [
            "mon_tmux",
            "mon_plain",
            "mon_console_tmux",
            "mon_console_plain",
        ] {
            let bindings = &current.controller.nav.profiles[profile];
            // The app's own start_action pauses it, so the profile's row does nothing.
            assert_eq!(bindings[&Input::Button(0x13b)], Value::Press("none".into()));
            assert_eq!(bindings[&Input::Button(0x13a)].actions()[0], "key:o");
        }
        let pause = current.controller.nav.apps["mon"].start_action.as_deref();
        assert_eq!(pause, Some("key:p"));
        let (legacy, _) = crate::config::tests::try_fixture_mon_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["start_options"] = false.into();
            v["keybindings"]["global"]["controller"]["nav"]["mon_tmux"]
                .as_table_mut()
                .unwrap()
                .insert("BTN_START".into(), "key:ENTER".into());
        })
        .unwrap();
        assert!(legacy.controller.nav.contract_input("BTN_START"));
        assert!(legacy.controller.nav.apps.is_empty());
        assert!(legacy
            .controller
            .nav
            .app_error
            .as_deref()
            .unwrap()
            .contains("capture contract"));
        // P0: a base context mapped to vpad has no navigation, so no app layer either.
        let (vpad, _) = crate::config::tests::try_fixture_mon_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["contexts"]["terminal"] = "vpad".into();
        })
        .unwrap();
        assert_eq!(
            vpad.controller.nav.app_profile("mon", "terminal", true),
            None
        );
        // The vendor SSOT without the app tables (the feature off) parses as before.
        let (off, _) = crate::config::tests::try_fixture_nav_with(|v| {
            let nav = v["keybindings"]["global"]["controller"]["nav"]
                .as_table_mut()
                .unwrap();
            nav.retain(|k, _| !k.starts_with("app") && !k.starts_with("mon_"));
        })
        .unwrap();
        assert!(off.controller.nav.apps.is_empty());
        assert_eq!(off.controller.nav.app_poll_ms, 0);
        let text = nav.text(500);
        assert!(
            text.contains("Foreground apps (verified every 250 ms, one query at most 150 ms")
                && text.contains("mon              exe /usr/bin/mios-mons  camera")
                && text.contains("terminal       mon_tmux (tmux client) / mon_plain")
                && text
                    .contains("console        mon_console_tmux (tmux client) / mon_console_plain")
                && text.contains("RS_UP 200/70"),
            "{text}"
        );
    }
    /// P2, every violation with its message (each guard has a planted negative in the commit body). A base-navigation
    /// violation rejects the policy; an app-layer violation drops only the app layer and reports why.
    #[test]
    fn app_layer_validation_rejects_every_p2_violation() {
        let rejected =
            |r: Result<(crate::config::GlobalConfig, crate::config::LegacyConfig), String>| match r
            {
                Err(e) => e,
                Ok((c, _)) => {
                    let nav = &c.controller.nav;
                    assert!(
                        nav.app_error.is_none() || nav.apps.is_empty(),
                        "a rejected app layer never stays live"
                    );
                    nav.app_error.clone().unwrap_or_default()
                }
            };
        let set = |path: &[&str], val: toml::Value| {
            rejected(crate::config::tests::try_fixture_mon_with(|v| {
                let mut t = &mut v["keybindings"]["global"]["controller"]["nav"];
                for p in &path[..path.len() - 1] {
                    t = &mut t[*p];
                }
                t.as_table_mut()
                    .unwrap()
                    .insert(path[path.len() - 1].into(), val);
            }))
        };
        let arr = |v: &[&str]| toml::Value::Array(v.iter().map(|s| (*s).into()).collect());
        let pair = || toml::Value::Array(vec![200.into(), 70.into()]);
        let ctx = |k: &str, p: &str| {
            let mut t = toml::value::Table::new();
            t.insert(k.into(), p.into());
            toml::Value::Table(t)
        };
        for (path, val, why) in [
            (
                vec!["apps", "mon", "exe"],
                arr(&["usr/bin/mios-mons"]),
                "not an absolute path",
            ),
            (
                vec!["apps", "mon", "exe"],
                arr(&["/usr/../bin/x"]),
                "not an absolute path",
            ),
            (
                vec!["apps", "mon", "exe"],
                arr(&["/usr//bin/x"]),
                "not an absolute path",
            ),
            (vec!["apps", "mon", "exe"], arr(&[]), "1 to 8"),
            (vec!["apps", "mon", "exe"], arr(&["/a"; 9]), "1 to 8"),
            (
                vec!["apps", "mon", "contexts"],
                ctx("desktop-3d", "mon"),
                "only the terminal or console",
            ),
            (
                vec!["apps", "mon", "contexts"],
                ctx("shell", "mon"),
                "only the terminal or console",
            ),
            (
                vec!["apps", "mon", "contexts"],
                ctx("app-capture", "mon"),
                "only the terminal or console",
            ),
            (
                vec!["apps", "mon", "contexts"],
                ctx("terminal", "missing"),
                "no profile missing",
            ),
            (
                vec!["mon_tmux", "RS_UP"],
                "tmux:focus up".into(),
                "camera app's stick rows are key: or none",
            ),
            (
                vec!["mon_plain", "LS_UP"],
                "pointer:wheel-up".into(),
                "camera app's stick rows are key: or none",
            ),
            (
                vec!["mon_console_plain", "BTN_SOUTH"],
                "hypr:movefocus left".into(),
                "cannot reach a VT",
            ),
            (
                vec!["mon_tmux", "BTN_START"],
                "key:ENTER".into(),
                "Start pause/options",
            ),
            (
                vec!["apps", "mon", "camera"],
                false.into(),
                "only a camera app",
            ),
            (
                vec!["apps", "mon", "camera"],
                "yes".into(),
                "camera must be a boolean",
            ),
            (
                vec!["apps", "mon", "repeat", "TOGGLE_CHORD"],
                pair(),
                "toggle chord never repeats",
            ),
            (
                vec!["apps", "mon", "repeat", "RS_UP"],
                toml::Value::Array(vec![49.into(), 70.into()]),
                "delay 50..=5000",
            ),
            (vec!["apps", "mon", "launcher"], "x".into(), "unknown key"),
            (
                vec!["apps", "Mon"],
                toml::Value::Table(Default::default()),
                "[a-z0-9_]{1,32}",
            ),
            (
                vec!["app_poll_ms"],
                49.into(),
                "app_poll_ms: an integer in 50..=2000",
            ),
            (
                vec!["app_poll_ms"],
                2001.into(),
                "app_poll_ms: an integer in 50..=2000",
            ),
            (
                vec!["app_query_timeout_ms"],
                19.into(),
                "app_query_timeout_ms: an integer in 20..=1000",
            ),
            (
                vec!["app_query_timeout_ms"],
                1001.into(),
                "app_query_timeout_ms: an integer in 20..=1000",
            ),
            (
                vec!["app_query_timeout_ms"],
                300.into(),
                "must not exceed nav.app_poll_ms",
            ),
            (
                vec!["app_poll_ms"],
                900.into(),
                "must stay below controller.context_stale_ms",
            ),
            (
                vec!["repeat", "RS_UP"],
                pair(),
                "right-stick flicks repeat only inside a camera app ([nav.apps.<name>].repeat)",
            ),
            (
                vec!["repeat", "TOGGLE_CHORD"],
                pair(),
                "toggle chord never repeats",
            ),
        ] {
            let e = set(&path, val);
            assert!(e.contains(why), "{path:?}: {e}");
        }
        let e = rejected(crate::config::tests::try_fixture_mon_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]
                .as_table_mut()
                .unwrap()
                .remove("app_poll_ms");
        }));
        assert!(e.contains("needs nav.app_poll_ms"), "{e}");
        // Positive halves: the same app with RS repeat (camera) and app settings without any app.
        let (c, _) = crate::config::tests::try_fixture_mon_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["apps"]["mon"]["repeat"]["RS_LEFT"] =
                pair();
        })
        .unwrap();
        assert!(c.controller.nav.app_error.is_none() && c.controller.nav.apps.contains_key("mon"));
        assert!(crate::config::tests::try_fixture_nav_with(|v| {
            let nav = v["keybindings"]["global"]["controller"]["nav"]
                .as_table_mut()
                .unwrap();
            // Explicitly model the legacy policy: the vendor now ships the Mon app.
            nav.remove("apps");
            nav.insert("app_poll_ms".into(), 250.into());
        })
        .is_ok_and(|(c, _)| c.controller.nav.apps.is_empty()));
    }
    #[test]
    fn malformed_app_only_profiles_keep_base_navigation_live() {
        for (profile, input, value) in [
            ("mon_tmux", "LS_UP", "key:HYPER+a"),
            ("mon_tmux", "LS_UP", "keyALT+8"),
            ("mon_tmux", "inherits", "terminal_missing"),
            ("mon_tmux", "inherits", "mon_tmux"),
            ("mon_plain", "inherits", "mon_tmux"),
        ] {
            let (cfg, _) = crate::config::tests::try_fixture_mon_with(|v| {
                let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
                nav[profile][input] = value.into();
                if profile == "mon_plain" {
                    nav["mon_tmux"]["inherits"] = "mon_plain".into();
                }
            })
            .unwrap_or_else(|e| panic!("{profile}.{input}: base input stopped: {e}"));
            let nav = cfg.controller.nav;
            assert!(nav.apps.is_empty());
            assert!(nav.app_error.is_some());
            assert_eq!(
                nav.profile_name("terminal", true).as_deref(),
                Some("terminal_tmux")
            );
            assert_eq!(
                nav.profile_name("desktop-2d", false).as_deref(),
                Some("desktop")
            );
            assert!(nav.profiles.contains_key("terminal_tmux"));
            assert!(!nav.profiles.contains_key("mon_tmux"));
            assert!(nav.actions().iter().all(|a| !a.contains("HYPER")));
        }
    }

    #[test]
    fn shared_and_unreferenced_invalid_profiles_still_fail_closed() {
        for shared in [false, true] {
            let result = crate::config::tests::try_fixture_mon_with(|v| {
                let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
                nav["mon_tmux"]["LS_UP"] = "key:HYPER+a".into();
                if shared {
                    nav["contexts"]["terminal"] = "mon".into();
                } else {
                    nav.as_table_mut().unwrap().remove("apps");
                }
            });
            assert!(
                result.is_err(),
                "base or unreferenced invalid profiles must stay fatal"
            );
        }
        let result = crate::config::tests::try_fixture_mon_with(|v| {
            let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
            nav["terminal_tmux"]["RS_LEFT"] = "key:HYPER+a".into();
        });
        assert!(
            result.is_err(),
            "an inherited base defect is never swallowed as an app error"
        );
    }

    #[test]
    fn transitive_app_parent_errors_are_reported_and_base_parents_stay_fatal() {
        for shared in [false, true] {
            let result = crate::config::tests::try_fixture_mon_with(|v| {
                let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
                nav.as_table_mut()
                    .unwrap()
                    .insert("mon_lib".into(), "LS_UP='key:HYPER+a'".parse().unwrap());
                nav[if shared { "terminal_tmux" } else { "mon_tmux" }]["inherits"] =
                    "mon_lib".into();
            });
            if shared {
                let error = result.unwrap_err();
                assert!(
                    error.contains("nav.mon_lib.LS_UP") && error.contains("HYPER"),
                    "{error}"
                );
            } else {
                let (cfg, _) = result.unwrap();
                let error = cfg.controller.nav.app_error.as_deref().unwrap();
                assert!(
                    error.contains("nav.mon_lib.LS_UP") && error.contains("HYPER"),
                    "{error}"
                );
                assert!(cfg.controller.nav.profiles.contains_key("terminal_tmux"));
                assert!(!cfg.controller.nav.profiles.contains_key("mon_lib"));
            }
        }
    }

    #[test]
    fn unreferenced_child_reports_the_invalid_parent_instead_of_an_unknown_profile() {
        let error = crate::config::tests::try_fixture_mon_with(|v| {
            let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
            nav["mon_tmux"]["LS_UP"] = "key:HYPER+a".into();
            nav.as_table_mut()
                .unwrap()
                .insert("mon_extra".into(), "inherits='mon_tmux'".parse().unwrap());
        })
        .unwrap_err();
        assert!(
            error.contains("mon_tmux is invalid") && error.contains("HYPER"),
            "{error}"
        );
        assert!(!error.contains("unknown profile mon_tmux"), "{error}");
    }

    #[test]
    fn reserved_root_names_keep_both_base_context_profiles_after_app_failure() {
        let (cfg, _) = crate::config::tests::try_fixture_mon_with(|v| {
            let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
            let plain = nav["terminal_plain"].clone();
            let tmux = nav["terminal_tmux"].clone();
            nav.as_table_mut()
                .unwrap()
                .insert("repeat_plain".into(), plain);
            nav.as_table_mut()
                .unwrap()
                .insert("repeat_tmux".into(), tmux);
            nav["contexts"]["terminal"] = "repeat".into();
            nav["apps"]["mon"]["contexts"]["terminal"] = "repeat_tmux".into();
            nav["mon_console_plain"]["LS_UP"] = "key:HYPER+a".into();
        })
        .unwrap();
        let nav = cfg.controller.nav;
        assert!(nav.apps.is_empty() && nav.app_error.is_some());
        assert!(nav.profiles.contains_key("repeat_tmux"));
        assert!(nav.profiles.contains_key("repeat_plain"));
        assert_eq!(
            nav.profile_name("terminal", true).as_deref(),
            Some("repeat_tmux")
        );
        assert_eq!(
            nav.profile_name("terminal", false).as_deref(),
            Some("repeat_plain")
        );
    }

    #[test]
    fn disabling_two_apps_keeps_the_all_or_nothing_contract_and_base_navigation() {
        let (cfg, _) = crate::config::tests::try_fixture_mon_with(|v| {
            let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
            let mut other = nav["apps"]["mon"].clone();
            other["contexts"]["terminal"] = "other".into();
            nav["apps"]
                .as_table_mut()
                .unwrap()
                .insert("other".into(), other);
            let mut broken = nav["mon_tmux"].clone();
            broken["LS_UP"] = "key:HYPER+a".into();
            let plain = nav["mon_plain"].clone();
            nav.as_table_mut()
                .unwrap()
                .insert("other_tmux".into(), broken);
            nav.as_table_mut()
                .unwrap()
                .insert("other_plain".into(), plain);
        })
        .unwrap();
        let nav = cfg.controller.nav;
        assert!(nav.apps.is_empty());
        assert!(nav.app_error.as_deref().unwrap().contains("other_tmux"));
        assert!(nav.profiles.contains_key("terminal_tmux"));
        assert!(nav.profiles.contains_key("desktop"));
    }

    #[test]
    fn vt_bytes_follow_the_linux_console_keymap() {
        let b = |s: &str| vt_bytes(&parse_key_chord(s).unwrap());
        assert_eq!(b("ENTER").unwrap(), b"\r");
        assert_eq!(b("TAB").unwrap(), b"\t");
        assert_eq!(
            b("SHIFT+TAB").unwrap(),
            b"\x1b\t",
            "T-I3-4: shift keycode 15 = Meta_Tab = ESC TAB, the linux terminfo kcbt (O-6)"
        );
        assert_eq!(
            b("ALT+TAB").unwrap(),
            b"\x1b\t",
            "alt keycode 15 = Meta_Tab too"
        );
        assert_eq!(b("CTRL+TAB").unwrap(), b"\t");
        assert_eq!(b("PAGEDOWN").unwrap(), b"\x1b[6~");
        assert_eq!(b("ESC").unwrap(), b"\x1b");
        assert_eq!(b("CTRL+c").unwrap(), b"\x03");
        assert_eq!(b("UP").unwrap(), b"\x1b[A");
        assert_eq!(b("PAGEUP").unwrap(), b"\x1b[5~");
        assert_eq!(b("F1").unwrap(), b"\x1b[[A");
        assert_eq!(
            b("CTRL+ALT+F2"),
            None,
            "Console_2 switches the VT and sends nothing"
        );
        assert_eq!(b("t").unwrap(), b"t");
        assert_eq!(b("SHIFT+t").unwrap(), b"T");
        // The camera's Alt forms reach a VT as Meta (ESC-prefixed) characters.
        assert_eq!(b("MINUS").unwrap(), b"-");
        assert_eq!(b("EQUAL").unwrap(), b"=");
        assert_eq!(b("ALT+MINUS").unwrap(), b"\x1b-");
        assert_eq!(b("ALT+EQUAL").unwrap(), b"\x1b=");
        assert_eq!(b("ALT+4").unwrap(), b"\x1b4");
        assert_eq!(b("ALT+z").unwrap(), b"\x1bz");
    }
    #[test]
    fn a_stroke_releases_everything_it_presses() {
        let s = stroke(&parse_key_chord("CTRL+SHIFT+TAB").unwrap());
        let mut held = BTreeSet::new();
        for e in s.iter().filter(|e| e.kind == 1) {
            if e.value == 1 {
                held.insert(e.code);
            } else {
                held.remove(&e.code);
            }
        }
        assert!(held.is_empty());
        assert_eq!(s.iter().filter(|e| e.kind == 0).count(), 2);
    }

    #[test]
    fn focus_gesture_table_parses_and_validates() {
        // The vendor table parses with its shipped values.
        let (cfg, _) = crate::config::tests::fixture_nav();
        let g = cfg.controller.nav.focus_gesture.expect("vendor table");
        assert!((g.neutral_pct - 0.15).abs() < 1e-9);
        assert_eq!(
            (
                g.neutral_ms,
                g.rise_ms,
                g.direction_deg,
                g.return_ms,
                g.cooldown_ms
            ),
            (80, 120, 20, 250, 400)
        );
        assert!((g.rise_pct - 0.9).abs() < 1e-9);
        // Every out-of-range or mistyped field is rejected with its named reason.
        for (field, value, reason) in [
            (
                "neutral_pct",
                toml::Value::Float(0.6),
                "neutral_pct: 0 < x <= 0.5",
            ),
            (
                "neutral_pct",
                toml::Value::Float(0.0),
                "neutral_pct: 0 < x <= 0.5",
            ),
            (
                "rise_pct",
                toml::Value::Float(0.15),
                "rise_pct: neutral_pct < x <= 1",
            ),
            (
                "rise_pct",
                toml::Value::Float(1.5),
                "rise_pct: neutral_pct < x <= 1",
            ),
            (
                "neutral_ms",
                toml::Value::Integer(0),
                "neutral_ms: 1..=2000 ms",
            ),
            (
                "rise_ms",
                toml::Value::Integer(2001),
                "rise_ms: 1..=2000 ms",
            ),
            (
                "direction_deg",
                toml::Value::Integer(46),
                "direction_deg: 1..=45 degrees",
            ),
            (
                "return_ms",
                toml::Value::Integer(0),
                "return_ms: 1..=2000 ms",
            ),
            (
                "cooldown_ms",
                toml::Value::Integer(5001),
                "cooldown_ms: 0..=5000 ms",
            ),
            (
                "neutral_ms",
                toml::Value::String("80".into()),
                "a whole number",
            ),
        ] {
            let verdict = crate::config::tests::try_fixture_nav_with(|v| {
                v["keybindings"]["global"]["controller"]["nav"]["focus_gesture"][field] =
                    value.clone();
            });
            let err = verdict.err().unwrap_or_else(|| panic!("{field} accepted"));
            assert!(err.contains(reason), "{field}: {err}");
        }
        // A partial table is refused: no hidden defaults mix with operator units.
        let verdict = crate::config::tests::try_fixture_nav_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["focus_gesture"]
                .as_table_mut()
                .unwrap()
                .remove("cooldown_ms");
        });
        assert!(verdict.is_err());
        // An absent table is the documented legacy policy.
        let (cfg, _) = crate::config::tests::try_fixture_nav_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]
                .as_table_mut()
                .unwrap()
                .remove("focus_gesture");
        })
        .unwrap();
        assert!(cfg.controller.nav.focus_gesture.is_none());
    }
}
