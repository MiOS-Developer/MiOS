// AI-hint: Project SSOT global remaps and native compositor shortcut-inhibition escapes.
// AI-related: keybindings.global, mios-inputd/src/vm.rs, render.rs
use mios_resolver::keybindings::{normalize_chord, normalize_device_chord, UNBOUND};
use toml::Value;
fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |v, k| v.get(k))
}
fn canonical(v: &str, sep: &str) -> Result<String, String> {
    let normalized = normalize_chord(v, sep)?;
    Ok(if let Some((mods, key)) = normalized.rsplit_once('+') {
        format!("{mods}+{}", key.to_lowercase())
    } else {
        normalized.to_lowercase()
    })
}
fn q(v: &str) -> String {
    serde_json::to_string(v).unwrap()
}
// ---- Registry rows: the device columns the compositor realises ----------------------------------------------------------
// A [[keybindings.global.bindings]] row is one action with a column per device. The compositor binds the keyboard
// columns (`chord`, `also`) and the `mouse` column, and registers the `touchpad` column as a gesture (hl.gesture); the
// `touch` column is sensed by the shell and reported to the same policy ([`finish`]). "none" is the one unbind word.
// render-hyprland and the keymap overlay read the same functions, so a chord is declared once and never restated as a
// literal in a renderer.

/// The rows the compositor's own bind sites realise natively: the terminal, the dock and the Hypr3D room toggle.
pub const TERMINAL_ROW: &str = "terminal";
pub const DRAWER_ROW: &str = "app-drawer";
pub const ROOM_ROW: &str = "hypr3d-toggle";
/// The room toggle's action: the fallback of a host array that predates the registry row (its argv is
/// [keybindings.global.action_argv]).
pub const ROOM_ACTION: &str = "mios:hyprland-3d-toggle";

fn global_rows(data: &Value) -> impl Iterator<Item = &Value> {
    at(data, "keybindings.global.bindings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}
fn chord_sep(data: &Value) -> &str {
    at(data, "keybindings.global.chord_sep")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(" ")
}
fn row_id(row: &Value) -> &str {
    row.get("id").and_then(Value::as_str).unwrap_or("?")
}
fn host_row(row: &Value) -> bool {
    row.get("scope").and_then(Value::as_str) != Some("app")
}
/// The registry row `id`.
pub fn row<'a>(data: &'a Value, id: &str) -> Option<&'a Value> {
    global_rows(data).find(|b| b.get("id").and_then(Value::as_str) == Some(id))
}
/// The keyboard chords of a row as declared: `chord`, then every `also`. "none" binds nothing.
pub fn keyboard_chords(row: &Value) -> Result<Vec<&str>, String> {
    let id = row_id(row);
    let chord = row
        .get("chord")
        .and_then(Value::as_str)
        .ok_or("binding chord missing")?;
    let mut out = Vec::new();
    if chord != UNBOUND {
        out.push(chord);
    }
    match row.get("also") {
        None => {}
        Some(Value::Array(a)) => {
            for v in a {
                out.push(
                    v.as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("binding {id}: also must be an array of chords"))?,
                );
            }
        }
        Some(_) => return Err(format!("binding {id}: also must be an array of chords")),
    }
    Ok(out)
}
/// One `mouse`, `touch` or `touchpad` column: a device chord, or { chord, bypass, passthrough, contexts }.
pub struct DeviceChord {
    /// Canonical (mios_resolver::keybindings::normalize_device_chord).
    pub chord: String,
    pub bypass: Option<String>,
    /// A device chord states its own passthrough: the row's list covers the keyboard chords only (the gate's rule).
    pub passthrough: Vec<Value>,
    /// None: the row's contexts.
    pub contexts: Option<Vec<Value>>,
}
/// The `device` column of a row; None when it is absent or "none".
pub fn device_chord(row: &Value, device: &str) -> Result<Option<DeviceChord>, String> {
    let id = row_id(row);
    let bad = |e: String| format!("binding {id}: {device}: {e}");
    let (chord, table) = match row.get(device) {
        None => return Ok(None),
        Some(Value::String(s)) => (s.as_str(), None),
        Some(Value::Table(t)) => (
            t.get("chord")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("chord must be a device chord or \"none\"".into()))?,
            Some(t),
        ),
        Some(_) => return Err(bad("must be \"none\", a device chord or a table".into())),
    };
    let Some(chord) = normalize_device_chord(device, chord).map_err(bad)? else {
        return Ok(None);
    };
    let list = |k: &str| {
        table
            .and_then(|t| t.get(k))
            .and_then(Value::as_array)
            .cloned()
    };
    let bypass = match table.and_then(|t| t.get("bypass")).and_then(Value::as_str) {
        None => None,
        Some(b) => normalize_device_chord(device, b).map_err(bad)?,
    };
    Ok(Some(DeviceChord {
        chord,
        bypass,
        passthrough: list("passthrough").unwrap_or_default(),
        contexts: list("contexts"),
    }))
}
/// The compositor's spelling of a chord: " + " between the parts, a letter key in upper case ("SUPER + Q").
pub fn compositor_key(chord: &str) -> String {
    let mut parts: Vec<String> = chord
        .split('+')
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if let Some(leaf) = parts.last_mut() {
        if leaf.len() == 1 {
            *leaf = leaf.to_ascii_uppercase();
        }
    }
    parts.join(" + ")
}
/// The spelling the compositor tables give a chord ([desktop.hyprland].bindings, and the pre-registry keys
/// launcher_keys and hypr3d toggle_key where a host or user tier still sets them), by canonical chord: a row on the
/// same chord keeps it, so the projection does not churn. A chord no table spells is bound in [`compositor_key`]'s
/// form (the dock is "SUPER + Space" since the vendor SSOT dropped launcher_keys).
fn table_spellings(data: &Value) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let Some(h) = at(data, "desktop.hyprland") else {
        return out;
    };
    let mut add = |k: String| {
        if let Ok(c) = canonical(&k, "\0") {
            out.entry(c).or_insert(k);
        }
    };
    for k in legacy_launcher_keys(data) {
        add(k);
    }
    for b in h
        .get("bindings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(k) = b.get("key").and_then(Value::as_str) {
            add(k.into());
        }
    }
    if let Some(k) = str_of(h, "hypr3d.toggle_key") {
        add(k.into());
    }
    out
}
/// [desktop.hyprland].launcher_keys under main_modifier: the dock chords of a host array that has no dock row.
fn legacy_launcher_keys(data: &Value) -> Vec<String> {
    let Some(h) = at(data, "desktop.hyprland") else {
        return Vec::new();
    };
    let main = str_of(h, "main_modifier").unwrap_or("SUPER");
    list(h, "launcher_keys")
        .into_iter()
        .map(|k| format!("{main} + {k}"))
        .collect()
}
/// Every key the compositor binds for `row`, spelled for hl.bind, without duplicates: its keyboard chords (a
/// `trigger = "release"` chord as each of its modifier keys), then its mouse chord.
pub fn compositor_keys(data: &Value, row: &Value) -> Result<Vec<String>, String> {
    let sep = chord_sep(data);
    let mut declared: Vec<String> = Vec::new();
    for chord in keyboard_chords(row)? {
        let c = canonical(chord, sep)?;
        if c.contains(sep) {
            return Err("host multi-step chords require an explicit native submap".into());
        }
        match release_chords(row, &c, sep)? {
            Some(keys) => declared.extend(keys),
            None => declared.push(chord.into()),
        }
    }
    if let Some(m) = device_chord(row, "mouse")? {
        declared.push(m.chord);
    }
    let spellings = table_spellings(data);
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for chord in declared {
        let c = canonical(&chord, sep)?;
        if seen.insert(c.clone()) {
            out.push(
                spellings
                    .get(&c)
                    .cloned()
                    .unwrap_or_else(|| compositor_key(&chord)),
            );
        }
    }
    Ok(out)
}
/// The keys a bind site gives the row `id`; nothing when the row is absent or app-scoped.
pub fn site_keys(data: &Value, id: &str) -> Result<Vec<String>, String> {
    match row(data, id).filter(|r| host_row(r)) {
        Some(r) => compositor_keys(data, r),
        None => Ok(Vec::new()),
    }
}
/// The dock's keys: the dock row's columns, then every [desktop.hyprland].launcher_keys entry the row does not
/// cover. The vendor SSOT sets no launcher_keys (the row is the source); a host or user tier that still sets it is
/// bound, never a dead knob, and keybind-collisions reports an entry the row does not declare. It cannot unbind a
/// chord the row declares (edit the row for that). A host array without a dock row binds the table alone.
pub fn drawer_keys(data: &Value) -> Result<Vec<String>, String> {
    let legacy = legacy_launcher_keys(data);
    if row(data, DRAWER_ROW).is_none() {
        return Ok(legacy);
    }
    let sep = chord_sep(data);
    let mut keys = site_keys(data, DRAWER_ROW)?;
    let mut seen = std::collections::BTreeSet::new();
    for k in &keys {
        seen.insert(canonical(k, sep)?);
    }
    for k in legacy {
        if seen.insert(canonical(&k, sep)?) {
            keys.push(k);
        }
    }
    Ok(keys)
}
/// The room toggle's keys: the room row's columns, then `toggle_key` ([desktop.hyprland.hypr3d]) when the row does
/// not cover it (the same rule as [`drawer_keys`]). A host array without the row binds `toggle_key` alone.
pub fn room_keys(data: &Value, toggle_key: Option<&str>) -> Result<Vec<String>, String> {
    let mut keys = site_keys(data, ROOM_ROW)?;
    if let Some(k) = toggle_key {
        let sep = chord_sep(data);
        let own = canonical(k, sep)?;
        let mut covered = false;
        for have in &keys {
            covered |= canonical(have, sep)? == own;
        }
        if !covered {
            keys.push(k.to_owned());
        }
    }
    Ok(keys)
}
/// The command the compositor runs for `action` itself: its [keybindings.global.action_argv], one shell word each.
pub fn native_command(data: &Value, action: &str) -> Result<String, String> {
    let argv = at(data, "keybindings.global.action_argv")
        .and_then(|a| a.get(action))
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| format!("[keybindings.global.action_argv] has no argv for {action}"))?;
    argv.iter()
        .map(|w| {
            w.as_str()
                .filter(|w| !w.is_empty() && !w.contains(char::is_whitespace))
                .ok_or_else(|| {
                    format!("[keybindings.global.action_argv] {action}: every word must be a nonempty string without whitespace")
                })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|w| w.join(" "))
}
/// The room toggle's command: the argv of the room row's action.
pub fn room_command(data: &Value) -> Result<String, String> {
    let action = row(data, ROOM_ROW)
        .and_then(|r| r.get("action"))
        .and_then(Value::as_str)
        .unwrap_or(ROOM_ACTION);
    native_command(data, action)
}
/// One [desktop.hyprland].bindings entry as the compositor binds it.
pub struct TableBind<'a> {
    pub entry: &'a Value,
    /// The keys it is bound on: the realised row's columns, or the entry's own key.
    pub keys: Vec<String>,
    /// The registry row the entry's dispatcher runs.
    pub row: Option<&'a Value>,
}
/// Join the compositor table to the registry by what each entry RUNS (the gate's rule, [`realizes`]), never by its
/// spelling: the first entry whose dispatcher runs a row's action is that row's realisation and is bound on the row's
/// columns (chord, also, mouse), so a remapped row moves its bind. A later entry running the same action is dropped
/// when the row already binds its key, and stays a bind of its own otherwise. `dispatcher` is the entry's Lua
/// dispatcher; `taken` (canonical chords) and `done` (row ids) carry what the bind sites before the table emitted.
pub fn table_binds<'a>(
    data: &'a Value,
    entries: &'a [Value],
    dispatcher: &dyn Fn(&Value) -> Result<String, String>,
    taken: &mut std::collections::BTreeSet<String>,
    done: &mut std::collections::BTreeSet<String>,
) -> Result<Vec<TableBind<'a>>, String> {
    let sep = chord_sep(data);
    // What the terminal and dock sites bound before the table: a table entry running another action on one of those
    // chords would fire beside the row, so it is an error and never a silent second bind.
    let sites = taken.clone();
    let mut out = Vec::new();
    for entry in entries {
        let key = entry
            .get("key")
            .and_then(Value::as_str)
            .ok_or("[desktop.hyprland].bindings row without key")?;
        let d = dispatcher(entry)?;
        let row = global_rows(data).find(|r| {
            host_row(r)
                && r.get("tier").and_then(Value::as_integer) != Some(2)
                && realizes(data, r, &d)
        });
        let own = canonical(key, sep).ok();
        let keys = match row {
            Some(r) if done.insert(row_id(r).to_owned()) => {
                // Every key of the row is bound, also one another row already holds (the terminal row moved onto
                // this row's chord): the session then carries both binds and keybind-collisions names the two rows.
                // Dropping this one would leave the row unbound and blame it for the other row's move.
                let keys = compositor_keys(data, r)?;
                for k in &keys {
                    taken.insert(canonical(k, sep)?);
                }
                keys
            }
            Some(_) if own.as_ref().is_some_and(|c| taken.contains(c)) => continue,
            _ => {
                if let Some(c) = own {
                    if row.is_none() && sites.contains(&c) {
                        return Err(format!(
                            "[desktop.hyprland].bindings key {key:?} is already bound by the {TERMINAL_ROW} or {DRAWER_ROW} row of [[keybindings.global.bindings]] (its chord/also columns, or [desktop.hyprland].launcher_keys); remove the chord from that row or move this entry"
                        ));
                    }
                    taken.insert(c);
                }
                vec![key.to_owned()]
            }
        };
        out.push(TableBind { entry, keys, row });
    }
    Ok(out)
}
/// The chords and row ids the terminal, dock and room sites hold before the compositor table is bound.
pub fn site_claims(
    data: &Value,
) -> Result<
    (
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
    ),
    String,
