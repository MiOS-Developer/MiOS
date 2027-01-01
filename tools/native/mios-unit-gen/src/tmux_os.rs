// AI-hint: Shared MiOS-Tmux (tmux-os) policy read from SSOT: hidden internal session prefixes, Linux-console client detection, tmux key grammar and quoting, and the tmux formats the theme, keys, selector and executor all use.
// AI-related: usr/share/mios/mios.toml [terminal.sessions], tools/native/mios-service-core/src/tmux_theme.rs, src/mios-rs/miosd/src/sessions.rs, tools/native/mios-gen/src/tmux_os.rs
// AI-functions: hidden_session_prefixes, visible_session_format, console_terms, console_client, console_client_format, term_glob, valid_key, tmux_key, quote, plain_text

/// Agent worker parking sessions (`mios-workspace-<head>`) are named by the relay and the MCP server, not by
/// the SSOT: the prefix is part of their storage contract, so it is always hidden and is not tunable.
pub const WORKSPACE_SESSION_PREFIX: &str = "mios-workspace-";

fn get<'a>(doc: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    path.split('.').try_fold(doc, |cur, key| cur.get(key))
}

fn str_list(doc: &toml::Value, path: &str) -> Result<Vec<String>, String> {
    get(doc, path)
        .ok_or_else(|| format!("[{path}] is missing from SSOT"))?
        .as_array()
        .ok_or_else(|| format!("{path} must be an array of strings"))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{path} must contain only strings"))
        })
        .collect()
}

/// A session-name prefix MiOS can put inside a tmux `#{m:PREFIX*,...}` match without escaping.
fn valid_prefix(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Effective hidden-session prefixes: `[terminal.sessions].hidden_session_prefixes` plus the fixed workspace
/// prefix. The float session prefix must be listed explicitly, so the SSOT shows every hidden family.
pub fn hidden_session_prefixes(doc: &toml::Value) -> Result<Vec<String>, String> {
    let mut out = str_list(doc, "terminal.sessions.hidden_session_prefixes")?;
    if let Some(bad) = out.iter().find(|p| !valid_prefix(p)) {
        return Err(format!(
            "[terminal.sessions].hidden_session_prefixes: invalid prefix {bad:?}"
        ));
    }
    if let Some(float) = get(doc, "keybindings.tmux.float") {
        let prefix = float
            .get("session_prefix")
            .and_then(toml::Value::as_str)
            .ok_or("[keybindings.tmux.float].session_prefix is missing from SSOT")?;
        if !valid_prefix(prefix) {
            return Err(format!(
                "[keybindings.tmux.float].session_prefix: invalid prefix {prefix:?}"
            ));
        }
        if !out.iter().any(|p| p == prefix) {
            return Err(format!(
                "[keybindings.tmux.float].session_prefix {prefix:?} must be listed in [terminal.sessions].hidden_session_prefixes"
            ));
        }
    }
    if !out.iter().any(|p| p == WORKSPACE_SESSION_PREFIX) {
        out.push(WORKSPACE_SESSION_PREFIX.to_owned());
    }
    Ok(out)
}

/// `true` when `name` is an internal session no picker may list.
pub fn is_hidden_session(prefixes: &[String], name: &str) -> bool {
    prefixes.iter().any(|p| name.starts_with(p.as_str()))
}

/// tmux format that is true for a session every picker may list (`choose-tree -f`, session cycling).
/// `#{!m:` is not tmux syntax; negation is `#{!:#{m:...}}`.
pub fn visible_session_format(prefixes: &[String]) -> String {
    let mut terms = prefixes
        .iter()
        .map(|p| format!("#{{!:#{{m:{p}*,#{{session_name}}}}}}"));
    let first = terms.next().unwrap_or_else(|| "1".to_owned());
    terms.fold(first, |acc, t| format!("#{{&&:{acc},{t}}}"))
}

fn valid_term_pattern(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"*?._+-".contains(&b))
}

/// `[theme.tmux.console].terms`: TERM patterns of Linux-console clients.
pub fn console_terms(doc: &toml::Value) -> Result<Vec<String>, String> {
    let terms = str_list(doc, "theme.tmux.console.terms")?;
    if terms.is_empty() {
        return Err("[theme.tmux.console].terms must not be empty".into());
    }
    if let Some(bad) = terms.iter().find(|p| !valid_term_pattern(p)) {
        return Err(format!(
            "[theme.tmux.console].terms: invalid TERM pattern {bad:?}"
        ));
    }
    Ok(terms)
}

/// tmux fnmatch subset used for TERM patterns: `*` any run, `?` one byte, everything else literal.
pub fn term_glob(pattern: &str, term: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], t) || (!t.is_empty() && go(p, &t[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &t[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), term.as_bytes())
}

/// One console decision for the selector, the launcher flag and tmux (R16): a client is a Linux console when
/// its TERM matches `[theme.tmux.console].terms`, unless it arrives over SSH with a TERM that
/// `[theme.tmux].remote_truecolor_terms` re-declares as `remote_term` before it attaches (phone apps send
/// "linux" and then draw full colour and glyphs).
pub fn console_client(doc: &toml::Value, term: &str, ssh: bool) -> Result<bool, String> {
    let terms = console_terms(doc)?;
    if !terms.iter().any(|p| term_glob(p, term)) {
        return Ok(false);
    }
    if ssh {
        let remote = get(doc, "theme.tmux.remote_truecolor_terms")
            .and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(toml::Value::as_str)
                    .any(|p| term_glob(p, term))
            })
            .unwrap_or(false);
        if remote {
            return Ok(false);
        }
    }
    Ok(true)
}

/// tmux format, evaluated per client, that is true for a Linux-console client (a non-UTF-8 client counts:
/// it cannot draw the box-drawing or Nerd glyphs either).
pub fn console_client_format(terms: &[String]) -> String {
    terms
        .iter()
        .rev()
        .fold("#{!=:#{client_utf8},1}".to_owned(), |acc, p| {
            format!("#{{||:#{{m:{p},#{{client_termname}}}},{acc}}}")
        })
}

/// Prefix-table and menu key grammar: one ASCII letter or digit, one safe punctuation key, or a named key.
pub fn valid_key(key: &str) -> bool {
    const NAMED: &[&str] = &[
        "Space", "Enter", "Tab", "BTab", "BSpace", "Up", "Down", "Left", "Right", "PPage", "NPage",
    ];
    NAMED.contains(&key)
        || (key.len() == 1 && {
            let b = key.as_bytes()[0];
            b.is_ascii_alphanumeric() || b"*`:?[]=,$!&(){}<>".contains(&b)
        })
}

/// A key as one tmux word: letters, digits and named keys stay bare; punctuation is single-quoted
/// (the grammar has no `'`, so no escaping is ever needed).
pub fn tmux_key(key: &str) -> String {
    if key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        key.to_owned()
    } else {
        format!("'{key}'")
    }
}

/// One tmux word in double quotes. tmux expands `$VAR` and `~` and decodes `\\`, `\"` and `\$` inside double
/// quotes, so the result decodes to exactly `s` at every nesting level it is wrapped for.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if matches!(c, '\\' | '"' | '$') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// One tmux word: bare when it is a plain identifier, else [`quote`]d (empty words are `""`).
pub fn word(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./".contains(&b))
    {
        s.to_owned()
    } else {
        quote(s)
    }
}

/// SSOT text shown by tmux (labels, notes, messages): printable ASCII without quotes, `#`, braces, `$` or
/// backslash, so it can sit inside any quoting level and is never read as a format or a variable.
pub fn plain_text(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| (0x20..0x7f).contains(&b) && !b"'\"#{}$\\".contains(&b))
}

// ---- mios-keys.tmux.conf: prefix bindings, generated menus, floats, root keys ---------------------------

use crate::UnitGenError;
use std::collections::{BTreeMap, BTreeSet};

/// Human executor the generated helpers run (`mios-terminal --menu/--app/--float/--session-cycle`).
const TERMINAL: &str = "/usr/libexec/mios/mios-terminal";
/// Agent layout roles retain their float-shell creation behavior.
pub const AGENT_PANE: &str =
    "#{||:#{@mios-workspace-head},#{||:#{@mios-mcp-owner},#{@mios-workspace-worker}}}";
/// Layout-owned panes cannot be closed, tiled, moved, or floated as applications.
/// Desktop helpers are real roles; they are never labelled as agent workers.
pub const MANAGED_PANE: &str = "#{||:#{@mios-desktop-canvas},#{||:#{@mios-desktop-panel},#{||:#{@mios-desktop-chat},#{||:#{@mios-desktop-metrics},#{||:#{@mios-workspace-head},#{||:#{@mios-mcp-owner},#{@mios-workspace-worker}}}}}}}";
/// tmux 3.7c stock condition: the application owns the click, or the pane is in a mode other than copy/view.
const MOUSE_PASSTHROUGH: &str =
    "#{||:#{mouse_any_flag},#{&&:#{pane_in_mode},#{?#{m/r:(copy|view)-mode,#{pane_mode}},0,1}}}";
/// Centre a key-opened menu; put a right-click menu at the pointer (one alias serves both openers).
const MENU_X: &str = "C";
const MENU_Y: &str = "C";
/// Hook slot of the float-session reaper (the theme's workspace hooks use [90]).
const REAP_HOOK: &str = "session-closed[91]";

fn gm(msg: String) -> UnitGenError {
    UnitGenError::GoldenMaster(msg)
}

fn req<'a>(t: &'a toml::Value, section: &str, key: &str) -> Result<&'a toml::Value, UnitGenError> {
    t.get(key)
        .ok_or_else(|| gm(format!("[{section}].{key} is missing from SSOT")))
}

fn req_str(t: &toml::Value, section: &str, key: &str) -> Result<String, UnitGenError> {
    req(t, section, key)?
        .as_str()
        .filter(|v| !v.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| {
            gm(format!(
                "[{section}].{key} must be a string without control characters"
            ))
        })
}

fn req_text(t: &toml::Value, section: &str, key: &str) -> Result<String, UnitGenError> {
    let v = req_str(t, section, key)?;
    if !plain_text(&v) {
        return Err(gm(format!(
            "[{section}].{key} {v:?}: shown text must be printable ASCII without quotes, #, braces, $ or backslash"
        )));
    }
    Ok(v)
}

fn req_int(
    t: &toml::Value,
    section: &str,
    key: &str,
    range: std::ops::RangeInclusive<i64>,
) -> Result<i64, UnitGenError> {
    req(t, section, key)?
        .as_integer()
        .filter(|v| range.contains(v))
        .ok_or_else(|| {
            gm(format!(
                "[{section}].{key} must be an integer in {}..={}",
                range.start(),
                range.end()
            ))
        })
}

fn percent(t: &toml::Value, section: &str, key: &str) -> Result<u32, UnitGenError> {
    let v = req_str(t, section, key)?;
    v.strip_suffix('%')
        .filter(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| (1..=100).contains(n))
        .ok_or_else(|| {
            gm(format!(
                "[{section}].{key} {v:?} must be a percentage 1%..100%"
            ))
        })
}

/// `platforms` (optional) must list only linux/windows; a missing list means every platform.
fn on_platform(t: &toml::Value, section: &str, platform: &str) -> Result<bool, UnitGenError> {
    match t.get("platforms") {
        None => Ok(true),
        Some(v) => {
            let list = v
                .as_array()
                .ok_or_else(|| gm(format!("[{section}].platforms must be an array")))?
                .iter()
                .map(|p| p.as_str().filter(|p| matches!(*p, "linux" | "windows")))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    gm(format!(
                        "[{section}].platforms may list only linux and windows"
                    ))
                })?;
            Ok(list.contains(&platform))
        }
    }
}

/// A title may reference plain formats such as `#{pane_index}`; everything else follows [`plain_text`].
fn valid_title(t: &str) -> bool {
    let mut rest = t.to_owned();
    while let Some(i) = rest.find("#{") {
        let Some(len) = rest[i + 2..].find('}') else {
            return false;
        };
        let name = &rest[i + 2..i + 2 + len];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return false;
        }
        rest.replace_range(i..i + 3 + len, "x");
    }
    plain_text(&rest)
}

/// Alias invocations must stay inside quoted strings: a `{ ... }` block is parsed when the file is parsed,
/// before any `set -s command-alias` has run, so a block naming an alias rejects the whole conf.
fn alias_in_block(command: &str) -> bool {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut word = String::new();
    for c in command.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '{') => depth += 1,
            (None, '}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        if c.is_ascii_alphanumeric() || c == '-' {
            word.push(c);
        } else {
            word.clear();
        }
        if depth > 0 && quote.is_none() && word.starts_with("mios-menu-") {
            return true;
        }
    }
    false
}

/// `C-c` (tmux) against `CTRL+c` (global contract): same modifier set, same key, case-insensitive modifiers.
pub fn same_chord(tmux_key: &str, global: &str) -> bool {
    fn tmux_parts(k: &str) -> (BTreeSet<&'static str>, String) {
        let mut mods = BTreeSet::new();
        let mut rest = k;
        loop {
            let m = match rest.get(..2) {
                Some("C-") => "CTRL",
                Some("M-") => "ALT",
                Some("S-") => "SHIFT",
                _ => break,
            };
            mods.insert(m);
            rest = &rest[2..];
        }
        (mods, rest.to_ascii_lowercase())
    }
    let (tm, tk) = tmux_parts(tmux_key);
    let mut parts: Vec<&str> = global.split('+').collect();
    let key = parts.pop().unwrap_or("").to_ascii_lowercase();
    let Some(gm) = parts
        .iter()
        .map(|m| match m.to_ascii_uppercase().as_str() {
            "CTRL" | "CONTROL" => Some("CTRL"),
            "ALT" | "META" => Some("ALT"),
            "SHIFT" => Some("SHIFT"),
            _ => None, // SUPER and friends never reach a terminal application as a tmux key
        })
        .collect::<Option<BTreeSet<&'static str>>>()
    else {
        return false;
    };
    let key = if key == "return" {
        "enter".to_owned()
    } else {
        key
    };
    tm == gm && tk == key
}

