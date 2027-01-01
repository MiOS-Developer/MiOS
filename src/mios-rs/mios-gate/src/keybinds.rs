// AI-hint: Gate keybind-collisions: audits the keyboard, mouse, touch, controller and console bindings of [keybindings.global] against the compositor tables and the generated session for collisions, leaks and per-device coverage.
// AI-related: usr/share/mios/mios.toml ([keybindings.global]), usr/share/mios/hyprland/hyprland.lua, usr/share/doc/mios/keybinds.md, docs/design/mios-global-bindings-final.md

use crate::Report;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use toml::Value;

const CHECK: &str = "keybind-collisions";

/// Every context a binding can be active in (the schema's closed set). `console` is the Linux VT: no compositor
/// runs there, so it is never part of the default set (a row without `contexts` and every compositor bind are
/// active everywhere except the console).
const CONTEXTS: &[&str] = &[
    "desktop-2d",
    "desktop-3d",
    "terminal",
    "vm-passthrough",
    "game",
    "app-capture",
    "console",
];
const CONSOLE: &str = "console";
/// Namespaces that act on a VT (no compositor, no Quickshell): key projection, tmux client verbs, the VT switch.
const CONSOLE_NAMESPACES: &[&str] = &["key", "tmux"];
const CONSOLE_ACTIONS: &[&str] = &[
    "mios:graphical-vt",
    "mios:volume up",
    "mios:volume down",
    "mios:media previous",
    "mios:media next",
];

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// The neutral SSOT resolver owns normalization for both the gate and daemon.
fn normalize_step(raw: &str) -> Result<String, String> {
    mios_resolver::keybindings::normalize_chord(raw, "\0")
}
pub fn normalize_chord(raw: &str, multi: bool) -> Result<Vec<String>, String> {
    let canonical =
        mios_resolver::keybindings::normalize_chord(raw, if multi { " " } else { "\0" })?;
    Ok(if multi {
        canonical.split(' ').map(str::to_owned).collect()
    } else {
        vec![canonical]
    })
}

#[derive(Debug, Clone)]
struct Bound {
    source: String,
    id: String,
    steps: Vec<String>,
    contexts: BTreeSet<String>,
    legacy: bool,
    realized: bool,
    /// What a compositor-table entry runs (its exec command, or the hypr: verb of its native dispatcher); None when
    /// unknown or not a table entry.
    runs: Option<String>,
}