> {
    let sep = chord_sep(data);
    let mut taken = std::collections::BTreeSet::new();
    let mut keys = site_keys(data, TERMINAL_ROW)?;
    keys.extend(drawer_keys(data)?);
    for k in keys {
        if let Ok(c) = canonical(&k, sep) {
            taken.insert(c);
        }
    }
    let done = [TERMINAL_ROW, DRAWER_ROW, ROOM_ROW]
        .into_iter()
        .map(str::to_owned)
        .collect();
    Ok((taken, done))
}
/// The canonical bypass_mod prefix ("SUPER+CTRL"): a chord whose canonical form starts with it plus "+" is an escape.
fn bypass_prefix(data: &Value) -> Result<String, String> {
    let m = at(data, "keybindings.global.bypass_mod")
        .and_then(Value::as_str)
        .ok_or("missing [keybindings.global].bypass_mod")?;
    let c = canonical(&format!("{m}+x"), "\0")?;
    Ok(c.strip_suffix("+x")
        .ok_or("bypass_mod must be modifiers only")?
        .to_owned())
}
/// Explicit global action escapes are resolved to chords before literal handles are registered.
fn always_active_chords(
    data: &Value,
    sep: &str,
) -> Result<std::collections::BTreeSet<String>, String> {
    let mut chords = std::collections::BTreeSet::new();
    let Some(value) = at(data, "keybindings.global.always_active_actions") else {
        return Ok(chords);
    };
    let actions = value
        .as_array()
        .ok_or("global.always_active_actions must be an array of action strings")?
        .iter()
        .map(|action| {
            action
                .as_str()
                .filter(|action| !action.is_empty())
                .ok_or("global.always_active_actions must contain nonempty action strings")
        })
        .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
    if actions.is_empty() {
        return Ok(chords);
    }
    let bindings = at(data, "keybindings.global.bindings")
        .and_then(Value::as_array)
        .ok_or("missing global bindings")?;
    for binding in bindings {
        if binding.get("scope").and_then(Value::as_str) == Some("app")
            || !binding
                .get("action")
                .and_then(Value::as_str)
                .is_some_and(|action| actions.contains(action))
        {
            continue;
        }
        let chord = binding
            .get("chord")
            .and_then(Value::as_str)
            .ok_or("binding chord missing")?;
        if chord.starts_with("BTN_") || chord == UNBOUND {
            continue;
        }
        let chord = canonical(chord, sep)?;
        if chord.contains(sep) {
            return Err("host multi-step chords require an explicit native submap".into());
        }
        if let Some(keys) = release_chords(binding, &chord, sep)? {
            for key in keys {
                chords.insert(canonical(&key, sep)?);
            }
        }
        chords.insert(chord);
    }
    Ok(chords)
}
fn is_bypass(chord: &str, prefix: &str) -> bool {
    chord
        .strip_prefix(prefix)
        .is_some_and(|r| r.starts_with('+'))
}
/// Evaluate the literal part of a Lua string expression ("a" .. " + " .. "b"); None when any part is dynamic.
fn lua_literal(expr: &str) -> Option<String> {
    expr.split("..")
        .map(|p| {
            p.trim()
                .strip_prefix('"')?
                .strip_suffix('"')
                .map(str::to_owned)
        })
        .collect()
}
/// The literal compositor binds of `lua` (`hl.bind("<chord>", <dispatcher>...)` lines): canonical chord -> the
/// dispatcher expressions bound on it. A global row whose chord is here gets no second dispatch bind when one of
/// those dispatchers realizes the row's own action (C-22); any other literal on its chord is a collision.
pub fn literal_binds(lua: &str, sep: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for line in lua.lines() {
        let Some(rest) = line.trim_start().strip_prefix("hl.bind(") else {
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
        let Some(e) = end else { continue };
        if let Some(chord) = lua_literal(&rest[..e]) {
            // The dispatcher expression, without hl.bind's own closing parenthesis.
            let d = rest[e + 1..].trim();
            let d = d.strip_suffix(')').unwrap_or(d);
            if let Ok(c) = canonical(&chord, sep) {
                out.entry(c).or_default().push(d.trim().to_owned());
            }
        }
    }
    out
}
/// Canonical chords the compositor already binds literally (the keys of [`literal_binds`]).
#[cfg(test)]
pub fn literal_chords(lua: &str, sep: &str) -> std::collections::BTreeSet<String> {
    literal_binds(lua, sep).into_keys().collect()
}
/// Whether a literal compositor `dispatcher` runs `binding`'s own action, i.e. the literal bind IS the row's
/// realization. The rule is shared with the gate (mios_resolver::keybindings::lua_dispatcher_realizes): exactly the
/// action's [keybindings.global.action_argv], `exec:mios-terminal` = the SSOT terminal action's command, any other
/// `exec:<prog>` = `prog` alone, and the native dispatchers of the hypr: verbs. A literal that merely mentions the
/// program (`alacritty -e ... --action system` for `exec:alacritty`) is another action (V1).
pub fn realizes(data: &Value, binding: &Value, dispatcher: &str) -> bool {
    binding
        .get("action")
        .and_then(Value::as_str)
        .is_some_and(|action| {
            mios_resolver::keybindings::lua_dispatcher_realizes(data, action, dispatcher)
        })
}
/// The keysyms of one modifier, as the compositor names them.
fn modifier_keys(m: &str) -> &'static [&'static str] {
    match m {
        "SUPER" => &["Super_L", "Super_R"],
        "CTRL" => &["Control_L", "Control_R"],
        "ALT" => &["Alt_L", "Alt_R"],
        "SHIFT" => &["Shift_L", "Shift_R"],
        _ => &[],
    }
}
/// `trigger = "release"` rows: a modifier-only chord written as its modifiers plus one of their own keys
/// ("SUPER+CTRL+Super_L"). Returns every release handle the chord needs: each modifier key of the set, with the
/// whole set held, so the chord fires on whichever key is released first. None for an ordinary (press) row.
pub fn release_chords(
    binding: &Value,
    chord: &str,
    sep: &str,
) -> Result<Option<Vec<String>>, String> {
    let id = binding.get("id").and_then(Value::as_str).unwrap_or("?");
    match binding.get("trigger").and_then(Value::as_str) {
        None | Some("press") => return Ok(None),
        Some("release") => {}
        Some(other) => {
            return Err(format!(
                "binding {id}: trigger {other:?} must be press or release"
            ))
        }
    }
    if chord.contains(sep) {
        return Err(format!("binding {id}: a release chord is one step"));
    }
    let (mods, leaf) = chord
        .rsplit_once('+')
        .ok_or_else(|| format!("binding {id}: a release chord needs its modifiers"))?;
    let mods: Vec<&str> = mods.split('+').collect();
    let owns = mods.iter().any(|m| {
        modifier_keys(m)
            .iter()
            .any(|k| k.eq_ignore_ascii_case(leaf))
    });
    if !owns || mods.iter().any(|m| modifier_keys(m).is_empty()) {
        return Err(format!("binding {id}: trigger = \"release\" is for modifier-only chords: the key must be one of the chord's own modifier keys (e.g. SUPER+CTRL+Super_L)"));
    }
    let prefix = mods.join("+");
    Ok(Some(
        mods.iter()
            .flat_map(|m| modifier_keys(m).iter().map(|k| format!("{prefix}+{k}")))
            .collect(),
    ))
}
/// The columns [`finish`] projects as gestures: `touchpad` (the compositor's own gesture) and `touch` (the shell's).
const GESTURE_DEVICES: &[&str] = &["touchpad", "touch"];
/// The compositor gesture of a canonical `touchpad` chord: one `hl.gesture` call (Hyprland 0.57 Lua API: fingers 2..9,
/// direction up|down|left|right|pinchin|pinchout, mods, disable_inhibit). The action is a `{finish}` table, never a
/// bare function: a bare function fires at the end of every swipe, a cancelled one included, while `finish` gets the
/// event and its `cancelled` flag. The gesture then asks the section's `gesture(token)` policy, so a touchpad swipe
/// obeys the row's contexts and passthrough like the row's binds. An escape (bypass_mod) also passes a shortcuts
/// inhibitor. Hyprland refuses a second gesture with the same fingers, modifiers and direction, and an earlier
/// axis-wide one ("vertical", "horizontal", "swipe") shadows a direction; only directions are emitted here.
fn gesture_registration(chord: &str, escape: bool) -> Result<String, String> {
    let (mods, token) = chord.rsplit_once('+').unwrap_or(("", chord));
    let parts: Vec<&str> = token.split(':').collect();
    let (fingers, direction) = match parts.as_slice() {
        ["touchpad", "swipe", n, d] => (*n, (*d).to_owned()),
        ["touchpad", "pinch", n, d] => (*n, format!("pinch{d}")),
        ["touchpad", "hold", _] => {
            return Err(format!(
                "touchpad gesture {chord}: the compositor binds swipes and pinches, not holds"
            ))
        }
        _ => return Err(format!("{chord} is not a touchpad gesture")),
    };
    let mut fields = format!("fingers={fingers},direction={}", q(&direction));
    if !mods.is_empty() {
        fields += &format!(",mods={}", q(mods));
    }
    if escape {
        fields += ",disable_inhibit=true";
    }
    Ok(format!(
        " mios_native_hl.gesture({{{fields},action={{finish=function(e) if e and e.cancelled then return end gesture({}) end}}}})\n",
        q(chord)
    ))
}
pub fn prelude(data: &Value) -> Result<String, String> {
    if at(data, "keybindings.global.enabled").and_then(Value::as_bool) != Some(true) {
        return Ok(String::new());
    }
    let sep = at(data, "keybindings.global.chord_sep")
        .and_then(Value::as_str)
        .ok_or("missing chord separator")?;
    let always = always_active_chords(data, sep)?
        .into_iter()
        .map(|chord| format!("[{}]=true", q(&chord)))
        .collect::<Vec<_>>()
        .join(",");
    // A local hl proxy captures only handles created by this projection. No
    // monkey-patching the compositor API or rewriting another client's bindings.
    // Every handle on bypass_mod is an escape (C-36): it keeps working, uninhibited, in app-capture and vm-passthrough.
    Ok(format!(
        r#"
-- MiOS global policy: ordinary handles respect app inhibition; bypass_mod and explicit global actions are escapes.
local mios_native_hl = hl
local mios_input_handles = {{}}
local mios_input_bypass = {}
local mios_input_always = {{{}}}
local function mios_input_canonical(key)
 key=key:gsub('%s','')
 local mods,leaf={{}},nil
 for token in key:gmatch('[^+]+') do
  local u=token:upper()
  if u=='SUPER' or u=='CTRL' or u=='ALT' or u=='SHIFT' then mods[u]=true else leaf=token:lower() end
 end
 local parts={{}}
 for _,m in ipairs({{'SUPER','CTRL','ALT','SHIFT'}}) do if mods[m] then table.insert(parts,m) end end
 table.insert(parts,leaf or '')
 return table.concat(parts,'+')
end
local function mios_input_is_bypass(key)
 local c=mios_input_canonical(key)
 return mios_input_always[c]==true or c:sub(1,#mios_input_bypass+1)==mios_input_bypass..'+'
end
local hl = setmetatable({{}}, {{__index=mios_native_hl}})
hl.bind = function(key, dispatcher, flags)
 local escape = mios_input_is_bypass(key)
 if escape then
  local f={{}}
  for k,v in pairs(flags or {{}}) do f[k]=v end
  f.dont_inhibit=true; f.submap_universal=true; flags=f
 end
 local handle = mios_native_hl.bind(key, dispatcher, flags)
 if handle then table.insert(mios_input_handles, {{handle=handle,key=key,dispatcher=dispatcher,flags=flags,escape=escape}}) end
 return handle
end
"#,
        q(&bypass_prefix(data)?),
        always
    ))
}
/// The global-input section. `literal` is the Lua emitted before it: rows whose chord it already binds get no
/// dispatch bind of their own (no double binds, C-22).
pub fn finish(data: &Value, literal: &str) -> Result<String, String> {
    if at(data, "keybindings.global.enabled").and_then(Value::as_bool) != Some(true) {
        return Ok(String::new());
    }
    let bindings = at(data, "keybindings.global.bindings")
        .and_then(Value::as_array)
        .ok_or("missing global bindings")?;
    let sep = at(data, "keybindings.global.chord_sep")
        .and_then(Value::as_str)
        .ok_or("missing chord separator")?;
    let prefix = bypass_prefix(data)?;
    let always = always_active_chords(data, sep)?;
    let bound = literal_binds(literal, sep);
    let ctl = |k: &str| at(data, &format!("keybindings.global.controller.{k}"));
    // The gesture lines (policy entries, then the compositor registrations) and the row that owns each gesture.
    let mut gestures = String::new();
    let mut gesture_rows: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut out = String::from(
        "\nmios_section(\"global-input\", function()\n local policies={}\n local escapes={}\n",
    );
    out += &format!(
        " local capture_fullscreen={}\n local capture_tag={}\n local release_tag={}\n",
        ctl("capture_fullscreen")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        q(ctl("capture_tag").and_then(Value::as_str).unwrap_or("")),
        q(ctl("release_tag").and_then(Value::as_str).unwrap_or(""))
    );
    for binding in bindings {
        if !host_row(binding) {
            continue;
        }
        let keyboard = keyboard_chords(binding)?;
        if keyboard.first().is_some_and(|c| c.starts_with("BTN_")) {
            continue;
        }
        let id = row_id(binding);
        let tier2 = binding.get("tier").and_then(Value::as_integer) == Some(2);
        let column = |k: &str| {
            binding
                .get(k)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let array = |v: Vec<Value>| -> Result<String, String> {
            Ok(format!(
                "{{{}}}",
                v.iter()
                    .map(|v| v.as_str().map(q).ok_or("context must be a string"))
                    .collect::<Result<Vec<_>, _>>()?
                    .join(",")
            ))
        };
        // The row's gestures: a policy entry per gesture (its own contexts and passthrough, like the mouse chord) that
        // runs the row's action through its dispatch command, and for a touchpad gesture the compositor registration.
        for device in GESTURE_DEVICES {
            let Some(g) = device_chord(binding, device)? else {
                continue;
            };
            let action = binding
                .get("action")
                .and_then(Value::as_str)
                .ok_or("binding action missing")?;
            if action == "mios:vm-command-modifier" {
                return Err(format!(
                    "[keybindings.global] {id}: the VM command key is held, not fired; it takes no {device} gesture"
                ));
            }
            let contexts = array(g.contexts.unwrap_or_else(|| column("contexts")))?;
            let passthrough = array(g.passthrough)?;
            for (chord, escape) in
                std::iter::once((g.chord, None)).chain(g.bypass.map(|b| (b, Some(true))))
            {
                if let Some(first) = gesture_rows.insert(chord.clone(), id.to_owned()) {
                    return Err(format!(
                        "[keybindings.global] {id}: {device} gesture {chord} is already bound by {first}; one gesture has one row (the compositor refuses a second hl.gesture on the same fingers, modifiers and direction)"
                    ));
                }
                let escape = escape.unwrap_or_else(|| is_bypass(&chord, &prefix));
                gestures += &format!(
                    " gestures[{}]={{contexts={contexts},passthrough={passthrough},escape={escape},dispatcher=mios_native_hl.dsp.exec_cmd({})}}\n",
                    q(&chord),
                    q(&mios_resolver::keybindings::dispatch_command(action))
                );
                if *device == "touchpad" {
                    gestures += &gesture_registration(&chord, escape)
                        .map_err(|e| format!("[keybindings.global] {id}: {e}"))?;
                }
            }
        }
        // One target per chord the row binds, each with its policy lines: the keyboard chord carries the row's
        // contexts, passthrough and bypass; every `also` shares that policy; the mouse chord states its own.
        let mut targets: Vec<(String, String, bool)> = Vec::new();
        for raw in keyboard {
            let chord = canonical(raw, sep)?;
            if chord.contains(sep) {
                return Err("host multi-step chords require an explicit native submap".into());
            }
            let head = match targets.first() {
                None => {
                    let mut head = format!(
                        " policies[{}]={{contexts={},passthrough={}}}\n",
                        q(&chord),
                        array(column("contexts"))?,
                        array(column("passthrough"))?
                    );
                    if let Some(bypass) = binding.get("bypass").and_then(Value::as_str) {
                        head +=
                            &format!(" escapes[{}]={}\n", q(&chord), q(&canonical(bypass, sep)?));
                    }
                    head
                }
                Some(_) if targets.iter().any(|(c, _, _)| *c == chord) => continue,
                Some((first, _, _)) => format!(" policies[{}]=policies[{}]\n", q(&chord), q(first)),
            };
            targets.push((chord, head, true));
        }
        if let Some(m) = device_chord(binding, "mouse")? {
            let chord = canonical(&m.chord, sep)?;
            if !targets.iter().any(|(c, _, _)| *c == chord) {
                let mut head = format!(
                    " policies[{}]={{contexts={},passthrough={}}}\n",
                    q(&chord),
                    array(m.contexts.unwrap_or_else(|| column("contexts")))?,
                    array(m.passthrough)?
                );
                if let Some(bypass) = &m.bypass {
                    head += &format!(" escapes[{}]={}\n", q(&chord), q(&canonical(bypass, sep)?));
                }
                targets.push((chord, head, false));
            }
        }
        for (n, (chord, head, key)) in targets.into_iter().enumerate() {
            out += &head;
            let literal_runs = |c: &str| {
                bound
                    .get(c)
                    .is_some_and(|ds| ds.iter().any(|d| realizes(data, binding, d)))
            };
            let release = if key {
                release_chords(binding, &chord, sep)?
            } else {
                None
            };
            if let Some(keys) = release {
                // A modifier-only chord: every modifier key of the chord is a release handle (one fires per chord, in
                // either press order; none fires once another key was pressed, so SUPER+CTRL+<key> binds still work).
                let action = binding
                    .get("action")
                    .and_then(Value::as_str)
                    .ok_or("binding action missing")?;
                let escape = is_bypass(&chord, &prefix) || always.contains(&chord);
                for k in keys {
                    let c = canonical(&k, sep)?;
                    if c != chord {
                        out += &format!(" policies[{}]=policies[{}]\n", q(&c), q(&chord));
                    }
                    // C-22 for a release row: the compositor table already binds this key to the row's action.
                    if literal_runs(&c) {
                        continue;
                    }
                    out+=&format!(" do local d=mios_native_hl.dsp.exec_cmd({})\n local b=mios_native_hl.bind({},d,{{release=true,dont_inhibit=true,submap_universal=true}})\n if b then table.insert(mios_input_handles,{{handle=b,key={},dispatcher=d,escape={escape}}}) end end\n",q(&mios_resolver::keybindings::dispatch_command(action)),q(&k),q(&k));
                }
                continue;
            }
            let escape = is_bypass(&chord, &prefix) || always.contains(&chord);
            // repeat = true: holding the key keeps running the action at the keyboard's repeat rate.
            let repeat = match binding.get("repeat") {
                None => false,
                Some(v) => v.as_bool().ok_or_else(|| {
                    format!("[keybindings.global] {id}: repeat must be true or false")
                })?,
            };
            let flags = match (escape, key && repeat) {
                (true, true) => ",{dont_inhibit=true,submap_universal=true,repeating=true}",
                (true, false) => ",{dont_inhibit=true,submap_universal=true}",
                (false, true) => ",{repeating=true}",
                (false, false) => "",
            };
            // C-22: the literal bind on this chord realizes the row -> no second handle. A literal that runs a different
            // action would make the row dead (no handle of its own) and hide the collision, so it is an error (D1).
            // A second, foreign literal beside the realizing one is a collision the gate reports (keybind-collisions);
            // the row itself is live through its realization.
            let realized = match bound.get(&chord) {
                None => false,
                Some(_) if literal_runs(&chord) => true,
                Some(dispatchers) => {
                    let action = binding.get("action").and_then(Value::as_str).unwrap_or("?");
                    if !tier2 {
                        return Err(format!("[keybindings.global] {id}: chord {chord} is already bound by the compositor to {} (not {action}); choose a free chord", dispatchers.join(" and ")));
                    }
                    false
                }
            };
            if !tier2 && !realized {
                let action = binding
                    .get("action")
                    .and_then(Value::as_str)
                    .ok_or("binding action missing")?;

                // The dispatcher is kept with the handle so a `bypass` on this row binds the same action (escapes below).
                // do ... end scopes d and b to this row: the section's closure keeps its Lua local budget (200) for rows.
                out+=&format!(" do local d=mios_native_hl.dsp.exec_cmd({})\n local b=mios_native_hl.bind({},d{flags})\n if b then table.insert(mios_input_handles,{{handle=b,key={},dispatcher=d,escape={escape}}}) end end\n",q(&mios_resolver::keybindings::dispatch_command(action)),q(&chord),q(&chord));
            }
            if tier2 {
                let action = binding
                    .get("action")
                    .and_then(Value::as_str)
                    .ok_or("VM action missing")?;
                if action == "mios:vm-command-modifier" {
                    if n > 0 {
                        return Err(format!("[keybindings.global] {id}: the VM command key holds one chord (no also, no mouse)"));
                    }
                    let classes = at(data, "keybindings.global.vm.looking_glass_classes")
                        .and_then(Value::as_array)
                        .ok_or("Looking Glass classes missing")?;
                    let key = at(data, "keybindings.global.vm.looking_glass_escape_key")
                        .and_then(Value::as_str)
                        .ok_or("Looking Glass command key missing")?;
                    let classes = classes
                        .iter()
                        .map(|v| v.as_str().map(q).ok_or("invalid VM class"))
                        .collect::<Result<Vec<_>, _>>()?
                        .join(",");
                    out += &format!(
                        " local lg_classes={{{classes}}}\n local lg_key={}\n",
                        q(key)
                    );
                    out += r#" local held=nil
 local function release_vm_command()
  local h=held; held=nil
  if not h then return end
  for _,w in ipairs(hl.get_windows() or {}) do
   if w.address==h.address and w.pid==h.pid then
    pcall(function() hl.dispatch(hl.dsp.send_key_state({mods='',key=lg_key,state='up',window='address:'..h.address})) end)
   end
  end
 end
 local function press_vm_command()
  if held then return end
  local w=hl.get_active_window(); if not w then return end
  local allowed=false; for _,class in ipairs(lg_classes) do if w.class==class then allowed=true end end
  if not allowed then return end
  held={address=w.address,pid=w.pid}
  hl.dispatch(hl.dsp.send_key_state({mods='',key=lg_key,state='down',window='address:'..w.address}))
 end
 hl.on('window.active',release_vm_command)
 hl.on('config.reloaded',release_vm_command)
"#;
                    out+=&format!(" local down=mios_native_hl.bind({},press_vm_command,{{dont_inhibit=true,submap_universal=true}})\n local up=mios_native_hl.bind({},release_vm_command,{{release=true,dont_inhibit=true,submap_universal=true}})\n if down then table.insert(mios_input_handles,{{handle=down,key={},escape=true}}) end\n",q(&chord),q(&chord),q(&chord));
                    continue;
                }
                if !matches!(
                    action,
                    "mios:toggle_vm_passthrough" | "mios:vm-capture-toggle" | "mios:vm-fullscreen"
                ) {
                    return Err(format!("unsupported native VM action {action}"));
                }
                let action = action.strip_prefix("mios:").unwrap();
                out+=&format!(" do local b=mios_native_hl.bind({},mios_native_hl.dsp.exec_cmd({}),{{dont_inhibit=true,submap_universal=true}})\n if b then table.insert(mios_input_handles,{{handle=b,key={},escape=true}}) end end\n",q(&chord),q(&format!("/usr/libexec/mios/mios-inputd vm-action {action}")),q(&chord));
            }
        }
    }
    for name in ["vm-passthrough", "game", "terminal"] {
        if let Some(patterns) =
            at(data, &format!("keybindings.global.contexts.{name}")).and_then(Value::as_array)
        {
            let patterns = patterns
                .iter()
                .map(|v| v.as_str().ok_or("class pattern must be a string"))
                .collect::<Result<Vec<_>, _>>()?;
            if !patterns.is_empty() {
                out += &format!(
                    " hl.window_rule({{name={},match={{class={}}},tag={}}})\n",
                    q(&format!("mios-input-{name}")),
                    q(&format!("^({})$", patterns.join("|"))),
                    q(&format!("+mios-input-{name}"))
                );
            }
        }
    }
    out += r#" local canonical=mios_input_canonical
 local function contains(list,value) for _,v in pairs(list or {}) do if type(v)=='string' and v:gsub('%*$','')==value then return true end end return false end
 -- THE capture predicate (C-35): fullscreen==2, capture_tag or the room's input_owner capture a window; release_tag
 -- cancels all three. Class contexts (vm-passthrough, game) are never demoted by it.
 local function captured(w)
  if not w then return false end
  local tags=w.tags or {}
  if release_tag~='' and contains(tags,release_tag) then return false end
  if capture_fullscreen and tonumber(w.fullscreen)==2 then return true end
  if capture_tag~='' and contains(tags,capture_tag) then return true end
  local p=hl.plugin and hl.plugin.hypr3d
  if p and p.input_owner then
   local ok,id=pcall(p.input_owner)
   if ok and id and id~=0 and tonumber(w.address)==id then return true end
  end
  return false
 end
 local function context()
  local w=hl.get_active_window()
  local tags=w and w.tags or {}
  if captured(w) then return 'app-capture' end
  local ok,room=pcall(function() return hl.plugin.hypr3d.active() end)
  if ok and room then return 'desktop-3d' end
  if contains(tags,'mios-input-vm-passthrough') then return 'vm-passthrough' end
  if contains(tags,'mios-input-game') then return 'game' end
  if contains(tags,'mios-input-terminal') then return 'terminal' end
  return 'desktop-2d'
 end
 local function refresh()
  local ctx=context()
  for _,v in ipairs(mios_input_handles) do
   local p=policies[canonical(v.key)]
   local enabled=ctx~='vm-passthrough'
   if p then enabled=(#p.contexts==0 or contains(p.contexts,ctx)) and not contains(p.passthrough,ctx) end
   if ctx=='app-capture' or ctx=='vm-passthrough' then enabled=v.escape==true end
   v.handle:set_enabled(enabled)
  end
 end
 -- Gestures have no handle to enable: the policy is asked when one fires. A touchpad gesture is the compositor's
 -- (hl.gesture, registered below); a touchscreen gesture is sensed by the shell, which reports its token here
 -- (MIOS_INPUT_POLICY.gesture). Same rule as refresh(): the row's contexts and passthrough, escapes only in a capture.
 local gestures={}
 local function gesture(token)
  local g=gestures[token]
  if not g then return false end
  local ctx=context()
  local enabled=(#g.contexts==0 or contains(g.contexts,ctx)) and not contains(g.passthrough,ctx)
  if ctx=='app-capture' or ctx=='vm-passthrough' then enabled=g.escape==true end
  if not enabled then return false end
  hl.dispatch(g.dispatcher)
  return true
 end
 local extra={}
 for _,v in ipairs(mios_input_handles) do
  local escape=escapes[canonical(v.key)]
  if escape then
   local b=mios_native_hl.bind(escape,v.dispatcher,{dont_inhibit=true,submap_universal=true})
   if b then table.insert(extra,{handle=b,key=escape,escape=true}) end
  end
 end
 for _,v in ipairs(extra) do table.insert(mios_input_handles,v) end
 -- Expose read-only status for native integration tests and the global map UI.
 MIOS_INPUT_POLICY={handles=mios_input_handles,context=context,captured=captured,refresh=refresh,bypass=mios_input_bypass,gesture=gesture,gestures=gestures}
 hl.on('window.active',refresh)
 hl.on('window.class',refresh)
 hl.on('window.fullscreen',refresh)
 hl.on('window.update_rules',refresh)
 refresh()
"#;
    // Registered last: a gesture the compositor refuses ends the section here, with the handle policy above live.
    out += &gestures;
    out += "end)\n";
    Ok(out)
}
// ---- Super+Escape overlay (C-25) ----------------------------------------------------------------------------------
// The keymap overlay is generated here, from the same tables and the same row functions render-hyprland binds: the
// bind sites and the compositor table (on the registry rows' columns), every global row and its bypass, the toggle
// chord, North, Start, the half-capture chord, the system layer and the nav / room tables. Every row carries one
// column per device (keyboard, mouse, touch, touchpad, controller, console), "none" where the action has no binding
// there. mios-sync-theme writes the result into theme.json (Keymap.qml).

const PAD_NAMES: &[(&str, &str)] = &[
    ("BTN_SOUTH", "South"),
    ("BTN_EAST", "East"),
    ("BTN_WEST", "West"),
    ("BTN_NORTH", "North"),
    ("BTN_TL", "LB"),
    ("BTN_TR", "RB"),
    ("BTN_TL2", "LT"),
    ("BTN_TR2", "RT"),
    ("BTN_SELECT", "Select"),
    ("BTN_START", "Start"),
    ("BTN_MODE", "Guide"),
    ("BTN_THUMBL", "L3"),
    ("BTN_THUMBR", "R3"),
    ("BTN_DPAD_UP", "D-pad up"),
    ("BTN_DPAD_DOWN", "D-pad down"),
    ("BTN_DPAD_LEFT", "D-pad left"),
    ("BTN_DPAD_RIGHT", "D-pad right"),
    ("LS_UP", "Left stick up"),
    ("LS_DOWN", "Left stick down"),
    ("LS_LEFT", "Left stick left"),
    ("LS_RIGHT", "Left stick right"),
    ("RS_UP", "Right stick up"),
    ("RS_DOWN", "Right stick down"),
    ("RS_LEFT", "Right stick left"),
    ("RS_RIGHT", "Right stick right"),
];

const ACTION_LABELS: &[(&str, &str)] = &[
    ("hypr:togglefloating", "Toggle floating"),
    ("hypr:killactive", "Close window"),
    ("hypr:fullscreen", "Fullscreen"),
    ("mios:launch-browser", "Browser"),
    ("quickshell:monitor-toggle", "System monitor"),
    ("mios:system-monitor", "System monitor"),
    ("quickshell:lock", "Lock"),
    ("mios:toggle_vm_passthrough", "VM passthrough latch"),
    ("mios:vm-fullscreen", "VM fullscreen"),
    ("mios:vm-command-modifier", "Looking Glass command key"),
    ("hypr:workspace e-1", "Previous workspace"),
    ("hypr:workspace e+1", "Next workspace"),
    ("hypr:movetoworkspace e-1", "Window to previous workspace"),
    ("hypr:movetoworkspace e+1", "Window to next workspace"),
    ("quickshell:drawer-toggle", "App drawer"),
    ("quickshell:keymap-toggle", "Bindings overlay"),
    ("mios:screenshot-region", "Screenshot region"),
    ("mios:placement-toggle", "Placement toggle"),
    ("mios:hyprland-3d-toggle", "Hypr3D room"),
    ("mios:session-scale-up", "Session scale up"),
    ("mios:session-scale-down", "Session scale down"),
    ("mios:session-scale-reset", "Session scale reset"),
    ("mios:graphical-vt", "Back to the graphical VT"),
    ("none", "nothing"),
];

const OVER: &str = " (over captured apps and VMs)";

fn pad_name(button: &str, toggle: &str) -> String {
    if button == "TOGGLE_CHORD" && !toggle.is_empty() {
        return toggle.into();
    }
    PAD_NAMES
        .iter()
        .find(|(b, _)| *b == button)
        .map(|(_, n)| (*n).to_string())
        .unwrap_or_else(|| button.into())
}

/// The overlay's chord identity: the resolver's normalizer, falling back to a lowercase spelling for display-only
/// keys ("SUPER (tap)", "SUPER + 1-0").
fn overlay_canon(chord: &str) -> String {
    canonical(chord, "\0")
        .unwrap_or_else(|_| chord.split_whitespace().collect::<String>().to_lowercase())
}

fn spaced(chord: &str) -> String {
    chord
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" + ")
}

fn str_of<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    at(v, path).and_then(Value::as_str)
}
fn on(v: &Value, path: &str, default: bool) -> bool {
    at(v, path).and_then(Value::as_bool).unwrap_or(default)
}
fn list<'a>(v: &'a Value, path: &str) -> Vec<&'a str> {
    at(v, path)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn action_label(data: &Value, terminal: &str, action: &str) -> String {
    if action == "exec:mios-terminal" {
        return terminal.into();
    }
    if let Some((_, l)) = ACTION_LABELS.iter().find(|(a, _)| *a == action) {
        return (*l).into();
    }
    let (ns, verb) = action.split_once(':').unwrap_or(("", action));
    let first = verb.split(' ').next().unwrap_or("");
    match ns {
        "hypr" if first == "movefocus" || first == "movewindow" => {
            let rest = verb.split_once(' ').map(|x| x.1).unwrap_or(verb);
            format!(
                "{}{rest}",
                if first == "movefocus" {
                    "Focus "
                } else {
                    "Move window "
                }
            )
        }
        "key" => verb.replace('+', " + "),
        "tmux" => {
            let prefix = str_of(data, "keybindings.tmux_prefix").unwrap_or("C-b");
            format!("tmux {}", verb.replace("key ", &format!("{prefix} ")))
        }
        _ => action.into(),
    }
}

/// The device columns of an overlay row, in display order.
pub const OVERLAY_DEVICES: &[&str] = &[
    "keyboard",
    "mouse",
    "touch",
    "touchpad",
    "controller",
    "console",
];
/// The console projections of a row's `console` column, in display order.
const CONSOLE_TARGETS: &[&str] = &["tmux", "native", "plain"];

/// One line of the overlay: a binding (`keys`), what it does, and the registry row it belongs to.
pub struct OverlayRow {
    pub keys: String,
    pub label: String,
    /// Index into [[keybindings.global.bindings]].
    row: Option<usize>,
}

/// The `keys` prefix of a line that shows a row with no keyboard or mouse chord, by the device it is bound on.
const SYNTHETIC_LEADS: [(&str, &str); 4] = [
    ("touch", "Touch "),
    ("touchpad", "Touchpad "),
    ("controller", "Pad "),
    ("console", "Console "),
];
/// The device the overlay line's own `keys` are on.
fn keys_device(keys: &str) -> &'static str {
    if keys.starts_with("Room ") {
        return "controller";
    }
    if let Some((device, _)) = SYNTHETIC_LEADS
        .iter()
        .find(|(_, lead)| keys.starts_with(lead))
    {
        return device;
    }
    let canon = overlay_canon(keys);
    if mios_resolver::keybindings::is_mouse_token(canon.rsplit('+').next().unwrap_or("")) {
        "mouse"
    } else {
        "keyboard"
    }
}
/// One `controller` column token as the overlay names it: "guide:tap" -> "Guide tap", "guide:BTN_WEST" ->
/// "Guide + West", "BTN_SELECT:hold" -> "Select hold".
fn controller_text(token: &str, guide: &str) -> String {
    if let Some(rest) = token.strip_prefix("guide:") {
        return if matches!(rest, "tap" | "double" | "hold") {
            format!("{guide} {rest}")
        } else {
            format!("{guide} + {}", pad_name(rest, ""))
        };
    }
    let (buttons, edge) = match token.rsplit_once(':') {
        Some((b, e)) => (b, format!(" {e}")),
        None => (token, String::new()),
    };
    format!(
        "{}{edge}",
        buttons
            .split('+')
            .map(|b| pad_name(b, ""))
            .collect::<Vec<_>>()
            .join(" + ")
    )
}
/// What the registry row binds on `device`, as overlay text; "none" when it binds nothing there.
fn column_text(data: &Value, row: &Value, device: &str) -> Result<String, String> {
    let parts: Vec<String> = match device {
        "mouse" | "touch" | "touchpad" => device_chord(row, device)?
            .map(|d| {
                std::iter::once(d.chord)
                    .chain(d.bypass)
                    .map(|c| spaced(&c))
                    .collect()
            })
            .unwrap_or_default(),
        "controller" => {
            let guide = pad_name(
                str_of(data, "keybindings.global.controller.guide_button").unwrap_or("BTN_MODE"),
                "",
            );
            let tokens: Vec<&str> = match row.get(device) {
                Some(Value::String(s)) => vec![s.as_str()],
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            tokens
                .into_iter()
                .filter(|t| !t.is_empty() && *t != UNBOUND)
                .map(|t| controller_text(t, &guide))
                .collect()
        }
        // A console has no compositor: tmux (the Tmux OS key table), native (mios-inputd on a bare VT) and plain
        // (a VT without tmux) each state their projection.
        "console" => match row.get(device) {
            Some(Value::Table(t)) => {
                let text = CONSOLE_TARGETS
                    .iter()
                    .filter_map(|k| {
                        t.get(*k)
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty() && *v != UNBOUND)
                            .map(|v| format!("{k} {v}"))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text]
                }
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    Ok(if parts.is_empty() {
        UNBOUND.into()
    } else {
        parts.join(" / ")
    })
}

/// The overlay rows in display order, without duplicates.
pub fn keymap_rows(data: &Value) -> Result<Vec<OverlayRow>, String> {
    let h = at(data, "desktop.hyprland").ok_or("missing [desktop.hyprland]")?;
    let modifier = str_of(h, "main_modifier").ok_or("missing [desktop.hyprland].main_modifier")?;
    let actions = at(data, "keybindings.actions")
        .and_then(Value::as_array)
        .ok_or("missing [[keybindings.actions]]")?;
    let label_of = |v: &Value| {
        v.get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let terminal = actions
        .iter()
        .find(|a| a.get("id").and_then(Value::as_str) == Some("terminal"))
        .map(label_of)
        .ok_or("[[keybindings.actions]] has no terminal row")?;
    let desk = str_of(data, "keybindings.desktop_modifier")
        .ok_or("missing [keybindings].desktop_modifier")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" + ");
    let index = |r: &Value| global_rows(data).position(|b| std::ptr::eq(b, r));
    let index_of = |id: &str| row(data, id).and_then(index);
    let free = |keys: String, label: String| OverlayRow {
        keys,
        label,
        row: None,
    };
    let mut rows: Vec<OverlayRow> = Vec::new();
    for keys in site_keys(data, TERMINAL_ROW)? {
        rows.push(OverlayRow {
            keys,
            label: terminal.clone(),
            row: index_of(TERMINAL_ROW),
        });
    }
    for keys in drawer_keys(data)? {
        rows.push(OverlayRow {
            keys,
            label: "App drawer".into(),
            row: index_of(DRAWER_ROW),
        });
    }
    for a in actions {
        rows.push(free(
            format!(
                "{desk} + {}",
                a.get("key").and_then(Value::as_str).unwrap_or("")
            ),
            label_of(a),
        ));
    }
    let table: &[Value] = h
        .get("bindings")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    let (mut taken, mut done) = site_claims(data)?;
    // What the compositor table calls the action of a row it realises (the row's line keeps that name with no chord).
    let mut table_labels: std::collections::BTreeMap<usize, String> =
        std::collections::BTreeMap::new();
    for bind in table_binds(
        data,
        table,
        &crate::render::render_hyprland::bind_dispatcher,
        &mut taken,
        &mut done,
    )? {
        let label = bind
            .entry
            .get("label")
            .or_else(|| bind.entry.get("dispatcher"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(n) = bind.row.and_then(index) {
            table_labels.entry(n).or_insert_with(|| label.clone());
        }
        for k in bind.keys {
            rows.push(OverlayRow {
                keys: if k == "SUPER + Super_L" || k == "SUPER + Super_R" {
                    "SUPER (tap)".to_string()
                } else {
                    k
                },
                label: label.clone(),
                row: bind.row.and_then(index),
            });
        }
    }
    if on(data, "desktop.screenshot.enabled", true) {
        for b in at(data, "desktop.screenshot.bindings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            rows.push(free(
                b.get("key").and_then(Value::as_str).unwrap_or("").into(),
                b.get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("Screenshot")
                    .into(),
            ));
        }
    }
    if at(data, "desktop.shaderglass.enabled").and_then(Value::as_bool) == Some(true) {
        for b in at(data, "desktop.shaderglass.bindings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            rows.push(free(
                b.get("key").and_then(Value::as_str).unwrap_or("").into(),
                b.get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("ShaderGlass")
                    .into(),
            ));
        }
    }
    let h3d_on = on(h, "hypr3d.enabled", true);
    if h3d_on {
        for keys in room_keys(data, str_of(h, "hypr3d.toggle_key"))? {
            rows.push(OverlayRow {
                keys,
                label: "Hypr3D: 3D glass room toggle".into(),
                row: index_of(ROOM_ROW),
            });
        }
    }
    let count = at(h, "workspace_count")
        .and_then(Value::as_integer)
        .ok_or("missing workspace_count")?;
    rows.push(free(
        format!("{modifier} + 1-{}", count % 10),
        "Switch workspace".into(),
    ));
    rows.push(free(
        format!("{modifier} + SHIFT + 1-{}", count % 10),
        "Move window to workspace".into(),
    ));

    // Global rows: every chord of a row (chord, also, mouse) the lines above do not list, then its bypass chords. A
    // chord on bypass_mod reaches the host over captured apps and VMs (its handle is an escape), so the overlay says so.
    let g = at(data, "keybindings.global");
    let enabled = g.and_then(|g| g.get("enabled")).and_then(Value::as_bool) == Some(true);
    if enabled {
        let prefix = bypass_prefix(data)?;
        let mut listed: std::collections::BTreeMap<String, String> = rows
            .iter()
            .map(|r| (overlay_canon(&r.keys), r.label.clone()))
            .collect();
        for (n, r) in global_rows(data).enumerate() {
            let primary = r.get("chord").and_then(Value::as_str).unwrap_or("");
            if primary.is_empty() || primary.starts_with("BTN_") || !host_row(r) {
                continue;
            }
            let mouse = device_chord(r, "mouse")?;
            // (chord, its bypass): the keyboard chord with the row's bypass, every `also`, then the mouse chord.
            let mut chords: Vec<(String, Option<String>)> = Vec::new();
            for (i, c) in keyboard_chords(r)?.into_iter().enumerate() {
                let bypass = r.get("bypass").and_then(Value::as_str).map(str::to_owned);
                chords.push((c.into(), bypass.filter(|_| i == 0)));
            }
            if let Some(m) = mouse {
                chords.push((m.chord, m.bypass));
            }
            for (chord, bypass) in chords {
                let c = overlay_canon(&chord);
                let label = listed.get(&c).cloned().unwrap_or_else(|| {
                    action_label(
                        data,
                        &terminal,
                        r.get("action").and_then(Value::as_str).unwrap_or(""),
                    )
                });
                if let std::collections::btree_map::Entry::Vacant(entry) = listed.entry(c.clone()) {
                    let vm = if r.get("tier").and_then(Value::as_integer) == Some(2) {
                        "VM: "
                    } else {
                        ""
                    };
                    let tag = if is_bypass(entry.key(), &prefix) {
                        OVER
                    } else {
                        ""
                    };
                    rows.push(OverlayRow {
                        keys: spaced(&chord),
                        label: format!("{vm}{label}{tag}"),
                        row: Some(n),
                    });
                    entry.insert(label.clone());
                } else if let Some(line) = rows
                    .iter_mut()
                    .find(|line| line.row.is_none() && overlay_canon(&line.keys) == c)
                {
                    // A compositor table already lists the chord (Print): the line is this row's binding.
                    line.row = Some(n);
                }
                if let Some(bypass) = bypass {
                    rows.push(OverlayRow {
                        keys: spaced(&bypass),
                        label: format!("{label}{OVER}"),
                        row: Some(n),
                    });
                }
            }
        }
    }

    // A host row no line above shows (chord "none", or no keyboard or mouse chord at all) still has its line when it
    // is bound on any device: a console-only or controller-only action (a bare VT, Tmux OS) is in the table too. Its
    // keys are its first bound device column, named by that device.
    for (n, r) in global_rows(data).enumerate() {
        if !host_row(r)
            || rows.iter().any(|line| line.row == Some(n))
            || (!h3d_on && row_id(r) == ROOM_ROW)
        {
            continue;
        }
        if r.get("chord")
            .and_then(Value::as_str)
            .is_some_and(|c| c.starts_with("BTN_"))
        {
            continue;
        }
        for (device, lead) in SYNTHETIC_LEADS {
            let text = column_text(data, r, device)?;
            if text != UNBOUND {
                let vm = if r.get("tier").and_then(Value::as_integer) == Some(2) {
                    "VM: "
                } else {
                    ""
                };
                rows.push(OverlayRow {
                    keys: format!("{lead}{text}"),
                    label: format!(
                        "{vm}{}",
                        table_labels
                            .get(&n)
                            .cloned()
                            .unwrap_or_else(|| action_label(
                                data,
                                &terminal,
                                r.get("action").and_then(Value::as_str).unwrap_or(""),
                            ))
                    ),
                    row: Some(n),
                });
                break;
            }
        }
    }

    // Controller rows: names, chords and maps from the SSOT (never a hard-coded "L3 + R3").
    let gc = at(data, "keybindings.global.controller");
    let gcv = |k: &str| gc.and_then(|c| c.get(k));
    if h3d_on
        && on(h, "hypr3d.controller.enabled", true)
        && on(data, "keybindings.controller.enabled", true)
        && gcv("enabled").and_then(Value::as_bool).unwrap_or(true)
    {
        let hold = gcv("capture_hold_ms")
            .and_then(Value::as_integer)
            .unwrap_or(500);
        let toggle = list(h, "hypr3d.controller.toggle_chord")
            .iter()
            .map(|b| pad_name(b, ""))
            .collect::<Vec<_>>()
            .join(" + ");
        let name = |b: &str| pad_name(b, &toggle);
        let pad = |v: &Value| match v {
            Value::String(a) => action_label(data, &terminal, a),
            Value::Array(a) if a.len() == 2 => format!(
                "{} · hold: {}",
                action_label(data, &terminal, a[0].as_str().unwrap_or("")),
                action_label(data, &terminal, a[1].as_str().unwrap_or(""))
            ),
            other => other.to_string(),
        };
        if !toggle.is_empty() {
            rows.push(free(
                format!("Pad {toggle}"),
                if gcv("global_capture_toggle").and_then(Value::as_bool) == Some(true) {
                    "Attach/detach focused window controls · release returns cursor".into()
                } else {
                    format!("Hypr3D room (tap) · release capture (hold {hold} ms)")
                },
            ));
        }
        let zoom = gcv("window_zoom_chord")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(name)
            .collect::<Vec<_>>();
        if !zoom.is_empty() {
            rows.push(free(
                format!("Pad {}", zoom.join(" + ")),
                "Zoom focused window/pane · release both once".into(),
            ));
        }
        rows.push(free(
            format!(
                "Pad {}",
                name(str_of(h, "hypr3d.controller.fullscreen_button").unwrap_or("BTN_NORTH"))
            ),
            format!("Capture the aimed window (tap) · fullscreen + capture (hold {hold} ms)"),
        ));
        if !gcv("nav")
            .and_then(|nav| nav.get("start_options"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            rows.push(free(
                format!(
                    "Pad {}",
                    name(
                        gcv("cursor_mode_button")
                            .and_then(Value::as_str)
                            .unwrap_or("BTN_START")
                    )
                ),
                "Cursor mode".into(),
            ));
        }
        let over = gcv("mode_override_chord")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(name)
            .collect::<Vec<_>>();
        if !over.is_empty() {
            rows.push(free(
                format!("Pad {}", over.join(" + ")),
                "Half-capture: host pointer over a captured app".into(),
            ));
        }
        let guide = name(
            gcv("guide_button")
                .and_then(Value::as_str)
                .unwrap_or("BTN_MODE"),
        );
        for (b, a) in gcv("system_layer")
            .and_then(Value::as_table)
            .into_iter()
            .flatten()
        {
            rows.push(free(format!("Pad {guide} + {}", name(b)), pad(a)));
        }
        if let Some(nav) = gcv("nav")
            .and_then(Value::as_table)
            .filter(|n| n.get("enabled").and_then(Value::as_bool).unwrap_or(true))
        {
            let profile = nav
                .get("contexts")
                .and_then(|c| c.get("desktop-2d"))
                .and_then(Value::as_str);
            if let Some(t) = profile
                .filter(|p| *p != "vpad")
                .and_then(|p| nav.get(p))
                .and_then(Value::as_table)
            {
                for (b, v) in t.iter().filter(|(b, _)| *b != "inherits") {
                    rows.push(free(format!("Pad {}", name(b)), pad(v)));
                }
            }
        }
        for (b, v) in gcv("room").and_then(Value::as_table).into_iter().flatten() {
            rows.push(free(format!("Room {}", name(b)), pad(v)));
        }
    }
    // One line per (keys, label); a duplicate hands its registry row to the line that stays.
    let mut out: Vec<OverlayRow> = Vec::new();
    for r in rows {
        match out
            .iter_mut()
            .find(|o| o.keys == r.keys && o.label == r.label)
        {
            Some(o) => o.row = o.row.or(r.row),
            None => out.push(r),
        }
    }
    Ok(out)
}

/// The overlay as (keys, label) pairs.
#[cfg(test)]
pub fn keymap_overlay(data: &Value) -> Result<Vec<(String, String)>, String> {
    Ok(keymap_rows(data)?
        .into_iter()
        .map(|r| (r.keys, r.label))
        .collect())
}

/// `mios-gen keymap-overlay`: the overlay rows as a JSON array of {keys, label, device, keyboard, mouse, touch,
/// touchpad, controller, console}. `keys` is the line's own binding and `device` names the column that repeats it.
/// The other columns are the same action on the other devices: every line of a registry row carries that row's
/// columns, so "none" always means the action is not bound on that device (never "see the row's first line").
pub fn keymap_overlay_json(data: &Value) -> Result<String, String> {
    let rows = keymap_rows(data)?;
    let registry: Vec<&Value> = global_rows(data).collect();
    let mut v: Vec<serde_json::Value> = Vec::new();
    for r in rows {
        let mut line = serde_json::Map::new();
        let own = keys_device(&r.keys);
        let row = r.row.and_then(|n| registry.get(n));
        for device in OVERLAY_DEVICES {
            let text = if *device == own {
                SYNTHETIC_LEADS
                    .iter()
                    .find_map(|(_, lead)| r.keys.strip_prefix(lead))
                    .unwrap_or(&r.keys)
                    .to_owned()
            } else {
                match row {
                    Some(row) if *device == "keyboard" => {
                        let chords: Vec<String> = keyboard_chords(row)?
                            .into_iter()
                            .filter(|c| !c.starts_with("BTN_"))
                            .map(spaced)
                            .collect();
                        if chords.is_empty() {
                            UNBOUND.into()
                        } else {
                            chords.join(" / ")
                        }
                    }
                    Some(row) => column_text(data, row, device)?,
                    None => UNBOUND.into(),
                }
            };
            line.insert((*device).into(), text.into());
        }
        line.insert("device".into(), own.into());
        line.insert("keys".into(), r.keys.into());
        line.insert("label".into(), r.label.into());
        v.push(line.into());
    }
    serde_json::to_string(&v).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_policy_is_inert() {
        let d: Value = toml::from_str("[keybindings.global]\nenabled=false").unwrap();
        assert!(prelude(&d).unwrap().is_empty());
        assert!(finish(&d, "").unwrap().is_empty());
    }
    #[test]
    fn generated_policy_uses_native_handles_and_bypass_flags() {
        let d: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let lua = finish(&d, "").unwrap();
        assert!(lua.contains("dont_inhibit=true,submap_universal=true"));
        assert!(lua.contains("v.handle:set_enabled(enabled)"));
        assert!(lua.contains("mios-input-vm-passthrough"));
        assert!(lua.contains("vm-action toggle_vm_passthrough"));
    }
    #[test]
    fn remapping_has_one_source() {
        let mut d: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let b = d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|b| b["id"].as_str() == Some("fullscreen"))
            .unwrap();
        b["chord"] = Value::String("SUPER+F10".into());
        assert_eq!(site_keys(&d, "fullscreen").unwrap(), ["SUPER + F10"]);
    }
    #[test]
    fn native_tag_context_and_hold_release_lifecycle() {
        let mut data: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        data["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert("always_active_actions".into(), Value::Array(vec![]));
        let fixture = r#"
local window={address='0xabc',pid=42,class='looking-glass-client',tags={'mios-input-vm-passthrough*'}}
local events,hooks,handles={},{},{}
hl={plugin={},dsp={exec_cmd=function() return function() end end,send_key_state=function(t) return t end},get_active_window=function() return window end,get_windows=function() return {window} end,window_rule=function() end}
hl.dispatch=function(t) table.insert(events,t.state) end
hl.gesture=function() end
hl.bind=function(key,dispatcher,flags)
 local h={enabled=true,dispatcher=dispatcher,flags=flags or {}}
 h.set_enabled=function(self,value) self.enabled=value end
 h.is_enabled=function(self) return self.enabled end
 table.insert(handles,h); return h
end
hl.on=function(event,fn) hooks[event]=hooks[event] or {};table.insert(hooks[event],fn) end
local function mios_section(_,fn) fn() end
"#;
        let checks = r#"
local p=MIOS_INPUT_POLICY
assert(p.context()=='vm-passthrough','native dynamic tag must match')
local ordinary,bypass,hold
for _,v in ipairs(p.handles) do
 if v.key=='SUPER+Space' then ordinary=v.handle end
 if v.key=='SUPER+CTRL+space' then bypass=v.handle end
 if v.key=='SUPER+CTRL+m' then hold=v.handle end
end
assert(ordinary and not ordinary.enabled)
assert(bypass and bypass.enabled and bypass.flags.dont_inhibit and bypass.flags.submap_universal)
hold.dispatcher();hold.dispatcher();assert(#events==1 and events[1]=='down')
for _,fn in ipairs(hooks['window.active']) do fn() end
assert(#events==2 and events[2]=='up','focus loss must release the original target')
for _,fn in ipairs(hooks['window.active']) do fn() end
assert(#events==2,'release must be idempotent')
window.tags={};window.class='Alacritty';p.refresh();assert(ordinary.enabled)
io.write('native policy controls passed')
"#;
        let text = format!(
            "{fixture}\n{}\nhl.bind('SUPER+Space',function() end)\n{}\n{checks}",
            prelude(&data).unwrap(),
            finish(&data, "").unwrap()
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("policy.lua");
        std::fs::write(&file, text).unwrap();
        let output = std::process::Command::new("lua")
            .arg(&file)
            .output()
            .expect("native Lua interpreter required");
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn modifier_only_release_chord_binds_every_modifier_key_as_an_escape() {
        let d: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let lua = finish(&d, "").unwrap();
        let cmd="mios_native_hl.dsp.exec_cmd(\"/usr/libexec/mios/mios-inputd dispatch 'mios:tmux-os-launcher'\")";
        for k in ["Super_L", "Super_R", "Control_L", "Control_R"] {
            let line=format!(" do local d={cmd}\n local b=mios_native_hl.bind(\"SUPER+CTRL+{k}\",d,{{release=true,dont_inhibit=true,submap_universal=true}})\n");
            assert!(lua.contains(&line), "missing {line}\n{lua}");
        }
        assert_eq!(
            lua.matches("dispatch 'mios:tmux-os-launcher'").count(),
            4,
            "one handle per modifier key, nothing else"
        );
        assert!(
            lua.contains("key=\"SUPER+CTRL+Control_R\",dispatcher=d,escape=true}"),
            "on bypass_mod: an escape handle"
        );
        assert!(lua.contains("policies[\"SUPER+CTRL+control_l\"]=policies[\"SUPER+CTRL+super_l\"]"));
        // Negative control: the same row without trigger = "release" is one press bind on Super_L (it would fire on
        // the press and swallow every SUPER+CTRL+<key> chord typed after it).
        let mut press = d.clone();
        let row = press["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|b| b["id"].as_str() == Some("tmux-os-launcher"))
            .unwrap();
        row.as_table_mut().unwrap().remove("trigger");
        let plain = finish(&press, "").unwrap();
        assert_eq!(plain.matches("dispatch 'mios:tmux-os-launcher'").count(), 1);
        assert!(!plain.contains("SUPER+CTRL+Control_L") && plain.contains(&format!(" do local d={cmd}\n local b=mios_native_hl.bind(\"SUPER+CTRL+super_l\",d,{{dont_inhibit=true,submap_universal=true}})\n")),"a press row is one press handle: {plain}");
    }

    #[test]
    fn release_trigger_is_only_for_modifier_only_chords() {
        let row = |chord: &str, trigger: &str| -> Value {
            toml::from_str(&format!("id='x'\nchord='{chord}'\ntrigger='{trigger}'")).unwrap()
        };
        assert_eq!(
            release_chords(
                &row("SUPER+CTRL+Super_L", "release"),
                "SUPER+CTRL+super_l",
                " "
            )
            .unwrap()
            .unwrap()
            .len(),
            4
        );
        assert_eq!(
            release_chords(&row("SUPER+Super_L", "release"), "SUPER+super_l", " ")
                .unwrap()
                .unwrap(),
            ["SUPER+Super_L", "SUPER+Super_R"]
        );
        assert!(
            release_chords(&row("SUPER+CTRL+p", "release"), "SUPER+CTRL+p", " ").is_err(),
            "a key that is no modifier of the chord"
        );
        assert!(
            release_chords(&row("SUPER+Control_L", "release"), "SUPER+control_l", " ").is_err(),
            "Control_L without CTRL in the set"
        );
        assert!(release_chords(
            &row("SUPER+CTRL+Super_L", "hold"),
            "SUPER+CTRL+super_l",
            " "
        )
        .is_err());
        assert!(release_chords(
            &row("SUPER+CTRL+Super_L", "press"),
            "SUPER+CTRL+super_l",
            " "
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn newly_registered_shortcut_is_projected_by_the_native_dispatcher() {
        let mut d: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let b:Value=toml::from_str("id='custom-browser'\ntier=1\nchord='SUPER+F8'\naction='mios:launch-browser'\nrealized_by='hyprland'\npassthrough=['vm-passthrough']").unwrap();
        d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
            .push(b);
        let lua = finish(&d, "").unwrap();
        assert!(lua.contains("mios-inputd dispatch 'mios:launch-browser'"));
        assert!(lua.contains("mios_native_hl.bind(\"SUPER+f8\""));
    }

    fn vendor() -> Value {
        toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap()
    }

    /// A mocked compositor: hl.bind handles with enable state, a focused window, an optional Hypr3D input owner.
    const MOCK: &str = r#"
local window={address='0xabc',pid=42,class='Alacritty',tags={},fullscreen=0}
local owner=0
local hooks,handles={},{}
hl={plugin={hypr3d={active=function() return false end,input_owner=function() return owner end}},dsp={exec_cmd=function(c) return c end,window={close=function() return 'close' end}},get_active_window=function() return window end,get_windows=function() return {window} end,window_rule=function() end}
hl.bind=function(key,dispatcher,flags)
 local h={key=key,enabled=true,dispatcher=dispatcher,flags=flags or {}}
 h.set_enabled=function(self,value) self.enabled=value end
 table.insert(handles,h); return h
end
hl.on=function(event,fn) hooks[event]=hooks[event] or {};table.insert(hooks[event],fn) end
local registered,dispatched={},{}
hl.gesture=function(g) table.insert(registered,g) end
hl.dispatch=function(d) table.insert(dispatched,d) end
local function mios_section(_,fn) fn() end
local function handle(key) for _,v in ipairs(MIOS_INPUT_POLICY.handles) do if v.key==key then return v end end end
"#;

    fn run_lua(data: &Value, literal: &str, checks: &str) {
        let text = format!(
            "{MOCK}\n{}\n{literal}\n{}\n{checks}\nio.write('ok')",
            prelude(data).unwrap(),
            finish(data, literal).unwrap()
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("policy.lua");
        std::fs::write(&file, text).unwrap();
        let output = std::process::Command::new("lua")
            .arg(&file)
            .output()
            .expect("native Lua interpreter required");
        assert!(
            output.status.success() && output.stdout.ends_with(b"ok"),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn always_active_dock_uses_one_uninhibited_literal_handle_in_capture_and_vm() {
        let mut data = vendor();
        data["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert(
                "always_active_actions".into(),
                Value::Array(vec!["quickshell:drawer-toggle".into()]),
            );
        let literal="hl.bind(\"SUPER + Space\",hl.dsp.exec_cmd(\"quickshell ipc --path /usr/share/mios/quickshell/Config.qml --any-display call drawer toggle\"))\nassert(handles[#handles].flags.dont_inhibit and handles[#handles].flags.submap_universal,'flags must be set at native registration')\nhl.bind(\"SUPER + C\",hl.dsp.window.close())";
        let rendered = finish(&data, literal).unwrap();
        assert!(
            !rendered.contains("mios_native_hl.bind(\"SUPER+space\""),
            "reuse the actual literal handle"
        );
        run_lua(
            &data,
            literal,
            r#"
local p=MIOS_INPUT_POLICY
local dock=handle('SUPER + Space')
local bypass=handle('SUPER+CTRL+space')
local close=handle('SUPER + C')
assert(dock and dock.escape and dock.handle.flags.dont_inhibit and dock.handle.flags.submap_universal)
assert(bypass and bypass.escape and bypass.handle.flags.dont_inhibit and bypass.handle.flags.submap_universal)
local count=0
for _,v in ipairs(p.handles) do if mios_input_canonical(v.key)=='SUPER+space' then count=count+1 end end
assert(count==1,'there must be exactly one normal dock handle')
for _,tags in ipairs({{'mios-input-captured'},{'mios-input-game','mios-input-captured'},{'mios-input-vm-passthrough'},{'mios-input-vm-passthrough','mios-input-captured'}}) do
 window.tags=tags;p.refresh()
 assert(dock.handle.enabled and bypass.handle.enabled,'both dock shortcuts escape capture/VM inhibition')
 assert(not close.handle.enabled,'ordinary window-close remains with the captured app/VM')
end
window.tags={};p.refresh();assert(close.handle.enabled)
"#,
        );
    }
    #[test]
    fn always_active_escape_follows_action_remaps_and_an_empty_list_restores_inhibition() {
        let mut data = vendor();
        data["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert(
                "always_active_actions".into(),
                Value::Array(vec!["quickshell:drawer-toggle".into()]),
            );
        data["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|row| row["action"].as_str() == Some("quickshell:drawer-toggle"))
            .unwrap()["chord"] = "SUPER+F8".into();
        let literal="hl.bind(\"SUPER + F8\",hl.dsp.exec_cmd(\"quickshell ipc --path /usr/share/mios/quickshell/Config.qml --any-display call drawer toggle\"))\nhl.bind(\"SUPER + Space\",hl.dsp.exec_cmd(\"unrelated\"))";
        run_lua(
            &data,
            literal,
            r#"
window.tags={'mios-input-captured'};MIOS_INPUT_POLICY.refresh()
assert(handle('SUPER + F8').escape and handle('SUPER + F8').handle.enabled)
assert(not handle('SUPER + Space').escape and not handle('SUPER + Space').handle.enabled)
"#,
        );
        data["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert("always_active_actions".into(), Value::Array(vec![]));
        run_lua(
            &data,
            literal,
            r#"
window.tags={'mios-input-captured'};MIOS_INPUT_POLICY.refresh()
assert(not handle('SUPER + F8').escape and not handle('SUPER + F8').handle.enabled)
assert(not handle('SUPER + F8').handle.flags.dont_inhibit)
assert(handle('SUPER+CTRL+space').handle.enabled,'the explicit bypass remains available')
"#,
        );
    }
    #[test]
    fn always_active_rows_validate_types_ignore_app_scope_and_cover_generated_handles() {
        let mut data = vendor();
        data["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert(
                "always_active_actions".into(),
                Value::Array(vec!["quickshell:drawer-toggle".into()]),
            );
        let mut app: Value = toml::from_str(
            "id='app-dock'\ntier=3\nscope='app'\nchord='ALT+F7'\naction='quickshell:drawer-toggle'",
        )
        .unwrap();
        app["scope"] = "app".into();
        data["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
            .push(app);
        assert!(!always_active_chords(&data, " ").unwrap().contains("ALT+f7"));
        run_lua(
            &data,
            "",
            r#"
window.tags={'mios-input-captured'};MIOS_INPUT_POLICY.refresh()
assert(handle('SUPER+space').escape and handle('SUPER+space').handle.enabled)
assert(handle('SUPER+space').handle.flags.dont_inhibit and handle('SUPER+space').handle.flags.submap_universal)
"#,
        );
        data["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert(
                "always_active_actions".into(),
                "quickshell:drawer-toggle".into(),
            );
        assert!(prelude(&data).unwrap_err().contains("must be an array"));
        data["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert("always_active_actions".into(), Value::Array(vec![3.into()]));
        assert!(prelude(&data)
            .unwrap_err()
            .contains("nonempty action strings"));
    }

    /// C-36: every handle on bypass_mod is an escape (uninhibited, alive in app-capture and vm-passthrough); a chord
    /// off bypass_mod stays disabled there, including SUPER+ALT (not a prefix of SUPER+CTRL).
    #[test]
    fn bypass_mod_handles_are_escapes_and_nothing_else_is() {
        // SUPER+C is close-window's own realization (window.close = hypr:killactive), so it carries no second handle.
        let literal="hl.bind(\"SUPER + C\", hl.dsp.window.close())\nhl.bind(\"SUPER + ALT + G\", hl.dsp.exec_cmd(\"setup\"))\nhl.bind(\"SUPER + CTRL + SHIFT + k\", hl.dsp.exec_cmd(\"lit\"))";
        run_lua(
            &vendor(),
            literal,
            r#"
local p=MIOS_INPUT_POLICY
local scale,close,alt,lit=handle('SUPER+CTRL+equal'),handle('SUPER + C'),handle('SUPER + ALT + G'),handle('SUPER + CTRL + SHIFT + k')
assert(scale and scale.escape==true,'session-scale handle must be an escape')
assert(scale.handle.flags.dont_inhibit and scale.handle.flags.submap_universal,'escape must be uninhibited')
assert(scale.handle.flags.repeating and not handle('SUPER+CTRL+0').handle.flags.repeating,'a held scale key repeats, reset does not')
assert(not handle('SUPER+CTRL+mouse_up').handle.flags.repeating,'a wheel notch is one step')
assert(lit and lit.escape==true and lit.handle.flags.dont_inhibit,'a literal bypass_mod bind is an escape too')
assert(close and not close.escape and alt and not alt.escape,'off-bypass handles are not escapes')
window.fullscreen=2;window.tags={'mios-input-captured'};p.refresh();assert(p.context()=='app-capture')
assert(scale.handle.enabled and lit.handle.enabled,'bypass chords reach the host in app-capture')
assert(not close.handle.enabled and not alt.handle.enabled,'Super+C / Super+Alt stay with the captured app')
window.fullscreen=0;window.class='looking-glass-client';window.tags={'mios-input-vm-passthrough*'};p.refresh()
assert(p.context()=='vm-passthrough' and scale.handle.enabled and not close.handle.enabled)
window.tags={};p.refresh();assert(p.context()=='desktop-2d' and close.handle.enabled and alt.handle.enabled)
"#,
        );
    }

    /// Negative control for C-36: with bypass_mod moved off SUPER+CTRL, the same session-scale handle is no longer
    /// an escape, so the property follows the SSOT and is not hard-coded.
    #[test]
    fn escape_marking_follows_bypass_mod() {
        let mut d = vendor();
        d["keybindings"]["global"]["bypass_mod"] = Value::String("SUPER+ALT".into());
        run_lua(
            &d,
            "",
            r#"
local scale=handle('SUPER+CTRL+equal')
assert(scale and scale.escape==false and not scale.handle.flags.dont_inhibit)
window.fullscreen=2;window.tags={'mios-input-captured'};MIOS_INPUT_POLICY.refresh();assert(not scale.handle.enabled)
"#,
        );
    }

    /// C-35: one capture predicate. The room input_owner captures; release_tag cancels fullscreen==2, capture_tag and
    /// input_owner; a vm-class window with release_tag stays vm-passthrough (INV-4).
    #[test]
    fn capture_predicate_covers_input_owner_and_release_tag() {
        let mut d = vendor();
        d["keybindings"]["global"]["controller"]
            .as_table_mut()
            .unwrap()
            .insert(
                "release_tag".into(),
                Value::String("mios-input-released".into()),
            );
        run_lua(
            &d,
            "",
            r#"
local p=MIOS_INPUT_POLICY
assert(p.context()=='terminal' or p.context()=='desktop-2d')
owner=0xabc;assert(p.captured(window) and p.context()=='app-capture','room input_owner must capture')
window.tags={'mios-input-released*'};assert(not p.captured(window) and p.context()~='app-capture','release_tag cancels input_owner')
owner=0;window.fullscreen=2;assert(not p.captured(window),'release_tag cancels fullscreen==2')
window.tags={'mios-input-released*','mios-input-captured'};window.fullscreen=0;assert(not p.captured(window),'release_tag cancels capture_tag')
window.class='looking-glass-client';window.tags={'mios-input-released*','mios-input-vm-passthrough*'}
assert(p.context()=='vm-passthrough','release_tag never demotes a vm-passthrough class')
window.tags={'mios-input-captured'};assert(p.context()=='app-capture')
"#,
        );
    }

    /// Fullscreen is geometry by default; only explicit ownership suppresses navigation.
    #[test]
    fn fullscreen_geometry_preserves_navigation_and_explicit_capture() {
        let d = vendor();
        assert_eq!(
            d["keybindings"]["global"]["controller"]["capture_fullscreen"].as_bool(),
            Some(false)
        );
        run_lua(
            &d,
            "",
            r#"
local p=MIOS_INPUT_POLICY
for _,entry in ipairs({
 {'Alacritty','mios-input-terminal*','terminal'},
 {'steam_app_570','mios-input-game*','game'},
 {'looking-glass-client','mios-input-vm-passthrough*','vm-passthrough'},
 {'org.any.Flatpak',nil,'desktop-2d'}
}) do
 window.class=entry[1];window.fullscreen=2;owner=0
 window.tags=entry[2] and {entry[2]} or {}
 assert(not p.captured(window),entry[1]..': fullscreen geometry is not ownership')
 assert(p.context()==entry[3],entry[1]..': fullscreen retains its uncaptured context')
 table.insert(window.tags,'mios-input-captured*')
 assert(p.captured(window) and p.context()=='app-capture',entry[1]..': explicit North capture still owns input')
 table.insert(window.tags,'mios-input-released*')
 assert(not p.captured(window) and p.context()==entry[3],entry[1]..': release cancels explicit capture')
 window.tags=entry[2] and {entry[2]} or {};owner=0xabc
 assert(p.captured(window),entry[1]..': explicit room owner still captures')
 table.insert(window.tags,'mios-input-released*')
 assert(not p.captured(window),entry[1]..': release cancels room owner')
end
"#,
        );
        let mut automatic = d;
        automatic["keybindings"]["global"]["controller"]["capture_fullscreen"] =
            Value::Boolean(true);
        run_lua(
            &automatic,
            "",
            r#"
local p=MIOS_INPUT_POLICY
window.fullscreen=2;window.tags={};owner=0
assert(p.captured(window) and p.context()=='app-capture','operator opt-in retains automatic fullscreen capture')
window.tags={'mios-input-released*'}
assert(not p.captured(window),'release overrides automatic capture')
"#,
        );
    }

    /// GT parity (C-35): test both fullscreen policies against inputd's independent fallback.
    #[test]
    fn capture_predicate_matches_the_inputd_template() {
        let runtime = include_str!("../../mios-inputd/src/runtime.rs");
        let (_, binding) = runtime
            .split_once("let template")
            .expect("inputd context template");
        let quoted = binding
            .trim_start()
            .strip_prefix('=')
            .expect("inputd context template assignment")
            .trim_start()
            .strip_prefix("r#\"")
            .expect("inputd raw context template");
        let (template, _) = quoted
            .split_once("\"#;")
            .expect("inputd context template terminator");
        let with_release = template.contains("RELEASE_TAG");
        for capture_fullscreen in [false, true] {
            let template = template
                .replace(
                    "CAPTURE_FULLSCREEN",
                    if capture_fullscreen { "true" } else { "false" },
                )
                .replace("CAPTURE_TAG", "\"mios-input-captured\"")
                .replace("RELEASE_TAG", "\"mios-input-released\"");
            let mut d = vendor();
            d["keybindings"]["global"]["controller"]["capture_fullscreen"] =
                Value::Boolean(capture_fullscreen);
            if with_release {
                d["keybindings"]["global"]["controller"]
                    .as_table_mut()
                    .unwrap()
                    .insert(
                        "release_tag".into(),
                        Value::String("mios-input-released".into()),
                    );
            }
            let n = if with_release { 16 } else { 8 };
            let checks = format!(
                r#"
local function inputd(w)
 local f=load({tpl})
 local saved=MIOS_INPUT_POLICY; MIOS_INPUT_POLICY=nil
 local ok,err=pcall(f)
 MIOS_INPUT_POLICY=saved
 local s=tostring(err)
 assert(s:find('MIOS_INPUT_CONTEXT:'),s)
 return s:find('"captured":true',1,true)~=nil
end
for i=0,{last} do
 local fs,tag,own,rel=i%2==1,math.floor(i/2)%2==1,math.floor(i/4)%2==1,math.floor(i/8)%2==1
 window.fullscreen=fs and 2 or 0; owner=own and 0xabc or 0
 window.tags={{}}; if tag then table.insert(window.tags,'mios-input-captured') end; if rel then table.insert(window.tags,'mios-input-released') end
 local a,b=MIOS_INPUT_POLICY.captured(window),inputd(window)
 assert(a==b,string.format('combination %d: lua=%s inputd=%s',i,tostring(a),tostring(b)))
end
"#,
                tpl = serde_json::to_string(&template).unwrap(),
                last = n - 1
            );
            run_lua(&d, "", &checks);
        }
    }

    /// C-22: a row whose chord the compositor binds literally gets no second dispatch bind, and its bypass becomes the
    /// literal handle's escape. Negative control: without the literal bind the same row does get a dispatch bind, and
    /// the session-scale rows (no literal bind) keep theirs.
    #[test]
    fn no_double_bind_for_literal_chords() {
        let d = vendor();
        assert!(d["keybindings"]["global"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["id"].as_str() == Some("screenshot-region")));
        let literal = " hl.bind(\"Print\", hl.dsp.exec_cmd(\"/usr/bin/mios-shot region\"))\n";
        let lua = finish(&d, literal).unwrap();
        assert!(!lua.contains("mios_native_hl.bind(\"print\""), "{lua}");
        assert!(lua.contains("escapes[\"print\"]=\"SUPER+CTRL+print\""));
        assert!(lua.contains("mios_native_hl.bind(\"SUPER+CTRL+equal\""));
        let without = finish(&d, "").unwrap();
        assert!(
            without.contains("mios_native_hl.bind(\"print\""),
            "control: no literal bind means a dispatch bind"
        );
        run_lua(
            &d,
            literal,
            r#"
local n,esc=0,0
for _,v in ipairs(MIOS_INPUT_POLICY.handles) do
 local c=MIOS_INPUT_POLICY.bypass and v.key
 if v.key=='Print' or v.key=='print' then n=n+1 end
 if v.key=='SUPER+CTRL+print' then esc=esc+1 end
end
assert(n==1,'exactly one Print handle, got '..n)
assert(esc==1,'exactly one SUPER+CTRL+Print escape, got '..esc)
window.fullscreen=2;window.tags={'mios-input-captured'};MIOS_INPUT_POLICY.refresh()
for _,v in ipairs(MIOS_INPUT_POLICY.handles) do
 if v.key=='SUPER+CTRL+print' then assert(v.handle.enabled,'screenshot bypass works over a captured app') end
 if v.key=='Print' then assert(not v.handle.enabled,'plain Print belongs to the captured app') end
end
"#,
        );
    }

    /// D1: a realized_by row moved onto a chord the compositor binds literally for ANOTHER action is an error (it used
    /// to be silently dropped: no dispatch bind, no finding, a dead row). Controls: the vendor projection renders, the
    /// literal that IS the row's realization (same argv) still suppresses the second handle, and an exec: row is
    /// realized by a literal running its program.
    #[test]
    fn remapped_row_on_a_foreign_literal_chord_is_rejected() {
        let mut d = vendor();
        let literal=" hl.bind(\"Print\", hl.dsp.exec_cmd(\"/usr/bin/mios-shot region\"))\nhl.bind(\"SUPER + J\", hl.dsp.layout(\"togglesplit\"))\n";
        assert!(
            finish(&d, literal).is_ok(),
            "control: the vendor rows render"
        );
        row_mut(&mut d, "session-scale-up")["chord"] = Value::String("SUPER+J".into());
        let err = finish(&d, literal).unwrap_err();
        assert!(err.contains("session-scale-up: chord SUPER+j is already bound by the compositor to hl.dsp.layout(\"togglesplit\") (not mios:session-scale-up)"),"{err}");
        let mut d = vendor();
        row_mut(&mut d, "screenshot-region")["chord"] = Value::String("SUPER+J".into());
        assert!(finish(&d, literal)
            .unwrap_err()
            .contains("screenshot-region: chord SUPER+j"));
        // realization rules
        let v = vendor();
        let b = |t: &str| -> Value { toml::from_str(t).unwrap() };
        assert!(realizes(
            &v,
            &b("action='mios:screenshot-region'"),
            "hl.dsp.exec_cmd(\"/usr/bin/mios-shot region\"))"
        ));
        assert!(!realizes(
            &v,
            &b("action='mios:screenshot-region'"),
            "hl.dsp.exec_cmd(\"/usr/bin/mios-shot window\"))"
        ));
        assert!(realizes(&v,&b("action='exec:mios-terminal'"),"hl.dsp.exec_cmd(\"alacritty -e env -u TMUX -u TMUX_PANE -u TMUX_TMPDIR /usr/libexec/mios/mios-terminal\"))"));
        assert!(!realizes(
            &v,
            &b("action='exec:mios-terminal'"),
            "hl.dsp.exec_cmd(\"alacritty\"))"
        ));
        assert!(!realizes(&v,&b("action='exec:mios-terminal'"),"hl.dsp.exec_cmd(\"alacritty -e env -u TMUX -u TMUX_PANE -u TMUX_TMPDIR /usr/libexec/mios/mios-terminal --action ai\"))"));
        assert!(!realizes(&v,&b("action='exec:alacritty'"),"hl.dsp.exec_cmd(\"alacritty -e env -u TMUX -u TMUX_PANE -u TMUX_TMPDIR /usr/libexec/mios/mios-terminal --action system\"))"));
        assert!(realizes(
            &v,
            &b("action='hypr:killactive'"),
            "hl.dsp.window.close())"
        ));
        assert!(!realizes(
            &v,
            &b("action='hypr:killactive'"),
            "hl.dsp.layout(\"togglesplit\"))"
        ));
        assert!(realizes(
            &v,
            &b("action='hypr:fullscreen'"),
            "hl.dsp.window.fullscreen({[\"mode\"] = \"fullscreen\", [\"action\"] = \"toggle\"}))"
        ));
        assert!(!realizes(
            &v,
            &b("action='hypr:fullscreen'"),
            "hl.dsp.window.fullscreen({[\"mode\"] = \"maximized\"}))"
        ));
    }

    /// V1 (round-2 verifier): an `exec:<prog>` row moved onto a chord whose literal merely mentions the program among
    /// its words was taken as realized -> no dispatch handle, a dead row, and a key that runs another action. Every
    /// probe the verifier ran goes through the FULL projection (the literals come from [keybindings.actions], the
    /// terminal and launcher keys, not the compositor tables). Positive control: the same row on a free chord gets its
    /// own dispatch handle, and the shipped terminal row stays realized by its literal (no second handle).
    #[test]
    fn exec_row_on_an_unrelated_literal_chord_is_rejected() {
        use crate::render::render_hyprland::project;
        let shipped = project(&vendor()).unwrap();
        assert!(
            !shipped.contains("mios-inputd dispatch 'exec:mios-terminal'"),
            "control: the terminal row is realized by SUPER+Return's literal"
        );
        for (action, chord, literal) in [
            ("exec:alacritty", "CTRL+ALT+SHIFT+m", "--action system"),
            ("exec:mios-terminal", "CTRL+ALT+SHIFT+a", "--action ai"),
            ("exec:quickshell", "SUPER+R", "call drawer toggle"),
            ("exec:env", "SUPER+Q", "mios-terminal\")"),
        ] {
            let mut d = vendor();
            row_mut(&mut d, "session-scale-up")["action"] = Value::String(action.into());
            row_mut(&mut d, "session-scale-up")["chord"] = Value::String(chord.into());
            let err = project(&d).unwrap_err();
            assert!(
                err.contains("session-scale-up: chord")
                    && err.contains(&format!("(not {action})"))
                    && err.contains(literal),
                "{action} on {chord}: {err}"
            );
            // positive control: a free chord renders, with the row's own dispatch handle
            row_mut(&mut d, "session-scale-up")["chord"] =
                Value::String("CTRL+ALT+SHIFT+F9".into());
            let lua = project(&d).unwrap();
            assert!(
                lua.contains(&format!("mios-inputd dispatch '{action}'"))
                    && lua.contains("mios_native_hl.bind(\"CTRL+ALT+SHIFT+f9\",d"),
                "{action}: no dispatch handle on the free chord"
            );
        }
    }

    /// Verifier observation 2: each dispatch row used to declare two section-level locals (d, b), halving the 200-local
    /// budget of the global-input closure. Rows are scoped in do ... end now: 250 rows load in real Lua. Negative
    /// control: the same rows without the scope exceed the limit.
    #[test]
    fn many_dispatch_rows_fit_the_lua_local_limit() {
        let mut d = vendor();
        let rows = d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap();
        for i in 0..250 {
            rows.push(toml::from_str(&format!("id='bulk-{i}'\ntier=1\nchord='SUPER+CTRL+ALT+SHIFT+F{}'\naction='mios:session-scale-up'\nrealized_by='hyprland'", i%24+1)).unwrap());
        }
        run_lua(&d, "", "");
        let unscoped = finish(&d, "")
            .unwrap()
            .replace(" do local d=", " local d=")
            .replace(" do local b=", " local b=")
            .replace(" end end\n", " end\n");
        let text = format!(
            "{MOCK}\n{}\n{unscoped}\nio.write('ok')",
            prelude(&d).unwrap()
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.lua");
        std::fs::write(&file, text).unwrap();
        let out = std::process::Command::new("lua")
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            !out.status.success()
                && String::from_utf8_lossy(&out.stderr).contains("too many local variables"),
            "control: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn literal_chord_scan_is_exact() {
        let set=literal_chords("hl.bind(\"SUPER + F11\", x)\n hl.bind(\"SUPER\" .. \" + \" .. key, y)\nlocal b=mios_native_hl.bind(\"SUPER+CTRL+0\",z)\nhl.bind(\"SUPER\" .. \" + \" .. \"1\", w)"," ");
        assert_eq!(
            set.into_iter().collect::<Vec<_>>(),
            vec!["SUPER+1".to_string(), "SUPER+f11".to_string()]
        );
    }

    // ---- Super+Escape overlay (C-25) ----
    fn rows(d: &Value) -> Vec<(String, String)> {
        keymap_overlay(d).unwrap()
    }
    fn has(r: &[(String, String)], keys: &str, label: &str) -> bool {
        let n = |s: &str| s.replace(' ', "").to_uppercase();
        r.iter().any(|(k, l)| n(k) == n(keys) && l.contains(label))
    }
    fn row_mut<'a>(d: &'a mut Value, id: &str) -> &'a mut Value {
        d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|b| b["id"].as_str() == Some(id))
            .unwrap()
    }

    #[test]
    fn overlay_lists_every_bypass_and_bypass_mod_chord_as_reaching_the_host() {
        let r = rows(&vendor());
        for c in [
            "SUPER+CTRL+Space",
            "SUPER+CTRL+Escape",
            "SUPER+CTRL+F11",
            "SUPER+CTRL+Print",
            "SUPER+CTRL+Return",
        ] {
            assert!(has(&r, c, OVER), "{c}: {r:#?}");
        }
        assert!(
            has(&r, "SUPER+CTRL+equal", "Session scale up (over captured"),
            "{r:#?}"
        );
        // negative control: a chord off bypass_mod is listed without the claim
        assert!(
            r.iter()
                .any(|(k, l)| k == "SUPER + Escape" && l == "Keybind map"),
            "{r:#?}"
        );
        assert!(!r
            .iter()
            .any(|(k, l)| k == "SUPER + Escape" && l.contains(OVER)));
    }

    #[test]
    fn overlay_controller_rows_come_from_the_ssot() {
        let r = rows(&vendor());
        assert!(
            has(&r, "Pad L3 + R3", "Attach/detach focused window controls")
                && has(&r, "Pad L3 + R3", "release returns cursor"),
            "{r:#?}"
        );
        assert!(
            has(&r, "Pad Guide + D-pad left", "Focus left")
                && has(&r, "Pad Guide + East", "Close window")
        );
        assert!(has(&r, "Pad North", "Capture the aimed window"));
        assert!(
            !has(&r, "Pad Start", "Cursor mode"),
            "app options reserve Start when start_options is enabled: {r:#?}"
        );
        let mut legacy = vendor();
        legacy["keybindings"]["global"]["controller"]["global_capture_toggle"] =
            Value::Boolean(false);
        legacy["keybindings"]["global"]["controller"]["nav"]["start_options"] =
            Value::Boolean(false);
        let legacy_rows = rows(&legacy);
        assert!(has(&legacy_rows, "Pad L3 + R3", "release capture"));
        assert!(has(&legacy_rows, "Pad Start", "Cursor mode"));
        let mut d = vendor();
        d["desktop"]["hyprland"]["hypr3d"]["controller"]["toggle_chord"] =
            Value::Array(vec!["BTN_TL".into(), "BTN_TR".into()]);
        let r = rows(&d);
        assert!(
            has(&r, "Pad LB + RB", "Attach/detach focused window controls"),
            "{r:#?}"
        );
        assert!(
            !r.iter().any(|(k, _)| k.contains("L3 + R3")),
            "no hard-coded L3 + R3"
        );
        legacy["desktop"]["hyprland"]["hypr3d"]["controller"]["toggle_chord"] =
            Value::Array(vec!["BTN_TL".into(), "BTN_TR".into()]);
        let legacy_rows = rows(&legacy);
        assert!(has(&legacy_rows, "Pad LB + RB", "release capture"));
        assert!(!legacy_rows.iter().any(|(k, _)| k.contains("L3 + R3")));
        // controller rows follow the master toggle
        let mut off = vendor();
        off["keybindings"]["controller"]["enabled"] = Value::Boolean(false);
        assert!(!rows(&off).iter().any(|(k, _)| k.starts_with("Pad ")));
    }

    #[test]
    fn overlay_follows_global_remaps_and_lists_nav_profiles() {
        let mut d = vendor();
        row_mut(&mut d, "keymap")["chord"] = Value::String("SUPER+F1".into());
        let r = rows(&d);
        let labels: Vec<_> = r.iter().filter(|(_, l)| l == "Keybind map").collect();
        assert_eq!(
            labels,
            vec![&("SUPER + F1".to_string(), "Keybind map".to_string())],
            "remap shown, stale chord gone"
        );
        let mut n = vendor();
        let nav: Value = toml::from_str("enabled = true\n[contexts]\ndesktop-2d = \"desktop\"\n[desktop]\nBTN_SOUTH = [\"key:ENTER\", \"key:SHIFT+ENTER\"]\nRS_LEFT = \"hypr:movefocus left\"\n").unwrap();
        n["keybindings"]["global"]["controller"]
            .as_table_mut()
            .unwrap()
            .insert("nav".into(), nav.clone());
        let r = rows(&n);
        assert!(
            has(&r, "Pad South", "ENTER · hold: SHIFT + ENTER")
                && has(&r, "Pad Right stick left", "Focus left"),
            "{r:#?}"
        );
        // negative control: desktop-2d = "vpad" lists no nav rows
        let mut v = nav;
        v["contexts"]["desktop-2d"] = Value::String("vpad".into());
        n["keybindings"]["global"]["controller"]["nav"] = v;
        assert!(!has(&rows(&n), "Pad South", "ENTER"));
    }

    #[test]
    fn overlay_has_no_duplicate_rows_and_the_json_is_well_formed() {
        let r = rows(&vendor());
        let set: std::collections::BTreeSet<_> = r.iter().collect();
        assert_eq!(set.len(), r.len());
        // the shipped Print row is a compositor bind: the global row adds only its bypass, not a second "Print"
        assert_eq!(
            r.iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("print"))
                .count(),
            1,
            "{r:#?}"
        );
        let j: serde_json::Value =
            serde_json::from_str(&keymap_overlay_json(&vendor()).unwrap()).unwrap();
        assert!(j
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["keys"].is_string() && x["label"].is_string()));
    }

    // ---- Registry rows drive the compositor binds ----
    fn set(d: &mut Value, id: &str, column: &str, toml_value: &str) {
        let v: Value = toml::from_str(&format!("v = {toml_value}")).unwrap();
        row_mut(d, id)
            .as_table_mut()
            .unwrap()
            .insert(column.into(), v["v"].clone());
    }
    fn table(d: &Value) -> Vec<(Vec<String>, Option<String>)> {
        let (mut taken, mut done) = site_claims(d).unwrap();
        table_binds(
            d,
            d["desktop"]["hyprland"]["bindings"].as_array().unwrap(),
            &crate::render::render_hyprland::bind_dispatcher,
            &mut taken,
            &mut done,
        )
        .unwrap()
        .into_iter()
        .map(|b| (b.keys, b.row.map(|r| row_id(r).to_owned())))
        .collect()
    }

    #[test]
    fn a_rows_columns_are_the_keys_its_bind_site_gets() {
        let d = vendor();
        // chord, then also: the terminal and the dock are bound on exactly what their rows declare
        assert_eq!(
            site_keys(&d, TERMINAL_ROW).unwrap(),
            ["SUPER + Return", "SUPER + Q"]
        );
        // ...and then its mouse column
        assert_eq!(
            drawer_keys(&d).unwrap(),
            ["SUPER + Space", "SUPER + R", "SUPER + mouse:274"]
        );
        assert_eq!(
            room_keys(&d, None).unwrap(),
            ["SUPER + F12", "SUPER + SHIFT + mouse:274"]
        );
        assert_eq!(
            room_command(&d).unwrap(),
            "/usr/bin/mios-gen hyprland-3d-toggle"
        );
        // negative controls: every column changes the keys
        let mut n = vendor();
        set(&mut n, TERMINAL_ROW, "also", "[]");
        set(&mut n, DRAWER_ROW, "chord", "\"SUPER+d\"");
        set(&mut n, DRAWER_ROW, "mouse", "\"SUPER+mouse:274\"");
        set(&mut n, ROOM_ROW, "chord", "\"none\"");
        // the mouse column alone still binds the row; "none" there unbinds the click
        assert_eq!(room_keys(&n, None).unwrap(), ["SUPER + SHIFT + mouse:274"]);
        set(&mut n, ROOM_ROW, "mouse", "\"none\"");
        assert_eq!(site_keys(&n, TERMINAL_ROW).unwrap(), ["SUPER + Return"]);
        // a remapped dock row moves its chord: the vendor tiers set no launcher_keys, so SUPER+Space is unbound
        assert_eq!(
            drawer_keys(&n).unwrap(),
            ["SUPER + D", "SUPER + R", "SUPER + mouse:274"]
        );
        // a tier that still sets the pre-registry key binds what the row does not cover (SPACE), once
        let legacy: Value = toml::from_str("v = [\"SPACE\", \"R\"]").unwrap();
        n["desktop"]["hyprland"]
            .as_table_mut()
            .unwrap()
            .insert("launcher_keys".into(), legacy["v"].clone());
        assert_eq!(
            drawer_keys(&n).unwrap(),
            [
                "SUPER + D",
                "SUPER + R",
                "SUPER + mouse:274",
                "SUPER + SPACE"
            ]
        );
        // "none" unbinds the row's own chord; a toggle_key the row does not cover is still bound, once
        assert!(room_keys(&n, None).unwrap().is_empty());
        assert_eq!(room_keys(&n, Some("SUPER + F12")).unwrap(), ["SUPER + F12"]);
        assert_eq!(
            room_keys(&d, Some("SUPER + F12")).unwrap(),
            ["SUPER + F12", "SUPER + SHIFT + mouse:274"]
        );
        assert_eq!(
            room_keys(&d, Some("SUPER + F11")).unwrap(),
            ["SUPER + F12", "SUPER + SHIFT + mouse:274", "SUPER + F11"]
        );
        let rows = n["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap();
        rows.retain(|r| ![ROOM_ROW, DRAWER_ROW].contains(&r["id"].as_str().unwrap()));
        assert_eq!(room_keys(&n, Some("SUPER + F12")).unwrap(), ["SUPER + F12"]);
        assert_eq!(drawer_keys(&n).unwrap(), ["SUPER + SPACE", "SUPER + R"]);
        // a mouse column that is no mouse chord is an error, not a silent keyboard bind
        let mut bad = vendor();
        set(&mut bad, DRAWER_ROW, "mouse", "\"SUPER+k\"");
        assert!(drawer_keys(&bad).unwrap_err().contains("app-drawer: mouse"));
    }

    /// A row moved onto another row's chord (terminal onto close-window's SUPER+c) renders with both binds, so
    /// keybind-collisions names the two rows. The table bind used to be dropped, and the render then failed blaming
    /// close-window for a chord the terminal row took. Control: the vendor rows bind SUPER + C once.
    #[test]
    fn a_row_moved_onto_another_rows_chord_keeps_both_binds() {
        let on = |d: &Value, runs: &str| {
            crate::render::render_hyprland::project(d)
                .unwrap()
                .lines()
                .filter(|l| l.starts_with("hl.bind(\"SUPER + C\", ") && l.contains(runs))
                .count()
        };
        let v = vendor();
        assert_eq!((on(&v, "mios-terminal"), on(&v, "window.close()")), (0, 1));
        let mut d = vendor();
        set(&mut d, TERMINAL_ROW, "chord", "\"SUPER+c\"");
        assert_eq!((on(&d, "mios-terminal"), on(&d, "window.close()")), (1, 1));
    }

    #[test]
    fn a_host_launcher_keys_override_is_bound_beside_the_dock_row() {
        let hypr = |d: &mut Value, k: &str, toml_value: &str| {
            let v: Value = toml::from_str(&format!("v = {toml_value}")).unwrap();
            d["desktop"]["hyprland"]
                .as_table_mut()
                .unwrap()
                .insert(k.into(), v["v"].clone());
        };
        // a host tier adds D: the row's chords stay, D is bound too (never a dead knob)
        let mut d = vendor();
        hypr(&mut d, "launcher_keys", "[\"SPACE\", \"D\"]");
        assert_eq!(
            drawer_keys(&d).unwrap(),
            [
                "SUPER + SPACE",
                "SUPER + R",
                "SUPER + mouse:274",
                "SUPER + D"
            ]
        );
        let lua = crate::render::render_hyprland::project(&d).unwrap();
        let drawer = |lua: &str, key: &str| {
            lua.lines()
                .filter(|l| {
                    l.starts_with(&format!("hl.bind({key:?}, ")) && l.contains("drawer toggle")
                })
                .count()
        };
        assert_eq!(
            drawer(&lua, "SUPER + D"),
            1,
            "the host's launcher key is bound"
        );
        assert_eq!(drawer(&lua, "SUPER + R"), 1);
        // negative control: the vendor tiers bind no SUPER + D
        let vendor_lua = crate::render::render_hyprland::project(&vendor()).unwrap();
        assert_eq!(drawer(&vendor_lua, "SUPER + D"), 0);
        // a table entry running something else on a chord the dock row declares fails the render, naming the row
        let mut c = vendor();
        hypr(&mut c, "launcher_keys", "[\"SPACE\"]");
        c["desktop"]["hyprland"]["bindings"]
            .as_array_mut()
            .unwrap()
            .push(
                toml::from_str::<Value>(
                    "key = \"SUPER + R\"\ndispatcher = \"exec_cmd\"\nargs = \"wofi --show run\"",
                )
                .unwrap(),
            );
        let err = crate::render::render_hyprland::project(&c).unwrap_err();
        assert!(
            err.contains("\"SUPER + R\"") && err.contains("app-drawer") && err.contains("also"),
            "{err}"
        );
        // negative control: with the row's `also` gone the same entry is the only bind on SUPER + R
        set(&mut c, DRAWER_ROW, "also", "[]");
        let lua = crate::render::render_hyprland::project(&c).unwrap();
        assert_eq!(drawer(&lua, "SUPER + R"), 0);
        assert_eq!(
            lua.lines()
                .filter(|l| l.starts_with("hl.bind(\"SUPER + R\", "))
                .count(),
            1
        );
    }

    #[test]
    fn the_compositor_table_joins_the_registry_by_what_an_entry_runs() {
        let d = vendor();
        let t = table(&d);
        let of = |t: &[(Vec<String>, Option<String>)], id: &str| -> Vec<Vec<String>> {
            t.iter()
                .filter(|(_, r)| r.as_deref() == Some(id))
                .map(|(k, _)| k.clone())
                .collect()
        };
        assert_eq!(of(&t, "close-window"), [["SUPER + C"]]);
        assert_eq!(of(&t, "fullscreen"), [["SUPER + F11"]]);
        assert_eq!(of(&t, "toggle-placement"), [["SUPER + V"]]);
        assert_eq!(of(&t, "keymap"), [["SUPER + Escape"]]);
        // an entry that runs no row's action keeps its own key (maximized is not the fullscreen row)
        assert!(
            t.contains(&(vec!["SUPER + SHIFT + F11".into()], None)),
            "{t:?}"
        );
        // a remapped row moves its entry, and its also / mouse columns bind the same dispatcher
        let mut m = vendor();
        set(&mut m, "close-window", "chord", "\"SUPER+x\"");
        set(&mut m, "close-window", "also", "[\"SUPER+w\"]");
        set(
            &mut m,
            "close-window",
            "mouse",
            "{ chord = \"SUPER+mouse:275\" }",
        );
        let t = table(&m);
        assert_eq!(
            of(&t, "close-window"),
            [["SUPER + X", "SUPER + W", "SUPER + mouse:275"]]
        );
        assert!(!t.iter().any(|(k, _)| k.contains(&"SUPER + C".to_string())));
        // a second entry running the same action: dropped on a key the row binds, kept on any other key
        let mut two = vendor();
        let extra: Value = toml::from_str("a = { key = 'SUPER + C', dispatcher = 'window.close' }\nb = { key = 'SUPER + F4', dispatcher = 'window.close' }\nc = { key = 'SUPER + F8', dispatcher = 'exec_cmd', args = 'quickshell ipc --path /usr/share/mios/quickshell/Config.qml --any-display call drawer toggle' }").unwrap();
        let entries = two["desktop"]["hyprland"]["bindings"]
            .as_array_mut()
            .unwrap();
        entries.extend(["a", "b", "c"].map(|k| extra[k].clone()));
        let t = table(&two);
        assert_eq!(
            of(&t, "close-window"),
            [vec!["SUPER + C"], vec!["SUPER + F4"]]
        );
        // the dock row is bound by its own site: a table entry running the dock is a bind of its own
        assert_eq!(of(&t, DRAWER_ROW), [["SUPER + F8"]]);
    }

    #[test]
    fn also_and_mouse_chords_share_the_rows_policy_without_a_second_handle() {
        let mut d = vendor();
        set(&mut d, "session-scale-reset", "also", "[\"SUPER+CTRL+9\"]");
        set(
            &mut d,
            "session-scale-reset",
            "mouse",
            "{ chord = \"SUPER+CTRL+mouse:274\", contexts = [\"desktop-2d\"] }",
        );
        set(&mut d, "close-window", "mouse", "{ chord = \"SUPER+mouse:275\", bypass = \"SUPER+CTRL+mouse:275\", passthrough = [\"vm-passthrough\"] }");
        let literal = "hl.bind(\"SUPER + C\", hl.dsp.window.close())\nhl.bind(\"SUPER + mouse:275\", hl.dsp.window.close())";
        let f = finish(&d, literal).unwrap();
        // a dispatched row: one handle per chord, the also chord on the keyboard chord's policy
        assert!(
            f.contains(" policies[\"SUPER+CTRL+9\"]=policies[\"SUPER+CTRL+0\"]\n"),
            "{f}"
        );
        assert!(
            f.contains(
                " policies[\"SUPER+CTRL+mouse:274\"]={contexts={\"desktop-2d\"},passthrough={}}\n"
            ),
            "{f}"
        );
        for chord in ["SUPER+CTRL+0", "SUPER+CTRL+9", "SUPER+CTRL+mouse:274"] {
            assert_eq!(
                f.matches(&format!("mios_native_hl.bind({},d,", q(chord)))
                    .count(),
                1,
                "{chord}: {f}"
            );
        }
        // a literally bound mouse chord: its policy and bypass, no second handle (C-22)
        assert!(f.contains(" policies[\"SUPER+mouse:275\"]={contexts={},passthrough={\"vm-passthrough\"}}\n escapes[\"SUPER+mouse:275\"]=\"SUPER+CTRL+mouse:275\"\n"), "{f}");
        assert!(
            !f.contains("mios_native_hl.bind(\"SUPER+mouse:275\""),
            "{f}"
        );
        // negative control: without the literal the mouse chord gets the row's dispatch handle
        let f = finish(&d, "hl.bind(\"SUPER + C\", hl.dsp.window.close())").unwrap();
        assert_eq!(
            f.matches("mios_native_hl.bind(\"SUPER+mouse:275\",d)")
                .count(),
            1,
            "{f}"
        );
        // a literal on the mouse chord that runs another action is the same error as on a keyboard chord
        let err = finish(&d, "hl.bind(\"SUPER + mouse:275\", hl.dsp.window.drag())").unwrap_err();
        assert!(
            err.contains("close-window: chord SUPER+mouse:275 is already bound"),
            "{err}"
        );
        run_lua(
            &d,
            literal,
            "local m=handle('SUPER + mouse:275'); assert(m and m.handle.enabled and not m.escape)\nlocal seen=false\nfor _,v in ipairs(MIOS_INPUT_POLICY.handles) do if v.key=='SUPER+CTRL+mouse:275' then seen=v.escape end end\nassert(seen==true,'the mouse bypass is an escape handle')",
        );
    }

    /// The `hl.gesture` calls of the global-input section, one per line.
    fn gesture_calls(d: &Value) -> Vec<String> {
        finish(d, "")
            .unwrap()
            .lines()
            .filter(|l| l.contains("hl.gesture({"))
            .map(|l| l.trim().to_owned())
            .collect()
    }
    /// Every registry row's gesture columns set to "none".
    fn without_gestures() -> Value {
        let mut d = vendor();
        for row in d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
        {
            for col in GESTURE_DEVICES {
                row.as_table_mut()
                    .unwrap()
                    .insert((*col).into(), Value::String("none".into()));
            }
        }
        d
    }

    #[test]
    fn a_touchpad_column_renders_exactly_one_gesture_and_none_renders_none() {
        // the vendor set (Kabu 2026-12-22): 4 fingers up = dock, down = 3D, 3 fingers left / right = workspaces
        let calls = gesture_calls(&vendor());
        for (fields, token) in [
            ("fingers=4,direction=\"up\"", "touchpad:swipe:4:up"),
            ("fingers=4,direction=\"down\"", "touchpad:swipe:4:down"),
            ("fingers=3,direction=\"left\"", "touchpad:swipe:3:left"),
            ("fingers=3,direction=\"right\"", "touchpad:swipe:3:right"),
        ] {
            let want = format!("mios_native_hl.gesture({{{fields},action={{finish=function(e) if e and e.cancelled then return end gesture({token:?}) end}}}})");
            assert_eq!(
                calls.iter().filter(|c| **c == want).count(),
                1,
                "{token}: {calls:#?}"
            );
        }
        assert_eq!(calls.len(), 4, "{calls:#?}");
        // never the native "workspace" action or a bare function: both fire on a cancelled swipe too
        assert!(calls
            .iter()
            .all(|c| !c.contains("action=\"") && !c.contains("action=function")));
        // "none" renders none: neither the registration nor the policy entry of that row, the others stay
        let mut d = vendor();
        set(&mut d, DRAWER_ROW, "touchpad", "\"none\"");
        let calls = gesture_calls(&d);
        assert_eq!(calls.len(), 3, "{calls:#?}");
        assert!(calls
            .iter()
            .all(|c| !c.contains("fingers=4,direction=\"up\"")));
        assert!(!finish(&d, "")
            .unwrap()
            .contains("gestures[\"touchpad:swipe:4:up\"]"));
        let none = without_gestures();
        assert!(gesture_calls(&none).is_empty());
        assert!(!finish(&none, "").unwrap().contains("gestures[\""));
        // one column, one gesture: a remapped column moves it, with modifiers, a pinch and the escape flag
        let mut m = without_gestures();
        set(
            &mut m,
            DRAWER_ROW,
            "touchpad",
            "\"SUPER+CTRL+touchpad:pinch:3:in\"",
        );
        assert_eq!(
            gesture_calls(&m),
            ["mios_native_hl.gesture({fingers=3,direction=\"pinchin\",mods=\"SUPER+CTRL\",disable_inhibit=true,action={finish=function(e) if e and e.cancelled then return end gesture(\"SUPER+CTRL+touchpad:pinch:3:in\") end}})"]
        );
        // a bypass is a second gesture of the same row, an escape
        let mut b = without_gestures();
        set(&mut b, DRAWER_ROW, "touchpad", "{ chord = \"touchpad:swipe:5:up\", bypass = \"SUPER+CTRL+touchpad:swipe:5:up\", passthrough = [\"vm-passthrough\"] }");
        let calls = gesture_calls(&b);
        assert_eq!(calls.len(), 2, "{calls:#?}");
        assert!(calls[0].starts_with("mios_native_hl.gesture({fingers=5,direction=\"up\",action="));
        assert!(calls[1].starts_with("mios_native_hl.gesture({fingers=5,direction=\"up\",mods=\"SUPER+CTRL\",disable_inhibit=true,action="));
        // a touch column is the shell's: a policy entry, no compositor gesture
        let mut t = without_gestures();
        set(
            &mut t,
            DRAWER_ROW,
            "touch",
            "{ chord = \"touch:edge:bottom:up\", passthrough = [\"vm-passthrough\"] }",
        );
        assert!(gesture_calls(&t).is_empty());
        assert!(finish(&t, "").unwrap().contains(" gestures[\"touch:edge:bottom:up\"]={contexts={},passthrough={\"vm-passthrough\"},escape=false,dispatcher=mios_native_hl.dsp.exec_cmd(\"/usr/libexec/mios/mios-inputd dispatch 'quickshell:drawer-toggle'\")}\n"));
        // the disabled policy registers nothing
        let mut off = vendor();
        off["keybindings"]["global"]["enabled"] = Value::Boolean(false);
        assert_eq!(finish(&off, "").unwrap(), "");
    }

    #[test]
    fn a_gesture_two_rows_claim_or_the_compositor_cannot_bind_is_rejected() {
        // two rows on one gesture: the compositor refuses the second registration, so the projection does
        let mut d = vendor();
        set(
            &mut d,
            ROOM_ROW,
            "touchpad",
            "{ chord = \"touchpad:swipe:4:up\", passthrough = [\"vm-passthrough\"] }",
        );
        let err = finish(&d, "").unwrap_err();
        assert!(
            err.contains("hypr3d-toggle: touchpad gesture touchpad:swipe:4:up is already bound by app-drawer"),
            "{err}"
        );
        // positive control: the opposite direction of the same axis is another gesture (the vendor set)
        assert!(finish(&vendor(), "").is_ok());
        // a hold has no compositor gesture
        let mut h = vendor();
        set(
            &mut h,
            TERMINAL_ROW,
            "touchpad",
            "{ chord = \"touchpad:hold:3\", passthrough = [\"vm-passthrough\"] }",
        );
        let err = finish(&h, "").unwrap_err();
        assert!(err.contains("terminal: touchpad gesture touchpad:hold:3: the compositor binds swipes and pinches, not holds"), "{err}");
        // a column that is no gesture token is an error, never a silent skip
        let mut bad = vendor();
        set(&mut bad, TERMINAL_ROW, "touchpad", "\"SUPER+k\"");
        assert!(finish(&bad, "").unwrap_err().contains("terminal: touchpad"));
        // the held VM command key takes no gesture
        let mut vm = vendor();
        set(
            &mut vm,
            "vm-command-modifier",
            "touchpad",
            "\"SUPER+CTRL+touchpad:swipe:5:up\"",
        );
        assert!(finish(&vm, "")
            .unwrap_err()
            .contains("takes no touchpad gesture"));
    }

    #[test]
    fn gestures_fire_once_at_the_end_never_when_cancelled_and_obey_the_row_policy() {
        run_lua(
            &vendor(),
            "",
            r#"
local function of(fingers,direction) for _,g in ipairs(registered) do if g.fingers==fingers and g.direction==direction then return g end end end
assert(#registered==4,'four compositor gestures, got '..#registered)
local up=of(4,'up'); assert(up and of(4,'down') and of(3,'left') and of(3,'right'))
-- a {finish} table: the compositor passes the end event; no start/update callback, no bare function
assert(type(up.action)=='table' and type(up.action.finish)=='function' and up.action.start==nil and up.action.update==nil)
assert(up.mods==nil and up.disable_inhibit==nil)
local dock="/usr/libexec/mios/mios-inputd dispatch 'quickshell:drawer-toggle'"
-- a cancelled swipe runs nothing
up.action.finish({phase='end',cancelled=true}); assert(#dispatched==0,'cancelled swipe fired')
-- a finished swipe runs the row's action once
up.action.finish({phase='end',cancelled=false}); assert(#dispatched==1 and dispatched[1]==dock)
of(4,'down').action.finish({cancelled=false}); assert(dispatched[2]=="/usr/libexec/mios/mios-inputd dispatch 'mios:hyprland-3d-toggle'")
of(3,'left').action.finish({cancelled=false}); assert(dispatched[3]=="/usr/libexec/mios/mios-inputd dispatch 'hypr:workspace e-1'")
of(3,'right').action.finish({cancelled=false}); assert(dispatched[4]=="/usr/libexec/mios/mios-inputd dispatch 'hypr:workspace e+1'")
-- the shell reports the touchscreen gesture by its token; an unknown token is nothing
assert(MIOS_INPUT_POLICY.gesture('touch:edge:bottom:up')==true and dispatched[5]==dock)
assert(MIOS_INPUT_POLICY.gesture('touch:swipe:3:down')==false and #dispatched==5)
-- the row policy: nothing in a VM client (passthrough) or a captured app, for either device
window.tags={'mios-input-vm-passthrough'}
up.action.finish({cancelled=false}); assert(#dispatched==5,'touchpad gesture leaked into the VM')
assert(MIOS_INPUT_POLICY.gesture('touch:edge:bottom:up')==false and #dispatched==5,'touch gesture leaked into the VM')
window.tags={'mios-input-captured'}
of(3,'left').action.finish({cancelled=false}); assert(#dispatched==5,'gesture leaked into a captured app')
window.tags={}
up.action.finish({cancelled=false}); assert(#dispatched==6)
"#,
        );
        // an escape gesture (bypass_mod) passes the inhibitor and fires over a VM; contexts scope a gesture
        let mut d = without_gestures();
        set(
            &mut d,
            DRAWER_ROW,
            "touchpad",
            "\"SUPER+CTRL+touchpad:swipe:4:up\"",
        );
        set(
            &mut d,
            ROOM_ROW,
            "touchpad",
            "{ chord = \"touchpad:swipe:4:down\", contexts = [\"desktop-3d\"] }",
        );
        run_lua(
            &d,
            "",
            r#"
assert(#registered==2)
local esc,room=registered[1],registered[2]
assert(esc.mods=='SUPER+CTRL' and esc.disable_inhibit==true and room.disable_inhibit==nil)
window.tags={'mios-input-vm-passthrough'}
esc.action.finish({cancelled=false}); assert(#dispatched==1,'escape gesture must reach the host over a VM')
window.tags={}
room.action.finish({cancelled=false}); assert(#dispatched==1,'desktop-3d gesture fired on the 2D desktop')
"#,
        );
    }

    #[test]
    fn overlay_rows_carry_one_column_per_device() {
        let j: serde_json::Value =
            serde_json::from_str(&keymap_overlay_json(&vendor()).unwrap()).unwrap();
        let rows = j.as_array().unwrap();
        // one uniform table: every line states every device, "none" included
        for r in rows {
            for d in OVERLAY_DEVICES {
                assert!(r[*d].as_str().is_some_and(|v| !v.is_empty()), "{d}: {r}");
            }
            let own = &r[r["device"].as_str().unwrap()];
            assert!(own.as_str().is_some_and(|v| !v.is_empty()), "{r}");
        }
        let line = |keys: &str| rows.iter().find(|r| r["keys"] == keys).unwrap();
        let dock = line("SUPER + Space");
        assert_eq!(dock["keyboard"], "SUPER + Space");
        assert_eq!(dock["controller"], "Guide tap");
        assert_eq!(dock["console"], "tmux M-Space, native tmux:menu");
        // the dock's device columns (Kabu 2026-12-22): middle click, bottom-edge swipe, 4-finger swipe up
        assert_eq!(dock["mouse"], "SUPER + mouse:274");
        assert_eq!(dock["touch"], "touch:edge:bottom:up");
        assert_eq!(dock["touchpad"], "touchpad:swipe:4:up");
        // a row with nothing on a device says "none" there
        let terminal = line("SUPER + Return");
        assert_eq!(
            (
                &terminal["mouse"],
                &terminal["touch"],
                &terminal["touchpad"]
            ),
            (&"none".into(), &"none".into(), &"none".into())
        );
        let room = line("SUPER + F12");
        assert_eq!(
            (&room["mouse"], &room["touch"], &room["touchpad"]),
            (
                &"SUPER + SHIFT + mouse:274".into(),
                &"none".into(),
                &"touchpad:swipe:4:down".into()
            )
        );
        // the workspace rows: a chord, a 3-finger swipe and the Guide layer
        for (keys, label, swipe, pad) in [
            (
                "SUPER + Prior",
                "Previous workspace",
                "touchpad:swipe:3:left",
                "Guide + LB",
            ),
            (
                "SUPER + Next",
                "Next workspace",
                "touchpad:swipe:3:right",
                "Guide + RB",
            ),
        ] {
            let l = line(keys);
            assert_eq!(
                (&l["label"], &l["touchpad"], &l["controller"], &l["touch"]),
                (&label.into(), &swipe.into(), &pad.into(), &"none".into()),
                "{keys}"
            );
        }
        assert_eq!(line("SUPER + Return")["controller"], "Guide + West");
        assert_eq!(line("SUPER + Escape")["controller"], "Select hold");
        assert_eq!(line("SUPER + Escape")["console"], "native tmux:keymap");
        // a row with no console projection says "none"
        assert_eq!(line("SUPER + F12")["console"], "none");
        assert_eq!(
            line("SUPER + F12")["controller"],
            "Guide double / Guide hold"
        );
        // every line of a row (an `also`, the bypass) carries the row's columns: "none" is never a ditto mark
        for keys in ["SUPER + R", "SUPER + CTRL + Space"] {
            let l = line(keys);
            assert_eq!(l["controller"], "Guide tap", "{keys}");
            assert_eq!(l["console"], "tmux M-Space, native tmux:menu", "{keys}");
            assert_eq!(l["mouse"], "SUPER + mouse:274", "{keys}");
            assert_eq!(l["touchpad"], "touchpad:swipe:4:up", "{keys}");
        }
        assert_eq!(line("SUPER + R")["keyboard"], "SUPER + R");
        // a line's own device: a mouse chord and a controller line are no keyboard binding
        let drag = line("SUPER + mouse:272");
        assert_eq!(
            (&drag["device"], &drag["mouse"], &drag["keyboard"]),
            (&"mouse".into(), &"SUPER + mouse:272".into(), &"none".into())
        );
        let pad = line("Pad Guide + East");
        assert_eq!(
            (&pad["device"], &pad["controller"], &pad["keyboard"]),
            (&"controller".into(), &"Guide + East".into(), &"none".into())
        );
        // negative control: the columns follow the row
        let mut d = vendor();
        set(&mut d, DRAWER_ROW, "console", "\"none\"");
        set(&mut d, DRAWER_ROW, "controller", "\"none\"");
        set(&mut d, DRAWER_ROW, "mouse", "{ chord = \"SUPER+mouse:274\", bypass = \"SUPER+CTRL+mouse:274\", passthrough = [\"vm-passthrough\"] }");
        set(&mut d, DRAWER_ROW, "touchpad", "\"touchpad:pinch:3:in\"");
        set(&mut d, DRAWER_ROW, "touch", "\"none\"");
        let j: serde_json::Value = serde_json::from_str(&keymap_overlay_json(&d).unwrap()).unwrap();
        let rows = j.as_array().unwrap();
        let dock = rows.iter().find(|r| r["keys"] == "SUPER + Space").unwrap();
        assert_eq!(dock["console"], "none");
        assert_eq!(dock["controller"], "none");
        assert_eq!(dock["touch"], "none");
        assert_eq!(
            dock["mouse"],
            "SUPER + mouse:274 / SUPER + CTRL + mouse:274"
        );
        assert_eq!(dock["touchpad"], "touchpad:pinch:3:in");
        // the mouse chord and its bypass are lines of their own, on the mouse device
        let click = rows
            .iter()
            .find(|r| r["keys"] == "SUPER + mouse:274")
            .unwrap();
        assert_eq!(
            (&click["device"], &click["label"]),
            (&"mouse".into(), &"App drawer".into())
        );
        assert!(rows.iter().any(|r| r["keys"] == "SUPER + CTRL + mouse:274"
            && r["label"].as_str().unwrap().ends_with(OVER)));
    }

    #[test]
    fn a_row_without_a_keyboard_chord_keeps_its_line() {
        let overlay = |d: &Value| -> Vec<serde_json::Value> {
            serde_json::from_str(&keymap_overlay_json(d).unwrap()).unwrap()
        };
        let of = |rows: &[serde_json::Value], label: &str| -> Vec<serde_json::Value> {
            rows.iter()
                .filter(|r| r["label"].as_str().unwrap().starts_with(label))
                .cloned()
                .collect()
        };
        // chord "none": the keymap row is still bound on the pad and on a bare console, so it has one line there
        let mut d = vendor();
        set(&mut d, "keymap", "chord", "\"none\"");
        row_mut(&mut d, "keymap")
            .as_table_mut()
            .unwrap()
            .remove("bypass");
        row_mut(&mut d, "keymap")
            .as_table_mut()
            .unwrap()
            .remove("also");
        let rows = overlay(&d);
        let lines = of(&rows, "Keybind map");
        assert_eq!(lines.len(), 1, "{lines:?}");
        let l = &lines[0];
        assert_eq!(l["keys"], "Pad Select hold");
        assert_eq!(l["device"], "controller");
        assert_eq!(l["controller"], "Select hold");
        assert_eq!(l["console"], "native tmux:keymap");
        assert_eq!(l["keyboard"], "none");
        // console only: the line is the console's
        set(&mut d, "keymap", "controller", "\"none\"");
        let rows = overlay(&d);
        let lines = of(&rows, "Keybind map");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["keys"], "Console native tmux:keymap");
        assert_eq!(lines[0]["device"], "console");
        assert_eq!(lines[0]["console"], "native tmux:keymap");
        assert_eq!(lines[0]["controller"], "none");
        // negative controls: bound nowhere -> no line; the vendor row has no synthetic line beside its chords
        set(&mut d, "keymap", "console", "\"none\"");
        for device in ["mouse", "touch", "touchpad"] {
            set(&mut d, "keymap", device, "\"none\"");
        }
        assert!(of(&overlay(&d), "Keybind map").is_empty());
        assert!(overlay(&vendor()).iter().all(|r| {
            let k = r["keys"].as_str().unwrap();
            !k.starts_with("Console ") && k != "Pad Select hold"
        }));
    }
}