/// One row of a generated menu, as the renderer and the launcher (miosd launcher) both read it.
#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub key: String,
    pub target: ItemTarget,
    /// Enabled only in copy or view mode (`mode = "copy"`).
    pub copy_only: bool,
    /// Disabled in managed AI workspace panes (`managed = "disable"`).
    pub managed_disable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemTarget {
    Separator,
    /// A centred, disabled heading over the rows that follow it.
    Header,
    /// Runs the prefix binding of the item's key.
    Bound,
    Command(String),
    /// Opens the menu with this id.
    Menu(String),
}

/// A generated menu after platform filtering (rows of unbound keys and other platforms dropped, separators and
/// headers that would lead, trail, repeat or head nothing removed).
#[derive(Clone, Debug)]
pub struct Menu {
    pub id: String,
    pub title: String,
    pub start: Option<i64>,
    pub items: Vec<Item>,
    pub rows: i64,
}

/// tmux's -C index of a menu's starting row: `start` counts selectable rows only (the first by default), while tmux
/// counts every line, headers and separators included. Starting on a disabled header would select nothing.
pub fn start_choice(menu: &Menu) -> usize {
    let want = menu.start.unwrap_or(0) as usize;
    menu.items
        .iter()
        .enumerate()
        .filter(|(_, i)| !matches!(i.target, ItemTarget::Separator | ItemTarget::Header))
        .nth(want)
        .map(|(n, _)| n)
        .unwrap_or(0)
}

/// Key table that maps each row key of menu `id` to the row's command: the client-exact route the launcher uses
/// (`switch-client -c CLIENT -T TABLE`, then `send-keys -c CLIENT -K KEY`).
pub fn menu_table(id: &str) -> String {
    format!("mios-menu-{id}")
}

struct Bind {
    key: String,
    command: String,
    note: String,
    repeat: bool,
    gate: Option<Gate>,
}

/// A minimum tmux version for a bind's command, and what a client below it is told instead.
struct Gate {
    version: String,
    message: String,
}

/// tmux's own version test: the format is true on a server at or above `version`.
fn version_at_least(version: &str) -> String {
    format!("#{{>=:#{{version}},{version}}}")
}

/// The command a menu row or menu key table runs for a bind. The bind itself is emitted under `%if`, but rows are
/// rendered inside one display-menu alias per menu and the key tables beside it, where `%if` cannot reach, so a
/// gated command is checked when it runs: below the gate, tmux shows the gate's message instead of rejecting the
/// row's line at load ("unknown command") or failing when the row is picked.
fn menu_row_command(bind: &Bind) -> String {
    match &bind.gate {
        Some(gate) => format!(
            "if-shell -F {} {} {}",
            quote(&version_at_least(&gate.version)),
            quote(&bind.command),
            quote(&format!("display-message {}", quote(&gate.message)))
        ),
        None => bind.command.clone(),
    }
}

fn with_label(item: &Item) -> String {
    if item.target == ItemTarget::Header {
        // A leading '-' disables the row (never chosen, skipped by the arrows); the heading is centred.
        return format!("-#[align=centre]{}", item.label);
    }
    // Labels are formats; a comma inside a #{?...} branch must be escaped as #, (plain_text has no #).
    let esc = item.label.replace(',', "#,");
    let mut label = item.label.clone();
    if item.copy_only {
        label = format!("#{{?#{{m/r:(copy|view)-mode,#{{pane_mode}}}},{esc},-{esc}}}");
    }
    if item.managed_disable {
        let inner = if item.copy_only {
            label.clone()
        } else {
            esc.clone()
        };
        label = format!("#{{?{MANAGED_PANE},-{esc},{inner}}}");
    }
    label
}

/// Menus a root-table mouse binding opens get extra `-mouse` aliases (see the alias loop).
const MOUSE_MENUS: &[&str] = &["pane", "root"];

fn menu_opener(id: &str, rows: i64, too_small: &str) -> String {
    menu_opener_for(id, rows, too_small, "")
}

/// `suffix` is "" for key openers and "-mouse" for the right-click openers.
fn menu_opener_for(id: &str, rows: i64, too_small: &str, suffix: &str) -> String {
    format!(
        "if-shell -F '#{{e|<:#{{client_height}},{rows}}}' \"display-message '{too_small}'\" \"if-shell -F '#{{E:@mios-console-client}}' 'mios-menu-{id}-vt{suffix}' 'mios-menu-{id}{suffix}'\""
    )
}

fn helper(args: &str) -> String {
    format!("run-shell -b -c '#{{pane_current_path}}' \"TMUX_PANE=#{{pane_id}} {TERMINAL} {args}\"")
}

/// The launcher executor (`miosd launcher`): the popup opener runs it with the launching pane and client.
const MIOSD: &str = "/usr/bin/miosd";

/// `[keybindings.tmux.launcher].enabled` (a missing table means the launcher is off).
fn launcher_enabled(tmux: &toml::Value) -> Result<bool, UnitGenError> {
    match tmux.get("launcher") {
        None => Ok(false),
        Some(l) => req(l, "keybindings.tmux.launcher", "enabled")?
            .as_bool()
            .ok_or_else(|| gm("[keybindings.tmux.launcher].enabled must be a boolean".into())),
    }
}

/// Opens the launcher popup on the client that pressed the key, for the pane it was pressed in.
fn launcher_opener(extra: &str) -> String {
    format!(
        "run-shell -b -c '#{{pane_current_path}}' \"TMUX_PANE=#{{pane_id}} {MIOSD} launcher open --client #{{q:client_name}} --console #{{?#{{E:@mios-console-client}},1,0}}{extra} >/dev/null 2>&1 || tmux -S #{{q:socket_path}} display-message -c #{{q:client_name}} 'MiOS launcher closed or unavailable' || :\""
    )
}