/// The default context set: every context a compositor serves (all but `console`).
fn all_contexts() -> BTreeSet<String> {
    CONTEXTS
        .iter()
        .filter(|c| **c != CONSOLE)
        .map(|c| c.to_string())
        .collect()
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Collect every array-of-tables named `bindings` below [desktop.hyprland] that carries `key` strings.
fn legacy_tables<'a>(v: &'a Value, path: String, out: &mut Vec<(String, &'a Vec<Value>)>) {
    if let Some(t) = v.as_table() {
        for (k, child) in t {
            let p = if path.is_empty() {
                k.clone()
            } else {
                format!("{path}.{k}")
            };
            if k == "bindings" {
                if let Some(arr) = child.as_array() {
                    if arr
                        .iter()
                        .any(|e| e.get("key").and_then(Value::as_str).is_some())
                    {
                        out.push((p.clone(), arr));
                    }
                }
            }
            legacy_tables(child, p, out);
        }
    }
}

/// Evaluate the literal part of a Lua string expression: "a" .. " + " .. "b". None when it is dynamic.
fn lua_literal(expr: &str) -> Option<String> {
    let mut out = String::new();
    for part in expr.split("..") {
        let p = part.trim();
        let inner = p.strip_prefix('"')?.strip_suffix('"')?;
        out.push_str(inner);
    }
    Some(out)
}

/// The literal hl.bind("<chord>", ...) lines of the generated session; dynamic ones are counted, not guessed.
fn lua_binds(lua: &str) -> (Vec<String>, usize) {
    let mut chords = Vec::new();
    let mut dynamic = 0;
    for line in lua.lines() {
        let t = line.trim_start();
        // Native hold release is the other edge of its declared press chord.
        // Count the press once; its lifecycle is verified by the native policy test.
        if t.starts_with("local up=mios_native_hl.bind(") {
            continue;
        }
        let rest = if let Some(rest) = t.strip_prefix("hl.bind(") {
            rest
        } else if let Some((_, rest)) = t.split_once("mios_native_hl.bind(") {
            rest
        } else {
            continue;
        };
        // the chord expression ends at the first top-level comma that follows the closing quote
        let mut depth_quote = false;
        let mut end = None;
        for (i, c) in rest.char_indices() {
            if c == '"' {
                depth_quote = !depth_quote;
            }
            if c == ',' && !depth_quote {
                end = Some(i);
                break;
            }
        }
        let Some(end) = end else {
            // no chord argument on this line (a wrapped call): counted as not audited, never dropped
            dynamic += 1;
            continue;
        };
        match lua_literal(&rest[..end]) {
            Some(c) => chords.push(c),
            None => dynamic += 1,
        }
    }
    (chords, dynamic)
}

/// The command render-hyprland binds to [desktop.hyprland.hypr3d].toggle_key.
const HYPR3D_TOGGLE_COMMAND: &str = "/usr/bin/mios-gen hyprland-3d-toggle";

/// What a compositor-table entry runs: the exec command (screenshot entries: `binary args`), or the hypr: verb of the
/// native dispatchers a realized row can name. None for anything else.
fn entry_runs(ssot: &Value, path: &str, e: &Value) -> Option<String> {
    if path == "desktop.screenshot.bindings" {
        let binary = ssot
            .get("desktop")?
            .get("screenshot")?
            .get("binary")?
            .as_str()?;
        let args = e.get("args").and_then(Value::as_str).unwrap_or("");
        return Some(
            std::iter::once(binary)
                .chain(args.split_whitespace())
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    let args = e.get("args");
    match e.get("dispatcher").and_then(Value::as_str)? {
        "exec_cmd" => args.and_then(Value::as_str).map(str::to_owned),
        "window.close" => Some("hypr:killactive".into()),
        "window.fullscreen"
            if args.and_then(|a| a.get("mode")).and_then(Value::as_str) == Some("fullscreen") =>
        {
            Some("hypr:fullscreen".into())
        }
        _ => None,
    }
}

/// Whether an entry that runs `runs` realizes `action`: the shared exact rule (mios-gen applies it to the literal Lua
/// binds): its [keybindings.global.action_argv], `exec:mios-terminal` = the SSOT terminal action's command, any other
/// `exec:<prog>` = `prog` alone, or the same hypr: verb. Sharing a word with the command is not running it.
fn runs_action(ssot: &Value, action: &str, runs: &str) -> bool {
    (action.starts_with("hypr:") && action == runs)
        || mios_resolver::keybindings::command_realizes(ssot, action, runs)
}

/// The literal binds of the generated session per chord, each with its dispatcher expression (`hl.dsp.*`). A
/// projection dispatch handle (`mios_native_hl.bind(chord, d)`) carries the `local d=` exec it binds.
fn lua_bind_dispatchers(lua: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut last_d = String::new();
    for line in lua.lines() {
        let t = line.trim_start();
        if let Some((_, d)) = t.split_once("local d=") {
            last_d = d.replace("mios_native_hl.dsp.", "hl.dsp.");
        }
        if t.starts_with("local up=mios_native_hl.bind(") {
            continue;
        }
        let rest = if let Some(rest) = t.strip_prefix("hl.bind(") {
            rest
        } else if let Some((_, rest)) = t.split_once("mios_native_hl.bind(") {
            rest
        } else {
            continue;
        };
        let mut quoted = false;
        let mut escaped = false;
        let mut end = None;
        for (i, c) in rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' && quoted {
                escaped = true;
                continue;
            }
            if c == '"' {
                quoted = !quoted
            }
            if c == ',' && !quoted {
                end = Some(i);
                break;
            }
        }
        let Some(end) = end else { continue };
        let Some(chord) = lua_literal(&rest[..end]) else {
            continue;
        };
        // the dispatcher expression, without hl.bind's own closing parenthesis
        let d = rest[end + 1..].trim();
        let d = d
            .strip_suffix(')')
            .unwrap_or(d)
            .trim()
            .replace("mios_native_hl.dsp.", "hl.dsp.");
        let is_d = d == "d" || d.starts_with("d,") || d.starts_with("d)");
        out.push((chord, if is_d { last_d.clone() } else { d }));
    }
    out
}
/// The prefix keys [keybindings.tmux] binds by name rather than in `bindings` (MiOS-Tmux menus, launcher, float
/// panes) and the agent accept key: `tmux:key` may send them too (`tmux:key Space` opens the MiOS menu).
fn tmux_named_keys(ssot: &Value) -> Vec<String> {
    let kb = ssot.get("keybindings");
    let tmux = kb.and_then(|k| k.get("tmux"));
    let float = tmux.and_then(|t| t.get("float"));
    let s = |t: Option<&Value>, k: &str| {
        t.and_then(|t| t.get(k))
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    [
        s(tmux, "menu_key"),
        s(tmux, "launcher_key"),
        s(float, "new_key"),
        s(float, "toggle_key"),
        s(float, "lift_key"),
        s(kb.and_then(|k| k.get("agent")), "accept_key"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub struct Analysis {
    pub findings: Vec<String>,
    /// The subset of `findings` that is the vendor Dock rule (the Guide tap on the desktop runs the Dock). It is a
    /// rule of the shipped defaults: a host or user tier may move or unbind the Guide tap, so an audit of a layered
    /// projection (mios-controls) drops these.
    #[allow(dead_code)] // read by mios-controls, which compiles this file
    pub vendor_rule: Vec<String>,
    /// The subset of `findings` that says a row's `controller` or `console.native` column disagrees with the
    /// controller tables. The tables are what the pad does; over a hand-edited tier the column is only stale text.
    #[allow(dead_code)] // read by mios-controls, which compiles this file
    pub column_claims: Vec<String>,
    pub bindings: usize,
    pub legacy: usize,
    pub lua_literal: usize,
    pub lua_dynamic: usize,
}

fn steps_prefix(a: &[String], b: &[String]) -> bool {
    a.len() < b.len() && b[..a.len()] == *a
}

/// A tmux key name (`C-a`, `M-x`, `S-Enter`) as a global-contract chord (`CTRL+a`, `ALT+x`, `SHIFT+Return`).
fn tmux_key_chord(key: &str) -> String {
    let mut mods = Vec::new();
    let mut rest = key;
    loop {
        let m = match rest.get(..2) {
            Some("C-") => "CTRL",
            Some("M-") => "ALT",
            Some("S-") => "SHIFT",
            _ => break,
        };
        mods.push(m);
        rest = &rest[2..];
    }
    mods.push(rest);
    mods.join("+")
}

/// rule 8 (tier 3, MiOS-Tmux): every root-table key tmux takes from the focused terminal (the agent accept
/// chord; the right-click menus are mouse events) must not be a reserved terminal chord. The tmux prefix is the
/// tier-3 owner of its chord and is exempt; prefix-table keys are second steps after it and cannot shadow one.
fn tmux_root_findings(ssot: &Value, reserved: &[(String, Vec<String>)]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(kb) = ssot.get("keybindings") else {
        return out;
    };
    let prefix = kb.get("tmux_prefix").and_then(Value::as_str).unwrap_or("");
    let roots = kb
        .get("agent")
        .and_then(|a| a.get("accept_chord"))
        .and_then(Value::as_str)
        .into_iter();
    for key in roots.filter(|k| *k != prefix) {
        match normalize_chord(&tmux_key_chord(key), false) {
            Ok(steps) => {
                for (raw, r) in reserved {
                    if *r == steps {
                        out.push(format!("keybindings.agent.accept_chord: tmux root key {key} shadows reserved terminal chord {raw:?} in every terminal"));
                    }
                }
            }
            Err(e) => out.push(format!(
                "keybindings.agent.accept_chord: tmux key {key:?} does not normalise: {e}"
            )),
        }
    }
    out
}

/// rules 2 and 3 for one keyboard chord of a host row (its `chord` and every `also` alternate): in vm-passthrough
/// only bypass_mod chords may be host-bound, and the POSIX/Readline reserved chords stay with the focused terminal.
fn host_chord_findings(
    tag: &str,
    steps: &[String],
    scope: &str,
    effective: &BTreeSet<String>,
    bypass_prefix: &str,
    reserved: &[(String, Vec<String>)],
) -> Vec<String> {
    let mut out = Vec::new();
    if scope != "host" {
        return out;
    }
    if effective.contains("vm-passthrough") && !steps[0].starts_with(bypass_prefix) {
        out.push(format!(
            "{tag}: chord {} is host-bound in vm-passthrough but does not use bypass_mod {bypass_prefix}; list vm-passthrough in passthrough or use the bypass chord",
            steps.join(" ")
        ));
    }
    if effective.contains("terminal") {
        for (raw, r) in reserved {
            if r == steps || steps_prefix(r, steps) || steps_prefix(steps, r) {
                out.push(format!("{tag}: chord {} shadows reserved terminal chord {raw:?} in the terminal context", steps.join(" ")));
            }
        }
    }
    out
}

/// The device columns a host row must carry beside its keyboard `chord` (a binding or "none"): the coverage rule.
/// `console` is the projection for MiOS-Tmux and the bare VT, where no compositor runs.
const DEVICE_COLUMNS: &[&str] = &["mouse", "touch", "touchpad", "controller", "console"];
/// The keys of a `console` column: the tmux root-table key (MiOS-Tmux, any terminal or VT), the native verb
/// mios-inputd runs on a VT whose client is tmux, and the one it runs on a plain VT (no tmux).
const CONSOLE_KEYS: &[&str] = &["tmux", "native", "plain"];
const REMOTE_KEYS: &[&str] = &["rdp_touch", "portal_web", "android", "windows"];
const DEVICE_TABLE_KEYS: &[&str] = &["chord", "bypass", "passthrough", "contexts"];
/// The row whose action is the Dock: the Guide single tap on the desktop must run it.
const DOCK_ROW: &str = "app-drawer";
/// The row whose action turns 3D mode on or off.
const ROOM_ROW: &str = "hypr3d-toggle";

/// What a row's `controller` column claims: (row tag, canonical token, the row's action).
type ControllerClaim = (String, String, String);
/// A row's console projection: (row tag, the row's action, console.native).
type ConsoleNative = (String, String, String);

/// A console verb (`console.native`, `console.plain`): "none" or an action that runs without a compositor.
fn console_verb_finding(a: &str, namespaces: &BTreeSet<String>, tmux: bool) -> Option<String> {
    if a.is_empty() {
        return Some("\"\" is not a value; use \"none\" to unbind".into());
    }
    if a == "none" {
        return None;
    }
    let Some((ns, verb)) = a.split_once(':').filter(|(ns, verb)| {
        !verb.is_empty() && (namespaces.contains(*ns) || CONSOLE_ACTIONS.contains(&a))
    }) else {
        return Some(format!(
            "{a:?} must be \"none\" or <namespace>:<verb> with a namespace in action_namespaces"
        ));
    };
    if !console_capable(a) || a == CURSOR {
        return Some(format!(
            "{a:?} cannot run on the console (no compositor); use key:, tmux:, mios:graphical-vt or \"none\""
        ));
    }
    if ns == "tmux" {
        if !tmux {
            return Some(format!(
                "{a:?} needs a tmux client; a plain VT takes key:, mios:graphical-vt or \"none\""
            ));
        }
        let (v, arg) = verb.split_once(' ').unwrap_or((verb, ""));
        if !TMUX_VERBS.contains(&v) {
            return Some(format!("unknown tmux verb {v:?}"));
        }
        if v == "desktop" && !TMUX_DESKTOP_ACTIONS.contains(&arg) {
            return Some(format!("unsupported tmux desktop action {arg:?}"));
        }
        if v == "focus" && !["left", "right", "up", "down"].contains(&arg) {
            return Some(format!(
                "tmux:focus takes left, right, up or down, not {arg:?}"
            ));
        }
        if !["key", "focus", "desktop"].contains(&v) && !arg.trim().is_empty() {
            return Some(format!("tmux:{v} takes no argument"));
        }
    }
    None
}

/// Everything the per-row device audit needs besides the row.
struct RowScope<'a> {
    tag: &'a str,
    id: &'a str,
    action: &'a str,
    host: bool,
    realized_by: bool,
    contexts: &'a BTreeSet<String>,
    bypass_prefix: &'a str,
    namespaces: &'a BTreeSet<String>,
    reserved: &'a [(String, Vec<String>)],
    /// The tmux root keys no console.tmux may take: the prefix and the agent accept chord.
    tmux_taken: &'a [(String, String)],
}

/// What the device audit hands back to [`analyze`] for the cross-row rules.
#[derive(Default)]
struct DeviceAudit {
    bound: Vec<Bound>,
    /// mouse chords of a `realized_by` row: the compositor must bind them, like the keyboard chord.
    realized: Vec<(String, Vec<String>, String)>,
    claims: Vec<ControllerClaim>,
    natives: Vec<ConsoleNative>,
    /// console.tmux keys as normalized chords, with the raw key and the row.
    tmux_keys: Vec<(Vec<String>, String, String)>,
    /// touch and touchpad gestures of host rows: (device, canonical chord, row tag, the row is `realized_by`).
    gestures: Vec<(&'static str, String, String, bool)>,
}

/// The one touchscreen gesture a MiOS component senses: the shell's bottom-edge strip (DockHotZone.qml) reports it to
/// the generated session policy. The compositor binds no touchscreen gestures, and a shell surface only sees touches
/// that start on it, so a swipe anywhere on the screen has no realizer.
const SHELL_TOUCH_GESTURE: &str = "touch:edge:bottom:up";

/// Why nothing realizes the gesture `canonical` of `device` (a row that binds it would be dead), else None.
/// - touchpad: the compositor's hl.gesture takes swipes and pinches; it has no hold gesture.
/// - touch: only [`SHELL_TOUCH_GESTURE`], without modifiers (the shell does not read the keyboard).
fn gesture_unrealized(device: &str, canonical: &str) -> Option<String> {
    let token = canonical.rsplit('+').next().unwrap_or(canonical);
    match device {
        "touchpad" if token.starts_with("touchpad:hold:") => Some(format!(
            "touchpad gesture {canonical} has no realizer: the compositor's hl.gesture binds swipes and pinches, not holds"
        )),
        "touch" if canonical != SHELL_TOUCH_GESTURE => Some(format!(
            "touch gesture {canonical} has no realizer: the shell senses {SHELL_TOUCH_GESTURE} alone (no modifiers) and the compositor binds no touchscreen gestures; use \"none\""
        )),
        _ => None,
    }
}

/// The gestures the generated session registers: every `hl.gesture({fingers=N,direction="D"[,mods="M"]...})` call of
/// `lua` as the canonical touchpad chord a registry row declares for it (`SUPER+touchpad:swipe:4:up`), in file order.
/// A call the grammar cannot name (an axis such as "horizontal", a finger count outside 2..=5) comes back as Err with
/// its own text.
fn lua_gestures(lua: &str) -> Vec<Result<String, String>> {
    let field = |call: &str, key: &str| -> Option<String> {
        let (_, rest) = call.split_once(&format!("{key}="))?;
        let rest = rest.trim_start();
        Some(match rest.strip_prefix('"') {
            Some(q) => q.split('"').next()?.to_owned(),
            None => rest
                .split(|c: char| c == ',' || c == '}' || c.is_whitespace())
                .next()?
                .to_owned(),
        })
    };
    let mut out = Vec::new();
    for line in lua.lines() {
        let Some((_, call)) = line.split_once("hl.gesture({") else {
            continue;
        };
        let (fingers, direction) = (field(call, "fingers"), field(call, "direction"));
        let named = (|| {
            let (n, d) = (fingers.as_deref()?, direction.as_deref()?);
            let token = match d {
                "up" | "down" | "left" | "right" => format!("touchpad:swipe:{n}:{d}"),
                "pinchin" => format!("touchpad:pinch:{n}:in"),
                "pinchout" => format!("touchpad:pinch:{n}:out"),
                _ => return None,
            };
            let chord = match field(call, "mods").filter(|m| !m.is_empty()) {
                Some(m) => format!("{m}+{token}"),
                None => token,
            };
            mios_resolver::keybindings::normalize_device_chord("touchpad", &chord)
                .ok()
                .flatten()
        })();
        out.push(named.ok_or_else(|| {
            format!(
                "hl.gesture(fingers={}, direction={})",
                fingers.as_deref().unwrap_or("?"),
                direction.as_deref().unwrap_or("?")
            )
        }));
    }
    out
}

/// The device columns of one row: coverage (a host row carries every column), the token grammar, and the mouse/touch
/// leak rules that mirror the keyboard ones. Collisions are found by the caller from `bound`.
fn device_columns(
    e: &Value,
    row: &RowScope<'_>,
    findings: &mut Vec<String>,
    out: &mut DeviceAudit,
) {
    let tag = row.tag;
    if row.host {
        for col in DEVICE_COLUMNS {
            if e.get(col).is_none() {
                findings.push(format!(
                    "{tag}: no {col} column (a host row gives every device a binding or \"none\")"
                ));
            }
        }
    }
    for device in mios_resolver::keybindings::CHORD_DEVICES {
        let Some(v) = e.get(device) else { continue };
        let (chord, bypass, passthrough, contexts) = match v {
            Value::String(s) => (s.as_str(), None, BTreeSet::new(), row.contexts.clone()),
            Value::Table(t) => {
                for k in t
                    .keys()
                    .filter(|k| !DEVICE_TABLE_KEYS.contains(&k.as_str()))
                {
                    findings.push(format!(
                        "{tag}: {device}.{k} is not a field ({})",
                        DEVICE_TABLE_KEYS.join(", ")
                    ));
                }
                let Some(chord) = t.get("chord").and_then(Value::as_str) else {
                    findings.push(format!(
                        "{tag}: {device}.chord must be a device chord or \"none\""
                    ));
                    continue;
                };
                (
                    chord,
                    t.get("bypass").and_then(Value::as_str),
                    str_list(t.get("passthrough")).into_iter().collect(),
                    match t.get("contexts") {
                        Some(c) => str_list(Some(c)).into_iter().collect(),
                        None => row.contexts.clone(),
                    },
                )
            }
            _ => {
                findings.push(format!("{tag}: {device} must be \"none\", a device chord or {{ chord, bypass, passthrough, contexts }}"));
                continue;
            }
        };
        let canonical = match mios_resolver::keybindings::normalize_device_chord(device, chord) {
            Ok(Some(c)) => c,
            Ok(None) => {
                if bypass.is_some() {
                    findings.push(format!(
                        "{tag}: {device}.bypass needs a {device} chord, not \"none\""
                    ));
                }
                continue;
            }
            Err(err) => {
                findings.push(format!("{tag}: {device} {chord:?}: {err}"));
                continue;
            }
        };
        for c in &contexts {
            if !CONTEXTS.contains(&c.as_str()) {
                findings.push(format!("{tag}: {device}: unknown context {c:?}"));
            } else if c == CONSOLE {
                findings.push(format!("{tag}: {device} chord {canonical} cannot be bound on the console (no compositor); use the console column"));
            }
        }
        if *device == "mouse" && mios_resolver::keybindings::chord_modifiers(&canonical).is_empty()
        {
            findings.push(format!("{tag}: mouse chord {canonical} has no modifier; an unmodified click or wheel belongs to the focused application"));
        }
        let effective: BTreeSet<String> = contexts.difference(&passthrough).cloned().collect();
        if row.host
            && effective.contains("vm-passthrough")
            && !canonical.starts_with(row.bypass_prefix)
        {
            findings.push(format!(
                "{tag}: {device} chord {canonical} is host-bound in vm-passthrough but does not use bypass_mod {}; list vm-passthrough in {device}.passthrough or use the bypass chord",
                row.bypass_prefix
            ));
        }
        if let Some(by) = bypass {
            match mios_resolver::keybindings::normalize_device_chord(device, by) {
                Ok(Some(b)) => {
                    if !b.starts_with(row.bypass_prefix) {
                        findings.push(format!(
                            "{tag}: {device}.bypass {by:?} must use bypass_mod {}",
                            row.bypass_prefix
                        ));
                    }
                    out.bound.push(Bound {
                        source: "keybindings.global".into(),
                        id: format!("{}#{device}-bypass", row.id),
                        steps: vec![b],
                        contexts: all_contexts(),
                        legacy: false,
                        realized: false,
                        runs: None,
                    });
                }
                Ok(None) => findings.push(format!(
                    "{tag}: {device}.bypass \"none\" is not a chord; drop the field"
                )),
                Err(err) => findings.push(format!("{tag}: {device}.bypass {by:?}: {err}")),
            }
        }
        if row.host && *device != "mouse" {
            if let Some(why) = gesture_unrealized(device, &canonical) {
                findings.push(format!("{tag}: {why}"));
            }
            out.gestures
                .push((*device, canonical.clone(), tag.to_string(), row.realized_by));
        }
        if row.host {
            // A mouse chord is a compositor bind (hl.bind) of the generated session; a touchpad gesture is an
            // hl.gesture, audited apart from the binds (gesture_findings).
            let realized = row.realized_by && *device == "mouse";
            if realized {
                out.realized.push((
                    format!("{tag}#mouse"),
                    vec![canonical.clone()],
                    row.action.to_string(),
                ));
            }
            out.bound.push(Bound {
                source: "keybindings.global".into(),
                id: format!("{}#{device}", row.id),
                steps: vec![canonical],
                contexts: effective,
                legacy: false,
                realized,
                runs: None,
            });
        }
    }
    if let Some(v) = e.get("controller") {
        let tokens: Option<Vec<&str>> = match v {
            Value::String(s) => Some(vec![s.as_str()]),
            Value::Array(a) if !a.is_empty() => a.iter().map(Value::as_str).collect(),
            _ => None,
        };
        match tokens {
            None => findings.push(format!(
                "{tag}: controller must be \"none\", a controller token or a list of tokens"
            )),
            Some(tokens) => {
                for t in &tokens {
                    match mios_resolver::keybindings::normalize_controller_binding(t) {
                        Ok(Some(c)) => {
                            out.claims
                                .push((tag.to_string(), c, row.action.to_string()))
                        }
                        Ok(None) if tokens.len() > 1 => findings.push(format!(
                            "{tag}: controller \"none\" stands alone, not in a list"
                        )),
                        Ok(None) => {}
                        Err(err) => findings.push(format!("{tag}: controller {t:?}: {err}")),
                    }
                }
            }
        }
    }
    match e.get("console") {
        None => {}
        // The short form is every console projection "none", so it states console.native = "none" too.
        Some(Value::String(s)) if s == "none" => {
            if row.host {
                out.natives
                    .push((tag.to_string(), row.action.to_string(), "none".into()));
            }
        }
        Some(Value::Table(t)) => {
            for k in t.keys().filter(|k| !CONSOLE_KEYS.contains(&k.as_str())) {
                findings.push(format!(
                    "{tag}: console.{k} is not a field ({})",
                    CONSOLE_KEYS.join(", ")
                ));
            }
            for k in CONSOLE_KEYS {
                let Some(v) = t.get(*k).and_then(Value::as_str) else {
                    findings.push(format!(
                        "{tag}: console.{k} is missing (a console projection or \"none\")"
                    ));
                    continue;
                };
                if *k != "tmux" {
                    if let Some(why) = console_verb_finding(v, row.namespaces, *k == "native") {
                        findings.push(format!("{tag}: console.{k}: {why}"));
                    } else if *k == "native" && row.host {
                        out.natives
                            .push((tag.to_string(), row.action.to_string(), v.to_string()));
                    }
                    continue;
                }
                if v == "none" {
                    continue;
                }
                let chord = tmux_key_chord(v);
                let steps = match normalize_chord(&chord, false) {
                    Ok(s) if !v.contains(char::is_whitespace) => s,
                    Ok(_) => {
                        findings.push(format!(
                            "{tag}: console.tmux {v:?} must be one tmux key name"
                        ));
                        continue;
                    }
                    Err(err) => {
                        findings.push(format!(
                            "{tag}: console.tmux {v:?} is not a tmux key name: {err}"
                        ));
                        continue;
                    }
                };
                let mods = mios_resolver::keybindings::chord_modifiers(&steps[0]);
                if !mods.split('+').any(|m| m == "CTRL" || m == "ALT") {
                    findings.push(format!("{tag}: console.tmux {v:?} is a root-table key and needs C- or M- (a bare key is the focused pane's typing)"));
                }
                for (raw, r) in row.reserved {
                    if *r == steps {
                        findings.push(format!("{tag}: console.tmux {v} shadows reserved terminal chord {raw:?} in every terminal"));
                    }
                }
                for (what, key) in row.tmux_taken {
                    if normalize_chord(&tmux_key_chord(key), false).is_ok_and(|k| k == steps) {
                        findings.push(format!("{tag}: console.tmux {v} is already {what}"));
                    }
                }
                out.tmux_keys.push((steps, v.to_string(), tag.to_string()));
            }
        }
        Some(_) => findings.push(format!(
            "{tag}: console must be \"none\" or {{ tmux, native, plain }}"
        )),
    }
    match e.get("remote") {
        None => {}
        Some(Value::Table(t)) => {
            for (k, v) in t {
                if !REMOTE_KEYS.contains(&k.as_str()) {
                    findings.push(format!(
                        "{tag}: remote.{k} is not a field ({})",
                        REMOTE_KEYS.join(", ")
                    ));
                    continue;
                }
                let ok = match (k.as_str(), v.as_str()) {
                    (_, Some("none")) => true,
                    // RDP touch arrives as a uinput touch device, so it can only follow the touch column.
                    ("rdp_touch", Some(s)) => s == "touch",
                    (_, Some(s)) => !s.is_empty() && normalize_chord(s, false).is_ok(),
                    (_, None) => false,
                };
                if !ok {
                    findings.push(format!(
                        "{tag}: remote.{k} must be \"none\"{}",
                        if k == "rdp_touch" {
                            " or \"touch\" (follow the touch column)"
                        } else {
                            " or a chord"
                        }
                    ));
                }
            }
        }
        Some(_) => findings.push(format!(
            "{tag}: remote must be a table ({})",
            REMOTE_KEYS.join(", ")
        )),
    }
}

/// Gestures across rows, and against the generated session.
/// - One gesture has one row, whatever the rows' contexts: a gesture is registered once (the compositor refuses a
///   second hl.gesture with the same fingers, modifiers and direction: "overshadowed by a previous gesture"; the shell
///   reports a touch gesture by its token) and its policy is the one row's. Opposite directions of one axis
///   (4 fingers up, 4 fingers down) are two gestures; the grammar has no axis-wide token that would shadow them.
/// - Every touchpad gesture of a `realized_by` row is registered by the generated session, and the session registers
///   no gesture a row does not declare ("none" registers none).
fn gesture_findings(
    gestures: &[(&'static str, String, String, bool)],
    lua: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (i, (device, chord, tag, _)) in gestures.iter().enumerate() {
        if let Some((_, _, first, _)) = gestures[..i]
            .iter()
            .find(|(d, c, _, _)| d == device && c == chord)
        {
            out.push(format!(
                "collision gesture {chord}: {first} vs {tag}: one {device} gesture has one row in every context (it is registered once: the compositor refuses a second hl.gesture on the same fingers, modifiers and direction)"
            ));
        }
    }
    let Some(lua) = lua else { return out };
    let registered = lua_gestures(lua);
    for (n, g) in registered.iter().enumerate() {
        match g {
            Err(call) => out.push(format!(
                "hyprland.lua: {call} is not a gesture a registry row can declare (fingers 2..=5; up, down, left, right, pinchin, pinchout)"
            )),
            Ok(chord) => {
                if registered[..n].iter().any(|r| r.as_ref() == Ok(chord)) {
                    out.push(format!(
                        "hyprland.lua: gesture {chord} is registered twice; the compositor refuses the second"
                    ));
                }
                if !gestures
                    .iter()
                    .any(|(d, c, _, realized)| *d == "touchpad" && *realized && c == chord)
                {
                    out.push(format!(
                        "hyprland.lua: registers gesture {chord}, which no realized_by row of [[keybindings.global.bindings]] declares in its touchpad column"
                    ));
                }
            }
        }
    }
    for (_, chord, tag, _) in gestures
        .iter()
        .filter(|(d, _, _, realized)| *d == "touchpad" && *realized)
    {
        if !registered.iter().any(|r| r.as_ref() == Ok(chord)) {
            out.push(format!(
                "{tag}#touchpad: realized_by hyprland but hyprland.lua registers no hl.gesture for {chord}"
            ));
        }
    }
    out
}

/// One nav input of a resolved profile at an edge: a plain value is the press (and the tap), a pair is [tap, hold].
fn nav_edge<'a>(map: &'a BTreeMap<String, Value>, input: &str, hold: bool) -> Option<&'a str> {
    match map.get(input)? {
        Value::String(s) if !hold => Some(s),
        Value::Array(a) if a.len() == 2 => a[usize::from(hold)].as_str(),
        _ => None,
    }
}

/// The actions mios-inputd resolves to a command (its `resolve_actions`): every [keybindings.global.action_argv] key,
/// plus the ones it derives from the launcher table, the lock command and the shell IPC argv. Its config refuses a
/// `guide_double_press_action` outside this set, so the gate must not be looser.
fn inputd_resolved_actions(ssot: &Value, implemented: &BTreeSet<String>) -> BTreeSet<String> {
    let mut out = implemented.clone();
    let at = |path: &[&str]| path.iter().try_fold(ssot, |v, k| v.get(k));
    for a in at(&["keybindings", "actions"])
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mapped = match a.get("id").and_then(Value::as_str) {
            Some("terminal") => "exec:mios-terminal",
            Some("system") => "mios:system-monitor",
            _ => continue,
        };
        if a.get("desktop_command").and_then(Value::as_str).is_some() {
            out.insert(mapped.into());
        }
    }
    if at(&["desktop", "topbar", "commands", "lock"])
        .and_then(Value::as_str)
        .is_some()
    {
        out.insert("quickshell:lock".into());
    }
    if at(&["desktop", "screenshot", "shell_ipc"])
        .and_then(Value::as_array)
        .is_some()
    {
        for a in [
            "quickshell:drawer-toggle",
            "quickshell:launcher",
            "quickshell:search-toggle",
            "quickshell:notifications-toggle",
            "quickshell:keymap-toggle",
        ] {
            out.insert(a.into());
        }
    }
    out
}

/// The Guide keys of [keybindings.global.controller], the Dock rule, and the `controller`/`console.native` columns
/// against the tables mios-inputd reads (they stay the source; a column that disagrees documents a binding that does
/// not exist).
fn guide_and_claims_audit(
    ssot: &Value,
    resolved: &BTreeSet<String>,
    dock: Option<&str>,
    audit: &DeviceAudit,
    out: &mut Vec<String>,
    vendor_rule: &mut Vec<String>,
    column_claims: &mut Vec<String>,
) {
    let Some(ctl) = ssot
        .get("keybindings")
        .and_then(|k| k.get("global"))
        .and_then(|g| g.get("controller"))
        .and_then(Value::as_table)
    else {
        return;
    };
    if let Some(b) = ctl.get("guide_button") {
        if !b
            .as_str()
            .is_some_and(|b| mios_resolver::keybindings::button_code(b).is_ok())
        {
            out.push(format!(
                "controller.guide_button: {b} is not a controller button"
            ));
        }
    }
    let ms = ctl.get("guide_double_press_ms");
    if let Some(v) = ms {
        if !v
            .as_integer()
            .is_some_and(|n| n == 0 || (80..=1000).contains(&n))
        {
            out.push(format!(
                "controller.guide_double_press_ms: {v} must be 0 (off) or 80..=1000 ms"
            ));
        }
    }
    let double_on = ms.and_then(Value::as_integer) != Some(0);
    let double = ctl.get("guide_double_press_action");
    if let Some(v) = double.filter(|_| double_on) {
        if !v.as_str().is_some_and(|a| resolved.contains(a)) {
            out.push(format!("controller.guide_double_press_action: {v} is not a known action (mios-inputd runs only an action it resolves to a command: a key of [keybindings.global.action_argv] or one it derives; a planned action or a bare verb of another namespace does not load)"));
        }
    }
    // Holding Guide alone is off when the key is absent, empty or "none", as in mios-inputd's config.rs.
    let hold = ctl.get("guide_hold_action").and_then(Value::as_str);
    if let Some(v) = ctl.get("guide_hold_action") {
        if !v
            .as_str()
            .is_some_and(|a| matches!(a, "" | "none") || resolved.contains(a))
        {
            out.push(format!("controller.guide_hold_action: {v} is not a known action (mios-inputd runs only an action it resolves to a command; \"none\" turns it off)"));
        }
    }
    let nav = ctl
        .get("nav")
        .and_then(Value::as_table)
        .filter(|n| n.get("enabled").and_then(Value::as_bool) != Some(false));
    let desktop_name = nav
        .and_then(|n| n.get("contexts"))
        .and_then(|c| c.get("desktop-2d"))
        .and_then(Value::as_str)
        .unwrap_or("desktop");
    let mut sink = Vec::new();
    let desktop = nav
        .filter(|n| n.contains_key(desktop_name))
        .and_then(|n| resolve_profile(n, desktop_name, &mut sink));
    if let (Some(map), Some(dock)) = (&desktop, dock) {
        let tap = map.get("BTN_MODE").and_then(Value::as_str);
        if tap != Some(dock) {
            out.push(format!(
                "controller.nav.{desktop_name}.BTN_MODE: the Guide single tap on the desktop must be the Dock action {dock:?} (row {DOCK_ROW}), not {}",
                tap.map_or("unmapped".to_string(), |t| format!("{t:?}"))
            ));
            vendor_rule.extend(out.last().cloned());
        }
    }
    let claims_from = out.len();
    let system = ctl.get("system_layer").and_then(Value::as_table);
    let room = ctl.get("room").and_then(Value::as_table).map(|t| {
        t.iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<BTreeMap<_, _>>()
    });
    for (tag, token, action) in &audit.claims {
        let wrong = |what: &str, runs: Option<&str>| {
            format!(
                "{tag}: controller {token:?} but {what} runs {}, not {action}",
                runs.map_or("nothing".to_string(), |r| format!("{r:?}"))
            )
        };
        if let Some(key) = token.strip_prefix("guide:") {
            match key {
                "tap" => {
                    let Some(map) = &desktop else { continue };
                    let runs = map.get("BTN_MODE").and_then(Value::as_str);
                    if runs != Some(action.as_str()) {
                        out.push(wrong(
                            &format!("the Guide tap (controller.nav.{desktop_name}.BTN_MODE)"),
                            runs,
                        ));
                    }
                }
                "double" => {
                    let runs = double.and_then(Value::as_str).filter(|_| double_on);
                    if runs != Some(action.as_str()) {
                        out.push(wrong(
                            "the Guide double tap (controller.guide_double_press_action)",
                            runs,
                        ));
                    }
                }
                "hold" => {
                    let runs = hold.filter(|a| !matches!(*a, "" | "none"));
                    if runs != Some(action.as_str()) {
                        out.push(wrong(
                            "holding Guide alone (controller.guide_hold_action)",
                            runs,
                        ));
                    }
                }
                key => {
                    let Some(system) = system else { continue };
                    let code = mios_resolver::keybindings::system_layer_code(key).ok();
                    let runs = system
                        .iter()
                        .find(|(k, _)| {
                            mios_resolver::keybindings::system_layer_code(k).ok() == code
                        })
                        .and_then(|(_, v)| v.as_str());
                    if runs != Some(action.as_str()) {
                        out.push(wrong(
                            &format!("Guide+{key} (controller.system_layer)"),
                            runs,
                        ));
                    }
                }
            }
            continue;
        }
        // A single button at an edge is a nav value on the desktop or in the room; a button chord is one of the
        // contract chords (capture toggle, zoom, override), which carry no action to compare.
        let (button, hold) = match token.rsplit_once(':') {
            Some((b, edge)) => (b, edge == "hold"),
            None => (token.as_str(), false),
        };
        if button.contains('+') {
            continue;
        }
        let maps: Vec<&BTreeMap<String, Value>> = desktop.iter().chain(room.iter()).collect();
        if maps.is_empty() {
            continue;
        }
        if !maps
            .iter()
            .any(|m| nav_edge(m, button, hold) == Some(action.as_str()))
        {
            out.push(wrong(
                &format!("{button} on the desktop (controller.nav.{desktop_name}) and in the room"),
                maps.iter().find_map(|m| nav_edge(m, button, hold)),
            ));
        }
    }
    // console.native must agree with the one table mios-inputd translates a desktop action through on a VT.
    let console_actions = nav
        .and_then(|n| n.get("console_actions"))
        .and_then(Value::as_table);
    for (tag, action, native) in &audit.natives {
        let record = console_actions
            .into_iter()
            .flatten()
            .find_map(|(label, r)| {
                (r.get("action").and_then(Value::as_str) == Some(action.as_str()))
                    .then(|| (label, r.get("native").and_then(Value::as_str).unwrap_or("")))
            });
        if let Some((label, theirs)) = record {
            if theirs != native {
                out.push(format!("{tag}: console.native {native:?} but controller.nav.console_actions.{label} projects {action} as {theirs:?}"));
            }
        }
    }
    column_claims.extend(out[claims_from..].iter().cloned());
}

/// [desktop.hyprland].launcher_keys and [desktop.hyprland.hypr3d].toggle_key are the pre-registry spellings of the
/// Dock and 3D-mode chords. The vendor SSOT no longer sets them, but render-hyprland still binds what a host or user
/// tier puts there. Beside a registry row that is a second source: the row, the keymap overlay and mios-controls
/// would not show the chord, and removing it from the row would not unbind it. So a chord of either key that its row
/// (`chord`, `also`) does not declare is a finding. An array without the row binds the key alone: nothing to compare.
fn legacy_key_findings(ssot: &Value, bound: &[Bound]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(h) = ssot.get("desktop").and_then(|d| d.get("hyprland")) else {
        return out;
    };
    let declared = |row: &str| -> Option<BTreeSet<Vec<String>>> {
        let also = format!("{row}#also");
        let own: BTreeSet<Vec<String>> = bound
            .iter()
            .filter(|b| {
                b.source == "keybindings.global" && (b.id == row || b.id.starts_with(&also))
            })
            .map(|b| b.steps.clone())
            .collect();
        bound
            .iter()
            .any(|b| b.source == "keybindings.global" && b.id == row)
            .then_some(own)
    };
    let mut check = |path: &str, raw: String, row: &str| {
        let (Some(own), Ok(steps)) = (declared(row), normalize_chord(&raw, false)) else {
            return;
        };
        if !own.contains(&steps) {
            out.push(format!(
                "{path}: {raw:?} binds {} for the {row} row, which does not declare it (chord, also): add it to the row, or remove it here ([[keybindings.global.bindings]] is the registry; this key is its pre-registry spelling)",
                steps.join(" ")
            ));
        }
    };
    let main = h
        .get("main_modifier")
        .and_then(Value::as_str)
        .unwrap_or("SUPER");
    for k in str_list(h.get("launcher_keys")) {
        check(
            "desktop.hyprland.launcher_keys",
            format!("{main} + {k}"),
            DOCK_ROW,
        );
    }
    if let Some(k) = h
        .get("hypr3d")
        .filter(|p| p.get("enabled").and_then(Value::as_bool) == Some(true))
        .and_then(|p| p.get("toggle_key"))
        .and_then(Value::as_str)
    {
        check("desktop.hyprland.hypr3d.toggle_key", k.to_owned(), ROOM_ROW);
    }
    out
}

pub fn analyze(ssot: &Value, lua: Option<&str>) -> Result<Analysis, String> {
    let global = ssot
        .get("keybindings")
        .and_then(|k| k.get("global"))
        .and_then(Value::as_table)
        .ok_or("mios.toml declares no [keybindings.global] table")?;
    let bypass_mod = global
        .get("bypass_mod")
        .and_then(Value::as_str)
        .ok_or("[keybindings.global].bypass_mod is missing")?;
    let bypass_mod_norm =
        normalize_step(&format!("{bypass_mod}+x")).map_err(|e| format!("bypass_mod: {e}"))?;
    let bypass_prefix = bypass_mod_norm.trim_end_matches("+x").to_string();
    let namespaces: BTreeSet<String> = str_list(global.get("action_namespaces"))
        .into_iter()
        .collect();
    if namespaces.is_empty() {
        return Err("[keybindings.global].action_namespaces is empty".into());
    }
    let planned: BTreeSet<String> = str_list(global.get("planned_actions"))
        .into_iter()
        .collect();
    let native = global.get("native_actions").and_then(Value::as_table);
    let implemented: BTreeSet<String> = global
        .get("action_argv")
        .and_then(Value::as_table)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default();
    let mut findings_pre: Vec<String> = Vec::new();
    for (action, backend) in native.into_iter().flatten() {
        if action != "mios:vm-command-modifier"
            || backend.as_str() != Some("hyprland")
            || planned.contains(action)
            || implemented.contains(action)
        {
            findings_pre.push(format!(
                "unsupported or conflicting native action realizer: {action}"
            ));
        }
    }
    for (a, v) in global
        .get("action_argv")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
    {
        let ok = v.as_array().is_some_and(|x| {
            !x.is_empty() && x.iter().all(|e| e.as_str().is_some_and(|s| !s.is_empty()))
        });
        if !ok {
            findings_pre.push(format!(
                "action_argv[{a}] must be a non-empty array of non-empty strings"
            ));
        }
        if planned.contains(a) {
            findings_pre.push(format!(
                "action {a} is both implemented (action_argv) and planned"
            ));
        }
    }
    let reserved: Vec<(String, Vec<String>)> = str_list(global.get("reserved_terminal"))
        .into_iter()
        .map(|c| normalize_chord(&c, true).map(|s| (c, s)))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("reserved_terminal: {e}"))?;

    let mut findings = findings_pre;
    findings.extend(tmux_root_findings(ssot, &reserved));
    let mut bound: Vec<Bound> = Vec::new();
    let mut ids = BTreeSet::new();
    let mut realized: Vec<(String, Vec<String>, String)> = Vec::new();
    // Tier-2 (VM) rows are bound by the projection's own VM handles, not by a literal or a dispatch handle.
    let mut vm_realized: BTreeSet<String> = BTreeSet::new();
    let mut devices = DeviceAudit::default();
    let mut dock: Option<String> = None;
    let kb_str = |path: &[&str]| {
        path.iter()
            .try_fold(ssot.get("keybindings")?, |v, k| v.get(k))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let tmux_taken: Vec<(String, String)> = [
        (
            "the tmux prefix ([keybindings].tmux_prefix)",
            kb_str(&["tmux_prefix"]),
        ),
        (
            "the agent accept chord ([keybindings.agent].accept_chord)",
            kb_str(&["agent", "accept_chord"]),
        ),
    ]
    .into_iter()
    .filter_map(|(what, key)| key.map(|k| (what.to_string(), k)))
    .collect();

    let entries = global.get("bindings").and_then(Value::as_array).ok_or(
        "[keybindings.global].bindings is not an array of tables, so no binding was audited",
    )?;
    for (i, e) in entries.iter().enumerate() {
        let id = e
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let tag = if id.is_empty() {
            format!("keybindings.global.bindings[{i}]")
        } else {
            id.clone()
        };
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            findings.push(format!("{tag}: id must be non-empty [a-z0-9-]"));
        }
        if !ids.insert(id.clone()) && !id.is_empty() {
            findings.push(format!("{tag}: duplicate binding id"));
        }
        match e.get("tier").and_then(Value::as_integer) {
            Some(1..=4) => {}
            _ => findings.push(format!("{tag}: tier must be an integer 1..=4")),
        }
        let action = e.get("action").and_then(Value::as_str).unwrap_or("");
        match action.split_once(':') {
            Some((ns, verb)) if !verb.is_empty() && namespaces.contains(ns) => {
                // rule 7: quickshell:/mios: actions are dispatched by a handler we ship; they must be implemented
                // (action_argv) or explicitly planned, so an unfinished action is visible instead of silently inert
                if (ns == "quickshell" || ns == "mios") && !implemented.contains(action) && !planned.contains(action) && !native.is_some_and(|n|n.contains_key(action)) {
                    findings.push(format!("{tag}: action {action:?} is neither in [keybindings.global.action_argv] nor planned_actions"));
                }
            }
            _ => findings.push(format!("{tag}: action {action:?} must be <namespace>:<verb> with a namespace in action_namespaces")),
        }
        let contexts: BTreeSet<String> = match e.get("contexts") {
            Some(v) => str_list(Some(v)).into_iter().collect(),
            None => all_contexts(),
        };
        for c in &contexts {
            if !CONTEXTS.contains(&c.as_str()) {
                findings.push(format!("{tag}: unknown context {c:?}"));
            }
        }
        if contexts.contains(CONSOLE) && !console_capable(action) {
            findings.push(format!("{tag}: action {action:?} cannot run on the console (no compositor); use key:, tmux: or mios:graphical-vt"));
        }
        let passthrough: BTreeSet<String> = str_list(e.get("passthrough")).into_iter().collect();
        let effective: BTreeSet<String> = contexts.difference(&passthrough).cloned().collect();
        let scope = e.get("scope").and_then(Value::as_str).unwrap_or("host");
        let realized_by = e.get("realized_by").and_then(Value::as_str).unwrap_or("");
        device_columns(
            e,
            &RowScope {
                tag: &tag,
                id: &id,
                action,
                host: scope != "app",
                realized_by: !realized_by.is_empty(),
                contexts: &contexts,
                bypass_prefix: &bypass_prefix,
                namespaces: &namespaces,
                reserved: &reserved,
                tmux_taken: &tmux_taken,
            },
            &mut findings,
            &mut devices,
        );
        if id == DOCK_ROW {
            dock = Some(action.to_string());
        }
        let chord_raw = e.get("chord").and_then(Value::as_str).unwrap_or("");
        let steps = match normalize_chord(chord_raw, true) {
            Ok(s) => s,
            Err(err) => {
                findings.push(format!("{tag}: chord {chord_raw:?}: {err}"));
                continue;
            }
        };
        // rule 9: trigger = "release" marks a modifier-only chord (its key is one of its own modifier keys); the
        // generator binds every modifier key of the set as a release handle
        match e.get("trigger").and_then(Value::as_str) {
            None | Some("press") => {}
            Some("release") => {
                let (mods, leaf) = steps[0].rsplit_once('+').unwrap_or(("", steps[0].as_str()));
                let own = mods.split('+').any(|m| match m {
                    "SUPER" => leaf.starts_with("super_"),
                    "CTRL" => leaf.starts_with("control_"),
                    "ALT" => leaf.starts_with("alt_"),
                    "SHIFT" => leaf.starts_with("shift_"),
                    _ => false,
                });
                if steps.len() != 1
                    || !own
                    || !matches!(&leaf[leaf.len().saturating_sub(2)..], "_l" | "_r")
                {
                    findings.push(format!("{tag}: trigger = \"release\" needs a modifier-only chord whose key is one of its own modifier keys, not {}", steps.join(" ")));
                }
            }
            Some(other) => {
                findings.push(format!("{tag}: trigger {other:?} must be press or release"))
            }
        }
        // rules 2 and 3: vm-passthrough takes only bypass_mod chords; reserved terminal chords stay with the terminal
        findings.extend(host_chord_findings(
            &tag,
            &steps,
            scope,
            &effective,
            &bypass_prefix,
            &reserved,
        ));
        // `also`: more keyboard chords of the same action, under the same rules as `chord`
        let mut also: Vec<Vec<String>> = Vec::new();
        match e.get("also") {
            None => {}
            Some(Value::Array(a)) if a.iter().all(Value::is_str) => {
                for raw in a.iter().filter_map(Value::as_str) {
                    match normalize_chord(raw, true) {
                        Ok(s) => {
                            findings.extend(host_chord_findings(
                                &tag,
                                &s,
                                scope,
                                &effective,
                                &bypass_prefix,
                                &reserved,
                            ));
                            also.push(s);
                        }
                        Err(err) => findings.push(format!("{tag}: also {raw:?}: {err}")),
                    }
                }
            }
            Some(_) => findings.push(format!("{tag}: also must be a list of chords")),
        }
        if let Some(by) = e.get("bypass").and_then(Value::as_str) {
            match normalize_chord(by, true) {
                Ok(bs) => {
                    if !bs[0].starts_with(&bypass_prefix) {
                        findings.push(format!(
                            "{tag}: bypass {by:?} must use bypass_mod {bypass_prefix}"
                        ));
                    }
                    bound.push(Bound {
                        source: "keybindings.global".into(),
                        id: format!("{id}#bypass"),
                        steps: bs,
                        contexts: all_contexts(),
                        legacy: false,
                        realized: false,
                        runs: None,
                    });
                }
                Err(err) => findings.push(format!("{tag}: bypass {by:?}: {err}")),
            }
        }
        if scope != "app" {
            if !realized_by.is_empty() && realized_by != "hyprland" {
                findings.push(format!(
                    "{tag}: realized_by {realized_by:?} is not a known realizer (hyprland)"
                ));
            }
            if !realized_by.is_empty() {
                realized.push((tag.clone(), steps.clone(), action.to_string()));
                if e.get("tier").and_then(Value::as_integer) == Some(2) {
                    vm_realized.insert(tag.clone());
                }
            }
            for (n, s) in also.into_iter().enumerate() {
                if !realized_by.is_empty() {
                    realized.push((
                        format!("{tag}#also{}", n + 1),
                        s.clone(),
                        action.to_string(),
                    ));
                }
                bound.push(Bound {
                    source: "keybindings.global".into(),
                    id: format!("{id}#also{}", n + 1),
                    steps: s,
                    contexts: effective.clone(),
                    legacy: false,
                    realized: !realized_by.is_empty(),
                    runs: None,
                });
            }
            bound.push(Bound {
                source: "keybindings.global".into(),
                id: id.clone(),
                steps,
                contexts: effective,
                legacy: false,
                realized: !realized_by.is_empty(),
                runs: None,
            });
        }
    }
    // Device chords join the same collision pass; a realized row's mouse chord must exist in the compositor too.
    bound.append(&mut devices.bound);
    realized.append(&mut devices.realized);
    // Two rows on one tmux root key: the later bind-key silently replaces the earlier one.
    for (i, (steps, key, tag)) in devices.tmux_keys.iter().enumerate() {
        if let Some((_, _, first)) = devices.tmux_keys[..i].iter().find(|(s, _, _)| s == steps) {
            findings.push(format!(
                "collision console.tmux {key}: {first} vs {tag} in the tmux root table"
            ));
        }
    }
    findings.extend(gesture_findings(&devices.gestures, lua));
    let (mut vendor_rule, mut column_claims) = (Vec::new(), Vec::new());
    guide_and_claims_audit(
        ssot,
        &inputd_resolved_actions(ssot, &implemented),
        dock.as_deref(),
        &devices,
        &mut findings,
        &mut vendor_rule,
        &mut column_claims,
    );
    findings.extend(legacy_key_findings(ssot, &bound));

    // [[keybindings.actions]]: the launcher table is a second chord source (desktop_modifier + key, bound by the
    // compositor projection). Its chords join the audit from the SSOT itself, so a registry row cannot take one.
    if let Some(kb) = ssot.get("keybindings") {
        if let (Some(modifier), Some(actions)) = (
            kb.get("desktop_modifier").and_then(Value::as_str),
            kb.get("actions").and_then(Value::as_array),
        ) {
            let modifier = modifier.split_whitespace().collect::<Vec<_>>().join("+");
            for (i, a) in actions.iter().enumerate() {
                let Some(key) = a.get("key").and_then(Value::as_str) else {
                    continue;
                };
                let name = a
                    .get("id")
                    .and_then(Value::as_str)
                    .map_or(format!("keybindings.actions[{i}]"), |id| {
                        format!("keybindings.actions:{id}")
                    });
                match normalize_chord(&format!("{modifier}+{key}"), false) {
                    Ok(steps) => bound.push(Bound {
                        source: "keybindings.actions".into(),
                        id: name,
                        steps,
                        contexts: all_contexts(),
                        legacy: true,
                        realized: false,
                        runs: a
                            .get("desktop_command")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    }),
                    Err(err) => {
                        findings.push(format!("{name}: desktop chord {modifier}+{key}: {err}"))
                    }
                }
            }
        }
    }

    // legacy compositor tables: bound in every context the compositor serves; they are the effective Tier 1 today
    let mut tables = Vec::new();
    if let Some(d) = ssot.get("desktop") {
        legacy_tables(d, "desktop".into(), &mut tables);
    }
    let mut legacy_count = 0;
    for (path, arr) in tables {
        for (i, e) in arr.iter().enumerate() {
            let Some(k) = e.get("key").and_then(Value::as_str) else {
                continue;
            };
            let label = e.get("label").and_then(Value::as_str).unwrap_or("");
            match normalize_chord(k, false) {
                Ok(steps) => {
                    legacy_count += 1;
                    bound.push(Bound {
                        source: path.clone(),
                        id: if label.is_empty() {
                            format!("{path}[{i}]")
                        } else {
                            format!("{path}:{label}")
                        },
                        steps,
                        contexts: all_contexts(),
                        legacy: true,
                        realized: false,
                        runs: entry_runs(ssot, &path, e),
                    });
                }
                Err(err) => findings.push(format!("{path}[{i}]: key {k:?}: {err}")),
            }
        }
    }

    // [desktop.hyprland.hypr3d].toggle_key is a compositor bind of its own (render-hyprland binds it, rejecting a
    // chord another table holds), not a `bindings` table: audit it like one so the gate and the generator agree.
    if let Some(h3d) = ssot
        .get("desktop")
        .and_then(|d| d.get("hyprland"))
        .and_then(|h| h.get("hypr3d"))
        .filter(|p| p.get("enabled").and_then(Value::as_bool) == Some(true))
    {
        if let Some(k) = h3d.get("toggle_key").and_then(Value::as_str) {
            match normalize_chord(k, false) {
                Ok(steps) => {
                    legacy_count += 1;
                    bound.push(Bound {
                        source: "desktop.hyprland.hypr3d".into(),
                        id: "desktop.hyprland.hypr3d.toggle_key".into(),
                        steps,
                        contexts: all_contexts(),
                        legacy: true,
                        realized: false,
                        runs: Some(HYPR3D_TOGGLE_COMMAND.into()),
                    });
                }
                Err(err) => {
                    findings.push(format!("desktop.hyprland.hypr3d.toggle_key {k:?}: {err}"))
                }
            }
        }
    }

    // A realized_by row whose chord a compositor-table entry holds must be realized BY that entry (it runs the row's
    // action). Otherwise the row is shadowed or dead and the realized-row exemption below would hide it.
    for (tag, steps, action) in &realized {
        let owners: Vec<&Bound> = bound
            .iter()
            .filter(|b| b.legacy && b.source != "hyprland.lua" && &b.steps == steps)
            .collect();
        if !owners.is_empty()
            && !owners.iter().any(|b| {
                b.runs
                    .as_deref()
                    .is_some_and(|r| runs_action(ssot, action, r))
            })
        {
            findings.push(format!(
                "{tag}: realized_by hyprland on {} but that chord is {} in the compositor tables, which does not run {action}",
                steps.join(" "),
                owners.iter().map(|b| b.id.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
    }

    let (lua_chords, lua_dynamic) = lua.map(lua_binds).unwrap_or_default();
    let mut lua_count = 0;
    for c in &lua_chords {
        match normalize_chord(c, false) {
            Ok(steps) => {
                lua_count += 1;
                bound.push(Bound {
                    source: "hyprland.lua".into(),
                    id: format!("hl.bind({c})"),
                    steps,
                    contexts: all_contexts(),
                    legacy: true,
                    realized: false,
                    runs: None,
                });
            }
            Err(err) => findings.push(format!("hyprland.lua: hl.bind({c:?}): {err}")),
        }
    }

    // a declared binding that claims the compositor realizes it must exist in the compositor tables
    for (tag, steps, _) in &realized {
        let found = bound
            .iter()
            .any(|b| b.source == "hyprland.lua" && &b.steps == steps);
        if !found {
            findings.push(format!(
                "{tag}: realized_by hyprland but no compositor binding for {} exists",
                steps.join(" ")
            ));
        }
    }

    // ...and every bind the session holds on its chord must BE its realization: a literal that runs the row's action
    // exactly (the shared rule) or the projection's dispatch handle for it. A literal from any other table (the
    // terminal and launcher keys, [keybindings.actions]) that runs something else leaves the row dead.
    if let Some(lua) = lua {
        let binds: Vec<(Vec<String>, String)> = lua_bind_dispatchers(lua)
            .into_iter()
            .filter_map(|(c, d)| normalize_chord(&c, false).ok().map(|s| (s, d)))
            .collect();
        for (tag, steps, action) in &realized {
            if vm_realized.contains(tag) {
                continue;
            }
            let own = mios_resolver::keybindings::dispatch_command(action);
            let foreign: Vec<&str> = binds
                .iter()
                .filter(|(s, _)| s == steps)
                .map(|(_, d)| d.as_str())
                .filter(|d| {
                    !mios_resolver::keybindings::lua_dispatcher_realizes(ssot, action, d)
                        && mios_resolver::keybindings::lua_exec_command(d).as_deref()
                            != Some(own.as_str())
                })
                .collect();
            if !foreign.is_empty() {
                findings.push(format!(
                    "{tag}: realized_by hyprland on {} but hyprland.lua binds that chord to {}, which does not run {action}",
                    steps.join(" "),
                    foreign.join(" and ")
                ));
            }
        }
    }

    // rules 5/6/8: same chord (or a strict multi-step prefix) in intersecting contexts. The same physical
    // bind appears in the SSOT table AND in the generated Lua; those two are one binding, not a collision.
    let mut seen: BTreeMap<(String, String), ()> = BTreeMap::new();
    for i in 0..bound.len() {
        for j in (i + 1)..bound.len() {
            let (a, b) = (&bound[i], &bound[j]);
            let same_physical = a.steps == b.steps
                && ((a.legacy
                    && b.legacy
                    && ((a.source == "hyprland.lua") != (b.source == "hyprland.lua")))
                    || (a.realized && b.legacy)
                    || (b.realized && a.legacy));
            if same_physical {
                continue;
            }
            let shared: Vec<&String> = a.contexts.intersection(&b.contexts).collect();
            if shared.is_empty() {
                continue;
            }
            let same = a.steps == b.steps;
            let prefix = steps_prefix(&a.steps, &b.steps) || steps_prefix(&b.steps, &a.steps);
            if !(same || prefix) {
                continue;
            }
            let key = (a.id.clone(), b.id.clone());
            if seen.insert(key, ()).is_some() {
                continue;
            }
            findings.push(format!(
                "{} chord {} / {}: {} [{}] vs {} [{}] in {}",
                if same {
                    "collision"
                } else {
                    "prefix-collision"
                },
                a.steps.join(" "),
                b.steps.join(" "),
                a.id,
                a.source,
                b.id,
                b.source,
                shared
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
    }

    findings.extend(controller_audit(
        ssot,
        &namespaces,
        &implemented,
        &planned,
        native,
    ));

    Ok(Analysis {
        findings,
        vendor_rule,
        column_claims,
        bindings: entries.len(),
        legacy: legacy_count,
        lua_literal: lua_count,
        lua_dynamic,
    })
}

fn console_capable(action: &str) -> bool {
    action == "none"
        || action == CURSOR
        || CONSOLE_ACTIONS.contains(&action)
        || action
            .split_once(':')
            .is_some_and(|(ns, _)| CONSOLE_NAMESPACES.contains(&ns))
}

/// Pseudo-inputs of the controller grammar besides the evdev buttons: stick directions and the toggle chord.
const PSEUDO_INPUTS: &[&str] = &[
    "LS_UP",
    "LS_DOWN",
    "LS_LEFT",
    "LS_RIGHT",
    "RS_UP",
    "RS_DOWN",
    "RS_LEFT",
    "RS_RIGHT",
    "TOGGLE_CHORD",
];
/// Every input a nav profile of an uncaptured compositor context must map (to an action or "none").
const NAV_REQUIRED: &[&str] = &[
    "BTN_SOUTH",
    "BTN_EAST",
    "BTN_WEST",
    "BTN_DPAD_UP",
    "BTN_DPAD_DOWN",
    "BTN_DPAD_LEFT",
    "BTN_DPAD_RIGHT",
    "LS_UP",
    "LS_DOWN",
    "LS_LEFT",
    "LS_RIGHT",
    "RS_UP",
    "RS_DOWN",
    "RS_LEFT",
    "RS_RIGHT",
    "BTN_TL2",
    "BTN_TR2",
    "BTN_SELECT",
    "BTN_MODE",
    "BTN_THUMBL",
    "BTN_THUMBR",
];
/// Owned by the capture contract or the room on a compositor (North capture, bumpers ShaderGlass, Start cursor mode,
/// the toggle chord); a console profile maps them too, because no compositor runs there.
const CONTRACT_INPUTS: &[&str] = &["BTN_NORTH", "BTN_TL", "BTN_TR", "BTN_START", "TOGGLE_CHORD"];
/// The uncaptured contexts MiOS owns outside the room (mios-inputd nav.rs, keybinds.md section 2). `game` and
/// `vm-passthrough` are class contexts that scope keyboard passthrough only: no window class captures the controller,
/// so an uncaptured game or VM window follows a nav profile like any window until North captures it. `app-capture`
/// (captured: the controller belongs to the app) and `desktop-3d` (the room has its own map) never take one.
const NAV_CONTEXTS: &[&str] = &[
    "shell",
    "desktop-2d",
    "terminal",
    "game",
    "vm-passthrough",
    "console",
];
/// Settings of [keybindings.global.controller.nav] that are not profiles (mios-inputd nav.rs RESERVED).
const NAV_SETTINGS: &[&str] = &[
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
/// The base contexts a foreground app may refine (mios-inputd nav.rs APP_CONTEXTS).
const APP_CONTEXTS: &[&str] = &["terminal", "console"];
const APP_KEYS: &[&str] = &[
    "exe",
    "user_exe",
    "camera",
    "contexts",
    "repeat",
    "start_action",
];
/// What an app's own pause may be: mios-inputd sends it over the app's private socket (nav.rs parse_app).
const START_ACTIONS: [&str; 3] = ["key:o", "key:F1", "key:p"];
/// An app's exe: absolute, no empty, `.` or `..` component (mios-inputd nav.rs exe_path_ok).
fn app_path_ok(p: &str) -> bool {
    p.len() <= 4096
        && !p.chars().any(char::is_control)
        && p.strip_prefix('/').is_some_and(|rest| {
            rest.split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
        })
}
/// `[delay_ms, rate_ms]` within the bounds mios-inputd accepts (50..=5000, 16..=5000).
fn repeat_ok(v: &Value) -> bool {
    v.as_array().is_some_and(|a| {
        a.len() == 2
            && a[0].as_integer().is_some_and(|d| (50..=5000).contains(&d))
            && a[1].as_integer().is_some_and(|r| (16..=5000).contains(&r))
    })
}
/// Cursor mode (mios-inputd nav.rs CURSOR): a button toggles it. On the console the sticks drive the gpm pointer and
/// the triggers select, so it is the one pointer: action a VT profile may use; no other pointer: action reaches a VT.
const CURSOR: &str = "pointer:cursor";
const TMUX_VERBS: &[&str] = &[
    "focus",
    "page-up",
    "page-down",
    "session-prev",
    "session-next",
    "menu",
    "keymap",
    "key",
    "desktop",
];
const TMUX_DESKTOP_ACTIONS: &[&str] = &[
    "center",
    "maximize",
    "restore",
    "float",
    "tile",
    "toggle-float",
    "new",
    "monitor",
    "minimize",
    "close",
    "context",
    "snap-left",
    "snap-right",
    "snap-top",
    "snap-bottom",
];

fn input_known(name: &str) -> bool {
    PSEUDO_INPUTS.contains(&name) || mios_resolver::keybindings::button_code(name).is_ok()
}

/// The analog wheel verbs of `pointer:` (mios-inputd nav.rs validate_value); `pointer:cursor` is the button toggle.
const POINTER_WHEEL: &[&str] = &["wheel-up", "wheel-down", "hwheel-left", "hwheel-right"];

/// What one nav profile input may carry beyond the action grammar, as mios-inputd's profile parser enforces it (a
/// violation there refuses the whole controller config, or drops an app layer): the wheel only on a stick, and a
/// [tap, hold] pair never on Guide (its hold is the system layer), a stick direction, the toggle chord, or with an
/// analog pointer: action.
fn nav_value_shape(tag: &str, input: &str, v: &Value, out: &mut Vec<String>) {
    let stick = input.starts_with("LS_") || input.starts_with("RS_");
    let (actions, tap_hold): (Vec<&str>, bool) = match v {
        Value::String(a) => (vec![a.as_str()], false),
        Value::Array(a) if a.len() == 2 && a.iter().all(Value::is_str) => {
            (a.iter().filter_map(Value::as_str).collect(), true)
        }
        _ => return,
    };
    for a in &actions {
        let Some(verb) = a.strip_prefix("pointer:").filter(|_| *a != CURSOR) else {
            continue;
        };
        if !POINTER_WHEEL.contains(&verb) {
            out.push(format!(
                "{tag}: unknown pointer verb {verb:?} ({}, cursor)",
                POINTER_WHEEL.join(", ")
            ));
        } else if !stick {
            out.push(format!(
                "{tag}: pointer: is the analog wheel; only LS_*/RS_* can drive it"
            ));
        }
        if tap_hold {
            out.push(format!(
                "{tag}: pointer: is analog and cannot be a tap or hold"
            ));
        }
    }
    if tap_hold {
        if input == "BTN_MODE" {
            out.push(format!(
                "{tag}: Guide hold is the system layer modifier; BTN_MODE takes one tap action"
            ));
        }
        if stick {
            out.push(format!(
                "{tag}: a stick direction takes one action (a flick has no hold)"
            ));
        }
        if input == "TOGGLE_CHORD" {
            out.push(format!(
                "{tag}: the toggle chord takes one action (its hold is the capture release)"
            ));
        }
    }
}

/// Start's host cursor toggle (cursor mode) in a nav profile.
const START_CURSOR: &str = "pointer:cursor";

/// Every profile the base `context` selects ([nav.contexts]) maps Start to the host cursor toggle. An app profile may
/// keep that shared toggle there; anywhere else Start inside a verified app is its own pause/options key.
fn base_start_is_cursor(nav: &toml::Table, context: &str) -> bool {
    let Some(p) = nav
        .get("contexts")
        .and_then(Value::as_table)
        .and_then(|c| c.get(context))
        .and_then(Value::as_str)
    else {
        return false;
    };
    let names: Vec<String> = if nav.contains_key(p) {
        vec![p.to_string()]
    } else {
        vec![format!("{p}_tmux"), format!("{p}_plain")]
    };
    names.iter().all(|n| {
        let mut sink = Vec::new();
        resolve_profile(nav, n, &mut sink)
            .is_some_and(|m| m.get("BTN_START").and_then(Value::as_str) == Some(START_CURSOR))
    })
}

/// Resolve a nav profile through `inherits` (once, no cycles).
fn resolve_profile(
    nav: &toml::Table,
    name: &str,
    out: &mut Vec<String>,
) -> Option<BTreeMap<String, Value>> {
    let mut chain = Vec::new();
    let mut cur = name.to_string();
    loop {
        if chain.contains(&cur) {
            out.push(format!(
                "controller.nav.{name}: inherits cycle {}",
                chain.join(" -> ")
            ));
            return None;
        }
        let Some(t) = nav.get(&cur).and_then(Value::as_table) else {
            out.push(format!(
                "controller.nav.{name}: profile {cur:?} does not exist"
            ));
            return None;
        };
        chain.push(cur.clone());
        match t.get("inherits") {
            None => break,
            Some(Value::String(p)) => cur = p.clone(),
            Some(_) => {
                out.push(format!(
                    "controller.nav.{cur}: inherits must be a profile name"
                ));
                return None;
            }
        }
    }
    let mut merged = BTreeMap::new();
    for p in chain.iter().rev() {
        for (k, v) in nav[p].as_table().into_iter().flatten() {
            if k != "inherits" {
                merged.insert(k.clone(), v.clone()); // arrays replace atomically
            }
        }
    }
    Some(merged)
}

/// Every input of every MiOS-owned context resolves to an action or "none", values follow the
/// grammar, console rows use console-capable namespaces only, and the contract chords do not overlap.
pub fn controller_audit(
    ssot: &Value,
    namespaces: &BTreeSet<String>,
    implemented: &BTreeSet<String>,
    planned: &BTreeSet<String>,
    native: Option<&toml::Table>,
) -> Vec<String> {
    let mut out = Vec::new();
    let ctl = ssot
        .get("keybindings")
        .and_then(|k| k.get("global"))
        .and_then(|g| g.get("controller"));
    let Some(ctl) = ctl.and_then(Value::as_table) else {
        return out;
    };
    teleport_audit(ctl, &mut out);
    clone_ff_audit(ctl, &mut out);
    let prefix_keys: BTreeSet<String> = ["actions"]
        .iter()
        .filter_map(|k| {
            ssot.get("keybindings")
                .and_then(|kb| kb.get(*k))
                .and_then(Value::as_array)
        })
        .chain(
            ssot.get("keybindings")
                .and_then(|kb| kb.get("tmux"))
                .and_then(|t| t.get("bindings"))
                .and_then(Value::as_array),
        )
        .flatten()
        .filter_map(|r| r.get("key").and_then(Value::as_str).map(str::to_owned))
        .chain(tmux_named_keys(ssot))
        .collect();
    // tmux:menu runs `send-keys -c <client> -K <tmux_prefix> <menu_key>` (the bare `mios-menu` alias cannot be aimed
    // at a client), so it needs the menu key.
    let menu_key = ssot
        .get("keybindings")
        .and_then(|kb| kb.get("tmux"))
        .and_then(|t| t.get("menu_key"))
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty());
    let check_action = |tag: &str, a: &str, console: bool, button: bool, out: &mut Vec<String>| {
        if a.is_empty() {
            out.push(format!(
                "{tag}: \"\" is not a value; use \"none\" to unbind"
            ));
            return;
        }
        if a == "none" {
            return;
        }
        if a == "app" {
            out.push(format!("{tag}: \"app\" is not a nav value (an uncaptured context is MiOS-owned; capture with North)"));
            return;
        }
        match a.split_once(':') {
            Some((ns, verb)) if !verb.is_empty() && namespaces.contains(ns) => {
                if (ns == "quickshell" || ns == "mios") && !implemented.contains(a) && !planned.contains(a)
                    && !native.is_some_and(|n| n.contains_key(a)) && !CONSOLE_ACTIONS.contains(&a)
                {
                    out.push(format!("{tag}: action {a:?} is neither in [keybindings.global.action_argv] nor planned_actions"));
                }
                if ns == "tmux" {
                    let (v, arg) = verb.split_once(' ').unwrap_or((verb, ""));
                    if !TMUX_VERBS.contains(&v) {
                        out.push(format!("{tag}: unknown tmux verb {v:?}"));
                    } else if v == "desktop" && !TMUX_DESKTOP_ACTIONS.contains(&arg) {
                        out.push(format!("{tag}: unsupported tmux desktop action {arg:?}"));
                    } else if v == "menu" && menu_key.is_none() {
                        out.push(format!("{tag}: tmux:menu needs [keybindings.tmux].menu_key (its client-exact route is send-keys -c <client> -K <tmux_prefix> <menu_key>)"));
                    } else if v == "key" && !prefix_keys.contains(arg) {
                        out.push(format!("{tag}: tmux:key {arg:?} is not a prefix key bound in [keybindings.tmux]/[keybindings.actions]"));
                    } else if v == "focus" && !["left", "right", "up", "down"].contains(&arg) {
                        out.push(format!(
                            "{tag}: tmux:focus takes left, right, up or down, not {arg:?}"
                        ));
                    } else if let Some(k) = ["h", "j", "k", "l"]
                        .into_iter()
                        .find(|k| v == "focus" && !prefix_keys.contains(*k))
                    {
                        // mios-inputd validate_tmux: tmux:focus runs select-pane through the h/j/k/l prefix keys.
                        out.push(format!(
                            "{tag}: tmux:focus needs the prefix key {k} (select-pane) bound in [keybindings.tmux]/[keybindings.actions]"
                        ));
                    } else if !["key", "focus", "desktop"].contains(&v) && !arg.trim().is_empty() {
                        out.push(format!("{tag}: tmux:{v} takes no argument"));
                    }
                }
            }
            _ => out.push(format!("{tag}: action {a:?} must be <namespace>:<verb> with a namespace in action_namespaces")),
        }
        if a == CURSOR && !button {
            out.push(format!("{tag}: {CURSOR} toggles cursor mode; only a button can fire it (not a stick direction or the toggle chord)"));
        }
        if console && !console_capable(a) && a != CURSOR {
            out.push(format!("{tag}: action {a:?} cannot run on the console (no compositor); use key:, tmux:, {CURSOR} or mios:graphical-vt"));
        }
    };
    // `input` is the mapped controller input: stick directions and the toggle chord are not buttons.
    let is_button = |input: &str| !PSEUDO_INPUTS.contains(&input);
    let check_value =
        |tag: &str, input: &str, v: &Value, console: bool, out: &mut Vec<String>| match v {
            Value::String(a) => check_action(tag, a, console, is_button(input), out),
            Value::Array(a) if a.len() == 2 && a.iter().all(|x| x.is_str()) => {
                for x in a {
                    check_action(
                        tag,
                        x.as_str().unwrap_or(""),
                        console,
                        is_button(input),
                        out,
                    );
                }
            }
            _ => out.push(format!(
                "{tag}: value must be \"ns:action\", \"none\" or [\"tap\", \"hold\"]"
            )),
        };
    let chord = |v: Option<&Value>| str_list(v).into_iter().collect::<BTreeSet<String>>();
    let toggle_value = ssot
        .get("desktop")
        .and_then(|d| d.get("hyprland"))
        .and_then(|h| h.get("hypr3d"))
        .and_then(|h| h.get("controller"))
        .and_then(|c| c.get("toggle_chord"));
    let toggle = chord(toggle_value);
    let over = chord(ctl.get("mode_override_chord"));
    let guide = ctl
        .get("guide_button")
        .and_then(Value::as_str)
        .unwrap_or("BTN_MODE");
    let physical = |value: &str| mios_resolver::keybindings::button_code(value).ok();
    if let Some(flag) = ctl.get("global_capture_toggle") {
        if flag.as_bool().is_none() {
            out.push("controller.global_capture_toggle: must be a boolean".into());
        }
        if flag.as_bool() == Some(true) {
            let codes = toggle
                .iter()
                .filter_map(|button| physical(button))
                .collect::<BTreeSet<_>>();
            let raw = toggle_value.and_then(Value::as_array);
            if !raw.is_some_and(|buttons| {
                buttons.len() == 2
                    && buttons
                        .iter()
                        .all(|button| button.as_str().and_then(physical).is_some())
            }) || toggle.len() != 2
                || codes.len() != 2
                || physical(guide).is_some_and(|guide| codes.contains(&guide))
            {
                out.push("controller.global_capture_toggle: requires two distinct non-Guide physical toggle_chord buttons".into());
            }
        }
    }
    if let Some(value) = ctl.get("window_zoom_chord") {
        let zoom = str_list(Some(value));
        let codes = zoom
            .iter()
            .filter_map(|button| physical(button))
            .collect::<BTreeSet<_>>();
        if !value
            .as_array()
            .is_some_and(|values| values.len() == zoom.len())
            || (!zoom.is_empty()
                && (zoom.len() != 2
                    || codes.len() != 2
                    || physical(guide).is_some_and(|guide| codes.contains(&guide))))
        {
            out.push("controller.window_zoom_chord: requires two distinct non-Guide physical buttons or an empty array".into());
        }
        if toggle
            .iter()
            .filter_map(|button| physical(button))
            .any(|button| codes.contains(&button))
        {
            out.push(
                "controller.window_zoom_chord: must not overlap the capture toggle_chord".into(),
            );
        }
    }
    let both: Vec<_> = toggle.intersection(&over).cloned().collect();
    if !both.is_empty() {
        out.push(format!(
            "controller: toggle_chord and mode_override_chord share {}",
            both.join(",")
        ));
    }
    if let Some(room) = ssot
        .get("desktop")
        .and_then(|d| d.get("hyprland"))
        .and_then(|h| h.get("hypr3d"))
        .and_then(|h| h.get("controller"))
        .and_then(Value::as_table)
    {
        let mut roles: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in room {
            let Some(b) = v.as_str().filter(|_| k.ends_with("_button")) else {
                continue;
            };
            if !input_known(b) {
                out.push(format!(
                    "hypr3d.controller.{k}: unknown controller button {b}"
                ));
            }
            if k == "cursor_mode_button" {
                continue; // mirrors [keybindings.global.controller].cursor_mode_button
            }
            if let Some(prev) = roles.insert(b.to_string(), k.clone()) {
                out.push(format!("hypr3d.controller: {prev} and {k} both use {b}"));
            }
            if toggle.contains(b) {
                out.push(format!(
                    "hypr3d.controller.{k}: {b} is part of toggle_chord"
                ));
            }
        }
    }
    if let Some(room) = ctl.get("room").and_then(Value::as_table) {
        for (k, v) in room {
            let tag = format!("controller.room.{k}");
            if !input_known(k) {
                out.push(format!("{tag}: unknown controller input {k}"));
            }
            check_value(&tag, k, v, false, &mut out);
        }
    }
    let Some(nav) = ctl.get("nav").and_then(Value::as_table) else {
        return out;
    };
    if nav
        .get("start_options")
        .is_some_and(|value| value.as_bool().is_none())
    {
        out.push("controller.nav.start_options: must be a boolean".into());
    }
    let start_options = nav.get("start_options").and_then(Value::as_bool) == Some(true);
    let contract =
        |input: &str| CONTRACT_INPUTS.contains(&input) && !(start_options && input == "BTN_START");
    let shared_console = nav
        .get("console_actions")
        .and_then(Value::as_table)
        .is_some_and(|table| !table.is_empty());
    if let Some(value) = nav.get("console_actions") {
        if let Some(table) = value.as_table() {
            let mut sources = BTreeSet::new();
            for (label, value) in table {
                let tag = format!("controller.nav.console_actions.{label}");
                if !label.starts_with(|c: char| c.is_ascii_lowercase())
                    || !label.split('_').all(|word| {
                        !word.is_empty()
                            && word
                                .bytes()
                                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    })
                {
                    out.push(format!("{tag}: label must use lowercase snake_case"));
                }
                let Some(record) = value.as_table() else {
                    out.push(format!("{tag}: action/native record required"));
                    continue;
                };
                if record
                    .keys()
                    .any(|key| !["action", "native"].contains(&key.as_str()))
                {
                    out.push(format!("{tag}: only action and native fields are accepted"));
                }
                let (Some(source), Some(action)) = (
                    record.get("action").and_then(Value::as_str),
                    record.get("native").and_then(Value::as_str),
                ) else {
                    out.push(format!("{tag}: action and native strings required"));
                    continue;
                };
                check_action(&format!("{tag}.action"), source, false, true, &mut out);
                check_action(&format!("{tag}.native"), action, true, true, &mut out);
                if source.trim() != source || action.trim() != action || !console_capable(action) {
                    out.push(format!(
                        "{tag}: requires one validated native console projection"
                    ));
                }
                if !sources.insert(source) {
                    out.push(format!("{tag}: duplicate desktop action {source}"));
                }
            }
        } else {
            out.push("controller.nav.console_actions: must be a table".into());
        }
    }
    if nav.get("enabled").and_then(Value::as_bool) == Some(false) {
        return out;
    }
    // mios-inputd nav.rs: an absent threshold is its default (0.6 on, 0.3 off), and a release threshold of 0 is valid.
    let flick = |k: &str, default: f64| match nav.get(k) {
        None => Some(default),
        Some(v) => v.as_float().or_else(|| v.as_integer().map(|i| i as f64)),
    };
    match (flick("flick_on", 0.6), flick("flick_off", 0.3)) {
        (Some(on), Some(off)) => {
            if !(on.is_finite() && off.is_finite() && 0.0 <= off && off < on && on <= 1.0) {
                out.push(format!(
                    "controller.nav: need 0 <= flick_off ({off}) < flick_on ({on}) <= 1 (absent: 0.3 / 0.6)"
                ));
            }
        }
        _ => out.push("controller.nav: flick_on and flick_off must be numbers".into()),
    }
    for (k, v) in nav
        .get("repeat")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
    {
        if !input_known(k) || !repeat_ok(v) {
            out.push(format!(
                "controller.nav.repeat.{k}: needs a known input and [delay_ms, rate_ms], delay 50..=5000 ms, rate 16..=5000 ms"
            ));
        }
        if k.starts_with("RS_") {
            out.push(format!("controller.nav.repeat.{k}: right-stick flicks repeat only inside a camera app ([nav.apps.<name>].repeat)"));
        }
        if k == "TOGGLE_CHORD" {
            out.push(format!(
                "controller.nav.repeat.{k}: the toggle chord never repeats"
            ));
        }
    }
    if let Some(s) = nav.get("tmux_sockets") {
        // tmux -L names whose clients select the <profile>_tmux profile (mios-inputd nav.rs, the same rule).
        let ok = |x: &Value| {
            x.as_str().is_some_and(|n| {
                !n.is_empty()
                    && n.len() <= 64
                    && n.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
        };
        if !s.as_array().is_some_and(|a| a.iter().all(ok)) {
            out.push("controller.nav.tmux_sockets: must be a list of tmux -L socket names ([A-Za-z0-9_-]{1,64})".into());
        }
    }
    for (name, t) in nav {
        if name.as_str() == "focus_gesture" {
            focus_gesture_audit(t, &mut out);
            continue;
        }
        if NAV_SETTINGS.contains(&name.as_str()) {
            continue;
        }
        let Some(t) = t.as_table() else {
            out.push(format!("controller.nav.{name}: must be a profile table"));
            continue;
        };
        for (k, v) in t {
            if k == "inherits" {
                continue;
            }
            if !input_known(k) {
                out.push(format!(
                    "controller.nav.{name}.{k}: unknown controller input {k}"
                ));
            }
            check_value(&format!("controller.nav.{name}.{k}"), k, v, false, &mut out);
            nav_value_shape(&format!("controller.nav.{name}.{k}"), k, v, &mut out);
        }
    }
    let contexts = nav
        .get("contexts")
        .and_then(Value::as_table)
        .cloned()
        .unwrap_or_default();
    for (ctx, profile) in &contexts {
        let Some(profile) = profile.as_str() else {
            out.push(format!(
                "controller.nav.contexts.{ctx}: must be a profile name or \"vpad\""
            ));
            continue;
        };
        if !NAV_CONTEXTS.contains(&ctx.as_str()) {
            out.push(format!("controller.nav.contexts.{ctx}: only {} take a nav profile (captured contexts belong to the app; the room has its own map)", NAV_CONTEXTS.join(", ")));
            continue;
        }
        if profile == "vpad" {
            if ctx == CONSOLE || ctx == "shell" {
                let owner = if ctx == CONSOLE {
                    "the console"
                } else {
                    "shell"
                };
                out.push(format!("controller.nav.contexts.{ctx}: {owner} has no virtual-pad consumer; give it a profile"));
            }
            continue;
        }
        let names: Vec<String> = if nav.contains_key(profile) {
            vec![profile.to_string()]
        } else if nav.contains_key(&format!("{profile}_tmux"))
            || nav.contains_key(&format!("{profile}_plain"))
        {
            vec![format!("{profile}_tmux"), format!("{profile}_plain")]
        } else {
            vec![profile.to_string()]
        };
        let console = ctx == CONSOLE;
        let shell = ctx == "shell";
        for name in names {
            let Some(map) = resolve_profile(nav, &name, &mut out) else {
                continue;
            };
            let tag = format!("controller.nav {ctx} ({name})");
            let required: Vec<&str> = if (console && !shared_console) || shell {
                NAV_REQUIRED
                    .iter()
                    .chain(CONTRACT_INPUTS)
                    .copied()
                    .collect()
            } else {
                NAV_REQUIRED.to_vec()
            };
            for input in required {
                match map.get(input) {
                    None => out.push(format!(
                        "{tag}: {input} unmapped (map it to an action or \"none\")"
                    )),
                    Some(v) => {
                        if console {
                            check_value(&format!("{tag}.{input}"), input, v, true, &mut out);
                        }
                    }
                }
            }
            if shell {
                for (input, value) in &map {
                    let actions: Vec<&str> = match value {
                        Value::String(action) => vec![action.as_str()],
                        Value::Array(actions) => actions.iter().filter_map(Value::as_str).collect(),
                        _ => vec![],
                    };
                    for action in actions {
                        if action != "none" && !action.starts_with("key:") {
                            out.push(format!("{tag}.{input}: shell navigation uses key: or none"));
                        }
                    }
                }
            }
            if start_options
                && map.get("BTN_START").is_some_and(|value| {
                    !matches!(value.as_str(), Some("none") | Some(START_CURSOR))
                })
            {
                out.push(format!(
                    "{tag}: Start pause/options requires none or pointer:cursor outside a verified app"
                ));
            }
            if !shell && (!console || shared_console) {
                for input in CONTRACT_INPUTS {
                    // Start mapped to the cursor toggle is the contract's own Start meaning, never a remap.
                    if contract(input)
                        && map.get(*input).is_some_and(|v| {
                            v.as_str() != Some("none")
                                && !(*input == "BTN_START" && v.as_str() == Some(START_CURSOR))
                        })
                    {
                        out.push(format!("{tag}: {input} is owned by the capture contract or the room on a compositor; it cannot be remapped here"));
                    }
                }
            }
        }
    }
    app_audit(nav, &check_value, &mut out);
    out
}

/// The identity sources [keybindings.global.controller.teleport].identity_sources may name, in mios-inputd's spelling
/// (config.rs IdentitySource; a mios-inputd test pins the two lists together).
const IDENTITY_SOURCES: &[&str] = &["usb_serial", "uniq", "phys"];
const TELEPORT_KEYS: &[&str] = &["enabled", "identity_sources"];
/// mios-inputd config.rs FF_MAX_EFFECTS: the most effects [keybindings.global.controller].clone_ff_effects_max may
/// offer (the kernel clamps every force-feedback device to it).
const FF_MAX_EFFECTS: i64 = 96;

/// [keybindings.global.controller].clone_ff_effects_max, as mios-inputd accepts it: a whole number of effects in
/// 0..=FF_MAX_EFFECTS (0 turns rumble passthrough off). Absent: the daemon's default.
fn clone_ff_audit(ctl: &toml::Table, out: &mut Vec<String>) {
    if ctl.get("clone_ff_effects_max").is_some_and(|v| {
        !v.as_integer()
            .is_some_and(|n| (0..=FF_MAX_EFFECTS).contains(&n))
    }) {
        out.push(format!(
            "controller.clone_ff_effects_max: a whole number of effects in 0..={FF_MAX_EFFECTS} (0 turns rumble passthrough off)"
        ));
    }
}

/// [keybindings.global.controller.teleport], as mios-inputd's TeleportConfig accepts it: a table of known keys,
/// `enabled` a boolean and `identity_sources` one or more distinct known source names. The table is optional (absent:
/// teleport off, the default source order).
fn teleport_audit(ctl: &toml::Table, out: &mut Vec<String>) {
    let Some(value) = ctl.get("teleport") else {
        return;
    };
    let Some(t) = value.as_table() else {
        out.push("controller.teleport: must be a table".into());
        return;
    };
    for k in t.keys().filter(|k| !TELEPORT_KEYS.contains(&k.as_str())) {
        out.push(format!(
            "controller.teleport.{k}: unknown key ({})",
            TELEPORT_KEYS.join(", ")
        ));
    }
    if t.get("enabled").is_some_and(|v| v.as_bool().is_none()) {
        out.push("controller.teleport.enabled: must be a boolean".into());
    }
    if let Some(v) = t.get("identity_sources") {
        let names: Vec<&str> = v
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let shaped = v
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.len() == names.len());
        let distinct: BTreeSet<&str> = names.iter().copied().collect();
        if !shaped || distinct.len() != names.len() {
            out.push(format!(
                "controller.teleport.identity_sources: one or more distinct sources ({})",
                IDENTITY_SOURCES.join(", ")
            ));
        }
        for name in names.iter().filter(|n| !IDENTITY_SOURCES.contains(n)) {
            out.push(format!(
                "controller.teleport.identity_sources: unknown source {name:?} ({})",
                IDENTITY_SOURCES.join(", ")
            ));
        }
    }
}

/// mios-inputd's right-stick focus-gesture table (nav.rs): all seven fields
/// required together, with the same ranges the native parser enforces. The table is
/// optional; an absent table is the legacy magnitude-flick policy and audits clean.
fn focus_gesture_audit(v: &toml::Value, out: &mut Vec<String>) {
    let Some(t) = v.as_table() else {
        out.push("controller.nav.focus_gesture: must be a table".into());
        return;
    };
    let pct = |k: &str, out: &mut Vec<String>| -> Option<f64> {
        let v = t.get(k)?;
        let n = v.as_float().or_else(|| v.as_integer().map(|v| v as f64));
        if n.is_none() {
            out.push(format!(
                "controller.nav.focus_gesture.{k}: a percentage 0 < x <= 1 is required"
            ));
        }
        n
    };
    let ms = |k: &str, out: &mut Vec<String>| -> Option<i64> {
        let n = t.get(k).and_then(toml::Value::as_integer);
        if n.is_none() {
            out.push(format!(
                "controller.nav.focus_gesture.{k}: a whole number of milliseconds is required"
            ));
        }
        n
    };
    let neutral = pct("neutral_pct", out);
    let rise = pct("rise_pct", out);
    let neutral_ms = ms("neutral_ms", out);
    let rise_ms = ms("rise_ms", out);
    let direction = ms("direction_deg", out);
    let ret = ms("return_ms", out);
    let cooldown = ms("cooldown_ms", out);
    for k in [
        "neutral_pct",
        "neutral_ms",
        "rise_pct",
        "rise_ms",
        "direction_deg",
        "return_ms",
        "cooldown_ms",
    ] {
        if !t.contains_key(k) {
            out.push(format!(
                "controller.nav.focus_gesture.{k}: required together with the rest of the table"
            ));
        }
    }
    if let (Some(n), Some(r)) = (neutral, rise) {
        if !(n > 0.0 && n <= 0.5) {
            out.push("controller.nav.focus_gesture.neutral_pct: 0 < x <= 0.5".into());
        }
        if !(r > n && r <= 1.0) {
            out.push("controller.nav.focus_gesture.rise_pct: neutral_pct < x <= 1".into());
        }
    }
    for (k, n) in [
        ("neutral_ms", neutral_ms),
        ("rise_ms", rise_ms),
        ("return_ms", ret),
    ] {
        if let Some(n) = n {
            if !(1..=2000).contains(&n) {
                out.push(format!("controller.nav.focus_gesture.{k}: 1..=2000 ms"));
            }
        }
    }
    if let Some(d) = direction {
        if !(1..=45).contains(&d) {
            out.push("controller.nav.focus_gesture.direction_deg: 1..=45 degrees".into());
        }
    }
    if let Some(c) = cooldown {
        if !(0..=5000).contains(&c) {
            out.push("controller.nav.focus_gesture.cooldown_ms: 0..=5000 ms".into());
        }
    }
}

/// mios-inputd's verified foreground-app layer (nav.rs load_apps): `app_poll_ms` and
/// `app_query_timeout_ms`, and each `[nav.apps.<name>]`. An app profile obeys the rules of the base context it
/// refines, a camera app's stick rows are `key:` or `none`, and only a camera app has a repeat table, the one place a
/// right-stick flick may repeat. mios-inputd drops an invalid app layer and keeps base navigation; the gate fails it.
type BindingValidator<'a> = dyn Fn(&str, &str, &Value, bool, &mut Vec<String>) + 'a;

fn app_audit(nav: &toml::Table, check_value: &BindingValidator<'_>, out: &mut Vec<String>) {
    let ms = |k: &str, lo: i64, hi: i64, out: &mut Vec<String>| -> Option<i64> {
        let v = nav.get(k)?;
        let n = v.as_integer().filter(|n| (lo..=hi).contains(n));
        if n.is_none() {
            out.push(format!("controller.nav.{k}: an integer in {lo}..={hi} ms"));
        }
        n
    };
    let poll = ms("app_poll_ms", 50, 2000, out);
    let query = ms("app_query_timeout_ms", 20, 1000, out);
    if let (Some(p), Some(q)) = (poll, query) {
        if q > p {
            out.push("controller.nav.app_query_timeout_ms must not exceed app_poll_ms".into());
        }
    }
    let Some(apps) = nav.get("apps") else {
        return;
    };
    let Some(apps) = apps.as_table() else {
        out.push("controller.nav.apps: must be a table of apps".into());
        return;
    };
    if !apps.is_empty()
        && !(nav.contains_key("app_poll_ms") && nav.contains_key("app_query_timeout_ms"))
    {
        out.push(
            "controller.nav.apps needs controller.nav.app_poll_ms and app_query_timeout_ms".into(),
        );
    }
    for (name, app) in apps {
        let tag = format!("controller.nav.apps.{name}");
        if name.is_empty()
            || name.len() > 32
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            out.push(format!("{tag}: an app name is [a-z0-9_]{{1,32}}"));
        }
        let Some(app) = app.as_table() else {
            out.push(format!("{tag}: must be a table"));
            continue;
        };
        for k in app.keys().filter(|k| !APP_KEYS.contains(&k.as_str())) {
            out.push(format!("{tag}.{k}: unknown key ({})", APP_KEYS.join(", ")));
        }
        for (key, min) in [("exe", 1usize), ("user_exe", 0)] {
            match app.get(key) {
                None if min == 0 => {}
                Some(Value::Array(list))
                    if (min..=8).contains(&list.len())
                        && list.iter().all(|e| e.as_str().is_some_and(app_path_ok)) => {}
                _ => out.push(format!("{tag}.{key}: {min} to 8 absolute paths without empty, . or .. components (never a basename)")),
            }
        }
        let camera = app.get("camera").and_then(Value::as_bool);
        if camera.is_none() {
            out.push(format!("{tag}.camera: must be a boolean"));
        }
        if let Some(action) = app.get("start_action") {
            if !action.as_str().is_some_and(|a| START_ACTIONS.contains(&a)) {
                out.push(format!(
                    "{tag}.start_action: must be {}",
                    START_ACTIONS.join(", ")
                ));
            }
            if nav.get("start_options").and_then(Value::as_bool) != Some(true) {
                out.push(format!(
                    "{tag}.start_action requires controller.nav.start_options"
                ));
            }
        }
        match app.get("repeat") {
            None => {}
            Some(_) if camera != Some(true) => out.push(format!(
                "{tag}.repeat: only a camera app (camera = true) has its own repeat table"
            )),
            Some(Value::Table(rows)) => {
                for (input, v) in rows {
                    if input == "TOGGLE_CHORD" {
                        out.push(format!(
                            "{tag}.repeat.{input}: the toggle chord never repeats"
                        ));
                    } else if !input_known(input) {
                        out.push(format!(
                            "{tag}.repeat.{input}: unknown controller input {input}"
                        ));
                    } else if !repeat_ok(v) {
                        out.push(format!("{tag}.repeat.{input}: [delay_ms, rate_ms], delay 50..=5000 ms, rate 16..=5000 ms"));
                    }
                }
            }
            Some(_) => out.push(format!("{tag}.repeat: must be a table")),
        }
        let contexts = app.get("contexts").and_then(Value::as_table);
        if contexts.is_none_or(toml::Table::is_empty) {
            out.push(format!(
                "{tag}.contexts: base context -> profile (terminal, console)"
            ));
        }
        for (ctx, profile) in contexts.into_iter().flatten() {
            if !APP_CONTEXTS.contains(&ctx.as_str()) {
                out.push(format!(
                    "{tag}.contexts.{ctx}: an app refines only the terminal or console context"
                ));
                continue;
            }
            let Some(profile) = profile.as_str() else {
                out.push(format!("{tag}.contexts.{ctx}: must name a profile"));
                continue;
            };
            let names: Vec<String> = if nav.contains_key(profile) {
                vec![profile.to_string()]
            } else if nav.contains_key(&format!("{profile}_tmux"))
                && nav.contains_key(&format!("{profile}_plain"))
            {
                vec![format!("{profile}_tmux"), format!("{profile}_plain")]
            } else {
                out.push(format!("{tag}.contexts.{ctx}: no profile {profile} (or {profile}_tmux and {profile}_plain)"));
                continue;
            };
            let console = ctx == CONSOLE;
            for n in names {
                let Some(map) = resolve_profile(nav, &n, out) else {
                    continue;
                };
                let ptag = format!("controller.nav {ctx} app {name} ({n})");
                for (input, v) in &map {
                    if nav.get("start_options").and_then(Value::as_bool) == Some(true) {
                        let actions = match v {
                            Value::String(action) => vec![action.as_str()],
                            Value::Array(actions) => {
                                actions.iter().filter_map(Value::as_str).collect()
                            }
                            _ => vec![],
                        };
                        if input == "BTN_START"
                            && actions.iter().any(|action| {
                                !["none", "key:o", "key:F1", "key:p"].contains(action)
                                    && !(*action == START_CURSOR && base_start_is_cursor(nav, ctx))
                            })
                        {
                            out.push(format!("{ptag}: Start pause/options requires an app-owned menu/pause key, none, or the base context's pointer:cursor"));
                        }
                        if input == "BTN_SELECT"
                            && actions.iter().any(|action| {
                                action.starts_with("key:") && !["key:o", "key:F1"].contains(action)
                            })
                        {
                            out.push(format!(
                                "{ptag}: app view/menu keys require the app-owned menu endpoint"
                            ));
                        }
                    }
                    if console {
                        check_value(&format!("{ptag}.{input}"), input, v, true, out);
                    }
                    if (ctx != CONSOLE
                        || nav
                            .get("console_actions")
                            .and_then(Value::as_table)
                            .is_some_and(|table| !table.is_empty()))
                        && CONTRACT_INPUTS.contains(&input.as_str())
                        && !(input == "BTN_START"
                            && (nav.get("start_options").and_then(Value::as_bool) == Some(true)
                                || v.as_str() == Some(START_CURSOR)))
                        && v.as_str() != Some("none")
                    {
                        out.push(format!("{ptag}: {input} is owned by the capture contract or the room on a compositor; it cannot be remapped here"));
                    }
                    if camera == Some(true)
                        && (input.starts_with("LS_") || input.starts_with("RS_"))
                    {
                        let ok = v
                            .as_str()
                            .is_some_and(|a| a == "none" || a.starts_with("key:"));
                        if !ok {
                            out.push(format!(
                                "{ptag}.{input}: a camera app's stick rows are key: or none"
                            ));
                        }
                    }
                }
            }
        }
    }
}

pub fn check(root: &Path) -> Report {
    let ssot_path = root.join("usr/share/mios/mios.toml");
    if !ssot_path.is_file() {
        return cannot_run(format!("{} is missing", ssot_path.display()));
    }
    let resolved = match mios_resolver::resolve_vendor_projection(root) {
        Ok(v) => v,
        Err(e) => return cannot_run(format!("the vendor SSOT did not resolve: {e}")),
    };
    let lua = match std::fs::read_to_string(root.join("usr/share/mios/hyprland/hyprland.lua")) {
        Ok(v) => Some(v),
        Err(e) => {
            return cannot_run(format!(
                "required compositor projection missing/unreadable: {e}"
            ))
        }
    };
    // The operator doc is optional for the audit (a fixture root carries none); when present its matrix is checked.
    let doc = std::fs::read_to_string(root.join(DOC_PATH)).ok();
    match analyze(&resolved, lua.as_deref()) {
        Err(why) => cannot_run(why),
        Ok(mut a) => {
            if let Some(doc) = &doc {
                a.findings.extend(doc_matrix_findings(&resolved, doc));
            }
            report(a)
        }
    }
}

fn report(a: Analysis) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: a.findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{} declared binding(s), {} compositor table binding(s), {} literal hl.bind line(s) ({} dynamic, not audited): {} finding(s)",
            a.bindings,
            a.legacy,
            a.lua_literal,
            a.lua_dynamic,
            a.findings.len()
        ),
        findings: a.findings,
    }
}

/// The operator-facing doc whose binding matrix restates the registry.
const DOC_PATH: &str = "usr/share/doc/mios/keybinds.md";
/// The matrix columns the gate compares, by header cell (case-insensitive). Other columns are prose.
const DOC_COLUMNS: &[&str] = &[
    "keyboard",
    "mouse",
    "touch",
    "touchpad",
    "controller",
    "console",
];

/// The cells of one markdown table line, or None when the line is not a table row.
fn md_cells(line: &str) -> Option<Vec<String>> {
    let line = line.trim().strip_prefix('|')?;
    let line = line.strip_suffix('|').unwrap_or(line);
    let mut cells = vec![String::new()];
    let mut code = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                cells.last_mut()?.push('|');
            }
            '|' if !code => cells.push(String::new()),
            c => {
                code ^= c == '`';
                cells.last_mut()?.push(c);
            }
        }
    }
    Some(cells.iter().map(|c| c.trim().to_string()).collect())
}

/// The code spans of a cell: the binding tokens it states. `none` is the unbind word, not a token.
fn md_code_spans(cell: &str) -> Vec<&str> {
    cell.split('`')
        .skip(1)
        .step_by(2)
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != "none")
        .collect()
}

/// One doc or registry token in the registry's canonical spelling, so `Super+Space` and `SUPER+space` compare equal.
fn doc_token(column: &str, raw: &str) -> String {
    match column {
        "keyboard" => normalize_chord(raw, true).map(|s| s.join(" ")).ok(),
        "mouse" | "touch" | "touchpad" => {
            mios_resolver::keybindings::normalize_device_chord(column, raw)
                .ok()
                .flatten()
        }
        "controller" => mios_resolver::keybindings::normalize_controller_binding(raw)
            .ok()
            .flatten(),
        _ => None,
    }
    .unwrap_or_else(|| raw.to_string())
}

/// What a registry row binds in one matrix column, as raw SSOT values.
fn row_column_values(row: &Value, column: &str) -> Vec<String> {
    let strs = |keys: &[&str], v: &Value| -> Vec<String> {
        keys.iter()
            .filter_map(|k| v.get(k).and_then(Value::as_str))
            .map(str::to_owned)
            .collect()
    };
    let mut out = match column {
        "keyboard" => {
            let mut v = strs(&["chord", "bypass"], row);
            v.extend(str_list(row.get("also")));
            v
        }
        "console" => row
            .get("console")
            .map_or_else(Vec::new, |c| strs(CONSOLE_KEYS, c)),
        "controller" => match row.get("controller") {
            Some(Value::String(s)) => vec![s.clone()],
            other => str_list(other),
        },
        device => match row.get(device) {
            Some(Value::String(s)) => vec![s.clone()],
            Some(t) => strs(&["chord", "bypass"], t),
            None => Vec::new(),
        },
    };
    out.retain(|v| v != "none" && !v.is_empty());
    out
}

/// The binding matrix of the operator doc against the registry. The matrix is the markdown table whose header has an
/// `Id` cell and at least one device column ([`DOC_COLUMNS`]); a doc without one states nothing and is not checked.
/// In a compared cell the code spans are the bindings (prose around them is free, `none` or no span is unbound), and
/// they must be exactly what the row declares. A matrix row for an id the registry does not have, a host row the
/// matrix leaves out, and an id listed twice are findings too.
pub fn doc_matrix_findings(ssot: &Value, doc: &str) -> Vec<String> {
    let rows: BTreeMap<&str, &Value> = ssot
        .get("keybindings")
        .and_then(|k| k.get("global"))
        .and_then(|g| g.get("bindings"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r.get("id")?.as_str()?, r)))
        .collect();
    let mut out = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut found = false;
    // (index of the Id cell, compared columns by cell index) while inside a matrix table
    let mut header: Option<(usize, Vec<(usize, &str)>)> = None;
    let mut in_table = false;
    for (n, line) in doc.lines().enumerate() {
        let Some(cells) = md_cells(line) else {
            header = None;
            in_table = false;
            continue;
        };
        if !in_table {
            in_table = true;
            let names: Vec<String> = cells
                .iter()
                .map(|c| c.replace('`', "").trim().to_ascii_lowercase())
                .collect();
            let columns: Vec<(usize, &str)> = names
                .iter()
                .enumerate()
                .filter_map(|(i, name)| DOC_COLUMNS.iter().find(|c| **c == name).map(|c| (i, *c)))
                .collect();
            if let (Some(id), false) = (names.iter().position(|c| c == "id"), columns.is_empty()) {
                header = Some((id, columns));
                found = true;
            }
            continue;
        }
        let Some((id_at, columns)) = &header else {
            continue;
        };
        // the |---|---| delimiter row
        if cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':'))
        {
            continue;
        }
        let at = format!("{DOC_PATH}:{}", n + 1);
        let id = cells
            .get(*id_at)
            .map(|c| c.replace('`', "").trim().to_string())
            .unwrap_or_default();
        let Some(row) = rows.get(id.as_str()) else {
            out.push(format!("{at}: binding matrix row {id:?} is not a [[keybindings.global.bindings]] id (stale row)"));
            continue;
        };
        if !seen.insert(id.clone()) {
            out.push(format!("{at}: binding matrix lists {id} twice"));
            continue;
        }
        for (i, column) in columns {
            let canonical = |raw: Vec<String>| -> BTreeSet<String> {
                raw.iter().map(|t| doc_token(column, t)).collect()
            };
            let doc_side = canonical(
                md_code_spans(cells.get(*i).map_or("", String::as_str))
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            );
            let registry = canonical(row_column_values(row, column));
            if doc_side != registry {
                let show = |s: &BTreeSet<String>| {
                    if s.is_empty() {
                        "none".to_string()
                    } else {
                        s.iter().cloned().collect::<Vec<_>>().join(", ")
                    }
                };
                out.push(format!(
                    "{at}: binding matrix {id}.{column} says {} but the registry row binds {}",
                    show(&doc_side),
                    show(&registry)
                ));
            }
        }
    }
    if found {
        for (id, row) in &rows {
            let host = row.get("scope").and_then(Value::as_str) != Some("app");
            if host && !seen.contains(*id) {
                out.push(format!(
                    "{DOC_PATH}: binding matrix has no row for {id} (every host row is documented)"
                ));
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[keybindings.global]
bypass_mod = "SUPER+CTRL"
planned_actions = ["quickshell:launcher", "mios:toggle_vm_passthrough"]
action_namespaces = ["hypr", "exec", "quickshell", "mios", "tmux", "readline"]
reserved_terminal = ["CTRL+C", "CTRL+Z", "CTRL+D", "CTRL+A", "CTRL+E"]

[[keybindings.global.bindings]]
id = "app-drawer"
tier = 1
chord = "SUPER+Space"
bypass = "SUPER+CTRL+Space"
action = "quickshell:launcher"
passthrough = ["vm-passthrough"]
mouse = "none"
touch = "none"
touchpad = "none"
controller = "none"
console = "none"

[[keybindings.global.bindings]]
id = "vm-toggle"
tier = 2
chord = "SUPER+ALT+p"
action = "mios:toggle_vm_passthrough"
passthrough = ["vm-passthrough"]
mouse = "none"
touch = "none"
touchpad = "none"
controller = "none"
console = "none"
"#;

    const PASS: &str = "passthrough = [\"vm-passthrough\"]";
    const REALIZED: &str = "realized_by = \"hyprland\"\npassthrough = [\"vm-passthrough\"]";

    /// The findings a row must produce, one fragment each and no finding over, or why the check could not run.
    type Want<'a> = Result<&'a [&'a str], &'a str>;
    const CLEAN: Want<'static> = Ok(&[]);

    #[derive(Default)]
    struct Table {
        rows: usize,
        failed: Vec<String>,
    }

    impl Table {
        fn row(&mut self, name: &str, got: Result<Vec<String>, String>, want: Want) {
            self.rows += 1;
            let wrong = match (&got, want) {
                (Err(got), Err(want)) if got.contains(want) => None,
                (Ok(got), Ok(want)) => {
                    let mut extra: Vec<&String> = got.iter().collect();
                    let mut missing = Vec::new();
                    for fragment in want {
                        match extra.iter().position(|f| f.contains(fragment)) {
                            Some(at) => drop(extra.remove(at)),
                            None => missing.push(fragment),
                        }
                    }
                    (!missing.is_empty() || !extra.is_empty())
                        .then(|| format!("missing {missing:#?}, unexpected {extra:#?}"))
                }
                _ => Some(format!("got {got:?}, want {want:?}")),
            };
            if let Some(wrong) = wrong {
                self.failed.push(format!("[{name}] {wrong}"));
            }
        }

        /// Rows that plant one text edit each in the same clean fixture.
        fn edits(
            &mut self,
            group: &str,
            clean: &str,
            probe: &dyn Fn(&str) -> Result<Vec<String>, String>,
            rows: &[(&str, &str, &str, &[&str])],
        ) {
            self.row(&format!("{group}: clean"), probe(clean), CLEAN);
            for (name, from, to, want) in rows {
                let name = format!("{group}: {name}");
                let planted = clean.replacen(from, to, 1);
                if planted == clean {
                    self.failed
                        .push(format!("[{name}] the fixture lacks {from:?}"));
                }
                self.row(&name, probe(&planted), Ok(want));
            }
        }

        fn finish(self) {
            assert!(
                self.failed.is_empty(),
                "{} of {} rows failed:\n{}",
                self.failed.len(),
                self.rows,
                self.failed.join("\n")
            );
        }
    }

    fn repo() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn findings(ssot: &Value, lua: Option<&str>) -> Result<Vec<String>, String> {
        analyze(ssot, lua).map(|a| a.findings)
    }

    fn parse(text: &str) -> Value {
        text.parse().expect("the fixture is TOML")
    }

    /// One host row; a device column `more` does not state is "none".
    fn bind(id: &str, chord: &str, action: &str, more: &str) -> String {
        let stated = |col: &str| more.lines().any(|l| l.starts_with(&format!("{col} = ")));
        let unbound: String = DEVICE_COLUMNS
            .iter()
            .filter(|col| !stated(col))
            .map(|col| format!("{col} = \"none\"\n"))
            .collect();
        format!("[[keybindings.global.bindings]]\nid = \"{id}\"\ntier = 1\nchord = \"{chord}\"\naction = \"{action}\"\n{more}\n{unbound}")
    }

    /// A row on a free chord that states only the columns under test.
    fn dev(id: &str, chord: &str, cols: &str) -> String {
        bind(id, chord, "exec:x", &format!("{PASS}\n{cols}"))
    }

    /// The whole keyboard side: chord grammar, declared rows, compositor tables, the generated session, the shipped map.
    #[test]
    fn chords_bindings_and_compositor_projection() {
        const GAME: &str = "contexts = [\"game\"]";
        const VT: &str = "contexts = [\"console\"]";
        const DISJOINT: &str = "contexts = [\"terminal\"]\npassthrough = [\"terminal\"]";
        let mut t = Table::default();

        // the normalizer vectors mios-inputd must pass too, so the gate and the daemon cannot drift apart
        let vectors: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(repo().join("usr/share/mios/keybinds/chord-vectors.json"))
                .expect("the shared chord vectors are required"),
        )
        .unwrap();
        let cases = vectors["cases"].as_array().unwrap();
        assert!(cases.len() >= 12);
        assert!(cases.iter().any(|c| c["expect"].is_null()));
        assert!(cases
            .iter()
            .any(|c| c["input"].as_str().unwrap().starts_with("BTN_") && c["expect"].is_array()));
        for c in cases {
            let input = c["input"].as_str().unwrap();
            let got = normalize_chord(input, c["multi"].as_bool().unwrap_or(false));
            let want: Option<Vec<String>> = c["expect"].as_array().map(|steps| {
                steps
                    .iter()
                    .map(|s| s.as_str().unwrap().to_string())
                    .collect()
            });
            t.rows += 1;
            if got.clone().ok() != want
                || want.is_some_and(|w| w.is_empty() || w.contains(&String::new()))
            {
                t.failed.push(format!("[chord {input:?}] got {got:?}"));
            }
        }
        // the resolver holds the device vectors; each device needs an accepted and a refused one, and "none" unbinds
        let devices = vectors["device_cases"].as_array().unwrap();
        for device in ["mouse", "touch", "touchpad", "controller"] {
            let of = |keep: &dyn Fn(&serde_json::Value) -> bool| {
                devices.iter().any(|c| c["device"] == device && keep(c))
            };
            assert!(of(&|c| c["expect"].is_string()), "{device}");
            assert!(of(&|c| c.get("expect").is_none()), "{device}");
        }
        let mut unbinds = devices.iter().filter(|c| c["input"] == "none").peekable();
        assert!(unbinds.peek().is_some());
        assert!(unbinds.all(|c| c.get("expect").is_some_and(serde_json::Value::is_null)));
        for (key, want) in [("S-Enter", "SHIFT+Enter"), ("C-M-x", "CTRL+ALT+x")] {
            t.rows += 1;
            if tmux_key_chord(key) != want {
                t.failed
                    .push(format!("[tmux key {key}] got {}", tmux_key_chord(key)));
            }
        }

        // rows declared beside BASE; no generated session
        let tmux = |accept: &str, prefix: &str| {
            format!("[keybindings]\ntmux_prefix = \"{prefix}\"\n[keybindings.agent]\naccept_chord = \"{accept}\"\n")
        };
        let ghost = bind("ghost-action", "SUPER+F6", "mios:no-such-verb", GAME);
        let vt_menu = bind("vt-a", "SUPER+CTRL+F3", "tmux:menu", VT);
        let release = |chord: &str, trigger: &str| {
            bind(
                "launch",
                chord,
                "quickshell:launcher",
                &format!("trigger = \"{trigger}\"\n{PASS}"),
            )
        };
        let rows: Vec<(&str, String, &[&str])> = vec![
            ("clean", String::new(), &[]),
            ("the same chord twice", bind("dup", "super+space", "exec:x", ""), &["dup: chord SUPER+space is host-bound", "collision chord SUPER+space / SUPER+space: app-drawer [keybindings.global] vs dup"]),
            ("the same chord in disjoint contexts", bind("other", "SUPER+Space", "exec:x", DISJOINT), &[]),
            ("bypass without bypass_mod", bind("bad-bypass", "SUPER+b", "exec:x", &format!("bypass = \"SUPER+SHIFT+b\"\n{PASS}")), &["bad-bypass: bypass \"SUPER+SHIFT+b\" must use bypass_mod SUPER+CTRL"]),
            ("host-bound in vm-passthrough", bind("leaky", "SUPER+n", "exec:x", ""), &["leaky: chord SUPER+n is host-bound in vm-passthrough"]),
            ("a reserved terminal chord", bind("steals", "CTRL+c", "exec:x", "contexts = [\"terminal\"]"), &["steals: chord CTRL+c shadows reserved terminal chord \"CTRL+C\""]),
            ("a multi-step prefix", bind("p1", "CTRL+x", "exec:x", GAME) + &bind("p2", "CTRL+x CTRL+b", "exec:y", GAME), &["prefix-collision chord CTRL+x / CTRL+x CTRL+b: p1"]),
            ("duplicate id and undeclared namespace", bind("app-drawer", "SUPER+F9", "nope:x", GAME), &["app-drawer: duplicate binding id", "app-drawer: action \"nope:x\" must be <namespace>:<verb> with a namespace in action_namespaces"]),
            ("tier out of range", bind("t9", "SUPER+F9", "exec:x", GAME).replace("tier = 1", "tier = 9"), &["t9: tier must be an integer 1..=4"]),
            ("release trigger on its own modifier", release("SUPER+CTRL+Super_L", "release"), &[]),
            ("release trigger on a letter", release("SUPER+CTRL+p", "release"), &["launch: trigger = \"release\" needs a modifier-only chord"]),
            ("release trigger on a foreign modifier", release("SUPER+Control_L", "release"), &["launch: trigger = \"release\" needs a modifier-only chord"]),
            ("unknown trigger", release("SUPER+CTRL+Super_L", "hold"), &["launch: trigger \"hold\" must be press or release"]),
            ("a mios: action nobody implements", ghost.clone(), &["ghost-action: action \"mios:no-such-verb\" is neither in [keybindings.global.action_argv] nor planned_actions"]),
            ("tmux accept chord", tmux("S-Enter", "C-b"), &[]),
            ("tmux accept chord on a reserved chord", tmux("C-a", "C-b"), &["tmux root key C-a shadows reserved terminal chord \"CTRL+A\""]),
            ("tmux accept chord with no key", tmux("C-", "C-b"), &["keybindings.agent.accept_chord: tmux key \"C-\" does not normalise"]),
            ("the tmux prefix may be a reserved chord", tmux("C-a", "C-a"), &[]),
            ("console is not a default context", vt_menu.clone() + &bind("desk-a", "SUPER+CTRL+F3", "exec:x", ""), &[]),
            ("an alternate chord", bind("more", "SUPER+F9", "exec:x", &format!("also = [\"SUPER+r\"]\n{PASS}")), &[]),
            ("an alternate chord on a held one", bind("more", "SUPER+F9", "exec:x", &format!("also = [\"SUPER+Space\"]\n{PASS}")), &["collision chord SUPER+space / SUPER+space: app-drawer [keybindings.global] vs more#also1"]),
            ("an alternate that is no chord", bind("more", "SUPER+F9", "exec:x", &format!("also = [\"SUPER+a+b\"]\n{PASS}")), &["more: also \"SUPER+a+b\""]),
            ("alternates as text", bind("more", "SUPER+F9", "exec:x", &format!("also = \"SUPER+r\"\n{PASS}")), &["more: also must be a list of chords"]),
            ("an alternate leaking to the VM", bind("more", "SUPER+CTRL+F9", "exec:x", "also = [\"SUPER+r\"]\ncontexts = [\"vm-passthrough\"]"), &["more: chord SUPER+r is host-bound in vm-passthrough"]),
            ("two console rows on one chord", vt_menu + &bind("vt-b", "SUPER+CTRL+F3", "tmux:keymap", VT), &["collision chord SUPER+CTRL+f3 / SUPER+CTRL+f3: vt-a [keybindings.global] vs vt-b [keybindings.global] in console"]),
            ("a compositor action on the console", bind("vt-hypr", "SUPER+CTRL+F4", "hypr:killactive", VT), &["vt-hypr: action \"hypr:killactive\" cannot run on the console"]),
        ];
        for (name, extra, want) in &rows {
            t.row(
                name,
                findings(&parse(&format!("{BASE}{extra}")), None),
                Ok(want),
            );
        }
        let planned = format!("{BASE}{ghost}").replace(
            "planned_actions = [",
            "planned_actions = [\"mios:no-such-verb\", ",
        );
        t.row(
            "the same action once planned",
            findings(&parse(&planned), None),
            CLEAN,
        );
        let close = bind("close", "SUPER+c", "hypr:killactive", REALIZED);
        let no_hypr = format!(
            "{BASE}{}",
            bind("close", "SUPER+c", "hypr:killactive", PASS)
        )
        .replace("[\"hypr\", ", "[");
        t.row("a namespace dropped from action_namespaces", findings(&parse(&no_hypr), None), Ok(&["close: action \"hypr:killactive\" must be <namespace>:<verb> with a namespace in action_namespaces"]));
        t.row(
            "no global table",
            findings(&parse("[x]\ny = 1\n"), None),
            Err("declares no [keybindings.global] table"),
        );
        let unread = parse(&BASE.replace(
            "[[keybindings.global.bindings]]",
            "[[keybindings.global.renamed]]",
        ));
        t.row(
            "no bindings array",
            findings(&unread, None),
            Err("bindings is not an array of tables"),
        );

        // compositor tables and the generated session: (row, SSOT beside BASE, session, findings)
        let scale = |chord: &str, action: &str| {
            format!("[keybindings.global.action_argv]\n\"mios:session-scale-up\" = [\"/usr/bin/mios-gen\", \"session-scale\", \"up\"]\n{}[desktop.hyprland]\nbindings = [ {{ key = \"SUPER + J\", dispatcher = \"layout\", args = \"togglesplit\", label = \"Toggle split direction\" }}, {{ key = \"SUPER + K\", dispatcher = \"exec_cmd\", args = \"/usr/bin/mios-gen session-scale up\", label = \"Scale up\" }}, {{ key = \"SUPER + C\", dispatcher = \"window.close\", label = \"Close\" }} ]\n",
                bind("session-scale-up", chord, action, REALIZED))
        };
        let scale_lua = "hl.bind(\"SUPER + J\", hl.dsp.layout(\"togglesplit\"))\nhl.bind(\"SUPER + K\", hl.dsp.exec_cmd(\"/usr/bin/mios-gen session-scale up\"))\nhl.bind(\"SUPER + C\", hl.dsp.window.close())\n";
        let term = "alacritty -e env -u TMUX /usr/libexec/mios/mios-terminal";
        let probe = |chord: &str, action: &str| {
            format!(
                "[[keybindings.actions]]\nid = \"terminal\"\ndesktop_command = \"{term}\"\n{}",
                bind("probe", chord, action, REALIZED)
            )
        };
        let probe_lua = format!("hl.bind(\"SUPER + Return\", hl.dsp.exec_cmd(\"{term}\"))\nhl.bind(\"CTRL + ALT + SHIFT + m\", hl.dsp.exec_cmd(\"{term} --action system\"))\n do local d=mios_native_hl.dsp.exec_cmd(\"/usr/libexec/mios/mios-inputd dispatch 'exec:alacritty'\")\n local b=mios_native_hl.bind(\"CTRL+ALT+SHIFT+f9\",d)\n if b then end end\n");
        let system = format!("probe: realized_by hyprland on CTRL+ALT+SHIFT+m but hyprland.lua binds that chord to hl.dsp.exec_cmd(\"{term} --action system\"), which does not run exec:alacritty");
        let system = [system.as_str()];
        let room = |key: &str, enabled: bool| {
            format!("[keybindings.global.action_argv]\n\"mios:hyprland-3d-toggle\" = [\"/usr/bin/mios-gen\", \"hyprland-3d-toggle\"]\n{}[desktop.shaderglass]\nbindings = [ {{ key = \"SUPER + G\", args = \"toggle\", label = \"ShaderGlass\" }} ]\n[desktop.hyprland.hypr3d]\nenabled = {enabled}\ntoggle_key = \"{key}\"\n",
                bind("hypr3d-toggle", "SUPER+F12", "mios:hyprland-3d-toggle", REALIZED))
        };
        let room_lua = "hl.bind(\"SUPER + G\", hl.dsp.exec_cmd(\"/usr/bin/mios-shaderglass toggle\"))\n hl.bind(\"SUPER + F12\", hl.dsp.exec_cmd(\"/usr/bin/mios-gen hyprland-3d-toggle\"))\n";
        let closing = format!("{close}[desktop.hyprland]\nbindings = [ {{ key = \"SUPER + C\", dispatcher = \"window.close\", label = \"close\" }} ]\n");
        // a key that predates the registry is a second source only beside a row that does not declare its chord
        let older = |rows: &str, keys: &str, toggle: &str| {
            format!("{rows}[desktop.hyprland]\nmain_modifier = \"SUPER\"\nlauncher_keys = {keys}\n[desktop.hyprland.hypr3d]\nenabled = true\ntoggle_key = \"{toggle}\"\n")
        };
        let room_row = bind(
            "hypr3d-toggle",
            "SUPER+F12",
            "exec:room",
            &format!("also = [\"SUPER+F10\"]\n{PASS}"),
        );
        // the launcher table: one chord per action, taken by no registry row that runs something else
        let launcher = |ai: &str| {
            format!("[keybindings]\ndesktop_modifier = \"CTRL ALT SHIFT\"\n[[keybindings.actions]]\nid = \"terminal\"\nkey = \"t\"\ndesktop_command = \"alacritty -e /usr/libexec/mios/mios-terminal\"\n[[keybindings.actions]]\nid = \"ai\"\nkey = \"{ai}\"\ndesktop_command = \"alacritty -e /usr/libexec/mios/mios-terminal --action ai\"\n")
        };
        let launched = |row: String| row + &launcher("a");
        let launcher_lua = "hl.bind(\"CTRL + ALT + SHIFT + t\", hl.dsp.exec_cmd(\"alacritty -e /usr/libexec/mios/mios-terminal\"))\nhl.bind(\"CTRL + ALT + SHIFT + a\", hl.dsp.exec_cmd(\"alacritty -e /usr/libexec/mios/mios-terminal --action ai\"))\n";
        let on_launcher =
            |action: &str| launched(bind("real", "CTRL+ALT+SHIFT+t", action, REALIZED));
        const NO_BIND: &[&str] =
            &["close: realized_by hyprland but no compositor binding for SUPER+c exists"];
        let print = " hl.bind(\"Print\", hl.dsp.exec_cmd(\"/usr/bin/mios-shot region\"))\n";
        let print_twice = format!(
            "{print} local b=mios_native_hl.bind(\"print\",mios_native_hl.dsp.exec_cmd(\"x\"))\n"
        );
        let rows: Vec<(&str, String, Option<&str>, &[&str])> = vec![
            ("realized row on another entry's chord", scale("SUPER+J", "mios:session-scale-up"), Some(scale_lua), &["session-scale-up: realized_by hyprland on SUPER+j but that chord is desktop.hyprland.bindings:Toggle split direction", "but hyprland.lua binds that chord to hl.dsp.layout(\"togglesplit\"), which does not run mios:session-scale-up"]),
            ("realized hypr: row on another entry's chord", scale("SUPER+J", "hypr:killactive"), Some(scale_lua), &["in the compositor tables, which does not run hypr:killactive", "hyprland.lua binds that chord to hl.dsp.layout(\"togglesplit\"), which does not run hypr:killactive"]),
            ("the entry that runs the row's argv", scale("SUPER+K", "mios:session-scale-up"), Some(scale_lua), &[]),
            ("the entry that runs the row's hypr: verb", scale("SUPER+C", "hypr:killactive"), Some(scale_lua), &[]),
            ("exec row on a literal that only mentions it", probe("CTRL+ALT+SHIFT+m", "exec:alacritty"), Some(&probe_lua), &system),
            ("terminal row on the system terminal literal", probe("CTRL+ALT+SHIFT+m", "exec:mios-terminal"), Some(&probe_lua), &["does not run exec:mios-terminal"]),
            ("exec row on a wrapper in the literal", probe("SUPER+Return", "exec:env"), Some(&probe_lua), &["does not run exec:env"]),
            ("exec row on its own dispatch handle", probe("CTRL+ALT+SHIFT+F9", "exec:alacritty"), Some(&probe_lua), &[]),
            ("terminal row on its literal", probe("SUPER+Return", "exec:mios-terminal"), Some(&probe_lua), &[]),
            ("the room toggle on a held chord", room("SUPER + G", true), Some(room_lua), &["collision chord SUPER+g / SUPER+g: desktop.shaderglass.bindings:ShaderGlass [desktop.shaderglass.bindings] vs desktop.hyprland.hypr3d.toggle_key", "desktop.hyprland.hypr3d.toggle_key: \"SUPER + G\" binds SUPER+g for the hypr3d-toggle row, which does not declare it"]),
            ("the room toggle on its own chord", room("SUPER + F12", true), Some(room_lua), &[]),
            ("a disabled room binds no toggle", room("SUPER + G", false), Some(room_lua), &[]),
            ("a realized row the session binds", closing.clone(), Some("hl.bind(\"SUPER\" .. \" + \" .. \"C\", hl.dsp.window.close())"), &[]),
            ("a realized row the session dropped", closing, Some("-- binding removed from projection"), NO_BIND),
            ("a realized row with no compositor at all", close, None, NO_BIND),
            ("compositor binds are not active on the console", bind("vt-print", "SUPER+CTRL+Print", "tmux:menu", VT), Some("hl.bind(\"SUPER + CTRL + Print\", x)\n"), &[]),
            ("older keys on chords their rows declare, one row not realized", older(&room_row, "[\"SPACE\"]", "SUPER + F10"), None, &["collision chord SUPER+f10 / SUPER+f10: hypr3d-toggle#also1 [keybindings.global] vs desktop.hyprland.hypr3d.toggle_key"]),
            ("older keys on chords their rows do not declare", older(&room_row, "[\"SPACE\", \"D\"]", "SUPER + F9"), None, &["desktop.hyprland.launcher_keys: \"SUPER + D\" binds SUPER+d for the app-drawer row, which does not declare it", "desktop.hyprland.hypr3d.toggle_key: \"SUPER + F9\" binds SUPER+f9 for the hypr3d-toggle row, which does not declare it"]),
            ("an older key without its row", older("", "[\"SPACE\"]", "SUPER + F9"), None, &[]),
            ("the launcher chords", launcher("a"), None, &[]),
            ("the launcher chords in the session", launcher("a"), Some(launcher_lua), &[]),
            ("a row on a launcher chord", launched(dev("steal", "CTRL+ALT+SHIFT+t", "")), None, &["collision chord CTRL+ALT+SHIFT+t / CTRL+ALT+SHIFT+t: steal [keybindings.global] vs keybindings.actions:terminal [keybindings.actions]"]),
            ("a row beside the launcher chords", launched(dev("free", "CTRL+ALT+SHIFT+y", "")), None, &[]),
            ("a realized row the launcher runs", on_launcher("exec:mios-terminal"), Some(launcher_lua), &[]),
            ("a realized row the launcher does not run", on_launcher("hypr:killactive"), Some(launcher_lua), &["real: realized_by hyprland on CTRL+ALT+SHIFT+t but that chord is keybindings.actions:terminal in the compositor tables, which does not run hypr:killactive", "hyprland.lua binds that chord to"]),
            ("two launcher actions on one key", launcher("t"), None, &["keybindings.actions:terminal [keybindings.actions] vs keybindings.actions:ai"]),
            ("a launcher key that is no chord", launcher("a+b"), None, &["keybindings.actions:ai: desktop chord CTRL+ALT+SHIFT+a+b"]),
            ("one literal bind", String::new(), Some(print), &[]),
            ("a dispatch bind beside the literal", String::new(), Some(&print_twice), &["collision chord print / print: hl.bind(Print) [hyprland.lua] vs hl.bind(print) [hyprland.lua]"]),
        ];
        for (name, extra, lua, want) in &rows {
            t.row(
                name,
                findings(&parse(&format!("{BASE}{extra}")), *lua),
                Ok(want),
            );
        }
        // a rule that takes any word of the command would accept both literals the exec rows above refuse
        for (prog, cmd) in [
            ("alacritty", format!("{term} --action system")),
            ("env", term.to_string()),
        ] {
            assert!(cmd
                .split_whitespace()
                .any(|w| w == prog || w.ends_with(&format!("/{prog}"))));
        }
        // two table entries on one chord collide once; the session's copy of them is not reported again
        let twice = parse(&format!("{BASE}[desktop.hyprland]\nbindings = [ {{ key = \"SUPER + C\", label = \"close\" }}, {{ key = \"super+c\", label = \"copy\" }} ]\n"));
        let lua = "hl.bind(\"SUPER + C\", hl.dsp.window.close())\nhl.bind(\"SUPER\" .. \" + \" .. key, x)\nhl.bind(\n";
        let counted = analyze(&twice, Some(lua)).map(|a| {
            let counts = format!("{} literal, {} dynamic", a.lua_literal, a.lua_dynamic);
            a.findings.into_iter().chain([counts]).collect()
        });
        t.row(
            "one binding in table and session, two tables collide",
            counted,
            Ok(&[
                "collision chord SUPER+c / SUPER+c: desktop.hyprland.bindings:close",
                "1 literal, 2 dynamic",
            ]),
        );

        // the shipped SSOT and its generated session
        let verdict = |root: &Path| {
            let r = check(root);
            match r.could_not_run {
                Some(why) => Err(why),
                None => Ok(r
                    .findings
                    .into_iter()
                    .chain([r.summary])
                    .collect::<Vec<_>>()),
            }
        };
        t.row(
            "the shipped map",
            verdict(&repo()),
            Ok(&["not audited): 0 finding(s)"]),
        );
        let vendor = mios_resolver::resolve_vendor_projection(&repo()).unwrap();
        let session =
            std::fs::read_to_string(repo().join("usr/share/mios/hyprland/hyprland.lua")).unwrap();
        let global = &vendor["keybindings"]["global"];
        let declared = global["bindings"].as_array().unwrap();
        let tiers: BTreeSet<i64> = declared
            .iter()
            .filter_map(|b| b["tier"].as_integer())
            .collect();
        let ids: BTreeSet<&str> = declared.iter().filter_map(|b| b["id"].as_str()).collect();
        let namespaces = str_list(global.get("action_namespaces"));
        let controller = &global["controller"];
        for (rule, holds) in [
            (
                "bypass_mod starts with SUPER",
                global["bypass_mod"].as_str().unwrap().starts_with("SUPER"),
            ),
            (
                "the core namespaces are declared",
                ["hypr", "exec", "quickshell", "mios", "tmux", "readline"]
                    .iter()
                    .all(|n| namespaces.iter().any(|x| x == n)),
            ),
            (
                "at least five reserved terminal chords",
                str_list(global.get("reserved_terminal")).len() >= 5,
            ),
            ("tiers 1 to 3 are used", (1..=3).all(|n| tiers.contains(&n))),
            (
                "every binding id is unique",
                !declared.is_empty() && ids.len() == declared.len(),
            ),
            (
                "the Guide layer maps BTN_TL",
                controller["system_layer"].get("BTN_TL").is_some(),
            ),
            (
                "exclusive_grab is a boolean",
                controller["exclusive_grab"].as_bool().is_some(),
            ),
            (
                "no recovery_argv",
                controller.get("recovery_argv").is_none(),
            ),
        ] {
            t.rows += 1;
            if !holds {
                t.failed
                    .push(format!("[shipped contract] {rule}: no longer true"));
            }
        }
        let with = |rows: &str, lua: &str| {
            let mut v = vendor.clone();
            let more = parse(rows)["keybindings"]["global"]["bindings"].clone();
            v["keybindings"]["global"]["bindings"]
                .as_array_mut()
                .unwrap()
                .extend(more.as_array().unwrap().iter().cloned());
            findings(&v, Some(lua))
        };
        // the console projection [controller.nav.console_actions] gives hypr:killactive
        let closes = format!("{PASS}\nconsole = {{ tmux = \"none\", native = \"tmux:desktop close\", plain = \"none\" }}");
        let concat =
            session.clone() + "\nhl.bind(\"SUPER\" .. \" + \" .. \"F7\", hl.dsp.window.close())\n";
        t.row(
            "shipped: a concatenated literal",
            with(
                &bind(
                    "concat",
                    "SUPER+F7",
                    "hypr:killactive",
                    &format!("realized_by = \"hyprland\"\n{closes}"),
                ),
                &concat,
            ),
            CLEAN,
        );
        t.row("shipped: a concatenated literal that runs something else", with(&bind("concat", "SUPER+F7", "exec:x", REALIZED), &concat), Ok(&["concat: realized_by hyprland on SUPER+f7 but hyprland.lua binds that chord to hl.dsp.window.close(), which does not run exec:x"]));
        t.row(
            "shipped: a compositor chord taken again",
            with(
                &bind("dup", "super+C", "hypr:killactive", &closes),
                &session,
            ),
            Ok(&[
                "close-window [keybindings.global] vs dup [keybindings.global]",
                "dup [keybindings.global] vs desktop.hyprland.bindings:Close window",
                "dup [keybindings.global] vs hl.bind(SUPER + C) [hyprland.lua]",
            ]),
        );
        t.row(
            "shipped: a reserved terminal chord",
            with(
                &bind("steal", "CTRL+c", "exec:x", "contexts = [\"terminal\"]"),
                &session,
            ),
            Ok(&["steal: chord CTRL+c shadows reserved terminal chord"]),
        );
        t.row(
            "shipped: a host chord leaking to the VM",
            with(&bind("leak", "SUPER+F9", "exec:x", ""), &session),
            Ok(&["leak: chord SUPER+f9 is host-bound in vm-passthrough"]),
        );
        t.row(
            "shipped: a bypass without bypass_mod",
            with(
                &bind(
                    "badbypass",
                    "SUPER+F8",
                    "exec:x",
                    &format!("bypass = \"SUPER+SHIFT+F8\"\n{PASS}"),
                ),
                &session,
            ),
            Ok(&["badbypass: bypass \"SUPER+SHIFT+F8\" must use bypass_mod"]),
        );
        t.row(
            "shipped: a realized row nothing binds",
            with(&bind("ghost", "SUPER+F7", "exec:x", REALIZED), &session),
            Ok(&["ghost: realized_by hyprland but no compositor binding for SUPER+f7 exists"]),
        );
        t.row(
            "shipped: the Dock's gesture taken again",
            with(
                &dev(
                    "g1",
                    "SUPER+F8",
                    "touchpad = { chord = \"touchpad:swipe:4:up\", contexts = [\"desktop-2d\"] }",
                ),
                &session,
            ),
            Ok(&[
                "collision gesture touchpad:swipe:4:up: app-drawer vs g1",
                "collision chord touchpad:swipe:4:up",
            ]),
        );
        t.row(
            "shipped: the Dock's console key taken again",
            with(
                &dev(
                    "con",
                    "SUPER+F9",
                    "console = { tmux = \"M-Space\", native = \"none\", plain = \"none\" }",
                ),
                &session,
            ),
            Ok(&["collision console.tmux M-Space: app-drawer vs con"]),
        );
        let launcher = &vendor["keybindings"];
        let modifier = launcher["desktop_modifier"]
            .as_str()
            .unwrap()
            .replace(' ', "+");
        let actions = launcher["actions"].as_array().unwrap();
        let used: Vec<&str> = actions.iter().filter_map(|a| a["key"].as_str()).collect();
        let free = ["y", "z", "j", "q", "k"]
            .into_iter()
            .find(|k| !used.contains(k))
            .unwrap();
        let held = format!(
            "[keybindings.global] vs keybindings.actions:{} [keybindings.actions]",
            actions[0]["id"].as_str().unwrap()
        );
        for (key, want) in [
            (used[0], &[held.as_str(), "[hyprland.lua]"][..]),
            (free, &[]),
        ] {
            t.row(
                &format!("shipped: a row on the launcher chord of {key}"),
                with(&dev("steal", &format!("{modifier}+{key}"), ""), &session),
                Ok(want),
            );
        }
        let ungestured: String = session
            .lines()
            .filter(|l| !l.contains("hl.gesture({"))
            .map(|l| format!("{l}\n"))
            .collect();
        t.row(
            "shipped: the gestures removed",
            findings(&vendor, Some(&ungestured)),
            Ok(&[
                "registers no hl.gesture for touchpad:swipe:4:up",
                "registers no hl.gesture for touchpad:swipe:4:down",
                "registers no hl.gesture for touchpad:swipe:3:left",
                "registers no hl.gesture for touchpad:swipe:3:right",
            ]),
        );
        let edited = |edit: &dyn Fn(&mut Value)| {
            let mut v = vendor.clone();
            edit(&mut v["keybindings"]["global"]);
            findings(&v, Some(&session))
        };
        t.row(
            "shipped: the Guide tap moved off the Dock",
            edited(&|g| g["controller"]["nav"]["desktop"]["BTN_MODE"] = "quickshell:keymap-toggle".into()),
            Ok(&["the Guide single tap on the desktop must be the Dock action \"quickshell:drawer-toggle\"", "app-drawer: controller \"guide:tap\" but the Guide tap"]),
        );
        t.row(
            "shipped: the terminal without its console projection",
            edited(&|g| {
                let rows = g["bindings"].as_array_mut().unwrap();
                let row = rows.iter_mut().find(|r| r["id"].as_str() == Some("terminal"));
                row.unwrap()["console"] = "none".into();
            }),
            Ok(&["terminal: console.native \"none\" but controller.nav.console_actions.new_terminal projects exec:mios-terminal as \"tmux:desktop new\""]),
        );
        let undrawn: Vec<&str> = session
            .lines()
            .filter(|l| !(l.contains("hl.bind(") && l.contains("drawer toggle")))
            .collect();
        assert!(
            undrawn.len() < session.lines().count(),
            "the drawer binds must exist for the row below"
        );
        t.row(
            "shipped: the drawer binds removed",
            findings(&vendor, Some(&undrawn.join("\n"))),
            Ok(&[
                "app-drawer: realized_by hyprland but no compositor binding",
                "app-drawer#also1: realized_by hyprland but no compositor binding for SUPER+r",
                "app-drawer#mouse: realized_by hyprland but no compositor binding for SUPER+mouse:274",
            ]),
        );
        let fullscreen = session.clone() + "\nhl.bind(\"SUPER + F11\", hl.dsp.window.fullscreen({mode=\"fullscreen\",action=\"toggle\"}))\n";
        t.row(
            "shipped: a literal bound twice",
            findings(&vendor, Some(&fullscreen)),
            Ok(&["collision chord SUPER+f11"]),
        );
        let accept = |chord: Value| {
            let mut v = vendor.clone();
            v["keybindings"]["agent"]["accept_chord"] = chord;
            findings(&v, Some(&session))
        };
        t.row(
            "shipped: the accept chord on a reserved chord",
            accept("C-a".into()),
            Ok(&["tmux root key C-a shadows reserved terminal chord"]),
        );
        t.row(
            "shipped: the accept chord on the prefix",
            accept(vendor["keybindings"]["tmux_prefix"].clone()),
            CLEAN,
        );
        let mut native = vendor.clone();
        native["keybindings"]["global"]["native_actions"]["mios:vm-command-modifier"] =
            "shell".into();
        t.row(
            "shipped: an unsupported native realizer",
            findings(&native, Some(&session)),
            Ok(&["native action realizer: mios:vm-command-modifier"]),
        );

        // the subjects themselves
        let tree = tempfile::tempdir().unwrap();
        let mios = tree.path().join("usr/share/mios");
        std::fs::create_dir_all(mios.join("hyprland")).unwrap();
        t.row("no SSOT", verdict(tree.path()), Err("mios.toml is missing"));
        std::fs::write(mios.join("mios.toml"), "not = [toml").unwrap();
        t.row(
            "an SSOT that does not parse",
            verdict(tree.path()),
            Err("the vendor SSOT did not resolve"),
        );
        std::fs::write(mios.join("mios.toml"), BASE).unwrap();
        t.row(
            "no generated session",
            verdict(tree.path()),
            Err("required compositor projection missing/unreadable"),
        );
        std::fs::write(mios.join("hyprland/hyprland.lua"), print).unwrap();
        t.row(
            "a small tree",
            verdict(tree.path()),
            Ok(&["2 declared binding(s), 0 compositor table binding(s), 1 literal"]),
        );
        let doc = tree.path().join(DOC_PATH);
        std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
        std::fs::write(&doc, "| Id | Keyboard |\n|---|---|\n| `app-drawer` | `SUPER+Space`, `SUPER+CTRL+Space` |\n| `gone` | `SUPER+F1` |\n").unwrap();
        t.row(
            "a small tree with a stale doc",
            verdict(tree.path()),
            Ok(&[
                "binding matrix row \"gone\" is not",
                "binding matrix has no row for vm-toggle",
                ": 2 finding(s)",
            ]),
        );
        t.finish();
    }

    /// A controller map in which every MiOS-owned context resolves every input.
    const NAV: &str = r#"
[keybindings]
[[keybindings.actions]]
key = "t"
[keybindings.tmux]
menu_key = "Space"
bindings = [{ key = "h" }, { key = "j" }, { key = "k" }, { key = "l" }, { key = "p" }, { key = "n" }, { key = "w" }, { key = "f" }, { key = "z" }, { key = "y" }]
[keybindings.global]
bypass_mod = "SUPER+CTRL"
action_namespaces = ["hypr", "exec", "quickshell", "mios", "tmux", "readline", "key", "pointer"]
[keybindings.global.action_argv]
"quickshell:keymap-toggle" = ["x"]
"quickshell:drawer-toggle" = ["x"]
[keybindings.global.controller]
mode_override_chord = ["BTN_MODE", "BTN_SELECT"]
[keybindings.global.controller.nav]
enabled = true
flick_on = 0.6
flick_off = 0.3
[keybindings.global.controller.nav.contexts]
desktop-2d = "desktop"
terminal = "terminal"
console = "console"
[keybindings.global.controller.nav.repeat]
BTN_DPAD_UP = [400, 60]
[keybindings.global.controller.nav.desktop]
BTN_SOUTH = ["key:ENTER", "key:SHIFT+ENTER"]
BTN_EAST = ["key:ESC", "key:ALT+LEFT"]
BTN_WEST = ["key:TAB", "key:SHIFT+TAB"]
BTN_DPAD_UP = "key:UP"
BTN_DPAD_DOWN = "key:DOWN"
BTN_DPAD_LEFT = "key:LEFT"
BTN_DPAD_RIGHT = "key:RIGHT"
LS_UP = "pointer:wheel-up"
LS_DOWN = "pointer:wheel-down"
LS_LEFT = "pointer:hwheel-left"
LS_RIGHT = "pointer:hwheel-right"
RS_LEFT = "hypr:movefocus left"
RS_RIGHT = "hypr:movefocus right"
RS_UP = "hypr:movefocus up"
RS_DOWN = "hypr:movefocus down"
BTN_TL2 = "key:CTRL+SHIFT+TAB"
BTN_TR2 = "key:CTRL+TAB"
BTN_SELECT = ["key:COMPOSE", "quickshell:keymap-toggle"]
BTN_MODE = "quickshell:drawer-toggle"
BTN_THUMBL = "key:CTRL+t"
BTN_THUMBR = "key:CTRL+0"
[keybindings.global.controller.nav.terminal_tmux]
inherits = "desktop"
RS_LEFT = "tmux:focus left"
BTN_TL2 = "tmux:key p"
[keybindings.global.controller.nav.terminal_plain]
inherits = "desktop"
BTN_SELECT = ["none", "quickshell:keymap-toggle"]
[keybindings.global.controller.nav.console_plain]
BTN_SOUTH = "key:ENTER"
BTN_EAST = ["key:ESC", "key:CTRL+c"]
BTN_WEST = ["key:TAB", "key:SHIFT+TAB"]
BTN_DPAD_UP = "key:UP"
BTN_DPAD_DOWN = "key:DOWN"
BTN_DPAD_LEFT = "key:LEFT"
BTN_DPAD_RIGHT = "key:RIGHT"
LS_UP = "none"
LS_DOWN = "none"
LS_LEFT = "none"
LS_RIGHT = "none"
RS_UP = "none"
RS_DOWN = "none"
RS_LEFT = "none"
RS_RIGHT = "none"
BTN_TL2 = "none"
BTN_TR2 = "none"
BTN_TL = "none"
BTN_TR = "none"
BTN_NORTH = "none"
BTN_SELECT = "none"
BTN_START = "none"
BTN_MODE = "none"
BTN_THUMBL = "none"
BTN_THUMBR = "none"
TOGGLE_CHORD = "mios:graphical-vt"
[keybindings.global.controller.nav.console_tmux]
inherits = "console_plain"
BTN_MODE = "tmux:menu"
BTN_SELECT = ["tmux:key w", "tmux:keymap"]
[desktop.hyprland.hypr3d.controller]
toggle_chord = ["BTN_THUMBL", "BTN_THUMBR"]
jump_button = "BTN_SOUTH"
crouch_button = "BTN_WEST"
"#;

    fn audit(toml: &str) -> Result<Vec<String>, String> {
        let v: Value = toml.parse().map_err(|e| format!("fixture: {e}"))?;
        Ok(inspect(&v))
    }

    fn inspect(v: &Value) -> Vec<String> {
        let global = &v["keybindings"]["global"];
        let list = |key: &str| str_list(global.get(key)).into_iter().collect();
        let implemented = global
            .get("action_argv")
            .and_then(Value::as_table)
            .map(|argv| argv.keys().cloned().collect())
            .unwrap_or_default();
        controller_audit(
            v,
            &list("action_namespaces"),
            &implemented,
            &list("planned_actions"),
            global.get("native_actions").and_then(Value::as_table),
        )
    }

    /// The stick and trigger rows every profile of the camera app carries.
    const MON_ROWS: &str = r#"LS_LEFT = "key:ALT+4"
LS_RIGHT = "key:ALT+6"
LS_UP = "key:ALT+8"
LS_DOWN = "key:ALT+2"
RS_LEFT = "key:ALT+7"
RS_RIGHT = "key:ALT+9"
RS_UP = "key:ALT+3"
RS_DOWN = "key:ALT+1"
BTN_TL2 = "key:ALT+MINUS"
BTN_TR2 = "key:ALT+EQUAL"
BTN_THUMBL = "key:ALT+z"
BTN_THUMBR = "key:ALT+5"
"#;

    /// `nav` with a foreground camera app over its base profiles.
    fn with_mon(nav: &str) -> String {
        let mut out = nav.replacen(
            "flick_off = 0.3",
            "flick_off = 0.3\napp_poll_ms = 250\napp_query_timeout_ms = 150",
            1,
        );
        out += r#"
[keybindings.global.controller.nav.apps.mon]
exe = ["/usr/bin/mios-mons"]
user_exe = ["/home/mios/.local/bin/mios-mons-sample"]
camera = true
contexts = { terminal = "mon", console = "mon_console" }
[keybindings.global.controller.nav.apps.mon.repeat]
LS_UP = [200, 70]
RS_UP = [200, 70]
RS_DOWN = [200, 70]
BTN_TL2 = [250, 90]
"#;
        for (profile, base) in [
            ("mon_tmux", "terminal_tmux"),
            ("mon_plain", "terminal_plain"),
            ("mon_console_tmux", "console_tmux"),
            ("mon_console_plain", "console_plain"),
        ] {
            out += &format!(
                "[keybindings.global.controller.nav.{profile}]\ninherits = \"{base}\"\n{MON_ROWS}"
            );
        }
        out
    }

    /// The controller map, held to what mios-inputd accepts: it refuses a bad base map whole and drops a bad app layer,
    /// and the gate fails the tree for both.
    #[test]
    fn controller_map() {
        let mut t = Table::default();
        let menu = NAV.replacen(
            "BTN_TL2 = \"tmux:key p\"",
            "BTN_TL2 = \"tmux:key Space\"",
            1,
        );
        t.edits(
            "menu key",
            &menu, &audit,
            &[(
                "unbound",
                "menu_key = \"Space\"\n",
                "",
                &["tmux:key \"Space\" is not a prefix key", "controller.nav.console_tmux.BTN_MODE: tmux:menu needs [keybindings.tmux].menu_key", "controller.nav console (console_tmux).BTN_MODE: tmux:menu needs [keybindings.tmux].menu_key"],
            )],
        );
        t.edits("nav", NAV, &audit, &[
            ("\"app\" is not a nav value", "BTN_MODE = \"quickshell:drawer-toggle\"", "BTN_MODE = \"app\"", &["\"app\" is not a nav value"]),
            ("an empty value", "BTN_MODE = \"quickshell:drawer-toggle\"", "BTN_MODE = \"\"", &["use \"none\" to unbind"]),
            ("no namespace", "BTN_MODE = \"quickshell:drawer-toggle\"", "BTN_MODE = \"bogus\"", &["must be <namespace>:<verb>"]),
            ("a compositor action on the console", "BTN_MODE = \"tmux:menu\"", "BTN_MODE = \"hypr:killactive\"", &["cannot run on the console"]),
            ("an unbound prefix key", "BTN_TL2 = \"tmux:key p\"", "BTN_TL2 = \"tmux:key q\"", &["tmux:key \"q\" is not a prefix key"]),
            ("tmux:menu without a menu key", "menu_key = \"Space\"\n", "", &["controller.nav.console_tmux.BTN_MODE: tmux:menu needs [keybindings.tmux].menu_key", "controller.nav console (console_tmux).BTN_MODE: tmux:menu needs [keybindings.tmux].menu_key"]),
            ("an unknown tmux verb", "RS_LEFT = \"tmux:focus left\"", "RS_LEFT = \"tmux:warp left\"", &["unknown tmux verb"]),
            ("North remapped", "BTN_THUMBR = \"key:CTRL+0\"", "BTN_THUMBR = \"key:CTRL+0\"\nBTN_NORTH = \"key:F\"", &["desktop-2d (desktop): BTN_NORTH is owned by the capture contract", "terminal (terminal_tmux): BTN_NORTH is owned by the capture contract", "terminal (terminal_plain): BTN_NORTH is owned by the capture contract"]),
            ("a captured context", "desktop-2d = \"desktop\"", "desktop-2d = \"desktop\"\napp-capture = \"desktop\"", &["captured contexts belong to the app"]),
            ("the room context", "desktop-2d = \"desktop\"", "desktop-2d = \"desktop\"\ndesktop-3d = \"desktop\"", &["the room has its own map"]),
            ("tmux_sockets is text", "flick_off = 0.3", "flick_off = 0.3\ntmux_sockets = \"mios-human\"", &["tmux_sockets: must be a list"]),
            ("a socket name with a space", "flick_off = 0.3", "flick_off = 0.3\ntmux_sockets = [\"mios human\"]", &["tmux_sockets: must be a list"]),
            ("the wheel on the console", "BTN_START = \"none\"", "BTN_START = \"pointer:wheel-up\"", &["console (console_plain).BTN_START: action \"pointer:wheel-up\" cannot run on the console", "console (console_tmux).BTN_START: action \"pointer:wheel-up\" cannot run on the console", "controller.nav.console_plain.BTN_START: pointer: is the analog wheel; only LS_*/RS_* can drive it"]),
            ("cursor mode on a console stick", "RS_UP = \"none\"", "RS_UP = \"pointer:cursor\"", &["controller.nav.console_plain.RS_UP: pointer:cursor toggles cursor mode; only a button can fire it", "console (console_tmux).RS_UP: pointer:cursor toggles cursor mode; only a button can fire it", "console (console_plain).RS_UP: pointer:cursor toggles cursor mode; only a button can fire it"]),
            ("cursor mode on the toggle chord", "TOGGLE_CHORD = \"mios:graphical-vt\"", "TOGGLE_CHORD = \"pointer:cursor\"", &["controller.nav.console_plain.TOGGLE_CHORD: pointer:cursor toggles cursor mode; only a button can fire it", "console (console_tmux).TOGGLE_CHORD: pointer:cursor toggles cursor mode; only a button can fire it", "console (console_plain).TOGGLE_CHORD: pointer:cursor toggles cursor mode; only a button can fire it"]),
            ("an inherits cycle", "inherits = \"console_plain\"", "inherits = \"console_tmux\"", &["inherits cycle"]),
            ("one entry in a tap/hold pair", "BTN_SOUTH = [\"key:ENTER\", \"key:SHIFT+ENTER\"]", "BTN_SOUTH = [\"key:ENTER\"]", &["value must be"]),
            ("flick_off above flick_on", "flick_off = 0.3", "flick_off = 0.7", &["flick_off"]),
            ("override and toggle share a button", "mode_override_chord = [\"BTN_MODE\", \"BTN_SELECT\"]", "mode_override_chord = [\"BTN_MODE\", \"BTN_THUMBL\"]", &["share BTN_THUMBL"]),
            ("two room roles on one button", "crouch_button = \"BTN_WEST\"", "crouch_button = \"BTN_SOUTH\"", &["both use BTN_SOUTH"]),
            ("an unknown repeat input", "BTN_DPAD_UP = [400, 60]", "BTN_BOGUS = [400, 60]", &["repeat.BTN_BOGUS"]),
            ("a virtual pad on the console", "console = \"console\"", "console = \"vpad\"", &["the console has no virtual-pad consumer"]),
            ("a repeat out of range", "BTN_DPAD_UP = [400, 60]", "BTN_DPAD_UP = [10, 5]", &["repeat.BTN_DPAD_UP: needs a known input and [delay_ms, rate_ms], delay 50..=5000"]),
            ("flick_off above the default flick_on", "flick_on = 0.6\nflick_off = 0.3", "flick_off = 0.7", &["flick_off (0.7) < flick_on (0.6)"]),
            ("flick_on is text", "flick_on = 0.6", "flick_on = \"high\"", &["flick_on and flick_off must be numbers"]),
            ("the wheel on a button", "BTN_SOUTH = [\"key:ENTER\", \"key:SHIFT+ENTER\"]", "BTN_SOUTH = \"pointer:wheel-up\"", &["only LS_*/RS_* can drive it"]),
            ("an unknown pointer verb", "LS_UP = \"pointer:wheel-up\"", "LS_UP = \"pointer:scroll-up\"", &["unknown pointer verb"]),
            ("the wheel in a tap/hold pair", "LS_LEFT = \"pointer:hwheel-left\"", "LS_LEFT = [\"pointer:hwheel-left\", \"none\"]", &["LS_LEFT: pointer: is analog and cannot be a tap or hold", "LS_LEFT: a stick direction takes one action"]),
            ("a tap/hold pair on Guide", "BTN_MODE = \"quickshell:drawer-toggle\"", "BTN_MODE = [\"quickshell:drawer-toggle\", \"quickshell:keymap-toggle\"]", &["BTN_MODE takes one tap action"]),
            ("a tap/hold pair on a stick", "RS_UP = \"hypr:movefocus up\"", "RS_UP = [\"hypr:movefocus up\", \"hypr:movefocus down\"]", &["a stick direction takes one action"]),
            ("a tap/hold pair on the toggle chord", "TOGGLE_CHORD = \"mios:graphical-vt\"", "TOGGLE_CHORD = [\"mios:graphical-vt\", \"none\"]", &["the toggle chord takes one action"]),
            ("tmux:focus a bad direction", "RS_LEFT = \"tmux:focus left\"", "RS_LEFT = \"tmux:focus west\"", &["tmux:focus takes left, right, up or down"]),
            ("tmux:focus without its prefix key", "bindings = [{ key = \"h\" }, ", "bindings = [", &["tmux:focus needs the prefix key h"]),
            ("an argument tmux:page-up does not take", "BTN_TL2 = \"tmux:key p\"", "BTN_TL2 = \"tmux:page-up now\"", &["tmux:page-up takes no argument"]),
            ("an unmapped input", "BTN_EAST = [\"key:ESC\", \"key:ALT+LEFT\"]\n", "", &["desktop-2d (desktop): BTN_EAST unmapped", "terminal (terminal_plain): BTN_EAST unmapped", "terminal (terminal_tmux): BTN_EAST unmapped"]),
            ("none counts as mapped", "BTN_EAST = [\"key:ESC\", \"key:ALT+LEFT\"]", "BTN_EAST = \"none\"", &[]),
            ("the menu key is a prefix key", "BTN_TL2 = \"tmux:key p\"", "BTN_TL2 = \"tmux:key Space\"", &[]),
            ("clone_ff_effects_max 0", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nclone_ff_effects_max = 0\n", &[]),
            ("clone_ff_effects_max 16", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nclone_ff_effects_max = 16\n", &[]),
            ("clone_ff_effects_max 96", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nclone_ff_effects_max = 96\n", &[]),
            ("clone_ff_effects_max 97", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nclone_ff_effects_max = 97\n", &["controller.clone_ff_effects_max: a whole number of effects"]),
            ("clone_ff_effects_max -1", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nclone_ff_effects_max = -1\n", &["controller.clone_ff_effects_max: a whole number of effects"]),
            ("clone_ff_effects_max \"16\"", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nclone_ff_effects_max = \"16\"\n", &["controller.clone_ff_effects_max: a whole number of effects"]),
            ("clone_ff_effects_max 1.5", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nclone_ff_effects_max = 1.5\n", &["controller.clone_ff_effects_max: a whole number of effects"]),
            ("teleport in the shipped order", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { enabled = false, identity_sources = [\"usb_serial\", \"uniq\", \"phys\"] }\n", &[]),
            ("teleport with one source", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { identity_sources = [\"uniq\"] }\n", &[]),
            ("teleport with an unknown source", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { identity_sources = [\"usb_serial\", \"serial\"] }\n", &["identity_sources: unknown source \"serial\""]),
            ("teleport with no source", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { identity_sources = [] }\n", &["identity_sources: one or more distinct sources"]),
            ("teleport with a repeated source", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { identity_sources = [\"uniq\", \"uniq\"] }\n", &["identity_sources: one or more distinct sources"]),
            ("teleport sources as text", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { identity_sources = \"uniq\" }\n", &["identity_sources: one or more distinct sources"]),
            ("teleport.enabled as text", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { enabled = \"yes\" }\n", &["controller.teleport.enabled: must be a boolean"]),
            ("an unknown teleport key", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = { relay = true }\n", &["controller.teleport.relay: unknown key"]),
            ("teleport is not a table", "[keybindings.global.controller]\n", "[keybindings.global.controller]\nteleport = 1\n", &["controller.teleport: must be a table"]),
        ]);

        // settings, class contexts and cursor mode the daemon accepts beside the base map
        let schema = NAV
            .replacen("[keybindings.global.controller.nav.terminal_tmux]", "[keybindings.global.controller.nav.gamenav]\ninherits = \"desktop\"\nBTN_NORTH = \"none\"\n[keybindings.global.controller.nav.terminal_tmux]", 1)
            .replacen("flick_off = 0.3\n", "flick_off = 0\ntmux_sockets = [\"mios-human\", \"mios-nested\"]\n", 1)
            .replacen("desktop-2d = \"desktop\"", "desktop-2d = \"desktop\"\ngame = \"gamenav\"\nvm-passthrough = \"desktop\"", 1)
            .replacen("BTN_START = \"none\"", "BTN_START = \"pointer:cursor\"", 1)
            .replacen("BTN_SELECT = [\"tmux:key w\", \"tmux:keymap\"]", "BTN_SELECT = [\"tmux:key w\", \"tmux:keymap\"]\nBTN_START = [\"tmux:key y\", \"pointer:cursor\"]", 1);
        t.edits(
            "schema",
            &schema,
            &audit,
            &[
                (
                    "a class profile takes North",
                    "BTN_NORTH = \"none\"\n[",
                    "BTN_NORTH = \"key:F\"\n[",
                    &["controller.nav game (gamenav): BTN_NORTH is owned by the capture contract"],
                ),
                (
                    "cursor mode on a desktop stick",
                    "RS_LEFT = \"hypr:movefocus left\"",
                    "RS_LEFT = \"pointer:cursor\"",
                    &["controller.nav.desktop.RS_LEFT: pointer:cursor toggles cursor mode"],
                ),
            ],
        );
        let shell = schema.replacen(
            "console = \"console\"",
            "console = \"console\"\nshell = \"shell\"",
            1,
        ) + r#"
[keybindings.global.controller.nav.shell]
inherits = "desktop"
BTN_NORTH = "key:COMPOSE"
BTN_TL = "key:PAGEUP"
BTN_TR = "key:PAGEDOWN"
BTN_START = "key:ENTER"
TOGGLE_CHORD = "key:ESC"
BTN_SELECT = "none"
BTN_MODE = "key:ESC"
LS_UP = "none"
LS_DOWN = "none"
LS_LEFT = "none"
LS_RIGHT = "none"
RS_UP = "none"
RS_DOWN = "none"
RS_LEFT = "none"
RS_RIGHT = "none"
"#;
        t.edits("shell", &shell, &audit, &[
            ("a compositor action", "BTN_NORTH = \"key:COMPOSE\"", "BTN_NORTH = \"hypr:killactive\"", &["controller.nav shell (shell).BTN_NORTH: shell navigation uses key: or none"]),
            ("a virtual pad", "shell = \"shell\"", "shell = \"vpad\"", &["contexts.shell: shell has no virtual-pad consumer"]),
        ]);

        // the verified foreground-app layer
        let mon = with_mon(NAV);
        let app = "[keybindings.global.controller.nav.apps.mon]\n";
        let exe = "exe = [\"/usr/bin/mios-mons\"]";
        let user_exe = "user_exe = [\"/home/mios/.local/bin/mios-mons-sample\"]";
        let terminal = "terminal = \"mon\", console";
        let plain = format!("inherits = \"terminal_plain\"\n{MON_ROWS}");
        let plain_focus = plain.replace("RS_UP = \"key:ALT+3\"", "RS_UP = \"tmux:focus up\"");
        t.edits("app", &mon, &audit, &[
            ("a relative exe", exe, "exe = [\"usr/bin/mios-mons\"]", &["apps.mon.exe: 1 to 8 absolute paths"]),
            ("a bare exe name", exe, "exe = [\"sample\"]", &["apps.mon.exe: 1 to 8 absolute paths"]),
            ("no exe", exe, "exe = []", &["apps.mon.exe: 1 to 8 absolute paths"]),
            ("a bare user_exe name", user_exe, "user_exe = [\"mios-mons-sample\"]", &["apps.mon.user_exe: 0 to 8 absolute paths without empty, . or .. components (never a basename)"]),
            ("a user_exe with ..", user_exe, "user_exe = [\"/home/mios/../x\"]", &["apps.mon.user_exe"]),
            ("refines the room", terminal, "desktop-3d = \"mon\", console", &["contexts.desktop-3d: an app refines only the terminal or console context"]),
            ("refines the shell", terminal, "shell = \"mon\", console", &["contexts.shell: an app refines only the terminal or console context"]),
            ("names no profile", terminal, "terminal = \"missing\", console", &["contexts.terminal: no profile missing"]),
            ("repeat without camera", "camera = true", "camera = false", &["apps.mon.repeat: only a camera app"]),
            ("camera is not a boolean", "camera = true", "camera = \"yes\"", &["apps.mon.camera: must be a boolean", "apps.mon.repeat: only a camera app"]),
            ("the toggle chord repeats", "RS_UP = [200, 70]\nRS_DOWN", "TOGGLE_CHORD = [200, 70]\nRS_DOWN", &["apps.mon.repeat.TOGGLE_CHORD: the toggle chord never repeats"]),
            ("a repeat delay below 50 ms", "RS_UP = [200, 70]\nRS_DOWN", "RS_UP = [49, 70]\nRS_DOWN", &["apps.mon.repeat.RS_UP: [delay_ms, rate_ms], delay 50..=5000"]),
            ("app_poll_ms too low", "app_poll_ms = 250", "app_poll_ms = 49", &["app_poll_ms: an integer in 50..=2000"]),
            ("app_poll_ms too high", "app_poll_ms = 250", "app_poll_ms = 2001", &["app_poll_ms: an integer in 50..=2000"]),
            ("the query outlasts the poll", "app_query_timeout_ms = 150", "app_query_timeout_ms = 300", &["app_query_timeout_ms must not exceed app_poll_ms"]),
            ("no query timeout", "app_query_timeout_ms = 150\n", "", &["controller.nav.apps needs controller.nav.app_poll_ms and app_query_timeout_ms"]),
            ("an upper-case app name", app, "[keybindings.global.controller.nav.apps.Mon]\n", &["apps.Mon: an app name is [a-z0-9_]{1,32}", "apps.mon.exe", "apps.mon.camera", "apps.mon.repeat", "apps.mon.contexts"]),
            ("a pause without start_options", app, "[keybindings.global.controller.nav.apps.mon]\nstart_action = \"key:p\"\n", &["apps.mon.start_action requires controller.nav.start_options"]),
            ("a pause that is no pause", app, "[keybindings.global.controller.nav.apps.mon]\nstart_action = \"exec:x\"\n", &["apps.mon.start_action: must be key:o, key:F1, key:p", "apps.mon.start_action requires"]),
            ("an unknown key", app, "[keybindings.global.controller.nav.apps.mon]\nlauncher = \"x\"\n", &["apps.mon.launcher: unknown key"]),
            ("Start remapped", "inherits = \"terminal_tmux\"\n", "inherits = \"terminal_tmux\"\nBTN_START = \"key:ENTER\"\n", &["app mon (mon_tmux): BTN_START is owned by the capture contract"]),
            ("a camera stick runs tmux", &plain, &plain_focus, &["app mon (mon_plain).RS_UP: a camera app's stick rows are key: or none"]),
            ("a compositor action on the console", "inherits = \"console_plain\"\nLS_LEFT", "inherits = \"console_plain\"\nBTN_SOUTH = \"hypr:movefocus left\"\nLS_LEFT", &["app mon (mon_console_plain).BTN_SOUTH: action \"hypr:movefocus left\" cannot run on the console"]),
            ("a right-stick repeat outside the app", "BTN_DPAD_UP = [400, 60]", "BTN_DPAD_UP = [400, 60]\nRS_UP = [400, 60]", &["nav.repeat.RS_UP: right-stick flicks repeat only inside a camera app"]),
        ]);

        // global capture and zoom chords, and Start as each app's own pause key
        let mut chords = with_mon(
            &NAV.replacen("mode_override_chord = [\"BTN_MODE\", \"BTN_SELECT\"]", "mode_override_chord = [\"BTN_MODE\", \"BTN_SELECT\"]\nglobal_capture_toggle = true\nwindow_zoom_chord = [\"BTN_SELECT\", \"BTN_START\"]", 1)
                .replacen("enabled = true\nflick_on", "enabled = true\nstart_options = true\nflick_on", 1)
                .replace("TOGGLE_CHORD = \"mios:graphical-vt\"", "TOGGLE_CHORD = \"none\""),
        );
        chords = chords.replace("\nLS_LEFT = \"key:ALT+4\"\n", "\nBTN_SELECT = \"key:o\"\nBTN_START = \"key:p\"\nLS_LEFT = \"key:ALT+4\"\n")
            + "\n[keybindings.global.controller.nav.console_actions]\nworkspace_next = { action = \"hypr:workspace e+1\", native = \"tmux:session-next\" }\n";
        let toggle = "toggle_chord = [\"BTN_THUMBL\", \"BTN_THUMBR\"]";
        let zoom = "window_zoom_chord = [\"BTN_SELECT\", \"BTN_START\"]";
        let two_toggles =
            "global_capture_toggle: requires two distinct non-Guide physical toggle_chord buttons";
        let two_zooms = "window_zoom_chord: requires two distinct non-Guide physical buttons";
        t.edits("chords", &chords, &audit, &[
            ("a repeated toggle button", toggle, "toggle_chord = [\"BTN_THUMBL\", \"BTN_THUMBR\", \"BTN_THUMBL\"]", &[two_toggles]),
            ("a toggle entry that is a number", toggle, "toggle_chord = [\"BTN_THUMBL\", 1, \"BTN_THUMBR\"]", &[two_toggles]),
            ("a stick in the toggle", toggle, "toggle_chord = [\"BTN_THUMBL\", \"LS_UP\"]", &[two_toggles]),
            ("the same zoom button twice", zoom, "window_zoom_chord = [\"BTN_SELECT\", \"BTN_SELECT\"]", &[two_zooms]),
            ("Guide in the zoom chord", zoom, "window_zoom_chord = [\"BTN_MODE\", \"BTN_START\"]", &[two_zooms]),
            ("a zoom entry that is a number", zoom, "window_zoom_chord = [1]", &[two_zooms]),
            ("zoom overlaps the toggle", zoom, "window_zoom_chord = [\"BTN_THUMBL\", \"BTN_START\"]", &["window_zoom_chord: must not overlap the capture toggle_chord"]),
            ("Start is not the app's menu key", "BTN_START = \"key:p\"", "BTN_START = \"key:CTRL+z\"", &["app mon (mon_tmux): Start pause/options requires an app-owned menu/pause key"]),
            ("Start remapped outside an app", "BTN_START = \"none\"", "BTN_START = [\"tmux:key y\", \"pointer:cursor\"]", &["controller.nav console (console_tmux): Start pause/options", "controller.nav console (console_plain): Start pause/options"]),
            ("a console projection that needs a compositor", "native = \"tmux:session-next\"", "native = \"hypr:killactive\"", &["workspace_next.native: action \"hypr:killactive\" cannot run on the console", "workspace_next: requires one validated native console projection"]),
        ]);

        // the right-stick focus gesture: absent is the magnitude-flick policy, present is all seven fields in range
        let gesture = with_mon(&format!("{NAV}\n[keybindings.global.controller.nav.focus_gesture]\nneutral_pct = 0.15\nneutral_ms = 80\nrise_pct = 0.9\nrise_ms = 120\ndirection_deg = 20\nreturn_ms = 250\ncooldown_ms = 400\n"));
        t.edits(
            "focus gesture",
            &gesture,
            &audit,
            &[
                (
                    "neutral_pct too high",
                    "neutral_pct = 0.15",
                    "neutral_pct = 0.6",
                    &["neutral_pct: 0 < x <= 0.5"],
                ),
                (
                    "rise below neutral",
                    "rise_pct = 0.9",
                    "rise_pct = 0.1",
                    &["rise_pct: neutral_pct < x <= 1"],
                ),
                (
                    "neutral_ms zero",
                    "neutral_ms = 80",
                    "neutral_ms = 0",
                    &["neutral_ms: 1..=2000 ms"],
                ),
                (
                    "rise_ms too long",
                    "rise_ms = 120",
                    "rise_ms = 2001",
                    &["rise_ms: 1..=2000 ms"],
                ),
                (
                    "direction too wide",
                    "direction_deg = 20",
                    "direction_deg = 46",
                    &["direction_deg: 1..=45 degrees"],
                ),
                (
                    "return_ms zero",
                    "return_ms = 250",
                    "return_ms = 0",
                    &["return_ms: 1..=2000 ms"],
                ),
                (
                    "cooldown too long",
                    "cooldown_ms = 400",
                    "cooldown_ms = 5001",
                    &["cooldown_ms: 0..=5000 ms"],
                ),
                (
                    "neutral_ms is text",
                    "neutral_ms = 80",
                    "neutral_ms = \"slow\"",
                    &["neutral_ms: a whole number of milliseconds is required"],
                ),
                (
                    "a missing field",
                    "cooldown_ms = 400\n",
                    "",
                    &[
                        "cooldown_ms: a whole number of milliseconds is required",
                        "cooldown_ms: required together with the rest of the table",
                    ],
                ),
            ],
        );

        // the staged all-steps SSOT: every "#@<STEP>" line enabled, every "@drop" line removed
        let staged = repo().join("docs/design/mios-global-bindings-staged.patch.toml");
        let staged =
            std::fs::read_to_string(&staged).map_err(|e| format!("{}: {e}", staged.display()));
        let applied = staged.map(|text| {
            text.lines()
                .filter(|line| !line.contains("# @drop:"))
                .map(|line| match line.strip_prefix("#@") {
                    Some(step) => step.split_once(' ').map_or("", |(_, row)| row),
                    None => line,
                })
                .collect::<Vec<_>>()
                .join("\n")
        });
        t.row(
            "the staged map",
            applied.and_then(|text| audit(&text)),
            CLEAN,
        );

        let mut vendor: Value = std::fs::read_to_string(repo().join("usr/share/mios/mios.toml"))
            .unwrap()
            .parse()
            .unwrap();
        t.row("the shipped map", Ok(inspect(&vendor)), CLEAN);
        for verb in ["kill-server", "snap-left extra", ""] {
            vendor["keybindings"]["global"]["controller"]["nav"]["console_actions"]
                ["close_window"]["native"] = format!("tmux:desktop {verb}").into();
            let want = format!("close_window.native: unsupported tmux desktop action {verb:?}");
            let mut want = vec![want.as_str()];
            if verb.is_empty() {
                want.push("close_window: requires one validated native console projection");
            }
            t.row(
                &format!("shipped: tmux desktop {verb:?}"),
                Ok(inspect(&vendor)),
                Ok(&want),
            );
        }
        t.finish();
    }

    /// The mouse, touch, touchpad, controller, console and remote columns of a row, and the gestures the session registers.
    #[test]
    fn device_columns() {
        const LEAK: &str = "is host-bound in vm-passthrough but does not use bypass_mod SUPER+CTRL";
        let mut t = Table::default();
        let on = |rows: &str, lua: Option<&str>| findings(&parse(&format!("{BASE}{rows}")), lua);

        for col in DEVICE_COLUMNS {
            let short = BASE.replacen(&format!("{col} = \"none\"\n"), "", 1);
            let want = format!(
                "app-drawer: no {col} column (a host row gives every device a binding or \"none\")"
            );
            t.row(
                &format!("a host row without {col}"),
                findings(&parse(&short), None),
                Ok(&[&want]),
            );
        }
        // an app row documents a chord or gesture of the focused application: no host component binds it
        let doc = "[[keybindings.global.bindings]]\nid = \"doc\"\ntier = 3\nchord = \"ALT+s\"\naction = \"readline:x\"\ncontexts = [\"terminal\"]\nscope = \"app\"\n";
        t.row("an app row without columns", on(doc, None), CLEAN);
        let own = format!("{doc}touch = \"touch:tap:3\"\n");
        t.row("an app row's own gesture", on(&own, None), CLEAN);

        // the columns of one row: (columns, findings)
        let one: &[(&str, &[&str])] = &[
            ("mouse = { chord = \"SUPER+mouse:274\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("mouse = { chord = \"SUPER+SHIFT+mouse_up\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("mouse = \"SUPER+CTRL+mouse:275\"", &[]),
            ("mouse = { chord = \"SUPER+mouse:274\", contexts = [\"desktop-2d\", \"desktop-3d\"] }", &[]),
            ("mouse = { chord = \"SUPER+mouse:274\", bypass = \"SUPER+CTRL+mouse:274\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touch = { chord = \"touch:edge:bottom:up\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touchpad = { chord = \"touchpad:swipe:4:up\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touchpad = { chord = \"touchpad:swipe:3:left\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touchpad = { chord = \"touchpad:pinch:2:in\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touchpad = \"SUPER+CTRL+touchpad:swipe:5:down\"", &[]),
            ("controller = \"guide:tap\"", &[]),
            ("controller = [\"guide:double\", \"BTN_THUMBL+BTN_THUMBR\"]", &[]),
            ("mouse = \"\"", &["dev: mouse \"\": \"\" is not a value; use \"none\" to unbind"]),
            ("mouse = \"SUPER+a\"", &["is not a mouse token"]),
            ("mouse = \"SUPER+middle\"", &["is not a mouse token"]),
            ("mouse = \"SUPER+mouse:280\"", &["is not a mouse token"]),
            ("mouse = \"SUPER+touch:tap:3\"", &["is not a mouse token"]),
            ("mouse = 3", &["dev: mouse must be \"none\", a device chord or"]),
            ("mouse = { chord = \"none\", bypass = \"SUPER+CTRL+mouse:274\" }", &["mouse.bypass needs a mouse chord"]),
            ("mouse = { chord = \"none\", button = 3 }", &["mouse.button is not a field"]),
            ("mouse = { passthrough = [] }", &["mouse.chord must be a device chord"]),
            ("touch = \"touch:swipe:2:up\"", &["touch:swipe takes 3..=5 fingers"]),
            ("touch = \"touch:swipe:9:up\"", &["touch:swipe takes 3..=5 fingers"]),
            ("touch = \"touch:edge:bottom:down\"", &["swipes off the screen"]),
            ("touch = \"touchpad:swipe:3:up\"", &["is not a touch gesture token"]),
            ("touchpad = \"touchpad:pinch:2:up\"", &["touchpad:pinch takes in or out"]),
            ("touchpad = \"SUPER+F1\"", &["is not a touchpad gesture token"]),
            ("controller = \"guide:triple\"", &["dev: controller \"guide:triple\""]),
            ("controller = \"BTN_SELECT:double\"", &["unknown controller edge"]),
            ("controller = \"\"", &["\"\" is not a value"]),
            ("controller = [\"none\", \"guide:tap\"]", &["\"none\" stands alone"]),
            ("controller = 4", &["controller must be \"none\", a controller token or a list"]),
            // the row's keyboard passthrough covers no device chord; a bare click or wheel is the application's
            ("mouse = \"SUPER+mouse:274\"", &[&format!("dev: mouse chord SUPER+mouse:274 {LEAK}")]),
            ("mouse = { chord = \"SUPER+mouse:274\" }", &[&format!("dev: mouse chord SUPER+mouse:274 {LEAK}")]),
            ("touch = \"touch:edge:bottom:up\"", &[&format!("dev: touch chord touch:edge:bottom:up {LEAK}")]),
            ("touchpad = \"touchpad:swipe:4:up\"", &[&format!("dev: touchpad chord touchpad:swipe:4:up {LEAK}")]),
            ("mouse = { chord = \"SUPER+mouse:274\", bypass = \"SUPER+SHIFT+mouse:274\", passthrough = [\"vm-passthrough\"] }", &["mouse.bypass \"SUPER+SHIFT+mouse:274\" must use bypass_mod SUPER+CTRL"]),
            ("mouse = { chord = \"mouse:274\", passthrough = [\"vm-passthrough\"] }", &["mouse chord mouse:274 has no modifier"]),
            ("mouse = { chord = \"mouse_up\", passthrough = [\"vm-passthrough\"] }", &["mouse chord mouse_up has no modifier"]),
            ("mouse = { chord = \"SUPER+mouse:274\", contexts = [\"console\"] }", &["mouse chord SUPER+mouse:274 cannot be bound on the console"]),
            ("mouse = { chord = \"SUPER+mouse:274\", contexts = [\"lobby\"] }", &["mouse: unknown context \"lobby\""]),
            // a gesture nothing can sense is a dead binding
            ("touch = { chord = \"touch:swipe:3:down\", passthrough = [\"vm-passthrough\"] }", &["dev: touch gesture touch:swipe:3:down has no realizer: the shell senses touch:edge:bottom:up alone"]),
            ("touch = { chord = \"touch:edge:top:down\", passthrough = [\"vm-passthrough\"] }", &["dev: touch gesture touch:edge:top:down has no realizer"]),
            ("touch = { chord = \"touch:tap:3\", passthrough = [\"vm-passthrough\"] }", &["dev: touch gesture touch:tap:3 has no realizer"]),
            ("touch = \"SUPER+CTRL+touch:edge:bottom:up\"", &["dev: touch gesture SUPER+CTRL+touch:edge:bottom:up has no realizer"]),
            ("touchpad = { chord = \"touchpad:hold:3\", passthrough = [\"vm-passthrough\"] }", &["dev: touchpad gesture touchpad:hold:3 has no realizer: the compositor's hl.gesture binds swipes and pinches, not holds"]),
            ("console = { tmux = \"none\", native = \"none\", plain = \"none\" }", &[]),
            ("console = { tmux = \"M-Space\", native = \"tmux:menu\", plain = \"none\" }", &[]),
            ("console = { tmux = \"M-F9\", native = \"tmux:keymap\", plain = \"none\" }", &[]),
            ("console = { tmux = \"C-M-k\", native = \"tmux:desktop close\", plain = \"mios:graphical-vt\" }", &[]),
            ("console = { tmux = \"none\", native = \"tmux:focus left\", plain = \"mios:volume up\" }", &[]),
            ("console = \"M-Space\"", &["dev: console must be \"none\" or { tmux, native, plain }"]),
            ("console = { tmux = \"none\", native = \"none\" }", &["dev: console.plain is missing"]),
            ("console = { native = \"none\", plain = \"none\" }", &["dev: console.tmux is missing"]),
            ("console = { tmux = \"none\", native = \"none\", plain = \"none\", vt = \"none\" }", &["dev: console.vt is not a field"]),
            ("console = { tmux = \"Space\", native = \"none\", plain = \"none\" }", &["needs C- or M-"]),
            ("console = { tmux = \"S-Enter\", native = \"none\", plain = \"none\" }", &["needs C- or M-"]),
            ("console = { tmux = \"C-c\", native = \"none\", plain = \"none\" }", &["console.tmux C-c shadows reserved terminal chord"]),
            ("console = { tmux = \"M-a b\", native = \"none\", plain = \"none\" }", &["console.tmux \"M-a b\""]),
            ("console = { tmux = \"\", native = \"none\", plain = \"none\" }", &["console.tmux \"\" is not a tmux key name"]),
            ("console = { tmux = \"none\", native = \"hypr:killactive\", plain = \"none\" }", &["console.native: \"hypr:killactive\" cannot run on the console"]),
            ("console = { tmux = \"none\", native = \"tmux:fly\", plain = \"none\" }", &["console.native: unknown tmux verb \"fly\""]),
            ("console = { tmux = \"none\", native = \"tmux:desktop explode\", plain = \"none\" }", &["unsupported tmux desktop action"]),
            ("console = { tmux = \"none\", native = \"tmux:menu now\", plain = \"none\" }", &["tmux:menu takes no argument"]),
            ("console = { tmux = \"none\", native = \"\", plain = \"none\" }", &["console.native: \"\" is not a value"]),
            ("console = { tmux = \"none\", native = \"menu\", plain = \"none\" }", &["console.native: \"menu\" must be \"none\" or <namespace>:<verb>"]),
            ("console = { tmux = \"none\", native = \"none\", plain = \"tmux:menu\" }", &["console.plain: \"tmux:menu\" needs a tmux client"]),
            ("console = { tmux = \"none\", native = \"none\", plain = \"exec:x\" }", &["console.plain: \"exec:x\" cannot run on the console"]),
            ("remote = { rdp_touch = \"touch\", portal_web = \"none\", android = \"none\", windows = \"CTRL+ALT+SHIFT+d\" }", &[]),
            ("remote = { rdp_touch = \"SUPER+a\" }", &["remote.rdp_touch must be \"none\" or \"touch\""]),
            ("remote = { android = \"\" }", &["remote.android must be \"none\" or a chord"]),
            ("remote = { ios = \"none\" }", &["remote.ios is not a field"]),
            ("remote = \"none\"", &["dev: remote must be a table"]),
        ];
        for (cols, want) in one {
            t.row(cols, on(&dev("dev", "SUPER+F9", cols), None), Ok(want));
        }

        // two rows: (columns of `one`, columns of `two`, findings)
        let two: &[(&str, &str, &[&str])] = &[
            ("mouse = { chord = \"SUPER+mouse:274\", passthrough = [\"vm-passthrough\"] }", "mouse = { chord = \"SUPER+mouse:274\", passthrough = [\"vm-passthrough\"] }", &["collision chord SUPER+mouse:274 / SUPER+mouse:274: one#mouse [keybindings.global] vs two#mouse"]),
            ("mouse = { chord = \"SUPER+mouse:274\", contexts = [\"desktop-2d\"] }", "mouse = { chord = \"SUPER+mouse:274\", contexts = [\"desktop-3d\"] }", &[]),
            ("mouse = { chord = \"SUPER+mouse:275\", bypass = \"SUPER+CTRL+mouse:274\", passthrough = [\"vm-passthrough\"] }", "mouse = \"SUPER+CTRL+mouse:274\"", &["one#mouse-bypass [keybindings.global] vs two#mouse"]),
            // a gesture is registered once, so it has one row whatever the contexts; the opposite direction is another one
            ("touchpad = \"SUPER+CTRL+touchpad:swipe:4:up\"", "touchpad = \"SUPER+CTRL+touchpad:swipe:4:up\"", &["collision chord SUPER+CTRL+touchpad:swipe:4:up", "collision gesture SUPER+CTRL+touchpad:swipe:4:up: one vs two"]),
            ("touchpad = { chord = \"touchpad:swipe:4:up\", contexts = [\"desktop-2d\"] }", "touchpad = { chord = \"touchpad:swipe:4:up\", contexts = [\"desktop-3d\"] }", &["collision gesture touchpad:swipe:4:up: one vs two: one touchpad gesture has one row in every context (it is registered once: the compositor refuses a second hl.gesture on the same fingers, modifiers and direction)"]),
            ("touch = { chord = \"touch:edge:bottom:up\", contexts = [\"desktop-2d\"] }", "touch = { chord = \"touch:edge:bottom:up\", contexts = [\"desktop-3d\"] }", &["collision gesture touch:edge:bottom:up: one vs two: one touch gesture has one row"]),
            ("touchpad = { chord = \"touchpad:swipe:4:up\", passthrough = [\"vm-passthrough\"] }", "touchpad = { chord = \"touchpad:swipe:4:down\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touchpad = { chord = \"touchpad:swipe:4:left\", passthrough = [\"vm-passthrough\"] }", "touchpad = { chord = \"touchpad:swipe:4:right\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touchpad = { chord = \"touchpad:swipe:4:up\", passthrough = [\"vm-passthrough\"] }", "touchpad = { chord = \"touchpad:swipe:3:up\", passthrough = [\"vm-passthrough\"] }", &[]),
            ("touchpad = { chord = \"touchpad:swipe:4:up\", passthrough = [\"vm-passthrough\"] }", "touchpad = \"SUPER+CTRL+touchpad:swipe:4:up\"", &[]),
            // tmux keeps the later bind-key of a root key
            ("console = { tmux = \"M-Space\", native = \"none\", plain = \"none\" }", "console = { tmux = \"M-Space\", native = \"none\", plain = \"none\" }", &["collision console.tmux M-Space: one vs two"]),
            ("console = { tmux = \"M-Space\", native = \"none\", plain = \"none\" }", "console = { tmux = \"M-x\", native = \"none\", plain = \"none\" }", &[]),
        ];
        for (a, b, want) in two {
            let rows = dev("one", "SUPER+F8", a) + &dev("two", "SUPER+F9", b);
            t.row(&format!("{a} beside {b}"), on(&rows, None), Ok(want));
        }
        let wheel = dev("wheel-row", "SUPER+CTRL+mouse_up", "")
            + &dev(
                "scale",
                "SUPER+CTRL+equal",
                "mouse = \"SUPER+CTRL+mouse_up\"",
            );
        t.row(
            "a wheel token as chord and as mouse column",
            on(&wheel, None),
            Ok(&["collision chord SUPER+CTRL+mouse_up"]),
        );
        // the prefix and the agent accept chord are tmux root keys already
        for (key, want) in [
            ("M-Space", &[][..]),
            ("C-b", &["console.tmux C-b is already the tmux prefix"][..]),
            (
                "M-Enter",
                &["console.tmux M-Enter is already the agent accept chord"][..],
            ),
        ] {
            let row = dev(
                "con",
                "SUPER+F9",
                &format!("console = {{ tmux = \"{key}\", native = \"none\", plain = \"none\" }}"),
            );
            let keys = "[keybindings]\ntmux_prefix = \"C-b\"\n[keybindings.agent]\naccept_chord = \"M-Enter\"\n";
            t.row(
                &format!("console.tmux {key} beside the root keys"),
                on(&format!("{row}{keys}"), None),
                Ok(want),
            );
        }

        // against the generated session: (name, rows, session, findings)
        let click = dev(
            "one",
            "SUPER+F8",
            "mouse = { chord = \"SUPER+mouse:274\", passthrough = [\"vm-passthrough\"] }",
        );
        let real = |cols: &str| {
            bind(
                "dock",
                "SUPER+F9",
                "hypr:killactive",
                &format!("{REALIZED}\n{cols}"),
            )
        };
        let close =
            real("mouse = { chord = \"SUPER+mouse:274\", passthrough = [\"vm-passthrough\"] }");
        let also = real("also = [\"SUPER+r\"]");
        let up = real(
            "touchpad = { chord = \"touchpad:swipe:4:up\", passthrough = [\"vm-passthrough\"] }",
        );
        let none = real("");
        let pinch = real("touchpad = \"SUPER+CTRL+touchpad:pinch:3:in\"");
        let key = "hl.bind(\"SUPER + F9\", hl.dsp.window.close())\n";
        let with = |more: &str| format!("{key}{more}\n");
        let gesture = |fields: &str| {
            format!(" mios_native_hl.gesture({{{fields},action={{finish=function(e) if e and e.cancelled then return end gesture(\"g\") end}}}})\n")
        };
        let swipe = |to: &str| gesture(&format!("fingers=4,direction=\"{to}\""));
        const UNDECLARED: &str = "which no realized_by row of [[keybindings.global.bindings]] declares in its touchpad column";
        const UNREGISTERED: &str = "dock#touchpad: realized_by hyprland but hyprland.lua registers no hl.gesture for touchpad:swipe:4:up";
        let stale = |to: &str| {
            format!("hyprland.lua: registers gesture touchpad:swipe:4:{to}, {UNDECLARED}")
        };
        let rows: &[(&str, &str, String, &[&str])] = &[
            ("a literal bind on an unrealized mouse chord", &click, "hl.bind(\"SUPER + mouse:274\", hl.dsp.window.drag())\n".into(), &["one#mouse [keybindings.global] vs hl.bind(SUPER + mouse:274)"]),
            ("a literal bind on another button", &click, "hl.bind(\"SUPER + mouse:273\", hl.dsp.window.resize())\n".into(), &[]),
            ("a realized mouse chord nothing binds", &close, with(""), &["dock#mouse: realized_by hyprland but no compositor binding for SUPER+mouse:274 exists"]),
            ("a realized mouse chord the session binds", &close, with("hl.bind(\"SUPER + mouse:274\", hl.dsp.window.close())"), &[]),
            ("a realized mouse chord that runs something else", &close, with("hl.bind(\"SUPER + mouse:274\", hl.dsp.window.drag())"), &["dock#mouse: realized_by hyprland on SUPER+mouse:274 but hyprland.lua binds that chord to hl.dsp.window.drag()"]),
            ("a realized alternate chord nothing binds", &also, with(""), &["dock#also1: realized_by hyprland but no compositor binding for SUPER+r exists"]),
            ("a realized alternate chord the session binds", &also, with("hl.bind(\"SUPER + R\", hl.dsp.window.close())"), &[]),
            ("a declared gesture registered once", &up, with(&swipe("up")), &[]),
            ("a declared gesture not registered", &up, with(""), &[UNREGISTERED]),
            ("another direction registered", &up, with(&swipe("down")), &[&stale("down"), UNREGISTERED]),
            ("a gesture registered twice", &up, with(&(swipe("up") + &swipe("up"))), &["hyprland.lua: gesture touchpad:swipe:4:up is registered twice; the compositor refuses the second"]),
            ("one gesture beside the declared one", &up, with(&(swipe("up") + &swipe("left"))), &[&stale("left")]),
            ("no gesture declared or registered", &none, with(""), &[]),
            ("a stale gesture", &none, with(&swipe("up")), &[&stale("up")]),
            ("a pinch with modifiers", &pinch, with(&gesture("fingers=3,direction=\"pinchin\",mods=\"SUPER+CTRL\",disable_inhibit=true")), &[]),
            ("an axis-wide gesture", &none, with(&gesture("fingers=3,direction=\"horizontal\"")), &["hyprland.lua: hl.gesture(fingers=3, direction=horizontal) is not a gesture a registry row can declare (fingers 2..=5; up, down, left, right, pinchin, pinchout)"]),
        ];
        for (name, rows, lua, want) in rows {
            t.row(name, on(rows, Some(lua)), Ok(want));
        }
        t.finish();
    }

    /// The Guide keys and the controller and console columns that name them, on the controller map above.
    #[test]
    fn guide_keys_and_claims() {
        let mut t = Table::default();
        let probe = |text: &str| findings(&parse(text), None);
        let keys = "guide_button = \"BTN_MODE\"\nguide_double_press_ms = 300\nguide_double_press_action = \"mios:hyprland-3d-toggle\"\n";
        let chord = "mode_override_chord = [\"BTN_MODE\", \"BTN_SELECT\"]\n";
        let nav = NAV.replacen(chord, &format!("{chord}{keys}"), 1).replacen(
            "\"quickshell:drawer-toggle\" = [\"x\"]\n",
            "\"quickshell:drawer-toggle\" = [\"x\"]\n\"mios:hyprland-3d-toggle\" = [\"x\"]\n",
            1,
        );
        let unbound = nav.replacen(
            "[keybindings.global]\n",
            "[keybindings.global]\nbindings = []\n",
            1,
        );
        let action = |bad: &str| {
            format!("controller.guide_double_press_action: \"{bad}\" is not a known action")
        };
        t.edits(
            "Guide keys",
            &unbound,
            &probe,
            &[
                (
                    "a button by its alias",
                    "\"BTN_MODE\"\nguide",
                    "\"BTN_GUIDE\"\nguide",
                    &["controller.guide_button: \"BTN_GUIDE\" is not a controller button"],
                ),
                (
                    "a stick",
                    "\"BTN_MODE\"\nguide",
                    "\"LS_UP\"\nguide",
                    &["controller.guide_button: \"LS_UP\" is not a controller button"],
                ),
                (
                    "a window below 80 ms",
                    "press_ms = 300",
                    "press_ms = 20",
                    &["controller.guide_double_press_ms: 20 must be 0 (off) or 80..=1000 ms"],
                ),
                (
                    "a window that is text",
                    "press_ms = 300",
                    "press_ms = \"fast\"",
                    &["controller.guide_double_press_ms"],
                ),
                (
                    "off, so its action is unread",
                    "press_ms = 300\nguide_double_press_action = \"mios:hyprland-3d-toggle\"",
                    "press_ms = 0\nguide_double_press_action = \"mios:not-an-action\"",
                    &[],
                ),
            ],
        );
        // what mios-inputd does not resolve to a command is as dead as an unknown name
        for dead in [
            "mios:not-an-action",
            "3d",
            "warp:room",
            "exec:whatever",
            "tmux:bogus",
            "hypr:togglefloating",
            "key:NOPE",
            "quickshell:launcher",
        ] {
            let text =
                unbound.replacen("\"mios:hyprland-3d-toggle\"\n", &format!("\"{dead}\"\n"), 1);
            t.row(
                &format!("a double tap on {dead}"),
                probe(&text),
                Ok(&[&action(dead)]),
            );
        }
        // the launcher table, the lock command and the shell IPC argv each resolve actions without an action_argv entry
        let sources = unbound.replacen("[[keybindings.actions]]\nkey = \"t\"\n", "[[keybindings.actions]]\nid = \"terminal\"\nkey = \"t\"\ndesktop_command = \"alacritty\"\n[[keybindings.actions]]\nid = \"system\"\nkey = \"s\"\ndesktop_command = \"alacritty -e btop\"\n", 1)
            + "[desktop.topbar.commands]\nlock = \"hyprlock\"\n[desktop.screenshot]\nshell_ipc = [\"qs\", \"ipc\", \"call\"]\n";
        for derived in [
            "exec:mios-terminal",
            "mios:system-monitor",
            "quickshell:lock",
            "quickshell:search-toggle",
            "quickshell:notifications-toggle",
        ] {
            let on = |text: &str| {
                probe(&text.replacen(
                    "\"mios:hyprland-3d-toggle\"\n",
                    &format!("\"{derived}\"\n"),
                    1,
                ))
            };
            t.row(&format!("{derived} with its source"), on(&sources), CLEAN);
            t.row(
                &format!("{derived} without its source"),
                on(&unbound),
                Ok(&[&action(derived)]),
            );
        }

        // the rows whose controller column names an input
        let pad = |id: &str, chord: &str, action: &str, claim: &str| {
            bind(id, chord, action, &format!("{PASS}\ncontroller = {claim}"))
        };
        let claims = nav.clone()
            + "[keybindings.global.controller.system_layer]\nBTN_WEST = \"exec:mios-terminal\"\nBTN_EAST = \"hypr:killactive\"\n"
            + &pad("app-drawer", "SUPER+Space", "quickshell:drawer-toggle", "\"guide:tap\"")
            + &pad("hypr3d-toggle", "SUPER+F12", "mios:hyprland-3d-toggle", "\"guide:double\"")
            + &pad("keymap", "SUPER+Escape", "quickshell:keymap-toggle", "\"BTN_SELECT:hold\"")
            + &pad("terminal", "SUPER+Return", "exec:mios-terminal", "\"guide:BTN_WEST\"");
        const NO_DOUBLE: &str = "hypr3d-toggle: controller \"guide:double\" but the Guide double tap (controller.guide_double_press_action) runs nothing";
        t.edits("claims", &claims, &probe, &[
            ("the desktop Guide tap moved off the Dock", "BTN_MODE = \"quickshell:drawer-toggle\"", "BTN_MODE = \"quickshell:keymap-toggle\"", &["controller.nav.desktop.BTN_MODE: the Guide single tap on the desktop must be the Dock action \"quickshell:drawer-toggle\" (row app-drawer), not \"quickshell:keymap-toggle\"", "app-drawer: controller \"guide:tap\" but the Guide tap (controller.nav.desktop.BTN_MODE) runs \"quickshell:keymap-toggle\", not quickshell:drawer-toggle"]),
            ("a tap that runs something else", "controller = \"guide:double\"", "controller = \"guide:tap\"", &["hypr3d-toggle: controller \"guide:tap\" but the Guide tap (controller.nav.desktop.BTN_MODE) runs \"quickshell:drawer-toggle\", not mios:hyprland-3d-toggle"]),
            ("a double tap that runs something else", "controller = \"guide:tap\"", "controller = \"guide:double\"", &["app-drawer: controller \"guide:double\" but the Guide double tap (controller.guide_double_press_action) runs \"mios:hyprland-3d-toggle\", not quickshell:drawer-toggle"]),
            ("a system-layer key that runs something else", "\"guide:BTN_WEST\"", "\"guide:BTN_EAST\"", &["terminal: controller \"guide:BTN_EAST\" but Guide+BTN_EAST (controller.system_layer) runs \"hypr:killactive\", not exec:mios-terminal"]),
            ("a system-layer key that runs nothing", "\"guide:BTN_WEST\"", "\"guide:BTN_TL\"", &["terminal: controller \"guide:BTN_TL\" but Guide+BTN_TL (controller.system_layer) runs nothing, not exec:mios-terminal"]),
            ("a system-layer key by its alias", "\"guide:BTN_WEST\"", "\"guide:BTN_Y\"", &[]),
            ("the tap of a hold binding", "\"BTN_SELECT:hold\"", "\"BTN_SELECT:tap\"", &["keymap: controller \"BTN_SELECT:tap\" but BTN_SELECT on the desktop (controller.nav.desktop) and in the room runs \"key:COMPOSE\", not quickshell:keymap-toggle"]),
            ("a hold on a button without one", "\"BTN_SELECT:hold\"", "\"BTN_START:hold\"", &["keymap: controller \"BTN_START:hold\" but BTN_START on the desktop"]),
            ("a double tap that is off", "press_ms = 300", "press_ms = 0", &[NO_DOUBLE]),
        ]);
        // with no Dock row there is no action to compare the tap with
        let other = nav.replacen(
            "BTN_MODE = \"quickshell:drawer-toggle\"",
            "BTN_MODE = \"quickshell:keymap-toggle\"",
            1,
        ) + &dev("other", "SUPER+F9", "");
        t.row("no Dock row", probe(&other), CLEAN);
        // holding Guide alone
        const NO_HOLD: &str = "hypr3d-toggle: controller \"guide:hold\" but holding Guide alone (controller.guide_hold_action) runs nothing";
        let held = claims
            .replacen(
                "controller = \"guide:double\"",
                "controller = [\"guide:double\", \"guide:hold\"]",
                1,
            )
            .replacen(
                keys,
                &format!("{keys}guide_hold_action = \"mios:hyprland-3d-toggle\"\n"),
                1,
            );
        let hold = "guide_hold_action = \"mios:hyprland-3d-toggle\"\n";
        t.edits("hold", &held, &probe, &[
            ("absent", hold, "", &[NO_HOLD]),
            ("empty", hold, "guide_hold_action = \"\"\n", &[NO_HOLD]),
            ("none", hold, "guide_hold_action = \"none\"\n", &[NO_HOLD]),
            ("another action", hold, "guide_hold_action = \"quickshell:drawer-toggle\"\n", &["(controller.guide_hold_action) runs \"quickshell:drawer-toggle\", not mios:hyprland-3d-toggle"]),
            ("an unknown action", hold, "guide_hold_action = \"mios:not-an-action\"\n", &["controller.guide_hold_action: \"mios:not-an-action\" is not a known action", "hypr3d-toggle: controller \"guide:hold\""]),
        ]);

        // console.native restates [controller.nav.console_actions]; "none" alone is native "none"
        let shown = bind("app-drawer", "SUPER+Space", "quickshell:drawer-toggle", &format!("{PASS}\nconsole = {{ tmux = \"M-Space\", native = \"tmux:menu\", plain = \"none\" }}"));
        let record = "[keybindings.global.controller.nav.console_actions]\napp_drawer = { action = \"quickshell:drawer-toggle\", native = \"tmux:menu\" }\n";
        let console = nav.replace(
            "TOGGLE_CHORD = \"mios:graphical-vt\"",
            "TOGGLE_CHORD = \"none\"",
        ) + record
            + &shown;
        let says = |native: &str| {
            format!("app-drawer: console.native \"{native}\" but controller.nav.console_actions.app_drawer projects quickshell:drawer-toggle as \"tmux:menu\"")
        };
        let columns = "console = { tmux = \"M-Space\", native = \"tmux:menu\", plain = \"none\" }";
        t.edits(
            "console_actions",
            &console,
            &probe,
            &[
                (
                    "another verb",
                    columns,
                    "console = { tmux = \"M-Space\", native = \"tmux:keymap\", plain = \"none\" }",
                    &[&says("tmux:keymap")],
                ),
                (
                    "native none",
                    columns,
                    "console = { tmux = \"M-Space\", native = \"none\", plain = \"none\" }",
                    &[&says("none")],
                ),
                (
                    "the short none",
                    columns,
                    "console = \"none\"",
                    &[&says("none")],
                ),
            ],
        );
        t.row(
            "another verb without a record",
            probe(&console.replacen(record, "", 1).replacen(
                "tmux:menu\", plain",
                "tmux:keymap\", plain",
                1,
            )),
            CLEAN,
        );
        let unprojected = console.replacen("native = \"tmux:menu\" }", "native = \"none\" }", 1);
        t.row(
            "the short none beside an unprojected record",
            probe(&unprojected.replacen(columns, "console = \"none\"", 1)),
            CLEAN,
        );
        t.finish();
    }

    /// The binding matrix of keybinds.md restates every host row; other tables, prose and app rows are free.
    #[test]
    fn the_doc_matrix() {
        const ROWS: &str = r#"
[[keybindings.global.bindings]]
id = "dock"
chord = "SUPER+Space"
also = ["SUPER+r"]
bypass = "SUPER+CTRL+Space"
mouse = { chord = "SUPER+mouse:274", passthrough = ["vm-passthrough"] }
touch = "none"
touchpad = "touchpad:swipe:4:up"
controller = ["guide:tap", "BTN_SELECT:hold"]
console = { tmux = "M-Space", native = "tmux:menu", plain = "none" }
[[keybindings.global.bindings]]
id = "bare"
chord = "SUPER+F9"
mouse = "none"
touch = "none"
touchpad = "none"
controller = "none"
console = "none"
[[keybindings.global.bindings]]
id = "in-app"
scope = "app"
chord = "CTRL+t"
"#;
        const DOC: &str = "# Bindings\n\n| Control | Tap |\n|---|---|\n| South | `Enter` |\n\n| Id | Intent | Keyboard | Mouse | Touch | Touchpad | Controller | Console |\n|---|---|---|---|---|---|---|---|\n| `dock` | Dock | `Super+Space`, `SUPER+R`; bypass `SUPER+CTRL+Space` | `SUPER+mouse:274` | none | `touchpad:swipe:4:up` | Guide tap `guide:tap`, `BTN_SELECT:hold` | `M-Space` \\| `tmux:menu`; bare VT `none` |\n| bare | Other | `SUPER+F9` | none | | none | `none` | none |\n";
        const BARE: &str = "| bare | Other | `SUPER+F9` | none | | none | `none` | none |\n";
        let mut t = Table::default();
        let ssot = parse(ROWS);
        let probe = |doc: &str| Ok(doc_matrix_findings(&ssot, doc));
        t.edits("matrix", DOC, &probe, &[
            ("keyboard", "`SUPER+R`", "`SUPER+Q`", &["usr/share/doc/mios/keybinds.md:9: binding matrix dock.keyboard says SUPER+CTRL+space, SUPER+q, SUPER+space but the registry row binds SUPER+CTRL+space, SUPER+r, SUPER+space"]),
            ("mouse", "| `SUPER+mouse:274` |", "| none |", &["binding matrix dock.mouse says none but the registry row binds SUPER+mouse:274"]),
            ("touch", "| none | `touchpad:swipe:4:up`", "| `touch:edge:bottom:up` | `touchpad:swipe:4:up`", &["binding matrix dock.touch says touch:edge:bottom:up but the registry row binds none"]),
            ("touchpad", "`touchpad:swipe:4:up`", "`touchpad:swipe:4:down`", &["binding matrix dock.touchpad says touchpad:swipe:4:down"]),
            ("controller", ", `BTN_SELECT:hold`", "", &["binding matrix dock.controller says guide:tap but the registry row binds"]),
            ("console", "`tmux:menu`", "`tmux:keymap`", &["binding matrix dock.console says M-Space, tmux:keymap but the registry row binds M-Space, tmux:menu"]),
            ("a mouse chord on a bare row", "| `SUPER+F9` | none |", "| `SUPER+F9` | `SUPER+mouse:273` |", &["usr/share/doc/mios/keybinds.md:10: binding matrix bare.mouse says SUPER+mouse:273 but the registry row binds none"]),
            ("a stale id", "| bare | Other", "| gone | Other", &["usr/share/doc/mios/keybinds.md:10: binding matrix row \"gone\" is not a [[keybindings.global.bindings]] id (stale row)", "binding matrix has no row for bare"]),
            ("a row left out", BARE, "", &["usr/share/doc/mios/keybinds.md: binding matrix has no row for bare (every host row is documented)"]),
            ("a row listed twice", BARE, &BARE.repeat(2), &["usr/share/doc/mios/keybinds.md:11: binding matrix lists bare twice"]),
        ]);
        let other = "| Control | Tap |\n|---|---|\n| South | `Enter` |\n";
        t.row("a doc without a matrix", probe(other), CLEAN);
        t.finish();
    }
}
