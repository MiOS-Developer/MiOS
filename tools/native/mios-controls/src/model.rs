// AI-hint: mios-controls model: loads the layered SSOT (vendor+host below the user tier, the user tier as an editable document), holds the binding draft (global bindings, Guide layer, Hypr3D room table, tmux-os prefix keys, compositor binding tables) and projects it back into the user tier touching only the [desktop.controls].editable paths.
// AI-related: tools/native/mios-resolver/src/layers.rs, tools/native/mios-resolver/src/merge.rs, usr/share/mios/mios.toml
// AI-functions: Layers::load, Layers::effective, Layers::user_doc_for, Draft::from_merged, keybindings_fragment, import_fragment, without_paths
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml::Value;
/// A binding array path with its draft, default and current rows.
type BindingArrayLayers<'a> = (
    &'a str,
    &'a [toml::Table],
    &'a [toml::Table],
    &'a [toml::Table],
);

/// The closed set of contexts a binding can be active in (the gate's schema). `console` (the Linux VT) is never in
/// a row's default set: a row without `contexts` is active in every context except the console.
pub const CONTEXTS: &[&str] = &[
    "desktop-2d",
    "desktop-3d",
    "terminal",
    "vm-passthrough",
    "game",
    "app-capture",
    "console",
];
pub const CONSOLE: &str = "console";

/// The default context set of a row without `contexts`.
pub fn default_contexts() -> impl Iterator<Item = &'static str> {
    CONTEXTS.iter().copied().filter(|c| *c != CONSOLE)
}

/// The L3+R3-style toggle chord, from its one source ([desktop.hyprland.hypr3d.controller].toggle_chord).
pub fn toggle_chord(merged: &Value) -> Vec<String> {
    str_list(at(
        merged,
        "desktop.hyprland.hypr3d.controller.toggle_chord",
    ))
}

pub const GLOBAL_BINDINGS: &str = "keybindings.global.bindings";
pub const SYSTEM_LAYER: &str = "keybindings.global.controller.system_layer";
pub const ROOM: &str = "keybindings.global.controller.room";
pub const TMUX_BINDINGS: &str = "keybindings.tmux.bindings";

/// The user-tier paths an editor without an SSOT list may write (the original contract).
pub const DEFAULT_EDITABLE: &[&str] = &[GLOBAL_BINDINGS, SYSTEM_LAYER];

/// An explicit, non-default root: its own tiers win over the process's tier pointers.
pub fn rooted(root: &Path) -> bool {
    root != Path::new("/")
}

pub fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |v, k| v.get(k))
}

pub fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn tables_at(merged: &Value, path: &str) -> Vec<toml::Table> {
    at(merged, path)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|b| b.as_table().cloned()).collect())
        .unwrap_or_default()
}

/// Is `path` one of the compositor binding tables ([desktop.<x>].bindings arrays of { key = ... }) the draft carries?
pub fn is_desktop_table(path: &str) -> bool {
    path.starts_with("desktop.") && path.ends_with(".bindings")
}

/// The editable binding map: the global bindings array, the Guide layer, the Hypr3D room table, tmux-os prefix keys
/// and the compositor binding tables.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub bindings: Vec<toml::Table>,
    pub system_layer: BTreeMap<String, String>,
    /// [keybindings.global.controller.room]: "ns:action", "none" or ["tap", "hold"]
    pub room: BTreeMap<String, Value>,
    pub tmux: Vec<toml::Table>,
    /// desktop.<x>.bindings path -> entries (each carries `key`)
    pub tables: BTreeMap<String, Vec<toml::Table>>,
}