/// The generated menus as the launcher shows them: exactly the rows the renderer puts into each `mios-menu-ID` key
/// table on `platform`, in SSOT order with their headers.
pub fn launcher_menus(doc: &toml::Value, platform: &str) -> Result<Vec<Menu>, UnitGenError> {
    let config = req(doc, "root", "keybindings")?;
    let tmux = req(config, "keybindings", "tmux")?;
    let max_rows = req_int(tmux, "keybindings.tmux", "menu_min_client_rows", 8..=200)? - 1;
    let action_keys = config
        .get("actions")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|a| {
            a.get("key")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    let mut keys: BTreeSet<String> = action_keys.iter().cloned().collect();
    let layout = prefix_layout(config, platform, &action_keys, &mut keys)?;
    parse_menus(tmux, platform, &layout.bound, max_rows)
}

fn refuse_if_managed(command: &str, message: &str) -> String {
    format!(
        "if-shell -F '{MANAGED_PANE}' \"display-message '{message}'\" {}",
        quote(command)
    )
}

/// Closing a worker parks its process; protected roles fail closed if no relay is available.
/// The same guarded command backs menus, launcher key tables and direct prefix keys.
fn guard_close_command(command: &str, linux: bool, message: &str) -> String {
    if !matches!(command, "kill-pane" | "kill-window") {
        return command.into();
    }
    let protected = format!("#{{||:#{{@mios-agent-kind}},{MANAGED_PANE}}}");
    let guard = if command == "kill-window" {
        let panes = format!("#{{m/r:1,#{{P:#{{?{protected},1,0}}}}}}");
        format!("#{{||:#{{@mios-workspace-active}},#{{||:#{{@mios-workspace-observer}},{panes}}}}}")
    } else {
        protected
    };
    let refuse = format!("display-message {}", quote(message));
    let ordinary = format!(
        "if-shell -F {} {} {}",
        quote(&guard),
        quote(&refuse),
        quote(command)
    );
    if command == "kill-pane" && linux {
        let park = "run-shell -b \"env TMUX_PANE=#{pane_id} #{E:@mios-workspace-relay-command} --workspace-park worker\"";
        format!("if-shell -F '#{{&&:#{{@mios-workspace-worker}},#{{@mios-workspace-relay-command}}}}' {} {}", quote(park), quote(&ordinary))
    } else {
        ordinary
    }
}

/// `[keybindings.agent]` dispatch: the focused CLI's adapter keys, else `fallback`.
fn accept_chain(agent: &toml::Value, fallback: String) -> Result<String, UnitGenError> {
    let mut command = fallback;
    for adapter in agent
        .get("adapters")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .rev()
    {
        let kind = req_str(adapter, "keybindings.agent.adapters", "kind")?;
        let keys = adapter
            .get("accept_keys")
            .and_then(toml::Value::as_array)
            .map(|k| {
                k.iter()
                    .filter_map(toml::Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        if !kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || keys.is_empty()
            || !keys
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"- ".contains(&b))
        {
            return Err(gm(format!(
                "[keybindings.agent].adapters invalid adapter: {kind}"
            )));
        }
        command = format!(
            "if-shell -F '#{{m:*{kind}*,#{{pane_current_command}} #{{pane_title}}}}' 'send-keys {keys}' \"{command}\""
        );
    }
    Ok(command)
}

/// The prefix keys of one platform: `bound` holds every key that platform binds (menus drop rows of the others);
/// `keys` collects every declared key so that a duplicate anywhere fails.
struct PrefixLayout {
    bound: BTreeSet<String>,
    new_key: String,
    toggle_key: String,
    lift_key: String,
    accept_key: Option<String>,
}

fn prefix_layout(
    config: &toml::Value,
    platform: &str,
    action_keys: &[String],
    keys: &mut BTreeSet<String>,
) -> Result<PrefixLayout, UnitGenError> {
    let linux = platform == "linux";
    let sec = "keybindings.tmux";
    let fsec = "keybindings.tmux.float";
    let tmux = req(config, "keybindings", "tmux")?;
    let mut add_key = |k: &str, what: &str| -> Result<(), UnitGenError> {
        if !valid_key(k) || !keys.insert(k.to_owned()) {
            return Err(gm(format!(
                "[keybindings.tmux] {what}: duplicate or invalid key {k:?}"
            )));
        }
        Ok(())
    };
    let mut bound: BTreeSet<String> = action_keys.iter().cloned().collect();
    let rows_cfg = req(tmux, sec, "bindings")?
        .as_array()
        .ok_or_else(|| gm("[keybindings.tmux].bindings must be an array".into()))?;
    for row in rows_cfg {
        let key = req_str(row, "keybindings.tmux.bindings", "key")?;
        add_key(&key, "bindings")?;
        if on_platform(row, "keybindings.tmux.bindings", platform)? {
            bound.insert(key);
        }
    }
    let menu_key = req_str(tmux, sec, "menu_key")?;
    let launcher_key = req_str(tmux, sec, "launcher_key")?;
    add_key(&menu_key, "menu_key")?;
    bound.insert(menu_key);
    add_key(&launcher_key, "launcher_key")?;
    if linux {
        bound.insert(launcher_key);
    }
    let float = tmux.get("float");
    let float_on = match float {
        Some(f) => req(f, fsec, "enabled")?
            .as_bool()
            .ok_or_else(|| gm("[keybindings.tmux.float].enabled must be a boolean".into()))?,
        None => false,
    };
    let (new_key, toggle_key, lift_key) = if let Some(f) = float {
        let (n, t, l) = (
            req_str(f, fsec, "new_key")?,
            req_str(f, fsec, "toggle_key")?,
            req_str(f, fsec, "lift_key")?,
        );
        add_key(&n, "float.new_key")?;
        add_key(&t, "float.toggle_key")?;
        add_key(&l, "float.lift_key")?;
        if float_on {
            bound.insert(n.clone());
            if linux {
                bound.insert(t.clone());
                bound.insert(l.clone());
            }
        }
        (n, t, l)
    } else {
        Default::default()
    };
    let agent = req(config, "keybindings", "agent")?;
    let accept_key = agent
        .get("accept_key")
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    if let Some(k) = &accept_key {
        add_key(k, "[keybindings.agent].accept_key")?;
        bound.insert(k.clone());
    }
    Ok(PrefixLayout {
        bound,
        new_key,
        toggle_key,
        lift_key,
        accept_key,
    })
}

/// `[[keybindings.tmux.menus]]` for one platform, validated: rows whose key `bound` lacks (and that set no command
/// or menu) and rows of other platforms are dropped; separators and headers never lead, trail, repeat or head nothing.
fn parse_menus(
    tmux: &toml::Value,
    platform: &str,
    bound_keys: &BTreeSet<String>,
    max_rows: i64,
) -> Result<Vec<Menu>, UnitGenError> {
    let sec = "keybindings.tmux";
    let menus_cfg = req(tmux, sec, "menus")?
        .as_array()
        .ok_or_else(|| gm("[[keybindings.tmux.menus]] must be an array of tables".into()))?;
    let mut menus: Vec<Menu> = Vec::new();
    for m in menus_cfg {
        let msec = "keybindings.tmux.menus";
        let id = req_str(m, msec, "id")?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || menus.iter().any(|x| x.id == id)
        {
            return Err(gm(format!(
                "[[keybindings.tmux.menus]] duplicate or invalid id {id:?}"
            )));
        }
        let title = req_str(m, msec, "title")?;
        if !valid_title(&title) {
            return Err(gm(format!("menu {id}: invalid title {title:?}")));
        }
        let mut items = Vec::new();
        let mut local = BTreeSet::new();
        for it in req(m, msec, "items")?
            .as_array()
            .ok_or_else(|| gm(format!("menu {id}: items must be an array")))?
        {
            if it.get("separator").and_then(toml::Value::as_bool) == Some(true) {
                items.push(Item {
                    label: String::new(),
                    key: String::new(),
                    target: ItemTarget::Separator,
                    copy_only: false,
                    managed_disable: false,
                });
                continue;
            }
            if it.get("header").is_some() {
                let label = req_text(it, msec, "header")?;
                items.push(Item {
                    label,
                    key: String::new(),
                    target: ItemTarget::Header,
                    copy_only: false,
                    managed_disable: false,
                });
                continue;
            }
            if !on_platform(it, msec, platform)? {
                continue;
            }
            let label = req_text(it, msec, "label")?;
            if label.starts_with('-') {
                return Err(gm(format!(
                    "menu {id}: label {label:?} must not start with '-' (tmux disables such items)"
                )));
            }
            let key = req_str(it, msec, "key")?;
            if !valid_key(&key) || !local.insert(key.clone()) {
                return Err(gm(format!(
                    "menu {id}: duplicate or invalid item key {key:?}"
                )));
            }
            let target = match (it.get("command"), it.get("menu")) {
                (Some(_), Some(_)) => {
                    return Err(gm(format!(
                        "menu {id}: item {label:?} sets both command and menu"
                    )))
                }
                (Some(_), None) => {
                    let c = req_str(it, msec, "command")?;
                    if alias_in_block(&c) {
                        return Err(gm(format!(
                            "menu {id}: item {label:?}: menu alias inside a {{ }} block"
                        )));
                    }
                    ItemTarget::Command(guard_close_command(
                        &c,
                        platform == "linux",
                        &req_text(tmux, "keybindings.tmux", "managed_refusal_message")?,
                    ))
                }
                (None, Some(_)) => ItemTarget::Menu(req_str(it, msec, "menu")?),
                (None, None) if bound_keys.contains(&key) => ItemTarget::Bound,
                (None, None) => continue, // the key is not bound on this platform
            };
            let copy_only = match it.get("mode").and_then(toml::Value::as_str) {
                None => false,
                Some("copy") => true,
                Some(other) => {
                    return Err(gm(format!("menu {id}: item mode {other:?} must be copy")))
                }
            };
            let managed_disable = match it.get("managed").and_then(toml::Value::as_str) {
                None => false,
                Some("disable") => true,
                Some(other) => {
                    return Err(gm(format!(
                        "menu {id}: item managed {other:?} must be disable"
                    )))
                }
            };
            items.push(Item {
                label,
                key,
                target,
                copy_only,
                managed_disable,
            });
        }
        // Separators and headers never lead, trail or repeat once platform items are dropped, and a header that heads
        // no row is dropped too. A header already separates, so a separator next to one is dropped.
        let divider = |i: &Item| matches!(i.target, ItemTarget::Separator | ItemTarget::Header);
        let mut clean: Vec<Item> = Vec::new();
        for item in items {
            if divider(&item) {
                if item.target == ItemTarget::Separator && clean.last().is_none_or(divider) {
                    continue;
                }
                while clean.last().is_some_and(divider) {
                    clean.pop();
                }
            }
            clean.push(item);
        }
        while clean.last().is_some_and(divider) {
            clean.pop();
        }
        if clean.is_empty() {
            return Err(gm(format!("menu {id}: no items on {platform}")));
        }
        let start = match m.get("start") {
            None => None,
            Some(v) => {
                let selectable = clean
                    .iter()
                    .filter(|i| !matches!(i.target, ItemTarget::Separator | ItemTarget::Header))
                    .count() as i64;
                Some(
                    v.as_integer()
                        .filter(|n| (0..selectable).contains(n))
                        .ok_or_else(|| {
                            gm(format!("menu {id}: start must index a selectable item"))
                        })?,
                )
            }
        };
        let rows = clean.len() as i64 + 2;
        if rows > max_rows {
            return Err(gm(format!(
                "menu {id}: {rows} rows (items, separators and borders) do not fit menu_min_client_rows - 1 = {max_rows}"
            )));
        }
        menus.push(Menu {
            id,
            title,
            start,
            items: clean,
            rows,
        });
    }
    Ok(menus)
}

/// The tmux half of `render_keybindings`: everything after the prefix header in mios-keys.tmux.conf.
/// `actions` are the validated `[[keybindings.actions]]` rows as (key, tmux_command, label).
pub(crate) fn render_tmux_keys(
    doc: &toml::Value,
    config: &toml::Value,
    platform: &str,
    keys: &mut BTreeSet<String>,
    actions: &[(String, String, String)],
) -> Result<String, UnitGenError> {
    let linux = platform == "linux";
    let sec = "keybindings.tmux";
    let tmux = req(config, "keybindings", "tmux")?;
    let console = doc
        .get("theme")
        .and_then(|t| t.get("tmux"))
        .and_then(|t| t.get("console"))
        .ok_or_else(|| gm("[theme.tmux.console] is missing from SSOT".into()))?;
    let csec = "theme.tmux.console";
    let mut out = String::new();
    // Actions were validated (and their keys reserved) by the caller.
    let mut binds: Vec<Bind> = actions
        .iter()
        .map(|(key, command, label)| Bind {
            key: key.clone(),
            command: command.clone(),
            note: label.clone(),
            repeat: false,
            gate: None,
        })
        .collect();
    for (_, command, label) in actions {
        if alias_in_block(command) {
            return Err(gm(format!(
                "[keybindings.actions] {label}: menu alias inside a {{ }} block"
            )));
        }
    }

    // ---- menus (structure first: openers need their row counts) ----
    let too_small = req_text(tmux, sec, "menu_too_small_message")?;
    let max_rows = req_int(tmux, sec, "menu_min_client_rows", 8..=200)? - 1; // one status line
    let managed_msg = req_text(tmux, sec, "managed_refusal_message")?;
    let menu_key = req_str(tmux, sec, "menu_key")?;
    let launcher_key = req_str(tmux, sec, "launcher_key")?;
    let float = tmux.get("float");
    let float_on = match float {
        Some(f) => req(f, "keybindings.tmux.float", "enabled")?
            .as_bool()
            .ok_or_else(|| gm("[keybindings.tmux.float].enabled must be a boolean".into()))?,
        None => false,
    };
    let fsec = "keybindings.tmux.float";

    let action_keys: Vec<String> = actions.iter().map(|a| a.0.clone()).collect();
    let PrefixLayout {
        bound: bound_keys,
        new_key,
        toggle_key,
        lift_key,
        accept_key,
    } = prefix_layout(config, platform, &action_keys, keys)?;
    let rows_cfg = req(tmux, sec, "bindings")?
        .as_array()
        .ok_or_else(|| gm("[keybindings.tmux].bindings must be an array".into()))?;
    let agent = req(config, "keybindings", "agent")?;
    let menus = parse_menus(tmux, platform, &bound_keys, max_rows)?;
    let menu_rows: BTreeMap<String, i64> = menus.iter().map(|m| (m.id.clone(), m.rows)).collect();
    let opener = |id: &str| -> Result<String, UnitGenError> {
        let rows = menu_rows.get(id).ok_or_else(|| {
            gm(format!(
                "menu {id:?} is not declared in [[keybindings.tmux.menus]]"
            ))
        })?;
        Ok(menu_opener(id, *rows, &too_small))
    };

    // ---- prefix bindings ----
    for row in rows_cfg {
        let bsec = "keybindings.tmux.bindings";
        if !on_platform(row, bsec, platform)? {
            continue;
        }
        let key = req_str(row, bsec, "key")?;
        let note = req_text(row, bsec, "note")?;
        let repeat = row
            .get("repeat")
            .map(|v| {
                v.as_bool()
                    .ok_or_else(|| gm(format!("bindings {key}: repeat must be a boolean")))
            })
            .transpose()?
            .unwrap_or(false);
        let mut command = match (row.get("command"), row.get("menu")) {
            (Some(_), None) => {
                let c = req_str(row, bsec, "command")?;
                if c.is_empty() {
                    return Err(gm(format!("bindings {key}: empty command")));
                }
                if alias_in_block(&c) {
                    return Err(gm(format!(
                        "bindings {key}: menu alias inside a {{ }} block"
                    )));
                }
                c
            }
            (None, Some(_)) => opener(&req_str(row, bsec, "menu")?)?,
            _ => {
                return Err(gm(format!(
                    "bindings {key}: set exactly one of command and menu"
                )))
            }
        };
        command = guard_close_command(&command, linux, &managed_msg);
        match row.get("managed").and_then(toml::Value::as_str) {
            None => {}
            Some("refuse") => command = refuse_if_managed(&command, &managed_msg),
            Some(other) => {
                return Err(gm(format!(
                    "bindings {key}: managed {other:?} must be refuse"
                )))
            }
        }
        binds.push(Bind {
            key,
            command,
            note,
            repeat,
            gate: None,
        });
    }
    // The launcher (miosd launcher) replaces the root display-menu on the menu key and the apps menu on the launcher
    // key; without it (or off Linux) both keys open the generated menus as before.
    let launcher_on = linux && launcher_enabled(tmux)?;
    let menu_command = if launcher_on {
        launcher_opener("")
    } else {
        opener("root")?
    };
    binds.push(Bind {
        key: menu_key.clone(),
        command: menu_command,
        note: req_text(tmux, sec, "menu_note")?,
        repeat: false,
        gate: None,
    });
    if linux {
        binds.push(Bind {
            key: launcher_key.clone(),
            command: if launcher_on {
                launcher_opener(" --start apps")
            } else {
                helper("--menu apps --client #{q:client_name} --console #{?#{E:@mios-console-client},1,0} --rows #{client_height}")
            },
            note: req_text(tmux, sec, "launcher_note")?,
            repeat: false,
            gate: None,
        });
    }
    if let (Some(f), true) = (float, float_on) {
        let w = percent(f, fsec, "pane_width")?;
        let h = percent(f, fsec, "pane_height")?;
        percent(f, fsec, "shell_width")?;
        percent(f, fsec, "shell_height")?;
        let version = req_str(f, fsec, "min_version")?;
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return Err(gm(format!(
                "[keybindings.tmux.float].min_version {version:?} must look like 3.7"
            )));
        }
        let version_message = req_text(f, fsec, "version_message")?;
        let shell = helper(
            "--float shell --client #{q:client_name} --console #{?#{E:@mios-console-client},1,0}",
        );
        let popup_enabled =
            mios_resolver::popup::PopupPolicy::enabled_from_value(doc).map_err(gm)?;
        let native = if linux && popup_enabled {
            helper(
                "--float new --client #{q:client_name} --console #{?#{E:@mios-console-client},1,0}",
            )
        } else {
            format!(
                "new-pane -c '#{{pane_current_path}}' -x {w}% -y {h}% -X {}% -Y {}%",
                (100 - w) / 2,
                (100 - h) / 2
            )
        };
        binds.push(Bind {
            key: new_key,
            command: if linux {
                format!(
                    "if-shell -F '{AGENT_PANE}' {} {}",
                    quote(&shell),
                    quote(&native)
                )
            } else {
                native
            },
            note: req_text(f, fsec, "new_note")?,
            repeat: false,
            gate: Some(Gate {
                version,
                message: version_message,
            }),
        });
        if linux {
            binds.push(Bind {
                key: toggle_key,
                command: shell,
                note: req_text(f, fsec, "toggle_note")?,
                repeat: false,
                gate: None,
            });
            binds.push(Bind {
                key: lift_key,
                command: refuse_if_managed(&helper("--float lift --client #{q:client_name} --console #{?#{E:@mios-console-client},1,0}"), &managed_msg),
                note: req_text(f, fsec, "lift_note")?,
                repeat: false,
                gate: None,
            });
        }
    }
    if let Some(k) = &accept_key {
        let message = req_text(agent, "keybindings.agent", "unavailable_message")?;
        binds.push(Bind {
            key: k.clone(),
            command: accept_chain(agent, format!("display-message '{message}'"))?,
            note: req_text(agent, "keybindings.agent", "accept_note")?,
            repeat: false,
            gate: None,
        });
    }
    let commands: BTreeMap<String, String> = binds
        .iter()
        .map(|b| (b.key.clone(), menu_row_command(b)))
        .collect();

    out += &format!("set -g @mios-managed-pane '{MANAGED_PANE}'\n");

    // ---- extended keys (S-Enter and other modified keys reach tmux) ----
    let ext = req_str(tmux, sec, "extended_keys")?;
    let fmt = req_str(tmux, sec, "extended_keys_format")?;
    let idx = req_int(tmux, sec, "extended_features_index", 100..=1000)?;
    let slots = req_int(tmux, sec, "extended_feature_slots", 1..=32)?;
    if !matches!(ext.as_str(), "on" | "off" | "always")
        || !matches!(fmt.as_str(), "csi-u" | "xterm")
    {
        return Err(gm("[keybindings.tmux].extended_keys must be on|off|always and extended_keys_format csi-u|xterm".into()));
    }
    let terms = req(tmux, sec, "extended_key_terms")?
        .as_array()
        .ok_or_else(|| gm("[keybindings.tmux].extended_key_terms must be an array".into()))?
        .iter()
        .map(|t| {
            t.as_str()
                .filter(|t| valid_term_pattern(t))
                .map(str::to_owned)
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| gm("[keybindings.tmux].extended_key_terms: invalid TERM pattern".into()))?;
    if terms.len() as i64 > slots {
        return Err(gm(format!(
            "[keybindings.tmux].extended_key_terms has {} terms for {slots} slots",
            terms.len()
        )));
    }
    for i in 0..slots {
        out += &format!("set -su terminal-features[{}]\n", idx + i);
    }
    out += &format!("set -s extended-keys {ext}\n");
    if ext != "off" {
        // Quiet: tmux 3.4 has no such option, and a refused line would show its error over the first pane.
        out += &format!("set -sq extended-keys-format {fmt}\n");
        for (i, t) in terms.iter().enumerate() {
            out += &format!(
                "set -s terminal-features[{}] '{t}:extkeys'\n",
                idx + i as i64
            );
        }
    }

    // ---- mouse reporting on client terminals whose terminfo may lack it (U1 C-18: the Linux VT with gpm) ----
    // The slot range is MiOS-owned and cleared on every reload; [keybindings].mouse = false emits only the clears.
    let mouse_on = crate::config_bool(config, "keybindings", "mouse")?;
    let mouse_terms = match tmux.get("mouse_terms") {
        None => Vec::new(),
        Some(v) => v
            .as_array()
            .ok_or_else(|| gm("[keybindings.tmux].mouse_terms must be an array".into()))?
            .iter()
            .map(|t| {
                t.as_str()
                    .filter(|t| valid_term_pattern(t))
                    .map(str::to_owned)
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| gm("[keybindings.tmux].mouse_terms: invalid terminal pattern".into()))?,
    };
    if !mouse_terms.is_empty() {
        let midx = req_int(tmux, sec, "mouse_features_index", 100..=1000)?;
        let mslots = req_int(tmux, sec, "mouse_feature_slots", 1..=32)?;
        if mouse_terms.len() as i64 > mslots {
            return Err(gm(format!(
                "[keybindings.tmux].mouse_terms has {} terms for {mslots} slots",
                mouse_terms.len()
            )));
        }
        if midx < idx + slots && idx < midx + mslots {
            return Err(gm("[keybindings.tmux].mouse_features_index overlaps the extended-keys terminal-features slots".into()));
        }
        for i in 0..mslots {
            out += &format!("set -su terminal-features[{}]\n", midx + i);
        }
        if mouse_on {
            for (i, t) in mouse_terms.iter().enumerate() {
                out += &format!(
                    "set -s terminal-features[{}] '{t}:mouse'\n",
                    midx + i as i64
                );
            }
        }
    }

    // ---- menus as command aliases (every slot of the range is cleared first: reloads stay idempotent) ----
    let aidx = req_int(tmux, sec, "command_alias_index", 100..=10_000)?;
    let aslots = req_int(tmux, sec, "command_alias_slots", 2..=128)?;
    let mouse_ids: Vec<&str> = if mouse_on {
        MOUSE_MENUS.to_vec()
    } else {
        Vec::new()
    };
    let needed = menus.len() * 2 + mouse_ids.len() * 2 + 1;
    if needed as i64 > aslots {
        return Err(gm(format!(
            "{} menus need {needed} command-alias slots; command_alias_slots = {aslots}",
            menus.len()
        )));
    }
    for i in 0..aslots {
        out += &format!("set -su command-alias[{}]\n", aidx + i);
    }
    let console_style = [
        ("-b", req_str(console, csec, "border_lines")?),
        ("-s", req_str(console, csec, "menu_style")?),
        ("-S", req_str(console, csec, "menu_border_style")?),
        ("-H", req_str(console, csec, "menu_selected_style")?),
    ];
    if !matches!(
        console_style[0].1.as_str(),
        "single" | "double" | "heavy" | "simple" | "rounded" | "padded" | "none"
    ) {
        return Err(gm(
            "[theme.tmux.console].border_lines is not a tmux border-lines value".into(),
        ));
    }
    for (_, style) in &console_style[1..] {
        if style.is_empty()
            || !style
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"=,-".contains(&b))
        {
            return Err(gm(format!(
                "[theme.tmux.console] style {style:?} must be named tmux styles (no #rrggbb)"
            )));
        }
    }
    let mut slot = aidx;
    for menu in &menus {
        let variants: &[(bool, bool)] = if mouse_ids.contains(&menu.id.as_str()) {
            &[(false, false), (true, false), (false, true), (true, true)]
        } else {
            &[(false, false), (true, false)]
        };
        for &(vt, mouse) in variants {
            // No -M: tmux 3.7c ignores -C for a menu that handles the mouse (man display-menu; probed: with -M the
            // menu opens with nothing selected, Enter chooses nothing and Up wraps to the last item, which on the
            // kill confirmation would be "Yes"). A right-click opens the menu from a mouse binding, so it still
            // takes clicks there; key-opened menus are driven by arrows, Enter and the shortcut keys.
            // The -mouse variants, opened by a right-click (or a touch long-press), add -O: the menu stays open when the
            // button is released and a click or tap chooses. -O, like -M, makes tmux ignore -C, so key openers never
            // use them.
            // A right-click menu opens with its top-left corner at the pointer (stock tmux -x M -y M): releasing
            // the button over an item would choose it, so a quick click or tap must land on the border instead.
            // tmux 3.7c never moves a menu back on screen: one that does not fit below the pointer is silently not
            // shown (probed: a 19-row menu from a click on row 12 of a 30-row client). Below the pointer when it
            // fits (#{popup_mouse_top} = -y M), else above it with its bottom border over the pointer row
            // (#{popup_mouse_y}), so the release still lands outside the items.
            let mouse_y = format!(
                "#{{?#{{e|<=:#{{e|+:#{{mouse_y}},{0}}},#{{client_height}}}},#{{popup_mouse_top}},#{{?#{{e|>=:#{{mouse_y}},{0}}},#{{popup_mouse_y}},#{{popup_centre_y}}}}}}",
                menu.rows
            );

            let center = mios_resolver::popup::PopupPolicy::enabled_from_value(doc).map_err(gm)?;
            let (x, y) = if mouse && !center {
                ("M", mouse_y.as_str())
            } else {
                (MENU_X, MENU_Y)
            };
            let title = if center {
                // Runtime projection forwards only this resolved size, never unrelated SSOT values.
                let columns = match doc
                    .get("terminal")
                    .and_then(|v| v.get("popups"))
                    .and_then(|v| v.get("_menu_columns"))
                {
                    Some(value) => value
                        .as_integer()
                        .and_then(|n| u16::try_from(n).ok())
                        .filter(|n| (4..=4096).contains(n))
                        .ok_or_else(|| gm("invalid projected popup menu columns".into()))?,
                    None => {
                        mios_resolver::popup::PopupPolicy::from_value(doc)
                            .map_err(gm)?
                            .size(mios_resolver::popup::SurfaceKind::Menu, u16::MAX, u16::MAX)
                            .0
                    }
                };
                // tmux adds four border/margin cells. Measure the controls expanded
                // for the current client, not the widest possible fallback tier.
                let has_controls = doc
                    .get("theme")
                    .and_then(|v| v.get("tmux"))
                    .and_then(|v| v.get("header"))
                    .is_some();
                let inner = columns.saturating_sub(if has_controls { 5 } else { 4 });
                let padded = if has_controls {
                    let width = format!("#{{e|-:{inner},#{{w:#{{E:@mios-header-controls}}}}}}");
                    format!("#{{p|{width}|;l:{}}}", menu.title)
                } else {
                    format!("#{{p{inner};l:{}}}", menu.title)
                };
                // A cramped client retains the natural label width rather than forcing a wide menu off-screen.
                format!(
                    "#[align=centre]#{{?#{{e|>=:#{{client_width}},{columns}}},{padded},#{{l:{}}}}}",
                    menu.title
                )
            } else {
                format!("#[align=centre]{}", menu.title)
            };
            let title = if doc
                .get("theme")
                .and_then(|t| t.get("tmux"))
                .and_then(|t| t.get("header"))
                .is_some()
            {
                format!("#{{E:@mios-header-controls}} {title}")
            } else {
                title
            };
            let mut args: Vec<String> = vec![
                "display-menu".into(),
                "-T".into(),
                title,
                "-x".into(),
                x.into(),
                "-y".into(),
                y.into(),
            ];
            if mouse {
                args.push("-O".into());
            } else {
                // Start on an item (the first unless the SSOT says otherwise): Enter alone then chooses, which the
                // controller vocabulary needs.
                args.extend(["-C".into(), start_choice(menu).to_string()]);
            }
            if vt {
                for (flag, value) in &console_style {
                    args.extend([flag.to_string(), value.clone()]);
                }
            }
            // End of flags: a { header } row is a disabled item, "-<label>", which tmux would otherwise parse as a
            // flag when it is the first item ("display-menu: invalid flag -#").
            args.push("--".into());
            for item in &menu.items {
                let command = match &item.target {
                    ItemTarget::Separator => {
                        args.push(String::new());
                        continue;
                    }
                    ItemTarget::Header => {
                        args.extend([with_label(item), String::new(), String::new()]);
                        continue;
                    }
                    ItemTarget::Bound => commands.get(&item.key).cloned().ok_or_else(|| {
                        gm(format!("menu {}: key {:?} is not bound", menu.id, item.key))
                    })?,
                    ItemTarget::Command(c) => c.clone(),
                    ItemTarget::Menu(id) => {
                        let rows = menu_rows.get(id).ok_or_else(|| {
                            gm(format!("menu {}: submenu {id:?} is not declared", menu.id))
                        })?;
                        let alias = if vt {
                            format!("mios-menu-{id}-vt")
                        } else {
                            format!("mios-menu-{id}")
                        };
                        format!("if-shell -F '#{{e|<:#{{client_height}},{rows}}}' \"display-message '{too_small}'\" '{alias}'")
                    }
                };
                args.extend([with_label(item), item.key.clone(), command]);
            }
            let name = format!(
                "mios-menu-{}{}{}",
                menu.id,
                if vt { "-vt" } else { "" },
                if mouse { "-mouse" } else { "" }
            );
            let text = args.iter().map(|a| word(a)).collect::<Vec<_>>().join(" ");
            out += &format!(
                "set -s command-alias[{slot}] {}\n",
                quote(&format!("{name}={text}"))
            );
            slot += 1;
        }
    }

    // `mios-menu`: the same size- and console-aware opener as prefix Space and the status-line right-click, by
    // name (the command prompt, scripts with one client). An alias appends its CLI arguments to the END of its
    // expansion, so `-c <client>` cannot aim it: run from outside, tmux picks the client. The controller's
    // `tmux:menu` verb (FINAL.md 3.3) therefore uses the client-exact route
    //   tmux -L <socket> send-keys -c <client> -K <tmux_prefix> <menu_key>
    // whose key words the server publishes as @mios-menu-keys, so a caller never re-derives them from the SSOT.
    out += &format!(
        "set -s command-alias[{slot}] {}\n",
        quote(&format!("mios-menu={}", opener("root")?))
    );
    let prefix = req_str(config, "keybindings", "tmux_prefix")?;
    if prefix.is_empty()
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(gm(format!(
            "[keybindings].tmux_prefix {prefix:?} is not a tmux key name"
        )));
    }
    // Two argv words (split on the space, no shell): send-keys -c <client> -K <prefix> <menu_key>.
    out += &format!(
        "set -s @mios-menu-keys {}\n",
        quote(&format!("{prefix} {menu_key}"))
    );

    // ---- one key table per menu: row key -> row command (the launcher's client-exact route) ----
    // Cleared first, so a reload drops rows the SSOT no longer has. A row whose command is empty binds nothing.
    // -q: on the first load the table does not exist yet, and a plain unbind-key -a is an error there (the server
    // would show "table mios-menu-ID doesn't exist" for every menu on every fresh start).
    for menu in &menus {
        let table = menu_table(&menu.id);
        out += &format!("unbind-key -q -a -T {table}\n");
        for item in &menu.items {
            let command = match &item.target {
                ItemTarget::Separator | ItemTarget::Header => continue,
                ItemTarget::Bound => commands.get(&item.key).cloned().ok_or_else(|| {
                    gm(format!("menu {}: key {:?} is not bound", menu.id, item.key))
                })?,
                ItemTarget::Command(c) if c.is_empty() => continue,
                ItemTarget::Command(c) => c.clone(),
                ItemTarget::Menu(id) => opener(id)?,
            };
            // A row bound to a gated key carries that key's version gate in its command (menu_row_command): the
            // row always binds, and below the gate it shows the gate's message instead of the command.
            out += &format!(
                "bind-key -N {} -T {table} {} {command}\n",
                quote(&item.label),
                tmux_key(&item.key)
            );
        }
    }

    for b in &binds {
        if let Some(gate) = &b.gate {
            out += &format!("%if {}\n", quote(&version_at_least(&gate.version)));
        }
        let repeat = if b.repeat { " -r" } else { "" };
        out += &format!(
            "bind-key -N {}{repeat} {} {}\n",
            quote(&b.note),
            tmux_key(&b.key),
            b.command
        );
        if b.gate.is_some() {
            out += "%endif\n";
        }
    }

    // ---- root table: launcher, right-click menus, the console row keys, and the agent accept chord ----
    out += "unbind-key -T root MouseDown3Pane\nunbind-key -T root MouseDown3Status\nunbind-key -T root MouseUp3Pane\nunbind-key -T root MouseUp3Status\nunbind-key -T root MouseDown1StatusLeft\n";
    let mouse_opener = |id: &str| -> Result<String, UnitGenError> {
        let rows = menu_rows.get(id).ok_or_else(|| {
            gm(format!(
                "menu {id:?} is not declared in [[keybindings.tmux.menus]]"
            ))
        })?;
        Ok(menu_opener_for(id, *rows, &too_small, "-mouse"))
    };
    if mouse_on {
        // A centered menu may be far from the pointer. Open after the initiating
        // release so tmux cannot interpret it as an outside click and dismiss it.
        // Applications that own mouse reporting still receive both event edges.
        let centered = mios_resolver::popup::PopupPolicy::enabled_from_value(doc).map_err(gm)?;
        let edge = if centered { "MouseUp3" } else { "MouseDown3" };
        let pane_note = quote(&req_text(tmux, sec, "pane_menu_note")?);
        if centered {
            out += &format!("bind-key -N {pane_note} -T root MouseDown3Pane select-pane -t = \\; if-shell -F '{MOUSE_PASSTHROUGH}' 'send-keys -M' ''\n");
        }
        out += &format!(
            "bind-key -N {pane_note} -T root {edge}Pane select-pane -t = \\; if-shell -F '{MOUSE_PASSTHROUGH}' 'send-keys -M' {}\n",
            quote(&mouse_opener("pane")?)
        );
        out += &format!(
            "bind-key -N {} -T root {edge}Status {}\n",
            quote(&req_text(tmux, sec, "menu_note")?),
            quote(&mouse_opener("root")?)
        );
        let status_left_cmd = if launcher_on {
            launcher_opener("")
        } else {
            quote(&mouse_opener("root")?)
        };
        out += &format!(
            "bind-key -N {} -T root MouseDown1StatusLeft {}\n",
            quote(&req_text(tmux, sec, "menu_note")?),
            status_left_cmd
        );
    }
    // The console projection of [[keybindings.global.bindings]]: one root-table key per row whose console.tmux is
    // set, running what the row's console.native names. /etc/tmux.conf loads this file on every server, so a
    // terminal client and a bare-VT client (no compositor) get the same keys.
    // A reload first drops the root keys the previous load recorded, so a key that moved or became "none" does
    // not stay bound on a running server.
    let mut root_keys: Vec<String> = Vec::new();
    if linux {
        out += &format!("if-shell -F '#{{{ROOT_KEYS}}}' 'run-shell -C \"#{{{ROOT_KEYS}}}\"'\n");
        for b in console_binds(doc, config, &binds, &menu_key)? {
            // The menu opener without the launcher is an alias chain, quoted as one word like the mouse openers.
            let command = if b.verb == "menu" && !launcher_on {
                quote(&b.command)
            } else {
                b.command
            };
            out += &format!(
                "unbind-key -T root {key}\nbind-key -N {} -n {key} {command}\n",
                quote(&b.note),
                key = b.key
            );
            root_keys.push(b.key);
        }
    }
    // One accept chord for every agent CLI (mobile-safe, no Ctrl-K): tmux receives it (extended keys) and
    // sends the key the focused CLI's adapter expects; unlisted CLIs get the chord itself.
    if let Some(chord) = agent.get("accept_chord").and_then(toml::Value::as_str) {
        if chord.is_empty()
            || !chord
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(gm(format!(
                "[keybindings.agent].accept_chord {chord:?} is not a tmux key name"
            )));
        }
        let reserved = config
            .get("global")
            .and_then(|g| g.get("reserved_terminal"))
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str);
        let prefix = req_str(config, "keybindings", "tmux_prefix")?;
        for r in reserved {
            if chord != prefix && same_chord(chord, r) {
                return Err(gm(format!(
                    "root key {chord} shadows [keybindings.global].reserved_terminal chord {r:?} in every terminal"
                )));
            }
        }
        out += &format!(
            "unbind-key -T root {chord}\nbind-key -n {chord} {}\n",
            accept_chain(agent, format!("send-keys {chord}"))?
        );
        root_keys.push(chord.to_owned());
    }
    if linux {
        if root_keys.is_empty() {
            out += &format!("set-option -gu {ROOT_KEYS}\n");
        } else {
            let unbind: Vec<String> = root_keys
                .iter()
                .map(|k| format!("unbind-key -T root {k}"))
                .collect();
            out += &format!("set-option -g {ROOT_KEYS} {}\n", quote(&unbind.join(" ; ")));
        }
    }
    // Float shells die with their parent session, decided and done inside tmux: the hook spawns no process (no
    // per-event interpreter or shell). `if-shell -F` finds the float session of the closed one by name, and
    // `run-shell -C` runs kill-session as a tmux command with its target format-expanded (a plain kill-session
    // target is not). mios-terminal --float also reaps orphans opportunistically whenever a float opens.
    out += &format!("set-hook -gu {REAP_HOOK}\n");
    if linux && float_on {
        out += &format!(
            "set-hook -g {REAP_HOOK} {}\n",
            quote(&float_reaper(&float_prefix(doc)?))
        );
    }
    Ok(out)
}