impl Draft {
    pub fn from_merged(merged: &Value) -> Self {
        let system_layer = at(merged, SYSTEM_LAYER)
            .and_then(Value::as_table)
            .map(|t| {
                t.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let room = at(merged, ROOM)
            .and_then(Value::as_table)
            .map(|t| t.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let mut tables = BTreeMap::new();
        for path in desktop_table_paths(merged) {
            tables.insert(path.clone(), tables_at(merged, &path));
        }
        Self {
            bindings: tables_at(merged, GLOBAL_BINDINGS),
            system_layer,
            room,
            tmux: tables_at(merged, TMUX_BINDINGS),
            tables,
        }
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.bindings
            .iter()
            .position(|b| b.get("id").and_then(Value::as_str) == Some(id))
    }
}

/// Every [desktop.*] `bindings` array whose entries carry `key` strings (the gate's legacy compositor tables).
pub fn desktop_table_paths(merged: &Value) -> Vec<String> {
    fn walk(v: &Value, path: String, out: &mut Vec<String>) {
        if let Some(t) = v.as_table() {
            for (k, child) in t {
                let p = format!("{path}.{k}");
                if k == "bindings"
                    && child.as_array().is_some_and(|a| {
                        a.iter()
                            .any(|e| e.get("key").and_then(Value::as_str).is_some())
                    })
                {
                    out.push(p.clone());
                }
                walk(child, p, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(d) = merged.get("desktop") {
        walk(d, "desktop".into(), &mut out);
    }
    out
}

pub fn field<'a>(b: &'a toml::Table, key: &str) -> &'a str {
    b.get(key).and_then(Value::as_str).unwrap_or("")
}

// ---- the device columns of a binding row ----------------------------------------------------------------------

/// The devices whose column is a device chord: "none", a chord, or { chord, bypass, passthrough, contexts }.
pub const CHORD_DEVICES: &[&str] = mios_resolver::keybindings::CHORD_DEVICES;
/// The only unbind word of every column.
pub const UNBOUND: &str = mios_resolver::keybindings::UNBOUND;
/// console { tmux, native, plain }: the MiOS-Tmux root-table key (any terminal or VT), the verb mios-inputd runs on a
/// VT whose client is tmux, and the one it runs on a plain VT (no compositor, no tmux).
pub const CONSOLE_KEYS: &[&str] = &["tmux", "native", "plain"];

/// Every column of a [[keybindings.global.bindings]] row beside its keyboard chord, as the references this editor
/// shows and edits (`set ID --col REF=VALUE`, the Bindings view's `o`).
pub const COLUMNS: &[&str] = &[
    "label",
    "also",
    "mouse",
    "mouse.bypass",
    "mouse.passthrough",
    "mouse.contexts",
    "touch",
    "touch.bypass",
    "touch.passthrough",
    "touch.contexts",
    "touchpad",
    "touchpad.bypass",
    "touchpad.passthrough",
    "touchpad.contexts",
    "controller",
    "console.tmux",
    "console.native",
    "console.plain",
    "remote.rdp_touch",
    "remote.portal_web",
    "remote.android",
    "remote.windows",
];

/// What a column takes, for the prompt.
pub fn column_hint(col: &str) -> &'static str {
    match col {
        "label" => "the action's name",
        "also" => "more keyboard chords, comma list (empty = none)",
        "mouse" => "none | MODS+mouse:272..279 | MODS+mouse_up|down|left|right",
        "touch" => "none | touch:swipe:3-5:DIR | touch:edge:EDGE:DIR | touch:tap|hold:2-5",
        "touchpad" => {
            "none | touchpad:swipe:3-5:DIR | touchpad:pinch:2-5:in|out | touchpad:hold:3-5"
        }
        "controller" => {
            "none | guide:tap|double|hold | guide:BTN_x | BTN_x[+BTN_y][:tap|:hold], comma list"
        }
        "console.tmux" => "none | one tmux root key with C- or M- (M-Space)",
        "console.native" => {
            "none | key:..., tmux:..., a verb that runs on a VT whose client is tmux"
        }
        "console.plain" => "none | key:..., a verb that runs on a plain VT",
        "remote.rdp_touch" => "none | touch (follows the touch column)",
        c if c.starts_with("remote.") => "none | a chord",
        c if c.ends_with(".bypass") => "a bypass_mod chord of the same device (empty = none)",
        c if c.ends_with(".passthrough") => "contexts that keep it for the app, comma list",
        c if c.ends_with(".contexts") => "contexts, comma list (empty = the row's)",
        _ => "",
    }
}

fn comma_list(v: &str) -> Vec<String> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn strings(v: Vec<String>) -> Value {
    Value::Array(v.into_iter().map(Value::String).collect())
}

/// The text of one column of a row ("" when the row does not carry it). A device chord in its table form shows its
/// chord; lists are comma joined; the short `console = "none"` reads "none" for each of its keys.
pub fn column_text(b: &toml::Table, col: &str) -> String {
    let one_or_list = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        other => str_list(other).join(","),
    };
    match col.split_once('.') {
        None if col == "also" || col == "controller" => one_or_list(b.get(col)),
        None => match b.get(col) {
            Some(Value::Table(t)) => field(t, "chord").to_owned(),
            _ => field(b, col).to_owned(),
        },
        Some((head, key)) => match b.get(head) {
            Some(Value::String(s)) if head == "console" && s == UNBOUND => s.clone(),
            Some(Value::Table(t)) => one_or_list(t.get(key)),
            _ => String::new(),
        },
    }
}

/// A row's device columns that are bound, as "column value" pairs for the table (label and the per-device
/// sub-fields are left to the detail pane).
pub fn bound_columns(b: &toml::Table) -> Vec<(&'static str, String)> {
    COLUMNS
        .iter()
        .filter(|c| {
            **c != "label"
                && !c.starts_with("remote.")
                && !CHORD_DEVICES
                    .iter()
                    .any(|d| c.starts_with(&format!("{d}.")))
        })
        .map(|c| (*c, column_text(b, c)))
        .filter(|(_, v)| !v.is_empty() && v != UNBOUND)
        .collect()
}

fn known_contexts(v: &str) -> Result<Vec<String>, String> {
    let list = comma_list(v);
    match list.iter().find(|c| !CONTEXTS.contains(&c.as_str())) {
        Some(bad) => Err(format!(
            "unknown context {bad:?}; one of {}",
            CONTEXTS.join(",")
        )),
        None => Ok(list),
    }
}

/// Write one column of a row after checking its value with the resolver's grammar (the same functions the gate
/// calls); an unknown token, "" where a binding or "none" is due, and an unknown column are refused and the row is
/// left as it was. Returns the text stored. `sep` is [keybindings.global].chord_sep, `namespaces` its
/// action_namespaces.
pub fn set_column(
    b: &mut toml::Table,
    col: &str,
    value: &str,
    sep: &str,
    namespaces: &[String],
) -> Result<String, String> {
    use mios_resolver::keybindings as kb;
    let v = value.trim();
    if !COLUMNS.contains(&col) {
        return Err(format!(
            "unknown column {col:?}; one of {}",
            COLUMNS.join(", ")
        ));
    }
    let not_a_value = || format!("{col}: \"\" is not a value; use \"none\" to unbind");
    let (head, key) = col.split_once('.').unwrap_or((col, ""));
    match (head, key) {
        ("label", _) => {
            if v.is_empty() {
                b.remove("label");
            } else {
                b.insert("label".into(), Value::String(v.into()));
            }
            Ok(v.into())
        }
        ("also", _) => {
            let mut seen = vec![kb::normalize_chord(field(b, "chord"), sep).unwrap_or_default()];
            for c in comma_list(v) {
                let n = kb::normalize_chord(&c, sep).map_err(|e| format!("also {c:?}: {e}"))?;
                if n.split('+').any(|t| t.starts_with("BTN_")) {
                    return Err(format!(
                        "also {c:?}: a controller button belongs in the controller column"
                    ));
                }
                if seen.contains(&n) {
                    return Err(format!("also {c:?} repeats a chord of this row"));
                }
                seen.push(n);
            }
            let list = comma_list(v);
            if list.is_empty() {
                b.remove("also");
            } else {
                b.insert("also".into(), strings(list.clone()));
            }
            Ok(list.join(","))
        }
        (device, "") if CHORD_DEVICES.contains(&device) => {
            let Some(chord) = kb::normalize_device_chord(device, v)
                .map_err(|e| format!("{device} {v:?}: {e}"))?
            else {
                // "none" drops the device's bypass/passthrough/contexts with it: they describe a chord
                b.insert(device.into(), Value::String(UNBOUND.into()));
                return Ok(UNBOUND.into());
            };
            match b.get_mut(device).and_then(Value::as_table_mut) {
                Some(t) => {
                    t.insert("chord".into(), Value::String(chord.clone()));
                }
                None => {
                    // a newly bound device chord keeps the row's passthrough, as its keyboard chord does
                    let pass = str_list(b.get("passthrough"));
                    let value = if pass.is_empty() {
                        Value::String(chord.clone())
                    } else {
                        let mut t = toml::Table::new();
                        t.insert("chord".into(), Value::String(chord.clone()));
                        t.insert("passthrough".into(), strings(pass));
                        Value::Table(t)
                    };
                    b.insert(device.into(), value);
                }
            }
            Ok(chord)
        }
        (device, sub) if CHORD_DEVICES.contains(&device) => {
            let stored = match sub {
                "bypass" if v.is_empty() => None,
                "bypass" => Some(Value::String(
                    kb::normalize_device_chord(device, v)
                        .map_err(|e| format!("{col} {v:?}: {e}"))?
                        .ok_or_else(|| format!("{col}: \"none\" is not a chord; leave it empty"))?,
                )),
                _ => Some(known_contexts(v)?)
                    .filter(|l| !l.is_empty())
                    .map(strings),
            };
            let chord = column_text(b, device);
            if chord.is_empty() || chord == UNBOUND {
                return match stored {
                    None => Ok(String::new()),
                    Some(_) => Err(format!(
                        "{col}: bind the {device} column first (it is unbound)"
                    )),
                };
            }
            if !b.get(device).is_some_and(Value::is_table) {
                let mut t = toml::Table::new();
                t.insert("chord".into(), Value::String(chord.clone()));
                b.insert(device.into(), Value::Table(t));
            }
            let t = b
                .get_mut(device)
                .and_then(Value::as_table_mut)
                .ok_or("device column")?;
            match stored {
                Some(s) => t.insert(sub.into(), s),
                None => t.remove(sub),
            };
            if t.len() == 1 {
                b.insert(device.into(), Value::String(chord));
            }
            Ok(column_text(b, col))
        }
        ("controller", _) => {
            if v.is_empty() {
                return Err(not_a_value());
            }
            let mut tokens = Vec::new();
            for t in comma_list(v) {
                match kb::normalize_controller_binding(&t)
                    .map_err(|e| format!("controller {t:?}: {e}"))?
                {
                    Some(c) if !tokens.contains(&c) => tokens.push(c),
                    Some(_) => {}
                    None if comma_list(v).len() > 1 => {
                        return Err("controller \"none\" stands alone, not in a list".into())
                    }
                    None => tokens.push(UNBOUND.into()),
                }
            }
            if tokens.is_empty() {
                return Err(not_a_value());
            }
            let text = tokens.join(",");
            b.insert(
                "controller".into(),
                if tokens.len() == 1 {
                    Value::String(tokens.remove(0))
                } else {
                    strings(tokens)
                },
            );
            Ok(text)
        }
        ("console", k) => {
            if v.is_empty() {
                return Err(not_a_value());
            }
            if v != UNBOUND {
                if k == "tmux" {
                    let (mods, _, _) = crate::layout::tmux_to_key(v)
                        .filter(|_| !v.contains(char::is_whitespace))
                        .ok_or_else(|| format!("console.tmux {v:?} is not one tmux key name"))?;
                    if mods.is_empty() {
                        return Err(format!("console.tmux {v:?} is a root-table key and needs C- or M- (a bare key is the focused pane's typing)"));
                    }
                } else {
                    let ns = v
                        .split_once(':')
                        .filter(|(_, verb)| !verb.is_empty())
                        .map(|(ns, _)| ns)
                        .ok_or_else(|| {
                            format!("{col} {v:?} must be \"none\" or <namespace>:<verb>")
                        })?;
                    if !namespaces.iter().any(|n| n == ns) {
                        return Err(format!(
                            "{col} {v:?}: unknown namespace {ns:?} (one of {})",
                            namespaces.join(", ")
                        ));
                    }
                    if k == "plain" && ns == "tmux" {
                        return Err(format!("{col} {v:?} needs a tmux client; a plain VT takes key:, mios:graphical-vt or \"none\""));
                    }
                }
            }
            // the short `console = "none"` (or no column) becomes the full record: the gate wants all three keys
            if !b.get("console").is_some_and(Value::is_table) {
                let mut t = toml::Table::new();
                for c in CONSOLE_KEYS {
                    t.insert((*c).into(), Value::String(UNBOUND.into()));
                }
                b.insert("console".into(), Value::Table(t));
            }
            let t = b
                .get_mut("console")
                .and_then(Value::as_table_mut)
                .ok_or("console column")?;
            t.insert(k.into(), Value::String(v.into()));
            Ok(v.into())
        }
        ("remote", k) => {
            let ok = match (k, v) {
                (_, "") => return Err(not_a_value()),
                (_, UNBOUND) => true,
                ("rdp_touch", s) => s == "touch",
                (_, s) => kb::normalize_chord(s, "\0").is_ok(),
            };
            if !ok {
                return Err(format!(
                    "{col} {v:?} must be \"none\"{}",
                    if k == "rdp_touch" {
                        " or \"touch\" (follow the touch column)"
                    } else {
                        " or a chord"
                    }
                ));
            }
            if !b.get("remote").is_some_and(Value::is_table) {
                b.insert("remote".into(), Value::Table(toml::Table::new()));
            }
            let t = b
                .get_mut("remote")
                .and_then(Value::as_table_mut)
                .ok_or("remote column")?;
            t.insert(k.into(), Value::String(v.into()));
            Ok(v.into())
        }
        _ => Err(format!("unknown column {col:?}")),
    }
}

/// A new host row's device columns: every device unbound, so the row passes the gate's coverage rule until a
/// column is bound. Columns the row already carries are kept.
pub fn fill_unbound_columns(b: &mut toml::Table) {
    for c in CHORD_DEVICES.iter().chain(&["controller"]) {
        b.entry(c.to_string())
            .or_insert_with(|| Value::String(UNBOUND.into()));
    }
    b.entry("console").or_insert_with(|| {
        Value::Table(
            CONSOLE_KEYS
                .iter()
                .map(|k| (k.to_string(), Value::String(UNBOUND.into())))
                .collect(),
        )
    });
}

/// One input of a controller map at an edge: a plain value is the press (and the tap), a pair is [tap, hold].
fn map_edge(v: Option<&Value>, hold: bool) -> Option<&str> {
    match v? {
        Value::String(s) if !hold => Some(s),
        Value::Array(a) if a.len() == 2 => a[usize::from(hold)].as_str(),
        _ => None,
    }
}

/// Keep each row's `controller` column true when the Guide layer, the room table or a row's action changes: a
/// token follows its action to another Guide button or is dropped. Returns one line per change.
pub fn reconcile_controller(draft: &mut Draft, before: &Draft, merged: &Value) -> Vec<String> {
    use mios_resolver::keybindings as kb;
    let old_action = |id: &str| {
        before
            .index(id)
            .map(|i| field(&before.bindings[i], "action").to_owned())
    };
    let actions_moved = draft
        .bindings
        .iter()
        .any(|b| old_action(field(b, "id")).is_some_and(|a| a != field(b, "action")));
    // a column the person just wrote is the gate's to judge: only a table or action change moves tokens
    if draft.system_layer == before.system_layer && draft.room == before.room && !actions_moved {
        return Vec::new();
    }
    let code = |k: &str| kb::system_layer_code(k).ok();
    let nav = at(merged, "keybindings.global.controller.nav");
    let desktop = nav.and_then(|n| {
        let name = n
            .get("contexts")
            .and_then(|c| c.get("desktop-2d"))
            .and_then(Value::as_str)
            .unwrap_or("desktop");
        n.get(name)
    });
    let system_layer = draft.system_layer.clone();
    let room = draft.room.clone();
    let mut notes = Vec::new();
    for row in draft.bindings.iter_mut() {
        let tokens: Vec<String> = match row.get("controller") {
            Some(Value::String(s)) if s != UNBOUND => vec![s.clone()],
            Some(Value::Array(_)) => str_list(row.get("controller")),
            _ => continue,
        };
        let (id, action) = (field(row, "id").to_owned(), field(row, "action").to_owned());
        let was = old_action(&id).unwrap_or_else(|| action.clone());
        let mut kept: Vec<String> = Vec::new();
        for t in &tokens {
            let Some(key) = t.strip_prefix("guide:") else {
                // a button at an edge: dropped when only the room held it and the edit took it away
                let (button, hold) = match t.rsplit_once(':') {
                    Some((b, edge)) => (b, edge == "hold"),
                    None => (t.as_str(), false),
                };
                let lost = !button.contains('+')
                    && map_edge(before.room.get(button), hold) == Some(was.as_str())
                    && map_edge(room.get(button), hold) != Some(action.as_str())
                    && map_edge(desktop.and_then(|d| d.get(button)), hold) != Some(action.as_str());
                if lost {
                    notes.push(format!(
                        "{id}: controller {t} dropped (the room no longer runs {action} there)"
                    ));
                } else {
                    kept.push(t.clone());
                }
                continue;
            };
            let runs = |k: &str| {
                system_layer
                    .iter()
                    .find(|(b, _)| code(b) == code(k))
                    .map(|(_, a)| a.as_str())
            };
            // guide:tap|double|hold rest on tables this editor does not write
            if matches!(key, "tap" | "double" | "hold") || runs(key) == Some(action.as_str()) {
                kept.push(t.clone());
                continue;
            }
            let claimed = |b: &str| {
                tokens
                    .iter()
                    .chain(&kept)
                    .filter_map(|x| x.strip_prefix("guide:"))
                    .any(|k| code(k) == code(b))
            };
            match system_layer
                .iter()
                .find(|(b, a)| **a == action && !claimed(b))
            {
                Some((b, _)) => {
                    notes.push(format!("{id}: controller {t} -> guide:{b}"));
                    kept.push(format!("guide:{b}"));
                }
                None => notes.push(format!(
                    "{id}: controller {t} dropped (Guide+{key} no longer runs {action})"
                )),
            }
        }
        if kept != tokens {
            row.insert(
                "controller".into(),
                match kept.len() {
                    0 => Value::String(UNBOUND.into()),
                    1 => Value::String(kept.remove(0)),
                    _ => strings(kept),
                },
            );
        }
    }
    notes
}

/// [keybindings.global].action_namespaces: the namespaces a console verb may name.
pub fn action_namespaces(merged: &Value) -> Vec<String> {
    str_list(at(merged, "keybindings.global.action_namespaces"))
}

pub struct Layers {
    pub root: PathBuf,
    pub user_path: PathBuf,
    /// vendor + host tiers (everything a user-tier write sits on)
    pub base: Value,
    /// the user tier exactly as read (empty when the file does not exist)
    pub user_text: String,
    pub user_value: Value,
}

impl Layers {
    /// `--root R` other than `/` reads R's vendor and host tiers, whatever MIOS_TOML / MIOS_VENDOR_TOML point at
    /// (a session that exports them must not redirect an explicit root). `/` keeps the layered environment.
    pub fn load(root: &Path) -> Result<Self, String> {
        let base = if rooted(root) {
            mios_resolver::resolve_projection(root)
        } else {
            mios_resolver::resolve_below_user(Some(root))
        }
        .map_err(|e| format!("SSOT below the user tier: {e}"))?;
        if at(&base, "keybindings.global")
            .and_then(Value::as_table)
            .is_none()
        {
            return Err("the SSOT declares no [keybindings.global] table".into());
        }
        let user_path = mios_resolver::user_toml_path(Some(root));
        let user_text = match std::fs::read_to_string(&user_path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {e}", user_path.display())),
        };
        let user_value =
            parse_value(&user_text).map_err(|e| format!("{}: {e}", user_path.display()))?;
        Ok(Self {
            root: root.to_owned(),
            user_path,
            base,
            user_text,
            user_value,
        })
    }

    pub fn merged_with(&self, user: Value) -> Value {
        let mut merged = self.base.clone();
        mios_resolver::merge::deep_merge(&mut merged, user);
        merged
    }

    pub fn effective(&self) -> Value {
        self.merged_with(self.user_value.clone())
    }

    pub fn defaults(&self) -> Draft {
        Draft::from_merged(&self.base)
    }

    /// The user-tier paths this editor may write: [desktop.controls].editable from the tiers BELOW the user tier (a
    /// user tier cannot widen what the editor writes into it), else the original two.
    pub fn editable(&self) -> Vec<String> {
        let list = str_list(at(&self.base, "desktop.controls.editable"));
        if list.is_empty() {
            DEFAULT_EDITABLE.iter().map(|s| s.to_string()).collect()
        } else {
            list
        }
    }

    /// The user tier with `draft` projected into it. Arrays replace across tiers, so an array is written whole when it
    /// differs from the tiers below and removed when it matches them; map entries are written only where they differ.
    /// Nothing outside the editable paths is touched, and a draft change to a path that is not editable is an error.
    pub fn user_doc_for(&self, draft: &Draft) -> Result<toml_edit::Document, String> {
        let mut doc: toml_edit::Document = self
            .user_text
            .parse()
            .map_err(|e| format!("{}: {e}", self.user_path.display()))?;
        let defaults = self.defaults();
        let current = Draft::from_merged(&self.effective());
        let editable = self.editable();
        let allowed = |p: &str| editable.iter().any(|e| e == p);
        let refuse = |p: &str| -> Result<(), String> {
            Err(format!(
                "{p} is not editable here ([desktop.controls].editable)"
            ))
        };
        let root = doc.as_table_mut();
        let empty = Vec::new();
        let mut arrays: Vec<BindingArrayLayers<'_>> = vec![
            (
                GLOBAL_BINDINGS,
                &draft.bindings,
                &defaults.bindings,
                &current.bindings,
            ),
            (TMUX_BINDINGS, &draft.tmux, &defaults.tmux, &current.tmux),
        ];
        for (p, entries) in &draft.tables {
            arrays.push((
                p.as_str(),
                entries,
                defaults.tables.get(p).unwrap_or(&empty),
                current.tables.get(p).unwrap_or(&empty),
            ));
        }
        for (path, want, below, now) in arrays {
            if !allowed(path) {
                if want != now {
                    refuse(path)?;
                }
                continue;
            }
            let (parent, leaf) = path.rsplit_once('.').ok_or("bad editable path")?;
            let table = ensure_path(root, parent)?;
            if want == below {
                table.remove(leaf);
            } else {
                let mut aot = toml_edit::ArrayOfTables::new();
                for b in want {
                    aot.push(to_edit_table(b)?);
                }
                table.insert(leaf, toml_edit::Item::ArrayOfTables(aot));
            }
        }
        let layer_value = |m: &BTreeMap<String, String>| -> BTreeMap<String, Value> {
            m.iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect()
        };
        let maps = [
            (
                SYSTEM_LAYER,
                layer_value(&draft.system_layer),
                layer_value(&defaults.system_layer),
                layer_value(&current.system_layer),
            ),
            (
                ROOM,
                draft.room.clone(),
                defaults.room.clone(),
                current.room.clone(),
            ),
        ];
        for (path, want, below, now) in maps {
            if !allowed(path) {
                if want != now {
                    refuse(path)?;
                }
                continue;
            }
            let layer = ensure_path(root, path)?;
            let keys: Vec<String> = layer.iter().map(|(k, _)| k.to_owned()).collect();
            for k in keys {
                if !want.contains_key(&k) || below.get(&k) == want.get(&k) {
                    layer.remove(&k);
                }
            }
            for (k, v) in &want {
                if below.get(k) != Some(v) {
                    layer.insert(k, toml_edit::Item::Value(to_edit_value(v)?));
                }
            }
        }
        for path in &editable {
            let segs: Vec<&str> = path.split('.').collect();
            prune_empty(root, &segs, &self.user_value, "");
        }
        Ok(doc)
    }

    /// A vendor/host map entry cannot be removed from a higher tier (tables merge per key and an empty string never
    /// shadows a value below it); report that instead of writing an inert override.
    pub fn removable_button(&self, button: &str) -> bool {
        !self.defaults().system_layer.contains_key(button)
    }

    pub fn removable_room(&self, button: &str) -> bool {
        !self.defaults().room.contains_key(button)
    }
}

pub fn parse_value(text: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(Value::Table(toml::Table::new()));
    }
    text.parse::<Value>().map_err(|e| e.to_string())
}

fn ensure_table<'a>(
    t: &'a mut toml_edit::Table,
    key: &str,
) -> Result<&'a mut toml_edit::Table, String> {
    if !t.contains_key(key) {
        let mut child = toml_edit::Table::new();
        child.set_implicit(true);
        t.insert(key, toml_edit::Item::Table(child));
    }
    t.get_mut(key)
        .and_then(toml_edit::Item::as_table_mut)
        .ok_or_else(|| format!("user tier: {key} is not a table"))
}