/// The controller executor whose `map --text` the tmux:keymap popup pages (the same text mios-inputd shows).
/// This path and the popup's size and title mirror `tmux_argv` in tools/native/mios-inputd/src/runtime.rs, so the
/// key and the controller open the same popup.
const INPUTD: &str = "/usr/libexec/mios/mios-inputd";
/// tmux:focus runs the prefix key mios-inputd sends for each direction.
const FOCUS_KEYS: &[(&str, &str)] = &[("left", "h"), ("down", "j"), ("up", "k"), ("right", "l")];
/// Server option holding the unbind commands of the root keys this file bound, read by the next reload.
const ROOT_KEYS: &str = "@mios-root-keys";
/// The row id of the Dock, and the root key every render bound to the menu before rows had a console column.
/// A row set written before the column existed (no row carries one, or the Dock row lacks it) keeps that key.
const DOCK_ROW: &str = "app-drawer";
const LEGACY_MENU_KEY: &str = "M-Space";

/// One root-table key of the console projection.
struct ConsoleBind {
    key: String,
    /// The tmux verb of console.native, without its argument.
    verb: String,
    note: String,
    command: String,
}

/// One POSIX shell word; a `{file}` placeholder becomes the expansion of the shell variable `f`.
fn sh_word(word: &str) -> String {
    word.split("{file}")
        .map(|part| format!("'{}'", part.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join("\"$f\"")
}

/// A tmux key name as the canonical global chord the gate compares (`C-M-t` and `M-C-t` are one chord), with
/// the keys a terminal cannot tell apart folded together as tmux folds them: C-m is Enter, C-i is Tab and C-[
/// is Escape.
fn root_chord(key: &str) -> Result<String, String> {
    if key.is_empty() || key.contains(char::is_whitespace) {
        return Err("must be one tmux key name".into());
    }
    let mut parts = Vec::new();
    let mut rest = key;
    loop {
        let m = match rest.get(..2) {
            Some("C-") => "CTRL",
            Some("M-") => "ALT",
            Some("S-") => "SHIFT",
            _ => break,
        };
        parts.push(m);
        rest = &rest[2..];
    }
    parts.push(rest);
    let canonical = mios_resolver::keybindings::normalize_chord(&parts.join("+"), "\0")?;
    let (mods, name) = canonical
        .rsplit_once('+')
        .unwrap_or(("", canonical.as_str()));
    let mut mods: Vec<&str> = mods.split('+').filter(|m| !m.is_empty()).collect();
    let folded = match name {
        "m" => Some("return"),
        "i" => Some("tab"),
        "[" => Some("escape"),
        _ => None,
    };
    let name = match folded {
        Some(f) if mods.contains(&"CTRL") => {
            mods.retain(|m| *m != "CTRL");
            f
        }
        _ => name,
    };
    mods.push(name);
    Ok(mods.join("+"))
}

/// A root key as one tmux word, or None when its name cannot be written safely in every quoting level used.
fn root_key_word(key: &str) -> Option<String> {
    let mut rest = key;
    while matches!(rest.get(..2), Some("C-" | "M-" | "S-")) {
        rest = &rest[2..];
    }
    let named = !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric());
    let punct = rest.len() == 1 && b"/.,=[]:?!*_".contains(&rest.as_bytes()[0]);
    match (named, punct) {
        (true, _) => Some(key.to_owned()),
        (_, true) => Some(format!("'{key}'")),
        _ => None,
    }
}

/// Root-table keys from `[[keybindings.global.bindings]]`: `console.tmux` is the key ("none" binds nothing) and
/// `console.native` the `tmux:` verb; menu, key, focus and page verbs run that prefix key's SSOT command.
/// `console.plain` is the VT without tmux, so nothing is rendered for it.
fn console_binds(
    doc: &toml::Value,
    config: &toml::Value,
    binds: &[Bind],
    menu_key: &str,
) -> Result<Vec<ConsoleBind>, UnitGenError> {
    let rows = match get(doc, "keybindings.global.bindings") {
        None => &[][..],
        Some(rows) => rows.as_array().ok_or_else(|| {
            gm("[[keybindings.global.bindings]] must be an array of tables".into())
        })?,
    };
    let prefix = req_str(config, "keybindings", "tmux_prefix")?;
    let accept_chord = get(config, "agent.accept_chord").and_then(toml::Value::as_str);
    // The root keys no row may take, as canonical chords: the prefix and the agent accept chord.
    let taken: Vec<String> = [Some(prefix.as_str()), accept_chord]
        .into_iter()
        .flatten()
        .filter_map(|k| root_chord(k).ok())
        .collect();
    let reserved: Vec<&str> = get(config, "global.reserved_terminal")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .collect();
    let prefix_bind = |key: &str, tag: &str| -> Result<(String, String), UnitGenError> {
        binds
            .iter()
            .find(|b| b.key == key)
            .map(|b| (b.note.clone(), menu_row_command(b)))
            .ok_or_else(|| {
                gm(format!(
                    "{tag}: prefix key {key:?} is not bound in [keybindings.tmux]"
                ))
            })
    };
    // (tag, id, label, console.tmux, console.native) of every key to bind, in row order.
    let mut wanted: Vec<(String, String, Option<String>, String, String)> = Vec::new();
    // Rows written before the console column existed keep the menu key every render bound until then.
    let dock_has_column = rows
        .iter()
        .find(|r| r.get("id").and_then(toml::Value::as_str) == Some(DOCK_ROW))
        .map(|r| r.get("console").is_some());
    if rows.iter().all(|r| r.get("console").is_none()) || dock_has_column == Some(false) {
        wanted.push((
            format!("[[keybindings.global.bindings]] {DOCK_ROW} (no console column)"),
            DOCK_ROW.to_owned(),
            None,
            LEGACY_MENU_KEY.to_owned(),
            "tmux:menu".to_owned(),
        ));
    }
    for (i, row) in rows.iter().enumerate() {
        let id = row.get("id").and_then(toml::Value::as_str).unwrap_or("");
        let tag = format!(
            "[[keybindings.global.bindings]] {}",
            if id.is_empty() {
                format!("#{i}")
            } else {
                id.to_owned()
            }
        );
        let console = match row.get("console") {
            None => continue,
            Some(toml::Value::String(s)) if s == "none" => continue,
            Some(t @ toml::Value::Table(_)) => t,
            Some(_) => {
                return Err(gm(format!(
                    "{tag}: console must be \"none\" or {{ tmux, native, plain }}"
                )))
            }
        };
        let field = |k: &str| -> Result<&str, UnitGenError> {
            console
                .get(k)
                .and_then(toml::Value::as_str)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    gm(format!(
                        "{tag}: console.{k} is missing (a projection or \"none\")"
                    ))
                })
        };
        let key = field("tmux")?;
        if key == "none" {
            continue;
        }
        let label = match row.get("label") {
            Some(_) => Some(req_text(row, "keybindings.global.bindings", "label")?),
            None => None,
        };
        let native = field("native")?.to_owned();
        wanted.push((tag, id.to_owned(), label, key.to_owned(), native));
    }
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let mut out = Vec::new();
    for (tag, id, label, key, native) in wanted {
        let chord = root_chord(&key).map_err(|e| {
            gm(format!(
                "{tag}: console.tmux {key:?} is not a tmux key name: {e}"
            ))
        })?;
        if !chord.split('+').any(|m| m == "CTRL" || m == "ALT") {
            return Err(gm(format!("{tag}: console.tmux {key:?} is a root-table key and needs C- or M- (a bare key is the focused pane's typing)")));
        }
        let word = root_key_word(&key)
            .ok_or_else(|| gm(format!("{tag}: console.tmux {key:?} is not a key tmux can bind from this file (letters, digits, a named key or one of / . , = [ ] : ? ! * _)")))?;
        if taken.contains(&chord) {
            return Err(gm(format!(
                "{tag}: console.tmux {key} is the tmux prefix or [keybindings.agent].accept_chord"
            )));
        }
        if let Some(r) = reserved.iter().find(|r| {
            same_chord(&key, r)
                || mios_resolver::keybindings::normalize_chord(r, "\0").is_ok_and(|n| n == chord)
        }) {
            return Err(gm(format!("{tag}: console.tmux {key} shadows [keybindings.global].reserved_terminal chord {r:?} in every terminal")));
        }
        if let Some(other) = seen.insert(chord, tag.clone()) {
            return Err(gm(format!(
                "{tag}: console.tmux {key} is bound by another row ({other})"
            )));
        }
        let words: Vec<&str> = native
            .strip_prefix("tmux:")
            .ok_or_else(|| gm(format!("{tag}: console.tmux {key} needs a tmux: verb in console.native, not {native:?}")))?
            .split(' ')
            .collect();
        let label = label.unwrap_or(id);
        let (note, command) = match words.as_slice() {
            ["menu"] => prefix_bind(menu_key, &tag)?,
            ["key", k] => prefix_bind(k, &tag)?,
            ["focus", d] => {
                let k = FOCUS_KEYS
                    .iter()
                    .find(|(dir, _)| dir == d)
                    .ok_or_else(|| {
                        gm(format!(
                            "{tag}: tmux:focus takes left, right, up or down, not {d:?}"
                        ))
                    })?
                    .1;
                prefix_bind(k, &tag)?
            }
            ["page-up"] => prefix_bind("PPage", &tag)?,
            ["page-down"] => prefix_bind("NPage", &tag)?,
            ["session-prev"] => (label, "switch-client -p".into()),
            ["session-next"] => (label, "switch-client -n".into()),
            ["desktop", action]
                if !action.is_empty()
                    && action.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') =>
            {
                (label, crate::tmux_desktop::key_callback(action))
            }
            ["keymap"] => {
                let argv = get(config, "global.controller.console.keymap_argv")
                    .and_then(toml::Value::as_array)
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| gm(format!("{tag}: tmux:keymap needs [keybindings.global.controller.console].keymap_argv")))?
                    .iter()
                    .map(|w| w.as_str().filter(|w| !w.is_empty() && !w.chars().any(|c| c.is_control() || c == '#')))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| gm("[keybindings.global.controller.console].keymap_argv: words must be plain strings without #".into()))?;
                let pager = argv
                    .iter()
                    .map(|w| sh_word(w))
                    .collect::<Vec<_>>()
                    .join(" ");
                let shell =
                    format!("f=$(mktemp) && {INPUTD} map --text >\"$f\" && {pager}; rm -f \"$f\"");
                (
                    label,
                    format!(
                        "display-popup -E -w 90% -h 90% -T \" MiOS controller \" {}",
                        quote(&shell)
                    ),
                )
            }
            _ => {
                return Err(gm(format!(
                    "{tag}: console.native {native:?} has no tmux root-key projection"
                )))
            }
        };
        if !plain_text(&note) {
            return Err(gm(format!(
                "{tag}: a console.tmux key needs a plain label or id for its note"
            )));
        }
        out.push(ConsoleBind {
            key: word,
            verb: words[0].to_owned(),
            note,
            command,
        });
    }
    Ok(out)
}