fn ensure_path<'a>(
    t: &'a mut toml_edit::Table,
    path: &str,
) -> Result<&'a mut toml_edit::Table, String> {
    path.split('.').try_fold(t, ensure_table)
}

/// Remove the tables on `path` (deepest first) that are left empty, so a restored default leaves no stub headers --
/// except a table the user tier itself held empty (that header is the user's, and apply proves it unchanged).
fn prune_empty(root: &mut toml_edit::Table, path: &[&str], original: &Value, prefix: &str) {
    if path.is_empty() {
        return;
    }
    let here = if prefix.is_empty() {
        path[0].to_owned()
    } else {
        format!("{prefix}.{}", path[0])
    };
    if let Some(child) = root
        .get_mut(path[0])
        .and_then(toml_edit::Item::as_table_mut)
    {
        prune_empty(child, &path[1..], original, &here);
        let user_kept_it_empty = at(original, &here)
            .and_then(Value::as_table)
            .is_some_and(|t| t.is_empty());
        if child.is_empty() && !user_kept_it_empty {
            root.remove(path[0]);
        }
    }
}

fn to_edit_table(t: &toml::Table) -> Result<toml_edit::Table, String> {
    let text = toml::to_string(t).map_err(|e| e.to_string())?;
    let mut doc: toml_edit::Document = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    // A row's records (console, remote, a device chord with its fields) stay inline, as the shipped rows write them:
    // as [sub.tables] of an array entry they would be emitted by their position in this scratch document, under
    // the wrong row.
    let table = doc.as_table_mut();
    let records: Vec<String> = table
        .iter()
        .filter(|(_, item)| item.is_table())
        .map(|(k, _)| k.to_owned())
        .collect();
    for k in records {
        if let Some(mut item) = table.remove(&k) {
            item.make_value();
            table.insert(&k, item);
        }
    }
    Ok(doc.as_table().clone())
}

fn to_edit_value(v: &Value) -> Result<toml_edit::Value, String> {
    let mut t = toml::Table::new();
    t.insert("v".into(), v.clone());
    let text = toml::to_string(&t).map_err(|e| e.to_string())?;
    let doc: toml_edit::Document = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    doc.get("v")
        .and_then(|i| i.as_value())
        .cloned()
        .ok_or_else(|| "value did not round-trip".to_string())
}

/// Set `value` at a dotted path inside a toml table tree, creating tables on the way.
fn set_path(root: &mut toml::Table, path: &str, value: Value) {
    let segs: Vec<&str> = path.split('.').collect();
    let mut t = root;
    for s in &segs[..segs.len() - 1] {
        t = t
            .entry(s.to_string())
            .or_insert_with(|| Value::Table(toml::Table::new()))
            .as_table_mut()
            .expect("fragment table");
    }
    t.insert(segs[segs.len() - 1].to_owned(), value);
}

/// A portable fragment carrying only the binding map (every editable path): what export writes and import reads.
/// It never contains anything else from the user tier (which also holds credentials).
pub fn keybindings_fragment(draft: &Draft, editable: &[String]) -> Result<String, String> {
    let mut doc = toml::Table::new();
    let arr = |v: &Vec<toml::Table>| Value::Array(v.iter().cloned().map(Value::Table).collect());
    for path in editable {
        let value = match path.as_str() {
            GLOBAL_BINDINGS => arr(&draft.bindings),
            TMUX_BINDINGS => arr(&draft.tmux),
            SYSTEM_LAYER => Value::Table(
                draft
                    .system_layer
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
            ROOM => Value::Table(
                draft
                    .room
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
            p if is_desktop_table(p) => match draft.tables.get(p) {
                Some(v) => arr(v),
                None => continue,
            },
            _ => continue,
        };
        set_path(&mut doc, path, value);
    }
    toml::to_string(&doc).map_err(|e| e.to_string())
}

/// Read an exported fragment over `current`: paths the fragment carries replace the draft's (map entries per key);
/// anything outside the editable binding map is refused rather than silently dropped.
pub fn import_fragment(text: &str, current: &Draft, editable: &[String]) -> Result<Draft, String> {
    let v = parse_value(text)?;
    fn check(v: &Value, prefix: &str, editable: &[String]) -> Result<(), String> {
        let Some(t) = v.as_table() else { return Ok(()) };
        for (k, child) in t {
            let p = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            if editable.contains(&p) {
                continue;
            }
            if child.is_table() && editable.iter().any(|e| e.starts_with(&format!("{p}."))) {
                check(child, &p, editable)?;
                continue;
            }
            return Err(format!(
                "import may carry only the editable binding map ({}), not {p}",
                editable.join(", ")
            ));
        }
        Ok(())
    }
    check(&v, "", editable)?;
    let mut out = current.clone();
    let arr = |path: &str| -> Result<Option<Vec<toml::Table>>, String> {
        match at(&v, path) {
            None => Ok(None),
            Some(a) => a
                .as_array()
                .ok_or_else(|| format!("{path} is not an array"))?
                .iter()
                .map(|b| {
                    b.as_table()
                        .cloned()
                        .ok_or_else(|| format!("an entry of {path} is not a table"))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
        }
    };
    if let Some(b) = arr(GLOBAL_BINDINGS)? {
        out.bindings = b;
    }
    if let Some(b) = arr(TMUX_BINDINGS)? {
        out.tmux = b;
    }
    for p in editable.iter().filter(|p| is_desktop_table(p)) {
        if let Some(b) = arr(p)? {
            out.tables.insert(p.clone(), b);
        }
    }
    if let Some(t) = at(&v, SYSTEM_LAYER) {
        let t = t
            .as_table()
            .ok_or("controller.system_layer is not a table")?;
        for (k, val) in t {
            let s = val
                .as_str()
                .ok_or_else(|| format!("system_layer.{k} is not a string"))?;
            out.system_layer.insert(k.clone(), s.to_owned());
        }
    }
    if let Some(t) = at(&v, ROOM) {
        let t = t.as_table().ok_or("controller.room is not a table")?;
        for (k, val) in t {
            out.room.insert(k.clone(), val.clone());
        }
    }
    Ok(out)
}

/// The user tier with every editable path removed -- the invariant apply proves before writing.
pub fn without_paths(v: &Value, paths: &[String]) -> Value {
    let mut v = v.clone();
    for p in paths {
        let segs: Vec<&str> = p.split('.').collect();
        let mut t = v.as_table_mut();
        for s in &segs[..segs.len() - 1] {
            t = t.and_then(|t| t.get_mut(*s)).and_then(Value::as_table_mut);
        }
        if let Some(t) = t {
            t.remove(segs[segs.len() - 1]);
        }
    }
    prune_value(&mut v);
    v
}

/// Drop empty tables left by without_paths (an implicit parent is not a user setting).
fn prune_value(v: &mut Value) {
    if let Some(t) = v.as_table_mut() {
        for (_, child) in t.iter_mut() {
            prune_value(child);
        }
        t.retain(|_, c| !c.as_table().is_some_and(|t| t.is_empty()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const VENDOR: &str = r#"
[keybindings.global]
enabled = true
[[keybindings.global.bindings]]
id = "terminal"
tier = 1
chord = "SUPER+Return"
action = "exec:mios-terminal"
[keybindings.global.controller.system_layer]
BTN_SOUTH = "hypr:togglefloating"
[keybindings.global.controller.room]
BTN_EAST = "hypr:hypr3d:cancel"
[keybindings.tmux]
bindings = [ { key = "h", command = "select-pane -L", note = "Pane left" } ]
[desktop.shaderglass]
bindings = [ { key = "SUPER + G", args = "toggle", label = "ShaderGlass" } ]
[desktop.controls]
editable = ["keybindings.global.bindings", "keybindings.global.controller.system_layer", "keybindings.global.controller.room", "keybindings.tmux.bindings", "desktop.shaderglass.bindings"]
"#;

    pub fn layers(user: &str) -> (tempfile::TempDir, Layers) {
        let d = tempfile::tempdir().unwrap();
        let base: Value = VENDOR.parse().unwrap();
        let user_value = parse_value(user).unwrap();
        let l = Layers {
            root: d.path().into(),
            user_path: d.path().join("user.toml"),
            base,
            user_text: user.into(),
            user_value,
        };
        (d, l)
    }

    #[test]
    fn unchanged_draft_leaves_the_user_tier_byte_identical() {
        let user = "# mine\n[identity]\nsecret = \"x\"\n[desktop.hyprland]\n";
        let (_d, l) = layers(user);
        let doc = l.user_doc_for(&Draft::from_merged(&l.effective())).unwrap();
        assert_eq!(
            doc.to_string(),
            user,
            "an empty header the user wrote is kept"
        );
    }

    #[test]
    fn a_rebind_writes_the_whole_array_and_restore_removes_it() {
        let user = "[identity]\nsecret = \"x\"\n";
        let (_d, mut l) = layers(user);
        let mut draft = Draft::from_merged(&l.effective());
        draft.bindings[0].insert("chord".into(), Value::String("SUPER+t".into()));
        draft
            .system_layer
            .insert("BTN_WEST".into(), "exec:foot".into());
        draft
            .room
            .insert("BTN_EAST".into(), Value::String("none".into()));
        draft.tmux[0].insert("key".into(), Value::String("x".into()));
        draft
            .tables
            .get_mut("desktop.shaderglass.bindings")
            .unwrap()[0]
            .insert("key".into(), Value::String("SUPER + F7".into()));
        let text = l.user_doc_for(&draft).unwrap().to_string();
        assert!(
            text.starts_with(user),
            "other tables keep their bytes: {text}"
        );
        let v = parse_value(&text).unwrap();
        assert_eq!(
            at(&v, "keybindings.global.bindings")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            at(&v, "keybindings.global.controller.system_layer.BTN_WEST")
                .unwrap()
                .as_str(),
            Some("exec:foot")
        );
        assert!(
            at(&v, "keybindings.global.controller.system_layer.BTN_SOUTH").is_none(),
            "unchanged button not frozen"
        );
        assert_eq!(
            at(&v, "keybindings.global.controller.room.BTN_EAST")
                .unwrap()
                .as_str(),
            Some("none")
        );
        assert_eq!(
            at(&v, "keybindings.tmux.bindings")
                .unwrap()
                .as_array()
                .unwrap()[0]
                .get("key")
                .unwrap()
                .as_str(),
            Some("x")
        );
        assert_eq!(
            at(&v, "desktop.shaderglass.bindings")
                .unwrap()
                .as_array()
                .unwrap()[0]
                .get("key")
                .unwrap()
                .as_str(),
            Some("SUPER + F7")
        );
        let editable = l.editable();
        assert_eq!(
            without_paths(&v, &editable),
            without_paths(&l.user_value, &editable)
        );
        // restore defaults over the written tier removes every override and every stub header
        l.user_text = text;
        l.user_value = v;
        let restored = l.user_doc_for(&l.defaults()).unwrap().to_string();
        assert_eq!(restored.trim_end(), user.trim_end());
    }

    #[test]
    fn rows_with_device_records_are_written_whole_and_read_back_equal() {
        let (_d, mut l) = layers("");
        let cols: toml::Table = r#"
mouse = "none"
touchpad = { chord = "touchpad:swipe:4:up", contexts = ["desktop-2d"] }
controller = ["guide:tap", "BTN_SELECT:hold"]
console = { tmux = "M-Space", native = "tmux:menu", plain = "none" }
remote = { rdp_touch = "touch", portal_web = "none" }
"#
        .parse()
        .unwrap();
        let rows = l.base["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap();
        let mut second = rows[0].as_table().unwrap().clone();
        second.insert("id".into(), Value::String("second".into()));
        second.insert("chord".into(), Value::String("SUPER+t".into()));
        rows.push(Value::Table(second));
        for r in rows.iter_mut() {
            r.as_table_mut().unwrap().extend(cols.clone());
        }
        let mut draft = Draft::from_merged(&l.effective());
        set_column(
            &mut draft.bindings[0],
            "console.native",
            "tmux:keymap",
            " ",
            &["tmux".to_string()],
        )
        .unwrap();
        let text = l.user_doc_for(&draft).unwrap().to_string();
        assert!(
            text.contains("console = {") && !text.contains("bindings.console]"),
            "records stay inline in their own row:\n{text}"
        );
        let v = parse_value(&text).unwrap();
        assert_eq!(
            Draft::from_merged(&l.merged_with(v)).bindings,
            draft.bindings
        );
        let ed = l.editable();
        let round = import_fragment(
            &keybindings_fragment(&draft, &ed).unwrap(),
            &l.defaults(),
            &ed,
        )
        .unwrap();
        assert_eq!(
            round.bindings, draft.bindings,
            "export and import keep every column"
        );
    }

    #[test]
    fn the_controller_column_follows_the_guide_layer_and_the_room() {
        let merged: Value = r#"
[[keybindings.global.bindings]]
id = "terminal"
action = "exec:mios-terminal"
controller = "guide:BTN_WEST"
[[keybindings.global.bindings]]
id = "float"
action = "hypr:togglefloating"
controller = ["guide:BTN_A", "guide:tap", "BTN_THUMBL+BTN_THUMBR:tap"]
[[keybindings.global.bindings]]
id = "keymap"
action = "quickshell:keymap-toggle"
controller = "BTN_SELECT:hold"
[[keybindings.global.bindings]]
id = "view"
action = "hypr:hypr3d:view"
controller = "BTN_SELECT:tap"
[keybindings.global.controller.system_layer]
BTN_WEST = "exec:mios-terminal"
BTN_NORTH = "mios:launch-browser"
BTN_SOUTH = "hypr:togglefloating"
[keybindings.global.controller.room]
BTN_SELECT = ["hypr:hypr3d:view", "quickshell:keymap-toggle"]
[keybindings.global.controller.nav.desktop]
BTN_SELECT = ["key:COMPOSE", "quickshell:keymap-toggle"]
"#
        .parse()
        .unwrap();
        let before = Draft::from_merged(&merged);
        let col =
            |d: &Draft, id: &str| column_text(&d.bindings[d.index(id).unwrap()], "controller");
        // nothing the tables hold changed: an untrue column the person wrote is the gate's to report, not ours to drop
        let mut d = before.clone();
        set_column(
            &mut d.bindings[0],
            "controller",
            "guide:BTN_NORTH",
            " ",
            &[],
        )
        .unwrap();
        assert!(reconcile_controller(&mut d, &before, &merged).is_empty());
        assert_eq!(col(&d, "terminal"), "guide:BTN_NORTH");
        // a Guide-layer swap: the token follows its action to the other button
        let mut d = before.clone();
        d.system_layer
            .insert("BTN_WEST".into(), "mios:launch-browser".into());
        d.system_layer
            .insert("BTN_NORTH".into(), "exec:mios-terminal".into());
        let notes = reconcile_controller(&mut d, &before, &merged);
        assert_eq!(
            notes,
            ["terminal: controller guide:BTN_WEST -> guide:BTN_NORTH"]
        );
        assert_eq!(col(&d, "terminal"), "guide:BTN_NORTH");
        assert_eq!(
            col(&d, "float"),
            "guide:BTN_A,guide:tap,BTN_THUMBL+BTN_THUMBR:tap",
            "BTN_A is BTN_SOUTH; tap and chords are left alone"
        );
        // the action leaves the Guide layer: the token goes, and a row left without one is "none"
        let mut d = before.clone();
        d.system_layer.insert("BTN_WEST".into(), "exec:foot".into());
        d.system_layer.remove("BTN_SOUTH");
        reconcile_controller(&mut d, &before, &merged);
        assert_eq!(col(&d, "terminal"), "none");
        assert_eq!(col(&d, "float"), "guide:tap,BTN_THUMBL+BTN_THUMBR:tap");
        // the room: a tap only the room held is dropped, a hold the desktop profile still holds is kept
        let mut d = before.clone();
        d.room
            .insert("BTN_SELECT".into(), Value::String("none".into()));
        let notes = reconcile_controller(&mut d, &before, &merged);
        assert_eq!(col(&d, "view"), "none", "{notes:?}");
        assert_eq!(col(&d, "keymap"), "BTN_SELECT:hold");
        // a row whose action changes loses the Guide button of its old action
        let mut d = before.clone();
        d.bindings[0].insert("action".into(), Value::String("exec:foot".into()));
        reconcile_controller(&mut d, &before, &merged);
        assert_eq!(col(&d, "terminal"), "none");
    }

    #[test]
    fn a_change_to_a_path_that_is_not_editable_is_refused() {
        let (_d, mut l) = layers("");
        l.base
            .as_table_mut()
            .unwrap()
            .get_mut("desktop")
            .unwrap()
            .as_table_mut()
            .unwrap()
            .remove("controls");
        assert_eq!(
            l.editable(),
            DEFAULT_EDITABLE
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        let mut draft = Draft::from_merged(&l.effective());
        draft.tmux[0].insert("key".into(), Value::String("x".into()));
        assert!(l
            .user_doc_for(&draft)
            .unwrap_err()
            .contains("keybindings.tmux.bindings is not editable"));
        let mut draft = Draft::from_merged(&l.effective());
        draft
            .room
            .insert("BTN_EAST".into(), Value::String("none".into()));
        assert!(l
            .user_doc_for(&draft)
            .unwrap_err()
            .contains("room is not editable"));
    }

    #[test]
    fn the_user_tier_cannot_widen_what_is_editable() {
        let (_d, l) = layers("[desktop.controls]\neditable = [\"identity\"]\n");
        assert!(!l.editable().contains(&"identity".to_string()));
    }

    #[test]
    fn import_refuses_anything_outside_the_binding_map() {
        let (_d, l) = layers("");
        let cur = l.defaults();
        let ed = l.editable();
        assert!(import_fragment("[identity]\nuser_password = \"p\"\n", &cur, &ed).is_err());
        assert!(
            import_fragment("[keybindings.global]\nbypass_mod = \"ALT\"\n", &cur, &ed).is_err()
        );
        assert!(import_fragment(
            "[keybindings.global.controller]\nexclusive_grab = false\n",
            &cur,
            &ed
        )
        .is_err());
        assert!(import_fragment("[keybindings.tmux]\ntmux_prefix = \"C-a\"\n", &cur, &ed).is_err());
        assert!(
            import_fragment("[desktop.hyprland]\nbindings = []\n", &cur, &ed).is_err(),
            "a table that is not in editable"
        );
        let round = import_fragment(&keybindings_fragment(&cur, &ed).unwrap(), &cur, &ed).unwrap();
        assert_eq!(round, cur);
        let one = import_fragment(
            "[keybindings.global.controller.system_layer]\nBTN_WEST = \"exec:foot\"\n",
            &cur,
            &ed,
        )
        .unwrap();
        assert_eq!(one.bindings, cur.bindings);
        assert_eq!(
            one.system_layer.get("BTN_WEST").map(String::as_str),
            Some("exec:foot")
        );
    }

    fn row() -> toml::Table {
        r#"
id = "app-drawer"
label = "Dock"
chord = "SUPER+Space"
also = ["SUPER+r"]
action = "quickshell:drawer-toggle"
passthrough = ["vm-passthrough"]
mouse = "none"
touch = "none"
touchpad = { chord = "touchpad:swipe:4:up", contexts = ["desktop-2d"] }
controller = ["guide:tap", "BTN_SELECT:hold"]
console = { tmux = "M-Space", native = "tmux:menu", plain = "none" }
remote = { rdp_touch = "touch", portal_web = "none" }
"#
        .parse()
        .unwrap()
    }

    fn set(b: &mut toml::Table, col: &str, v: &str) -> Result<String, String> {
        let ns: Vec<String> = ["mios", "tmux", "key"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        set_column(b, col, v, " ", &ns)
    }

    #[test]
    fn every_column_of_a_row_is_shown() {
        let b = row();
        for (col, want) in [
            ("label", "Dock"),
            ("also", "SUPER+r"),
            ("mouse", "none"),
            ("mouse.bypass", ""),
            ("touchpad", "touchpad:swipe:4:up"),
            ("touchpad.contexts", "desktop-2d"),
            ("controller", "guide:tap,BTN_SELECT:hold"),
            ("console.tmux", "M-Space"),
            ("console.native", "tmux:menu"),
            ("console.plain", "none"),
            ("remote.rdp_touch", "touch"),
            ("remote.android", ""),
        ] {
            assert_eq!(column_text(&b, col), want, "{col}");
        }
        let mut short = row();
        short.insert("console".into(), Value::String("none".into()));
        assert_eq!(column_text(&short, "console.native"), "none");
        let shown: Vec<&str> = bound_columns(&b).iter().map(|(c, _)| *c).collect();
        assert_eq!(
            shown,
            [
                "also",
                "touchpad",
                "controller",
                "console.tmux",
                "console.native"
            ],
            "unbound columns stay out of the table"
        );
        for c in COLUMNS {
            assert!(!column_hint(c).is_empty(), "{c} has a prompt hint");
        }
    }

    #[test]
    fn a_column_edit_stores_what_the_resolver_grammar_accepts() {
        let mut b = row();
        // a newly bound device chord is canonical and keeps the row's passthrough
        assert_eq!(
            set(&mut b, "mouse", "ctrl + super + mouse:274").unwrap(),
            "SUPER+CTRL+mouse:274"
        );
        assert_eq!(column_text(&b, "mouse.passthrough"), "vm-passthrough");
        assert_eq!(
            set(&mut b, "mouse.bypass", "SUPER+CTRL+mouse_up").unwrap(),
            "SUPER+CTRL+mouse_up"
        );
        set(&mut b, "mouse.passthrough", "").unwrap();
        set(&mut b, "mouse.bypass", "").unwrap();
        assert_eq!(
            b.get("mouse").and_then(Value::as_str),
            Some("SUPER+CTRL+mouse:274"),
            "a device table with only its chord is the plain string again"
        );
        set(&mut b, "touchpad", "none").unwrap();
        assert_eq!(b.get("touchpad").and_then(Value::as_str), Some("none"));
        assert_eq!(
            set(&mut b, "touch", "touch:edge:bottom:up").unwrap(),
            "touch:edge:bottom:up"
        );
        assert_eq!(
            set(&mut b, "controller", "guide:BTN_A").unwrap(),
            "guide:BTN_SOUTH"
        );
        assert_eq!(
            b.get("controller").and_then(Value::as_str),
            Some("guide:BTN_SOUTH")
        );
        set(&mut b, "controller", "none").unwrap();
        set(&mut b, "also", "SUPER+q, SUPER+t").unwrap();
        assert_eq!(str_list(b.get("also")), ["SUPER+q", "SUPER+t"]);
        set(&mut b, "also", "").unwrap();
        assert!(!b.contains_key("also"));
        set(&mut b, "console.tmux", "none").unwrap();
        set(&mut b, "console.plain", "key:ESC").unwrap();
        set(&mut b, "remote.windows", "SUPER+Space").unwrap();
        assert_eq!(column_text(&b, "remote.windows"), "SUPER+Space");
        // the short console form and a row without the columns become full records
        let mut bare = toml::Table::new();
        set(&mut bare, "console.native", "tmux:menu").unwrap();
        assert_eq!(column_text(&bare, "console.tmux"), "none");
        assert_eq!(column_text(&bare, "console.plain"), "none");
        fill_unbound_columns(&mut bare);
        assert_eq!(column_text(&bare, "console.native"), "tmux:menu", "kept");
        assert_eq!(column_text(&bare, "touchpad"), "none");
    }

    #[test]
    fn an_unknown_token_is_refused_and_the_row_is_left_as_it_was() {
        let before = row();
        for (col, bad) in [
            ("mouse", ""),
            ("mouse", "SUPER+a"),
            ("mouse", "SUPER+mouse:280"),
            ("mouse", "touch:tap:3"),
            ("mouse", "SUPER+mouse:272 SUPER+mouse:273"),
            ("touch", "touch:swipe:2:up"),
            ("touch", "touch:edge:bottom:down"),
            ("touch", "touchpad:swipe:3:up"),
            ("touchpad", "touchpad:pinch:2:up"),
            ("touchpad", "BTN_MODE"),
            ("mouse.bypass", "SUPER+CTRL+mouse:272"),
            ("touchpad.bypass", "none"),
            ("touchpad.contexts", "desktop-9"),
            ("controller", ""),
            ("controller", "guide:triple"),
            ("controller", "BTN_NOT_REAL"),
            ("controller", "guide:tap,none"),
            ("controller", "SUPER+a"),
            ("also", "SUPER+Space"),
            ("also", "SUPER+"),
            ("also", "BTN_SOUTH"),
            ("console.tmux", ""),
            ("console.tmux", "Space"),
            ("console.tmux", "M-Space x"),
            ("console.native", "menu"),
            ("console.native", "nosuch:menu"),
            ("console.plain", "tmux:menu"),
            ("remote.rdp_touch", "SUPER+a"),
            ("remote.android", ""),
            ("remote.android", "SUPER+"),
            ("gesture", "none"),
            ("console.serial", "none"),
        ] {
            let mut b = before.clone();
            assert!(
                set(&mut b, col, bad).is_err(),
                "{col} = {bad:?} must be refused"
            );
            assert_eq!(b, before, "{col} = {bad:?} left the row changed");
        }
    }

    #[test]
    fn vendor_entries_are_not_removable_from_the_user_tier() {
        let (_d, l) = layers("");
        assert!(!l.removable_button("BTN_SOUTH"));
        assert!(l.removable_button("BTN_WEST"));
        assert!(!l.removable_room("BTN_EAST"));
        assert!(l.removable_room("BTN_WEST"));
    }

    #[test]
    fn without_paths_ignores_only_the_listed_leaves() {
        let v: Value =
            "[keybindings]\ntmux_prefix = \"C-a\"\n[keybindings.global]\nbindings = []\n"
                .parse()
                .unwrap();
        let w = without_paths(&v, &[GLOBAL_BINDINGS.to_string()]);
        assert_eq!(
            at(&w, "keybindings.tmux_prefix").and_then(Value::as_str),
            Some("C-a"),
            "a sibling under [keybindings] is protected"
        );
        assert!(at(&w, "keybindings.global").is_none());
    }
}