/// `[keybindings.tmux.float].session_prefix`, validated (it is pasted into tmux formats).
fn float_prefix(doc: &toml::Value) -> Result<String, UnitGenError> {
    let p = get(doc, "keybindings.tmux.float.session_prefix")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| gm("[keybindings.tmux.float].session_prefix is missing from SSOT".into()))?;
    if !valid_prefix(p) {
        return Err(gm(format!(
            "[keybindings.tmux.float].session_prefix: invalid prefix {p:?}"
        )));
    }
    Ok(p.to_owned())
}

/// The session-closed hook body: kill `PREFIX<digits of the closed session id>` when it exists. Pure tmux
/// commands only (if-shell -F, run-shell -C), so closing sessions never starts a process.
pub fn float_reaper(prefix: &str) -> String {
    let name = format!("{prefix}#{{s/^.//:hook_session}}");
    format!("if-shell -F '#{{S:#{{?#{{==:#{{session_name}},{name}}},1,}}}}' \"run-shell -C 'kill-session -t ={name}'\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(extra: &str) -> toml::Value {
        format!(
            "[terminal.sessions]\nhidden_session_prefixes = [\"mios-float-\"]\n[keybindings.tmux.float]\nsession_prefix = \"mios-float-\"\n[theme.tmux]\nremote_truecolor_terms = [\"linux\", \"vt*\"]\n[theme.tmux.console]\nterms = [\"linux*\", \"vt*\"]\n{extra}"
        )
        .parse()
        .unwrap()
    }

    #[test]
    fn hidden_prefixes_add_the_workspace_family_and_require_the_float_prefix() {
        assert_eq!(
            hidden_session_prefixes(&doc("")).unwrap(),
            ["mios-float-", "mios-workspace-"]
        );
        let mut d = doc("");
        d["terminal"]["sessions"]["hidden_session_prefixes"] = toml::Value::Array(vec![]);
        let err = hidden_session_prefixes(&d).unwrap_err();
        assert!(err.contains("must be listed"), "{err}");
        d["terminal"]["sessions"]["hidden_session_prefixes"] =
            toml::Value::Array(vec!["bad*".into()]);
        assert!(hidden_session_prefixes(&d)
            .unwrap_err()
            .contains("invalid prefix"));
    }

    #[test]
    fn visible_format_negates_every_prefix() {
        let f = visible_session_format(&["a-".into(), "b-".into()]);
        assert_eq!(
            f,
            "#{&&:#{!:#{m:a-*,#{session_name}}},#{!:#{m:b-*,#{session_name}}}}"
        );
        assert!(!f.contains("#{!m:"));
        assert_eq!(visible_session_format(&[]), "1");
    }

    #[test]
    fn console_is_the_local_vt_not_an_upgraded_phone() {
        let d = doc("");
        assert!(console_client(&d, "linux", false).unwrap());
        assert!(console_client(&d, "vt220", false).unwrap());
        assert!(!console_client(&d, "xterm-256color", false).unwrap());
        // A phone over SSH sending "linux" is re-declared as remote_term by mios-terminal.
        assert!(!console_client(&d, "linux", true).unwrap());
        // A console TERM that is not upgraded stays a console over SSH.
        assert!(console_client(&d, "linux-16color", true).unwrap());
    }

    #[test]
    fn console_format_matches_each_term_and_non_utf8() {
        let f = console_client_format(&["linux*".into(), "vt*".into()]);
        assert_eq!(f, "#{||:#{m:linux*,#{client_termname}},#{||:#{m:vt*,#{client_termname}},#{!=:#{client_utf8},1}}}");
    }

    #[test]
    fn key_grammar_accepts_classes_and_rejects_others() {
        for k in [
            "a", "Z", "7", "*", "`", "{", "$", "Space", "Enter", "PPage", "BSpace",
        ] {
            assert!(valid_key(k), "{k}");
        }
        for k in ["", "ab", "C-a", "'", "\"", "#", ";", "~", "F1", "é"] {
            assert!(!valid_key(k), "{k}");
        }
        assert_eq!(tmux_key("Space"), "Space");
        assert_eq!(tmux_key("{"), "'{'");
    }

    #[test]
    fn quote_escapes_tmux_double_quote_specials() {
        assert_eq!(quote(r#"a "b" $c \d"#), r#""a \"b\" \$c \\d""#);
        assert!(plain_text("Kill pane..."));
        for bad in ["it's", "#{x}", "a$b", "x\"y", "", "tab\there"] {
            assert!(!plain_text(bad), "{bad}");
        }
    }

    const SSOT: &str = include_str!("../../../../usr/share/mios/mios.toml");
    const KEYS: &str = "usr/share/mios/tmux/mios-keys.tmux.conf";

    fn ssot() -> toml::Value {
        toml::from_str(SSOT).unwrap()
    }

    fn render(d: &toml::Value) -> Result<String, String> {
        crate::render_keybindings(&toml::to_string(d).unwrap())
            .map(|m| m[KEYS].clone())
            .map_err(|e| e.to_string())
    }

    fn render_for(d: &toml::Value, platform: &str) -> String {
        crate::render_keybindings_for(&toml::to_string(d).unwrap(), platform).unwrap()[KEYS].clone()
    }

    fn row(key: &str, command: &str) -> toml::Value {
        let mut t = toml::map::Map::new();
        t.insert("key".into(), key.into());
        t.insert("command".into(), command.into());
        t.insert("note".into(), "Test".into());
        toml::Value::Table(t)
    }

    /// The SSOT as the Windows projection reads it (each row's Windows command in place).
    fn windows_doc() -> toml::Value {
        let mut w = ssot();
        for b in w["keybindings"]["tmux"]["bindings"].as_array_mut().unwrap() {
            if let Some(c) = b.get("command_windows").cloned() {
                b["command"] = c;
            }
        }
        for a in w["keybindings"]["actions"].as_array_mut().unwrap() {
            a["tmux_command"] = a["tmux_command_windows"].clone();
        }
        w
    }

    fn push_row(d: &mut toml::Value, r: toml::Value) {
        d["keybindings"]["tmux"]["bindings"]
            .as_array_mut()
            .unwrap()
            .push(r);
    }

    #[test]
    fn every_prefix_key_carries_a_note_and_the_ssot_set_is_bound() {
        let conf = render(&ssot()).unwrap();
        // The prefix itself (pressed twice sends it) is the only unannotated prefix-table key.
        for line in conf.lines().filter(|l| {
            l.starts_with("bind-key")
                && !l.contains("-T root")
                && !l.starts_with("bind-key -n")
                && *l != "bind-key C-b send-prefix"
        }) {
            assert!(line.starts_with("bind-key -N \""), "{line}");
        }
        for key in [
            "Space", "e", "'*'", "'`'", "F", "Enter", "PPage", "NPage", "'?'", "':'", "x", "'&'",
            "0", "9", "H",
        ] {
            assert!(conf.lines().any(|l| l.starts_with("bind-key -N") && l.split_whitespace().any(|w| w == key)), "missing {key}");
        }
        assert!(conf.contains("bind-key -N \"Resize the pane left by 5\" -r H resize-pane -L 5"));
    }

    #[test]
    fn duplicate_keys_across_tables_fail() {
        for key in ["e", "Space", "*", "Enter", "a"] {
            let mut d = ssot();
            push_row(&mut d, row(key, "display-message dup"));
            let err = render(&d).unwrap_err();
            assert!(err.contains("duplicate"), "{key}: {err}");
        }
        let mut d = ssot();
        d["keybindings"]["tmux"]["float"]["lift_key"] = "e".into();
        assert!(render(&d).unwrap_err().contains("duplicate"));
    }

    #[test]
    fn invalid_keys_and_unsafe_text_fail() {
        let mut d = ssot();
        push_row(&mut d, row("~", "display-message x"));
        assert!(render(&d).unwrap_err().contains("invalid key"));
        let mut d = ssot();
        let mut r = row("Z", "display-message x");
        r["note"] = "it's".into();
        push_row(&mut d, r);
        assert!(render(&d).unwrap_err().contains("printable ASCII"));
        let mut d = ssot();
        d["keybindings"]["tmux"]["menus"][0]["items"][1]["label"] = "#{evil}".into();
        assert!(render(&d).is_err());
        let mut d = ssot();
        d["keybindings"]["tmux"]["menus"][0]["items"][0]["header"] = "#{evil}".into();
        assert!(
            render(&d).unwrap_err().contains("printable ASCII"),
            "headers are shown text too"
        );
    }

    #[test]
    fn alias_inside_a_block_is_rejected_but_quoted_alias_is_fine() {
        let mut d = ssot();
        push_row(
            &mut d,
            row(
                "Z",
                "if-shell -F 1 { mios-menu-root } { display-message no }",
            ),
        );
        assert!(render(&d).unwrap_err().contains("alias inside"));
        let mut d = ssot();
        push_row(
            &mut d,
            row("Z", "if-shell -F 1 'mios-menu-root' 'display-message no'"),
        );
        assert!(render(&d).is_ok());
        assert!(!alias_in_block(
            "command-prompt -I '#W' { rename-window -- '%%' }"
        ));
    }

    #[test]
    fn root_accept_chord_may_not_shadow_a_reserved_terminal_chord() {
        let mut d = ssot();
        d["keybindings"]["agent"]["accept_chord"] = "C-l".into();
        assert!(render(&d).unwrap_err().contains("reserved_terminal"));
        assert!(same_chord("C-c", "CTRL+c") && same_chord("S-Enter", "SHIFT+Return"));
        // FINAL.md adds CTRL+b (the prefix) to reserved_terminal: the tier-3 owner's own prefix stays legal.
        let mut d = ssot();
        d["keybindings"]["global"]["reserved_terminal"]
            .as_array_mut()
            .unwrap()
            .extend(["CTRL+b".into(), "CTRL+s".into()]);
        assert!(render(&d).is_ok());
        d["keybindings"]["agent"]["accept_chord"] = "C-s".into();
        assert!(render(&d).unwrap_err().contains("reserved_terminal"));
        assert!(!same_chord("c", "SUPER+c") && !same_chord("C-c", "CTRL+ALT+c"));
    }

    #[test]
    fn extended_keys_come_from_the_ssot_and_off_clears_them() {
        let conf = render(&ssot()).unwrap();
        assert!(conf.contains("set -s extended-keys on\nset -sq extended-keys-format csi-u\n"));
        assert!(conf.contains("set -su terminal-features[127]\n"));
        assert!(conf.contains("set -s terminal-features[123] 'alacritty*:extkeys'"));
        let mut d = ssot();
        d["keybindings"]["tmux"]["extended_keys"] = "off".into();
        let off = render(&d).unwrap();
        assert!(
            off.contains("set -s extended-keys off")
                && !off.contains(":extkeys")
                && off.contains("set -su terminal-features[120]")
        );
    }

    #[test]
    fn prefix_enter_accepts_with_the_unavailable_fallback() {
        let conf = render(&ssot()).unwrap();
        let line = conf
            .lines()
            .find(|l| l.starts_with("bind-key -N") && l.contains(" Enter if-shell"))
            .unwrap();
        assert!(
            line.contains("'send-keys C-k'")
                && line.contains("display-message 'No pending-action key adapter for this pane'"),
            "{line}"
        );
        assert!(conf.contains("bind-key -n S-Enter if-shell"));
    }

    #[test]
    fn each_menu_has_a_console_variant_whose_submenus_stay_console() {
        let conf = render(&ssot()).unwrap();
        let aliases: Vec<&str> = conf
            .lines()
            .filter(|l| l.starts_with("set -s command-alias["))
            .collect();
        assert_eq!(
            aliases.len(),
            2 * ssot()["keybindings"]["tmux"]["menus"]
                .as_array()
                .unwrap()
                .len()
                + 2 * MOUSE_MENUS.len()
                + 1
        );
        // Right-click variants stay open on release (-O) and carry no -C; key variants start on an item.
        let mouse = aliases
            .iter()
            .find(|l| l.contains("\"mios-menu-pane-mouse="))
            .unwrap();
        assert!(
            mouse.contains(" -x C -y C ") && mouse.contains(" -O ") && !mouse.contains(" -C "),
            "{mouse}"
        );
        assert!(!mouse.contains("popup_mouse_top"));
        let mut legacy = ssot();
        legacy["terminal"]["popups"]["enabled"] = false.into();
        assert!(
            render(&legacy).unwrap().contains(" -x M -y "),
            "explicit compatibility mode"
        );

        assert!(aliases
            .iter()
            .any(|l| l.contains("\"mios-menu-root-vt-mouse=") && l.contains("-b single")));
        assert!(conf
            .lines()
            .any(|l| l.contains("-T root MouseUp3Pane") && l.contains("'mios-menu-pane-mouse'")));
        assert!(conf.lines().any(
            |l| l.contains("-T root MouseUp3Status") && l.contains("'mios-menu-root-vt-mouse'")
        ));
        assert!(
            aliases
                .iter()
                .any(|l| l.contains("\"mios-menu=if-shell -F ")),
            "mios-menu by name"
        );
        // (a) the controller's client-exact tmux:menu route: send-keys -c <client> -K <prefix> <menu_key>
        assert!(
            conf.lines()
                .any(|l| l == "set -s @mios-menu-keys \"C-b Space\""),
            "client-exact menu route published"
        );
        let vt = aliases
            .iter()
            .find(|l| l.contains("\"mios-menu-root-vt="))
            .unwrap();
        assert!(
            vt.contains("-b single")
                && vt.contains("mios-menu-pane-vt")
                && !vt.contains("'mios-menu-pane'")
        );
        assert!(
            !vt.contains("#2") && !vt.contains("#F"),
            "console variant must not carry hex colours"
        );
        let normal = aliases
            .iter()
            .find(|l| l.contains("\"mios-menu-root="))
            .unwrap();
        assert!(normal.contains("'mios-menu-pane'") && !normal.contains("-b single"));
        assert!(
            normal.contains(" -C 1 "),
            "menus start on their first item, after the leading header: {normal}"
        );
        assert!(
            !normal.contains(" -M "),
            "-M would discard -C (no starting item for the controller): {normal}"
        );
        assert!(
            aliases
                .iter()
                .any(|l| l.contains("\"mios-menu-kill-pane=") && l.contains(" -C 1 ")),
            "kill confirmation starts on No"
        );
        // Reloads clear the whole alias range first.
        assert_eq!(conf.matches("set -su command-alias[").count(), 32);
    }

    #[test]
    fn menus_are_organised_with_centred_titles_and_headers() {
        let conf = render(&ssot()).unwrap();
        let root = conf
            .lines()
            .find(|l| l.contains("\"mios-menu-root="))
            .unwrap();
        assert!(
            root.contains("#[align=centre]#{?#{e|>=:#{client_width},60}")
                && root.contains("#{w:#{E:@mios-header-controls}}")
                && root.contains("#{l:MiOS}}"),
            "centred title: {root}"
        );
        assert!(
            root.contains("\\\"-#[align=centre]Launch\\\" \\\"\\\" \\\"\\\""),
            "a disabled, centred header row: {root}"
        );
        // tmux parses a leading "-<label>" item as a flag unless the flags end first (live: "invalid flag -#").
        for line in conf.lines().filter(|l| l.contains("=display-menu ")) {
            assert!(
                line.contains(" -- "),
                "every generated menu ends its flags before the items: {line}"
            );
            let (flags, _) = line.split_once(" -- ").unwrap();
            assert!(
                !flags.contains("align=centre]Launch"),
                "no item before the end of flags: {line}"
            );
        }
        let pane = conf
            .lines()
            .find(|l| l.contains("\"mios-menu-pane="))
            .unwrap();
        for h in ["View", "Layout"] {
            assert!(
                pane.contains(&format!("-#[align=centre]{h}")),
                "{h}: {pane}"
            );
        }
        // The kill confirmations have no header: their start (No) is still row 1.
        assert!(conf
            .lines()
            .any(|l| l.contains("\"mios-menu-kill-window=") && l.contains(" -C 1 ")));
    }

    #[test]
    fn headers_heading_nothing_and_separators_beside_them_are_dropped() {
        let mut d = ssot();
        let menus = d["keybindings"]["tmux"]["menus"].as_array_mut().unwrap();
        let mut m = toml::map::Map::new();
        m.insert("id".into(), "probe".into());
        m.insert("title".into(), "Probe".into());
        let items: toml::Value = toml::from_str(
            "items = [{ header = \"Linux only\" }, { label = \"Reload\", key = \"R\", command = \"display-message r\", platforms = [\"linux\"] }, { separator = true }, { header = \"Both\" }, { label = \"Zoom\", key = \"z\" }]",
        )
        .unwrap();
        m.insert("items".into(), items["items"].clone());
        menus.push(toml::Value::Table(m));
        let linux = launcher_menus(&d, "linux").unwrap();
        let probe = linux.iter().find(|m| m.id == "probe").unwrap();
        let kinds: Vec<String> = probe
            .items
            .iter()
            .map(|i| format!("{:?}:{}", i.target, i.label))
            .collect();
        assert_eq!(
            kinds,
            [
                "Header:Linux only",
                "Command(\"display-message r\"):Reload",
                "Header:Both",
                "Bound:Zoom"
            ],
            "the separator next to a header goes"
        );
        let windows = launcher_menus(&d, "windows").unwrap();
        let probe = windows.iter().find(|m| m.id == "probe").unwrap();
        assert_eq!(
            probe
                .items
                .iter()
                .map(|i| i.label.as_str())
                .collect::<Vec<_>>(),
            ["Both", "Zoom"],
            "a header that heads no row is dropped"
        );
        assert_eq!(start_choice(probe), 1, "the start skips the header");
    }

    #[test]
    fn every_menu_is_also_a_key_table_of_its_row_commands() {
        let conf = render(&ssot()).unwrap();
        let menus = launcher_menus(&ssot(), "linux").unwrap();
        for m in &menus {
            let table = menu_table(&m.id);
            let unbind = format!("unbind-key -q -a -T {table}");
            // Negative control: the unquiet form errors on a fresh server, where the table does not exist yet.
            assert!(
                !conf
                    .lines()
                    .any(|l| l == format!("unbind-key -a -T {table}")),
                "{table}: unbind without -q"
            );
            let at = conf
                .lines()
                .position(|l| l == unbind)
                .unwrap_or_else(|| panic!("{unbind} missing"));
            for it in m
                .items
                .iter()
                .filter(|i| !matches!(i.target, ItemTarget::Separator | ItemTarget::Header))
            {
                let needle = format!("-T {table} {} ", tmux_key(&it.key));
                let empty = matches!(&it.target, ItemTarget::Command(c) if c.is_empty());
                let line = conf.lines().skip(at).find(|l| l.contains(&needle));
                assert_eq!(line.is_some(), !empty, "{table} {}: {line:?}", it.key);
            }
        }
        // The rows run what the menus run: a bound row its prefix command, a submenu row its opener.
        assert!(conf.contains("-T mios-menu-pane v split-window -h -c '#{pane_current_path}'\n"));
        assert!(conf.lines().any(|l| l
            .contains("-T mios-menu-root P if-shell -F '#{e|<:#{client_height},")
            && l.contains("'mios-menu-pane'")));
        assert!(
            !conf
                .lines()
                .any(|l| l.contains("-T mios-menu-kill-pane n ")),
            "the empty No row binds nothing"
        );
    }

    /// The console column of one `[[keybindings.global.bindings]]` row.
    fn console_of<'a>(d: &'a mut toml::Value, id: &str) -> &'a mut toml::Value {
        d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|r| r["id"].as_str() == Some(id))
            .unwrap()
            .get_mut("console")
            .unwrap()
    }

    #[test]
    fn root_keys_come_from_the_console_column_of_the_global_rows() {
        let root_keys = |conf: &str| -> Vec<String> {
            conf.lines()
                .filter(|l| l.starts_with("bind-key -N") && l.contains("\" -n "))
                .map(|l| {
                    l.split("\" -n ")
                        .nth(1)
                        .unwrap()
                        .split(' ')
                        .next()
                        .unwrap()
                        .to_owned()
                })
                .collect()
        };
        // Positive control: the shipped rows bind exactly the Dock row's key, to the prefix menu key's command.
        let mut d = ssot();
        let key = console_of(&mut d, "app-drawer")["tmux"]
            .as_str()
            .unwrap()
            .to_owned();
        let conf = render(&d).unwrap();
        assert_eq!(root_keys(&conf), vec![key.clone()]);
        let space = conf
            .lines()
            .find(|l| l.contains("\" Space run-shell"))
            .unwrap();
        let root = conf
            .lines()
            .find(|l| l.contains(&format!("\" -n {key} ")))
            .unwrap();
        assert_eq!(
            root.split(&format!(" -n {key} ")).nth(1),
            space.split("\" Space ").nth(1)
        );
        assert!(conf.contains(&format!("unbind-key -T root {key}\nbind-key -N ")));
        // Negative control: "none" removes the key and nothing else.
        console_of(&mut d, "app-drawer")["tmux"] = "none".into();
        let none = render(&d).unwrap();
        assert!(
            root_keys(&none).is_empty() && !none.contains(&key),
            "{key} still bound"
        );
        assert_eq!(none.lines().count() + 2, conf.lines().count());
        // A changed key moves the bind; a second row gets its own key from its own verb.
        console_of(&mut d, "app-drawer")["tmux"] = "M-a".into();
        console_of(&mut d, "keymap")["tmux"] = "M-k".into();
        console_of(&mut d, "terminal")["tmux"] = "C-M-t".into();
        let moved = render(&d).unwrap();
        assert_eq!(root_keys(&moved), ["M-a", "C-M-t", "M-k"]);
        let keymap = moved.lines().find(|l| l.contains(" -n M-k ")).unwrap();
        assert!(
            keymap.starts_with("bind-key -N \"Keybind map\" -n M-k display-popup -E "),
            "{keymap}"
        );
        assert!(keymap.contains("/usr/libexec/mios/mios-inputd map --text >\\\"\\$f\\\" && '/usr/bin/less' '-R' ''\\\"\\$f\\\"''; rm -f"), "{keymap}");
        let terminal = moved.lines().find(|l| l.contains(" -n C-M-t ")).unwrap();
        assert!(terminal.contains("mios-gen tmux-os --root / desktop new --socket #{q:socket_path} --client #{q:client_name} --pane #{q:pane_id}"), "{terminal}");
        // Off Linux no console key is rendered (as before).
        assert!(!render_for(&windows_doc(), "windows").contains(" -n M-"));
    }

    #[test]
    fn console_keys_are_refused_when_they_cannot_be_bound() {
        let cases: &[(&str, &str, &str)] = &[
            ("tmux", "Space", "C- or M-"),
            ("tmux", "M-a b", "must be one tmux key name"),
            ("tmux", "M-;", "not a key tmux can bind"),
            ("tmux", "M-no+pe", "is not a tmux key name"),
            // C-m is Enter to a terminal: a bare key once folded, and with Shift it is the accept chord.
            ("tmux", "C-m", "C- or M-"),
            ("tmux", "S-C-m", "C- or M-"),
            ("tmux", "C-b", "tmux prefix"),
            ("tmux", "C-c", "reserved_terminal"),
            ("native", "none", "needs a tmux: verb"),
            ("native", "key:ESC", "needs a tmux: verb"),
            ("native", "tmux:key ~", "is not bound"),
            ("native", "tmux:focus sideways", "left, right, up or down"),
            (
                "native",
                "tmux:desktop new;kill-server",
                "no tmux root-key projection",
            ),
            ("native", "tmux:nope", "no tmux root-key projection"),
        ];
        for (field, value, why) in cases {
            let mut d = ssot();
            console_of(&mut d, "app-drawer")[*field] = (*value).into();
            let err = render(&d).unwrap_err();
            assert!(err.contains(why), "{field} = {value:?}: {err}");
        }
        let mut d = ssot();
        let key = console_of(&mut d, "app-drawer")["tmux"].clone();
        console_of(&mut d, "keymap")["tmux"] = key;
        assert!(render(&d).unwrap_err().contains("bound by another row"));
        // The accept chord under another spelling is still the accept chord (tmux lists C-M-m as M-Enter).
        let mut d = ssot();
        d["keybindings"]["agent"]["accept_chord"] = "M-Enter".into();
        console_of(&mut d, "app-drawer")["tmux"] = "C-M-m".into();
        assert!(render(&d).unwrap_err().contains("accept_chord"));
        // Two spellings of one key are one key: tmux would let the second bind replace the first.
        let mut d = ssot();
        console_of(&mut d, "app-drawer")["tmux"] = "C-M-t".into();
        console_of(&mut d, "keymap")["tmux"] = "M-C-t".into();
        let err = render(&d).unwrap_err();
        assert!(
            err.contains("keymap: console.tmux M-C-t is bound by another row")
                && err.contains("app-drawer"),
            "{err}"
        );
        // Positive control for the grammar the gate shares: any modifier order, Shift, and a punctuation key.
        let mut d = ssot();
        console_of(&mut d, "app-drawer")["tmux"] = "S-M-x".into();
        console_of(&mut d, "keymap")["tmux"] = "M-/".into();
        let conf = render(&d).unwrap();
        assert!(
            conf.contains("\" -n S-M-x run-shell")
                && conf.contains(
                    "unbind-key -T root 'M-/'\nbind-key -N \"Keybind map\" -n 'M-/' display-popup"
                ),
            "{conf}"
        );
        // Prefix-table verbs reuse the SSOT command of that prefix key.
        let mut d = ssot();
        console_of(&mut d, "app-drawer")["native"] = "tmux:focus left".into();
        console_of(&mut d, "app-drawer")["tmux"] = "M-h".into();
        let conf = render(&d).unwrap();
        assert!(conf.contains("bind-key -N \"Pane left\" -n M-h select-pane -L\n"));
    }

    #[test]
    fn rows_without_a_console_column_keep_the_menu_key_they_always_had() {
        let vendor = render(&ssot()).unwrap();
        // No [[keybindings.global.bindings]] at all: the render is the vendor one.
        let mut d = ssot();
        d["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .remove("bindings")
            .unwrap();
        assert_eq!(render(&d).unwrap(), vendor);
        // The Dock row without the column, the other rows with it.
        let mut d = ssot();
        let rows = d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap();
        let dock = rows
            .iter_mut()
            .find(|r| r["id"].as_str() == Some("app-drawer"))
            .unwrap();
        dock.as_table_mut().unwrap().remove("console").unwrap();
        assert_eq!(render(&d).unwrap(), vendor);
        // No row carries the column (a row set written before it existed).
        for r in d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap()
        {
            r.as_table_mut().unwrap().remove("console");
        }
        assert_eq!(render(&d).unwrap(), vendor);
        // Negative controls: an explicit "none" still removes the key, in either spelling ...
        for none in [
            toml::Value::from("none"),
            toml::from_str::<toml::Value>(
                "c = { tmux = \"none\", native = \"tmux:menu\", plain = \"none\" }",
            )
            .unwrap()["c"]
                .clone(),
        ] {
            let mut d = ssot();
            *console_of(&mut d, "app-drawer") = none;
            assert!(!render(&d).unwrap().contains("M-Space"));
        }
        // ... and the kept key is checked like a row key: another row cannot take it too.
        let mut d = ssot();
        let rows = d["keybindings"]["global"]["bindings"]
            .as_array_mut()
            .unwrap();
        rows.iter_mut()
            .find(|r| r["id"].as_str() == Some("app-drawer"))
            .unwrap()
            .as_table_mut()
            .unwrap()
            .remove("console");
        console_of(&mut d, "keymap")["tmux"] = "M-Space".into();
        assert!(render(&d).unwrap_err().contains("bound by another row"));
    }

    #[test]
    fn a_reload_drops_the_root_keys_the_previous_load_recorded() {
        let conf = render(&ssot()).unwrap();
        let wipe = "if-shell -F '#{@mios-root-keys}' 'run-shell -C \"#{@mios-root-keys}\"'\n";
        // The wipe runs before the first root key is bound; the record is written after the last.
        let (at_wipe, at_bind) = (
            conf.find(wipe).unwrap(),
            conf.find("\" -n M-Space ").unwrap(),
        );
        let record = "set-option -g @mios-root-keys \"unbind-key -T root M-Space ; unbind-key -T root S-Enter\"\n";
        assert!(
            at_wipe < at_bind && at_bind < conf.find(record).expect("record"),
            "{conf}"
        );
        // "none" takes the key out of the record, so the load after next has nothing stale to keep.
        let mut d = ssot();
        console_of(&mut d, "app-drawer")["tmux"] = "none".into();
        let none = render(&d).unwrap();
        assert!(
            none.contains(wipe)
                && none.contains("set-option -g @mios-root-keys \"unbind-key -T root S-Enter\"\n"),
            "{none}"
        );
        // Off Linux the projection is unchanged: no server option, no run-shell -C.
        assert!(!render_for(&windows_doc(), "windows").contains("@mios-root-keys"));
    }

    #[test]
    fn the_menu_and_launcher_keys_open_the_launcher_popup() {
        let conf = render(&ssot()).unwrap();
        let space = conf
            .lines()
            .find(|l| l.contains("\" Space run-shell"))
            .unwrap();
        assert!(space.contains("TMUX_PANE=#{pane_id} /usr/bin/miosd launcher open --client #{q:client_name} --console #{?#{E:@mios-console-client},1,0} >/dev/null 2>&1 || tmux -S #{q:socket_path} display-message -c #{q:client_name}"), "{space}");
        let e = conf.lines().find(|l| l.contains("\" e run-shell")).unwrap();
        assert!(e.contains("--start apps >/dev/null 2>&1 || tmux"), "{e}");
        assert!(conf.lines().any(
            |l| l.contains("-T root MouseDown1StatusLeft") && l.contains("miosd launcher open")
        ));
        assert!(conf
            .lines()
            .any(|l| l.contains("-n M-Space") && l.contains("miosd launcher open")));
        // Negative control: with the launcher off both keys open the generated menus, as before.
        let mut d = ssot();
        d["keybindings"]["tmux"]["launcher"]["enabled"] = false.into();
        let off = render(&d).unwrap();
        assert!(!off.contains("miosd launcher open --client #{q:client_name} --console #{?#{E:@mios-console-client},1,0}\""), "no launcher binding");
        assert!(off.lines().any(
            |l| l.contains("\" Space if-shell -F '#{e|<:#{client_height},")
                && l.contains("'mios-menu-root'")
        ));
        assert!(off
            .lines()
            .any(|l| l.contains("--menu apps --client #{q:client_name}")));
        assert!(!off.contains("MouseDown1StatusLeft run-shell"));
        assert!(!off.contains("-n M-Space run-shell"));
        // Off Linux there is no launcher either.
        assert!(!render_for(&windows_doc(), "windows").contains("miosd launcher"));
    }

    #[test]
    fn menu_rows_are_enforced_against_the_smallest_client() {
        let mut d = ssot();
        d["keybindings"]["tmux"]["menu_min_client_rows"] = 12.into();
        assert!(render(&d).unwrap_err().contains("do not fit"));
    }

    #[test]
    fn bound_items_take_the_platform_command_and_linux_helpers_stay_off_windows() {
        let conf = render(&ssot()).unwrap();
        let pane = conf
            .lines()
            .find(|l| l.contains("\"mios-menu-pane="))
            .unwrap();
        assert!(pane.contains("--workspace-focus next"), "{pane}");
        let mut d = ssot();
        for b in d["keybindings"]["tmux"]["bindings"].as_array_mut().unwrap() {
            if let Some(w) = b.get("command_windows").cloned() {
                b["command"] = w;
            }
        }
        for a in d["keybindings"]["actions"].as_array_mut().unwrap() {
            a["tmux_command"] = a["tmux_command_windows"].clone();
        }
        let win = render_for(&d, "windows");
        assert!(
            !win.contains("mios-terminal"),
            "windows render carries a Linux helper"
        );
        assert!(win.contains("select-pane -t :.+") && win.contains("\"mios-menu-session="));
        assert!(!win.contains("New bare Tmux-OS session"));
    }

    #[test]
    fn close_worker_parks_and_managed_window_close_is_refused() {
        let conf = render(&ssot()).unwrap();
        let pane = conf
            .lines()
            .find(|l| l.contains(" -T mios-menu-kill-pane y "))
            .unwrap();
        assert!(pane.contains("--workspace-park worker"));
        assert!(
            pane.contains("@mios-workspace-worker")
                && pane.contains("@mios-workspace-relay-command")
        );
        assert!(pane.contains("@mios-agent-kind") && pane.contains("display-message"));
        let window = conf
            .lines()
            .find(|l| l.contains(" -T mios-menu-kill-window y "))
            .unwrap();
        assert!(window.contains("#{P:") && window.contains("@mios-workspace-active"));
        assert!(!guard_close_command("kill-pane", false, "Protected").contains("run-shell"));
    }

    #[test]
    fn floats_are_version_gated_and_managed_panes_refuse_layout_keys() {
        let conf = render(&ssot()).unwrap();
        assert!(conf.contains("%if \"#{>=:#{version},3.7}\"\nbind-key -N \"New floating pane (keeps the directory)\" '*' if-shell -F '#{||:#{@mios-workspace-head}"));
        // The menu table row bound to the same key keeps the gate: older tmux has no floating panes. The row's
        // command checks the version when it runs (and shows the SSOT message below it), so the row is not
        // wrapped in %if and still binds on an older server.
        let lines: Vec<&str> = conf.lines().collect();
        let row = lines
            .iter()
            .position(|l| l.contains(" -T mios-menu-root '*' "))
            .expect("the root menu binds the floating-pane row");
        let float_message = ssot()["keybindings"]["tmux"]["float"]["version_message"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            lines[row].starts_with("bind-key -N \"New floating pane\" -T mios-menu-root '*' ")
                && lines[row].contains("if-shell -F \"#{>=:#{version},3.7}\"")
                && lines[row].contains(&float_message),
            "the root menu float row is version-gated at run time: {}",
            lines[row]
        );
        assert!(
            !lines[row - 1].starts_with("%if ") && lines[row + 1] != "%endif",
            "the root menu float row binds on every tmux version"
        );
        assert!(
            conf.contains("--float new --client #{q:client_name}"),
            "shared runtime geometry"
        );
        for key in ["'!'", "'{'", "'}'", "F"] {
            let needle = format!(" {key} if-shell -F '{MANAGED_PANE}'");
            let line = conf
                .lines()
                .find(|l| l.starts_with("bind-key -N") && l.contains(&needle))
                .unwrap_or_else(|| panic!("{key} not managed-guarded"));
            assert!(
                line.contains("display-message 'Managed AI workspace pane"),
                "{line}"
            );
        }
        let mut d = ssot();
        for b in d["keybindings"]["tmux"]["bindings"].as_array_mut().unwrap() {
            if let Some(w) = b.get("command_windows").cloned() {
                b["command"] = w;
            }
        }
        for a in d["keybindings"]["actions"].as_array_mut().unwrap() {
            a["tmux_command"] = a["tmux_command_windows"].clone();
        }
        // tmux for Windows (3.6) rejects any config line naming new-pane at load, so outside the gated bind every
        // menu row and menu key table checks the version when it runs and otherwise shows the SSOT message.
        let win = render_for(&d, "windows");
        let mut gated = false;
        for line in win.lines() {
            match line {
                l if l.starts_with("%if ") => gated = true,
                "%endif" => gated = false,
                l if !gated && l.contains("new-pane") => assert!(
                    l.contains("if-shell -F") && l.contains("#{>=:#{version},3.7}"),
                    "new-pane outside a version check: {l}"
                ),
                _ => (),
            }
        }
        let row = win
            .lines()
            .find(|l| l.contains(" -T mios-menu-root '*' "))
            .expect("the root menu keeps its floating-pane row");
        let message = d["keybindings"]["tmux"]["float"]["version_message"]
            .as_str()
            .unwrap();
        assert!(
            row.contains(
                "if-shell -F \"#{>=:#{version},3.7}\" \"new-pane -c '#{pane_current_path}'"
            ) && row.contains(message),
            "{row}"
        );
        let mut d = ssot();
        d["keybindings"]["tmux"]["float"]["enabled"] = false.into();
        let off = render(&d).unwrap();
        assert!(
            !off.contains("new-pane")
                && !off.contains("--float")
                && off.contains("set-hook -gu session-closed[91]")
        );
    }

    #[test]
    fn desktop_helpers_are_protected_without_becoming_agent_float_shells() {
        let conf = render(&ssot()).unwrap();
        assert!(MANAGED_PANE.contains("#{@mios-desktop-panel}"));
        assert!(MANAGED_PANE.contains("#{@mios-desktop-canvas}"));
        assert!(MANAGED_PANE.contains("#{@mios-desktop-chat}"));
        assert!(MANAGED_PANE.contains("#{@mios-desktop-metrics}"));
        assert!(MANAGED_PANE.contains(AGENT_PANE));
        for role in [
            "mios-workspace-head",
            "mios-mcp-owner",
            "mios-workspace-worker",
        ] {
            assert!(
                AGENT_PANE.contains(role),
                "existing agent role {role} must remain protected"
            );
        }
        let new = conf
            .lines()
            .find(|line| {
                line.starts_with("bind-key -N")
                    && line.contains("New floating pane (keeps the directory)")
            })
            .unwrap();
        assert!(new.contains(AGENT_PANE));
        assert!(!new.contains("mios-desktop-panel") && !new.contains("mios-desktop-canvas"));
    }

    #[test]
    fn every_generated_run_shell_names_its_pane() {
        let conf = render(&ssot()).unwrap();
        let mut n = 0;
        for (i, _) in conf.match_indices("run-shell") {
            let tail = &conf[i..conf[i..].find('\n').map_or(conf.len(), |e| i + e)];
            // `run-shell -C` runs a tmux command inside the server: no job, no TMUX_PANE to inherit.
            if tail.starts_with("run-shell -C ") {
                continue;
            }
            n += 1;
            assert!(tail.contains("TMUX_PANE=#{pane_id}"), "{tail}");
        }
        assert!(n > 10);
    }

    #[test]
    fn float_reaper_hook_spawns_no_process() {
        let conf = render(&ssot()).unwrap();
        let hook = conf
            .lines()
            .find(|l| l.starts_with("set-hook -g session-closed[91] "))
            .expect("reaper hook");
        assert!(
            hook.contains("run-shell -C 'kill-session -t =mios-float-#{s/^.//:hook_session}'"),
            "{hook}"
        );
        // Negative control: no shell job, interpreter or MiOS helper runs per session close.
        for bad in ["run-shell -b", "mios-terminal", "python", "TMUX_PANE"] {
            assert!(!hook.contains(bad), "{bad} in {hook}");
        }
        assert!(float_reaper("p-").starts_with(
            "if-shell -F '#{S:#{?#{==:#{session_name},p-#{s/^.//:hook_session}},1,}}'"
        ));
        let mut d = ssot();
        d["keybindings"]["tmux"]["float"]["session_prefix"] = "bad*".into();
        assert!(render(&d).is_err());
    }

    #[test]
    fn blink_layer_is_a_generated_shim() {
        let all = crate::render_keybindings(SSOT).unwrap();
        let blink = &all["usr/share/mios/tmux/blink-mobile-keys.tmux.conf"];
        assert!(
            blink.starts_with("# AI-hint: Generated from mios.toml")
                && blink.ends_with("source-file /etc/tmux.conf\n")
        );
    }

    #[test]
    fn term_glob_follows_the_fnmatch_subset() {
        assert!(term_glob("linux*", "linux-16color"));
        assert!(term_glob("vt?00", "vt100"));
        assert!(!term_glob("vt*", "xterm"));
    }
    #[test]
    fn default_context_menus_fit_the_shared_compact_height_without_losing_actions() {
        let data = ssot();
        let policy = mios_resolver::popup::PopupPolicy::from_value(&data).unwrap();
        let (_, height) = policy.size(mios_resolver::popup::SurfaceKind::Menu, u16::MAX, u16::MAX);
        for menu in launcher_menus(&data, "linux").unwrap() {
            assert!(
                menu.rows <= i64::from(height),
                "{} has {} rows, cap {height}",
                menu.id,
                menu.rows
            );
            if menu.id == "pane" {
                for label in ["New window", "Detach", "MiOS...", "Kill pane..."] {
                    assert!(
                        menu.items.iter().any(|item| item.label == label),
                        "missing {label}"
                    );
                }
            }
        }
    }
}
