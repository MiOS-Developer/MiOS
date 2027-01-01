// AI-hint: Renders, checks, captures and applies every theme and settings file that mios.toml [dotfiles.registry.*] declares.
// AI-related: usr/lib/mios/mios_theme_bridge.py, usr/libexec/mios/mios-dotfiles-render, usr/share/mios/mios.toml [dotfiles.registry]
use crate::{
    shared::mios_people,
    support::{at, float_repr, repr, run, standard_flags, Json},
};
use mios_resolver::{emit, expand, layers, palette, ports, stack_offset_of};
use regex::Regex;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[(NAME, main)];

const NAME: &str = "mios-dotfiles-render";
const DOC: &str = "Global runtime theme + dotfiles projection: render/check/capture/apply theme+dotfile surfaces from the mios.toml SSOT.";
const USAGE: &str = "usage: mios-dotfiles-render <render|check|capture|apply|diff> [surface...]
  render [names]   write build-tree artifacts from templates (default: all registered)
                   [--out PATH] one surface to PATH; [--mode M] force a mode-select mode
  check  [names]   diff committed artifact vs SSOT projection (drift-gate; exit 1 on drift)
  capture <names|all>  templatize existing artifact(s), self-verifying the round-trip
  apply  [names] [--dry-run]  write rendered surface(s) to LIVE HOME (backs up existing)
  diff   [names]   show what `apply` WOULD write to live HOME (writes nothing)";
const KINDS: &str =
    "ini-merge, json-merge, kargs-flatten, mode-select, registry, ssh-merge, template";
/// The palette names a template should use before any ansi_* one of the same colour.
#[rustfmt::skip]
const SEMANTIC: [&str; 12] = ["bg", "fg", "accent", "cursor", "success", "warning", "error", "info",
    "muted", "subtle", "earth", "silver"];
/// JSON pointers of lists that merge by a key: Windows Terminal colour schemes, by name.
const KEYED: (&str, &str) = ("/schemes", "name");

/// Output that ignores a closed pipe, so a reader that leaves never stops a write half way.
macro_rules! say {
    ($($part:tt)*) => { let _ = writeln!(std::io::stdout(), "[{NAME}] {}", format_args!($($part)*)); };
}
macro_rules! warn {
    ($($part:tt)*) => { let _ = writeln!(std::io::stderr(), "[{NAME}] {}", format_args!($($part)*)); };
}

/// The exit status and what to say on stderr.
#[derive(Debug)]
struct Fail(i32, String);
type Res<T> = Result<T, Fail>;

macro_rules! fail {
    ($code:expr, $($part:tt)*) => { Fail($code, format!("[{NAME}] FATAL: {}", format_args!($($part)*))) };
}
macro_rules! fatal {
    ($($part:tt)*) => { Err(fail!($($part)*)) };
}

impl From<regex::Error> for Fail {
    fn from(error: regex::Error) -> Self {
        fail!(1, "{error}")
    }
}

struct Surface {
    name: String,
    template: String,
    target: String,
    section: Option<String>,
    kind: String,
    base: String,
    expected: String,
    policy: Option<String>,
    /// Bools read true/false, for JSON and JavaScript, not btop's True/False.
    js: bool,
    edges: Vec<(String, Edge)>,
    mode_key: String,
    modes: BTreeMap<String, String>,
}

enum Edge {
    /// The captured value is built from tokens, or is exactly the pin.
    Value(Regex, Option<String>),
    /// CSS: in a rule whose selector matches the first, each property matching the second is built from tokens.
    Scope(Regex, Regex),
}

/// A pattern of mios.toml, written for an engine that has look-around. `(?<![-\w])` and `(?![-\w])` become
/// word boundaries over a text whose `-` is swapped for DASH, a word character.
fn pattern(source: &str) -> Result<Regex, regex::Error> {
    let plain = source
        .replace(r"(?<![-\w])", r"\b{start-half}")
        .replace(r"(?![-\w])", r"\b{end-half}");
    if plain == source {
        return Regex::new(source);
    }
    let mut class = false;
    let part = Regex::new(r"\\b\{[^}]*\}|\\.|\[\^?-?|-?\]|-")?;
    Regex::new(&part.replace_all(&plain, |found: &regex::Captures| {
        let part = &found[0];
        match part {
            r"\w" => return format!(r"[\w--{DASH}]"),
            r"\-" => return DASH.into(),
            _ if part.starts_with('\\') || (part == "-" && class) => return part.into(),
            _ if part != "-" => class = part.starts_with('['),
            _ => {}
        }
        part.replace('-', DASH)
    }))
}
const DASH: &str = "\u{2040}";

fn values(pattern: &Regex, text: &str) -> Vec<String> {
    let swapped = pattern.as_str().contains("-half}");
    let (from, to) = if swapped { ("-", DASH) } else { ("", "") };
    pattern
        .captures_iter(&text.replace(from, to))
        .filter_map(|found| Some(found.get(1)?.as_str().trim().replace(to, from)))
        .collect()
}

/// `str(value)`, a bool in the style of the surface; None for a table or a list.
fn scalar(value: &Value, js: bool) -> Option<String> {
    Some(match value {
        Value::Boolean(yes) if js => yes.to_string(),
        Value::Boolean(yes) => if *yes { "True" } else { "False" }.into(),
        Value::String(text) => text.clone(),
        Value::Integer(number) => number.to_string(),
        Value::Float(number) => float_repr(*number),
        Value::Datetime(when) => when.to_string().replacen('T', " ", 1),
        Value::Array(_) | Value::Table(_) => return None,
    })
}

fn json(value: &Value) -> Json {
    match value {
        Value::Boolean(yes) => Json::Bool(*yes),
        Value::Integer(number) => Json::Int(*number),
        Value::Float(number) => Json::Float(*number),
        Value::Array(rows) => Json::List(rows.iter().map(json).collect()),
        Value::Table(rows) => Json::Dict(
            rows.iter()
                .map(|(key, value)| (key.clone(), json(value)))
                .collect(),
        ),
        text => Json::Str(scalar(text, false).unwrap_or_default()),
    }
}

/// A whole number without its `.0`.
fn number(value: f64) -> Json {
    if value.fract() == 0.0 {
        Json::Int(value as i64)
    } else {
        Json::Float(value)
    }
}

fn need<'a>(table: &'a Value, dotted: &str) -> Res<&'a Value> {
    at(table, dotted).map_or_else(|| fatal!(1, "mios.toml has no {dotted}"), Ok)
}

fn as_number(value: &Value, what: &str) -> Res<f64> {
    match value {
        Value::Integer(number) => Ok(*number as f64),
        Value::Float(number) => Ok(*number),
        _ => fatal!(1, "mios.toml {what} is not a number"),
    }
}

fn need_number(table: &Value, dotted: &str) -> Res<f64> {
    as_number(need(table, dotted)?, dotted)
}

fn is_true(value: &Value) -> bool {
    !matches!(value, Value::Boolean(false) | Value::Integer(0))
}

fn text_of<'a>(table: &'a Value, dotted: &str) -> Option<&'a str> {
    at(table, dotted)?.as_str().filter(|text| !text.is_empty())
}

fn table<'a>(data: &'a Value, dotted: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    at(data, dotted)
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
}

fn strings<'a>(data: &'a Value, dotted: &str) -> impl Iterator<Item = &'a str> {
    let rows = at(data, dotted).and_then(Value::as_array);
    rows.into_iter().flatten().filter_map(Value::as_str)
}

/// An environment variable that is set to something.
fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

fn read(path: &Path) -> Res<String> {
    fs::read_to_string(path).map_err(|e| fail!(1, "{}: {e}", path.display()))
}

fn wrote<T, E: std::fmt::Display>(path: &Path, done: Result<T, E>) -> Res<T> {
    done.map_err(|e| fail!(1, "{}: {e}", path.display()))
}

fn surfaces(merged: &Value) -> Res<Vec<Surface>> {
    let mut out = Vec::new();
    for (name, cfg) in table(merged, "dotfiles.registry").filter(|row| row.1.is_table()) {
        if name.contains('.') {
            return fatal!(3, "surface name '{name}' contains a '.', which breaks the mios_toml dotted-walk -- rename it");
        }
        let entry = format!("[dotfiles.registry.{name}]");
        let own = |key: &str| text_of(cfg, key).map(str::to_owned);
        let (Some(template), Some(target)) = (own("template"), own("target")) else {
            return fatal!(3, "{entry} is missing a template/target");
        };
        let kind = own("kind").unwrap_or_else(|| "template".into());
        if !KINDS.split(", ").any(|known| known == kind) {
            return fatal!(3, "{entry} has unknown kind '{kind}' -- supported: {KINDS}");
        }
        let (base, expected) = (own("fixture.base"), own("fixture.expected"));
        if is_merge(&kind) && (base.is_none() || expected.is_none()) {
            return fatal!(3, "{entry} kind={kind} MUST declare fixture.base + fixture.expected (the drift-gate base + expected merge output) -- no ungated merge surface");
        }
        let literals = cfg
            .get("literals")
            .map(|style| style.as_str().unwrap_or_default());
        if literals.is_some_and(|style| style != "conf" && style != "js") {
            return fatal!(
                3,
                "{entry} literals='{}' -- supported: conf, js",
                literals.unwrap_or_default()
            );
        }
        let modes: BTreeMap<_, _> = table(cfg, "modes")
            .filter_map(|(mode, body)| Some((mode.clone(), body.as_str()?.to_owned())))
            .collect();
        let mode_key = own("mode_key").unwrap_or_default();
        if kind == "mode-select"
            && (mode_key.is_empty()
                || modes.is_empty()
                || modes.len() != table(cfg, "modes").count())
        {
            return fatal!(3, "{entry} kind=mode-select MUST declare mode_key (dotted SSOT path) + a non-empty modes table of mode -> body strings");
        }
        out.push(Surface {
            name: name.clone(),
            template,
            target,
            section: own("section"),
            kind,
            base: base.unwrap_or_default(),
            expected: expected.unwrap_or_default(),
            policy: own("policy"),
            js: literals == Some("js"),
            edges: edges(&entry, cfg)?,
            mode_key,
            modes,
        });
    }
    if out.is_empty() {
        return fatal!(3, "mios.toml [dotfiles.registry.*] is empty/absent -- no surface can be projected. If you just added the registry, ensure the `registry = \"\"` scalar stub was DELETED (a scalar cannot also be the parent table of [dotfiles.registry.*]).");
    }
    Ok(out)
}

/// The `kargs` of every *.toml in `dir`, by file name, on one line.
fn kernel_arguments(dir: &Path) -> Res<String> {
    let mut files: Vec<PathBuf> = wrote(dir, fs::read_dir(dir))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|end| end == "toml"))
        .collect();
    files.sort();
    let mut all = Vec::new();
    for path in files {
        let data: Value = wrote(&path, read(&path)?.parse())?;
        for value in at(&data, "kargs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match value.as_str() {
                Some(value) => all.extend((!value.is_empty()).then(|| value.to_owned())),
                None => return fatal!(1, "{}: kargs holds more than strings", path.display()),
            }
        }
    }
    Ok(all.join(" ") + "\n")
}

fn is_merge(kind: &str) -> bool {
    !matches!(kind, "template" | "mode-select" | "kargs-flatten")
}

fn edges(entry: &str, cfg: &Value) -> Res<Vec<(String, Edge)>> {
    if cfg.get("edge").and_then(Value::as_bool) != Some(true) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (prop, spec) in table(cfg, "edge_props") {
        let bad = |why: &str| fatal!(3, "{entry} edge = true edge_props.{prop}: {why}");
        let one = |key: &str| spec.get(key).and_then(Value::as_str);
        let edge = if spec.get("scope").is_some() {
            let (Some(scope), Some(props)) = (one("scope"), one("props")) else {
                return bad("want {scope, props} regexes");
            };
            match (Regex::new(scope), Regex::new(&format!(r"\A(?:{props})\z"))) {
                (Ok(scope), Ok(props)) => Edge::Scope(scope, props),
                (Err(e), _) | (_, Err(e)) => return bad(&format!("bad regex ({e})")),
            }
        } else {
            match spec.as_str().or(one("re")).map(pattern).transpose() {
                Err(e) => return bad(&format!("bad regex ({e})")),
                Ok(Some(regex))
                    if regex.captures_len() == 2 && spec.get("pin").is_none_or(Value::is_str) =>
                {
                    Edge::Value(regex, one("pin").map(str::to_owned))
                }
                _ => return bad("want a regex with ONE capture group (or {re, pin})"),
            }
        };
        out.push((prop.clone(), edge));
    }
    if out.is_empty() {
        return fatal!(3, "{entry} edge = true needs a non-empty edge_props table");
    }
    Ok(out)
}

struct Render {
    root: PathBuf,
    merged: Value,
    surfaces: Vec<Surface>,
    /// `render --mode M`: the caller already checked the mode.
    mode: Option<String>,
    sentinel: Regex,
    hex: Regex,
    vendor: OnceCell<Value>,
    exports: OnceCell<BTreeMap<String, String>>,
    /// theme.json, and why it has no keymap rows.
    bridge: OnceCell<(Json, Option<String>)>,
}

impl Render {
    fn new(root: PathBuf, merged: Value) -> Res<Self> {
        Ok(Render {
            root,
            surfaces: surfaces(&merged)?,
            merged,
            mode: None,
            sentinel: Regex::new(r"@MIOS:([a-z0-9_.-]+)@")?,
            hex: Regex::new(r"#[0-9A-Fa-f]{6}\b")?,
            vendor: OnceCell::new(),
            exports: OnceCell::new(),
            bridge: OnceCell::new(),
        })
    }

    /// The named surfaces, or all of them.
    fn chosen<'a>(&'a self, names: &'a [String]) -> Vec<(&'a str, Option<&'a Surface>)> {
        let find = |name: &str| self.surfaces.iter().find(|surface| surface.name == name);
        if names.is_empty() {
            let all = self.surfaces.iter();
            return all.map(|s| (s.name.as_str(), Some(s))).collect();
        }
        names
            .iter()
            .map(|name| (name.as_str(), find(name)))
            .collect()
    }

    /// The committed file check compares: the target, or a merge surface's expected fixture.
    fn committed<'a>(&self, surface: &'a Surface) -> &'a str {
        if is_merge(&surface.kind) {
            &surface.expected
        } else {
            &surface.target
        }
    }

    /// A kargs-flatten surface projects from a folder, every other one from a file.
    fn has_template(&self, surface: &Surface) -> bool {
        let template = self.root.join(&surface.template);
        if surface.kind == "kargs-flatten" {
            template.is_dir()
        } else {
            template.is_file()
        }
    }

    /// The vendor layers alone: no name, login or peer of this machine gets into a shipped file.
    fn vendor(&self) -> Res<&Value> {
        if self.vendor.get().is_none() {
            let (file, dir, ..) = layers::resolve_tier_dirs(None);
            let mut paths = vec![file];
            paths.extend(layers::fragments(&dir));
            let vendor = layers::merge_layer_files(&paths).map_err(|e| fail!(1, "{e}"))?;
            let _ = self.vendor.set(vendor);
        }
        Ok(self.vendor.get().unwrap_or(&self.merged))
    }

    /// The tokens a template may name directly: the palette, [identity] and the surface's own section.
    fn tokens(&self, section: Option<&str>) -> Res<BTreeMap<String, String>> {
        let mut out = palette::resolve(&self.merged);
        let opacity = need_number(&self.merged, "theme.opacity")?.clamp(0.0, 100.0);
        let clear = is_true(need(&self.merged, "theme.acrylic")?);
        let alpha = if clear {
            (opacity * 255.0 / 100.0).round_ties_even()
        } else {
            255.0
        };
        let bg = out.get("bg").cloned().unwrap_or_default();
        out.insert("bg_alpha".into(), format!("{bg}{:02X}", alpha as u8));
        for section in ["identity"].into_iter().chain(section) {
            for (key, value) in table(&self.merged, section) {
                if let Some(text) = scalar(value, false) {
                    out.insert(format!("{section}_{key}"), text);
                }
            }
        }
        Ok(out)
    }

    fn render(&self, template: &str, tokens: &BTreeMap<String, String>, js: bool) -> Res<String> {
        let (mut out, mut end) = (String::with_capacity(template.len()), 0);
        for found in self.sentinel.captures_iter(template) {
            let (Some(whole), Some(token)) = (found.get(0), found.get(1)) else {
                continue;
            };
            out.push_str(&template[end..whole.start()]);
            out.push_str(&self.token(token.as_str(), tokens, js)?);
            end = whole.end();
        }
        out.push_str(&template[end..]);
        Ok(out)
    }

    fn token(&self, token: &str, tokens: &BTreeMap<String, String>, js: bool) -> Res<String> {
        if let Some(name) = token.strip_prefix("edge.") {
            if let Some(value) = self.edge(name)? {
                return Ok(value);
            }
        }
        if let Some(name) = token.strip_prefix("panel.") {
            return self.panel(name);
        }
        if token == "fapolicyd.home_apps" {
            return self.home_app_rules();
        }
        if let Some(name) = token.strip_prefix("bridge.") {
            return self.bridge(name);
        }
        if let Some(path) = token.strip_prefix("json.") {
            // "<" is escaped so that a value cannot end the page's script.
            return match at(self.vendor()?, path) {
                Some(value) => Ok(json(value).compact(false, false).replace('<', "\\u003c")),
                None => fatal!(1, "token @MIOS:{token}@ names nothing in the settings"),
            };
        }
        // "#" starts a comment in some formats: the bare RRGGBB.
        if let Some(colour) = token.strip_suffix(".hex").and_then(|name| tokens.get(name)) {
            if colour.len() == 7 && self.hex.is_match(colour) {
                return Ok(colour[1..].into());
            }
        }
        if let Some(value) = tokens.get(token) {
            return Ok(value.clone());
        }
        let value = match at(&self.merged, token) {
            Some(Value::Table(_) | Value::Array(_)) => {
                return fatal!(
                    1,
                    "token @MIOS:{token}@ names a table or array, not a scalar"
                )
            }
            Some(value) => scalar(value, js),
            None => token.match_indices('_').find_map(|(cut, _)| {
                let dotted = format!("{}.{}", &token[..cut], &token[cut + 1..]);
                scalar(at(&self.merged, &dotted)?, js)
            }),
        };
        let Some(value) = value else {
            return fatal!(1, "unknown theme/dotfile token @MIOS:{token}@ (not in [colors] or arbitrary key lookup)");
        };
        if !value.contains("${") {
            return Ok(value);
        }
        let exports = self.exports.get_or_init(|| {
            let mut exports = emit::build_exports_map(&self.merged, stack_offset_of(&self.merged));
            emit::resolve_cross_references(&mut exports);
            exports
        });
        let full = expand::expand(&value, exports).text;
        if full.contains("${") {
            return fatal!(1, "token @MIOS:{token}@ = '{value}' keeps an unresolved reference after expansion ('{full}')");
        }
        Ok(full)
    }

    /// The terminal inset, from the Windows Terminal padding grammar: all, "left-right, top-bottom", or
    /// "left, top, right, bottom".
    fn edge(&self, name: &str) -> Res<Option<String>> {
        let raw = at(&self.merged, "theme.padding").filter(|v| !v.is_bool());
        let raw = raw.and_then(|v| scalar(v, false)).unwrap_or_default();
        let grammar = r"^([0-9]+)(?: *, *([0-9]+)(?: *, *([0-9]+) *, *([0-9]+))?)?$";
        let sides = Regex::new(grammar)?.captures(&raw).and_then(|found| {
            let side = |n| {
                found
                    .get(n)
                    .and_then(|side| side.as_str().parse::<u64>().ok())
            };
            let left = side(1)?;
            let top = side(2).unwrap_or(left);
            Some([left, top, side(3).unwrap_or(left), side(4).unwrap_or(top)])
        });
        let Some(sides) = sides else {
            return fatal!(
                2,
                "[theme].padding: '{raw}' is not a non-negative integer WT padding"
            );
        };
        let state = text_of(&self.merged, "theme.scrollbar_state").unwrap_or_default();
        if !["visible", "hidden", "always"].contains(&state) {
            return fatal!(
                2,
                "[theme].scrollbar_state: '{state}' is not one of visible, hidden, always"
            );
        }
        Ok(Some(match name {
            "left_px" => sides[0].to_string(),
            "top_px" => sides[1].to_string(),
            "right_px" => sides[2].to_string(),
            "bottom_px" => sides[3].to_string(),
            "scrollbar_display" => if state == "hidden" { "none" } else { "block" }.into(),
            "padding" => raw,
            "scrollbar_state" => state.into(),
            _ => return Ok(None),
        }))
    }

    /// The shell's panel padding and the corner of what sits inside it, so nested corners share one centre.
    /// A whole number written as a float keeps its `.0`.
    fn panel(&self, name: &str) -> Res<String> {
        let get = |dotted: &str| -> Res<(f64, bool)> {
            let value = need(&self.merged, dotted)?;
            Ok((as_number(value, dotted)?, value.is_float()))
        };
        let rounding = get("desktop.hyprland.config.decoration.rounding")?;
        let bar = get("theme.shell.top_height_px")?;
        let inset = get("theme.shell.inset_px")?;
        let nested = (rounding.0 - (bar.0 / 2.0).floor(), rounding.1 || bar.1);
        let pad = if nested.0 > inset.0 { nested } else { inset };
        let inner = (rounding.0 - pad.0, rounding.1 || pad.1);
        let (value, float) = match name {
            "pad_px" => pad,
            "inner_radius_px" if inner.0 > 0.0 => inner,
            "inner_radius_px" => (0.0, false),
            _ => return fatal!(1, "token @MIOS:panel.{name}@ is not a panel token"),
        };
        Ok(if float {
            float_repr(value)
        } else {
            (value as i64).to_string()
        })
    }

    /// One fapolicyd rule per login and folder. fapolicyd knows no ~ and no wildcard for subfolders, and its *
    /// skips names that start with a dot. So every depth has a pattern, and one more for each place where one
    /// hidden file or folder may stand. The owner may run them from any home; each enabled person with a Linux
    /// login only from their own.
    fn home_app_rules(&self) -> Res<String> {
        let apps = need(&self.merged, "security.fapolicyd_apps")?;
        let depth = need_number(apps, "depth")? as usize;
        let below: Vec<String> = (1..=depth)
            .flat_map(|depth| {
                [None]
                    .into_iter()
                    .chain((0..depth).map(Some))
                    .map(move |hidden| {
                        let part = |i| if Some(i) == hidden { ".*" } else { "*" };
                        (0..depth).map(part).collect::<Vec<_>>().join("/")
                    })
            })
            .collect();
        let settings = mios_people::settings(&self.merged).map_err(|e| fail!(1, "{e}"))?;
        let (people, _) = mios_people::declared(&self.merged, &settings);
        let mut logins = vec![(mios_people::OWNER_UID, "*")];
        logins.extend(
            people
                .iter()
                .filter(|person| person.enabled && person.os.iter().any(|os| os == "linux"))
                .map(|person| (person.uid, person.name.as_str())),
        );
        let mut rules = Vec::new();
        for (uid, own) in logins {
            for folder in strings(apps, "folders") {
                let globs: Vec<String> = strings(apps, "homes")
                    .flat_map(|home| {
                        below
                            .iter()
                            .map(move |path| format!("glob:{home}/{own}/{folder}/{path}"))
                    })
                    .collect();
                rules.push(format!(
                    "allow perm=execute uid={uid} : path={}",
                    globs.join(",")
                ));
            }
        }
        Ok(rules.join("\n"))
    }

    /// `@MIOS:bridge.<name>@`: json is the whole of theme.json, the rest are the scalars mios-theme.css reads.
    fn bridge(&self, name: &str) -> Res<String> {
        if self.bridge.get().is_none() {
            let _ = self.bridge.set(bridge(&self.merged)?);
        }
        let Some((whole, no_keymap)) = self.bridge.get() else {
            return fatal!(1, "token @MIOS:bridge.{name}@ has no value");
        };
        // Said for every token, as each surface that uses one lacks the rows.
        if let Some(why) = no_keymap {
            let _ = writeln!(std::io::stderr(), "[mios-sync-theme] WARNING: {why}");
        }
        let shell = || need_number(&self.merged, "theme.shell.outline_opacity_pct");
        let value = match name {
            "json" => return Ok(whole.pretty(2, true, true)),
            "opacity" => match whole.get("opacity_pct") {
                Some(Json::Int(percent)) => Some(Json::Float(*percent as f64 / 100.0)),
                _ => None,
            },
            "outline_opacity" => Some(Json::Float(shell()? / 100.0)),
            "outline_pct" => at(&self.merged, "theme.shell.outline_opacity_pct").map(json),
            "font_family" | "font_size" | "radius_px" => whole.get(name).cloned(),
            _ => name
                .strip_prefix("design_")
                .and_then(|key| whole.get("design")?.get(key).cloned()),
        };
        match value {
            Some(Json::Str(text)) => Ok(text),
            Some(value) => Ok(value.dumps(false, true)),
            None => fatal!(1, "token @MIOS:bridge.{name}@ is not a bridge token"),
        }
    }

    /// What a surface projects: its committed file, or its file in HOME when `live` holds that file's text
    /// (None: no file yet). Ok(None) means the mode of a mode-select surface projects nothing.
    fn project(&self, surface: &Surface, live: Option<Option<&str>>) -> Res<Option<String>> {
        if surface.kind == "mode-select" {
            let set = at(&self.merged, &surface.mode_key).and_then(Value::as_str);
            let mode = self.mode.as_deref().or(set);
            return Ok(match live {
                Some(current) => current.map(str::to_owned),
                None => mode.and_then(|mode| surface.modes.get(mode)).cloned(),
            });
        }
        if surface.kind == "kargs-flatten" {
            return kernel_arguments(&self.root.join(&surface.template)).map(Some);
        }
        let template = read(&self.root.join(&surface.template))?;
        let owned = self.render(
            &template,
            &self.tokens(surface.section.as_deref())?,
            surface.js && surface.kind == "template",
        )?;
        let base = |empty: &str| match live {
            Some(current) => Ok(current.unwrap_or(empty).to_owned()),
            None => read(&self.root.join(&surface.base)),
        };
        Ok(Some(match surface.kind.as_str() {
            "json-merge" => json_merge(&owned, &base("{}")?)?,
            "registry" => registry_values(&surface.name, &owned)?,
            "ini-merge" => self.lines_merge(surface, &template, &owned, &base("")?, false)?,
            "ssh-merge" => self.lines_merge(surface, &template, &owned, &base("")?, true)?,
            _ => owned,
        }))
    }

    /// Put each key of the rendered template into a git-config or ssh-config text. An absent key is added; one
    /// that is there changes as the policy allows; every other line stays byte for byte.
    fn lines_merge(
        &self,
        surface: &Surface,
        template: &str,
        owned: &str,
        base: &str,
        ssh: bool,
    ) -> Res<String> {
        let (source, owned) = (parse_lines(template, ssh)?, parse_lines(owned, ssh)?);
        let mut lines = parse_lines(base, ssh)?;
        let mut eols = lines.iter().map(|line| eol_of(&line.raw));
        let eol = eols.find(|eol| !eol.is_empty()).unwrap_or("\n").to_owned();
        let mut header = "";
        for (index, line) in owned.iter().enumerate() {
            let Some(key) = &line.key else {
                if line.place.is_some() {
                    header = line.raw.trim();
                }
                continue;
            };
            // Only the last of a repeated key counts.
            if find(&owned, line) != Some(index) {
                continue;
            }
            let Some(there) = find(&lines, line) else {
                let equals = if ssh { " " } else { " = " };
                let mut new = line.clone();
                new.raw = format!("\t{key}{equals}{}{eol}", line.value);
                let is_header = |line: &Line| line.place.is_some() && line.key.is_none();
                let mine = |l: &Line| is_header(l) && l.place == line.place;
                if let Some(start) = lines.iter().position(mine) {
                    let next = lines[start + 1..].iter().position(is_header);
                    let block = &lines[start..next.map_or(lines.len(), |n| start + 1 + n)];
                    let last = block.iter().rposition(|l| !l.raw.trim().is_empty());
                    lines.insert(start + last.unwrap_or(0) + 1, new);
                } else {
                    let blank = Line::default();
                    if let Some(last) = lines.last_mut() {
                        if eol_of(&last.raw).is_empty() {
                            last.raw.push_str(&eol);
                        }
                        let raw = eol.clone();
                        lines.push(Line {
                            raw,
                            ..blank.clone()
                        });
                    }
                    let (raw, place) = (format!("{header}{eol}"), line.place.clone());
                    lines.push(Line {
                        raw,
                        place,
                        ..blank
                    });
                    lines.push(new);
                }
                continue;
            };
            let write = match surface.policy.as_deref() {
                Some("enforce") => true,
                Some("seed-only") => false,
                _ => {
                    let value = find(&source, line).map_or("", |at| &source[at].value);
                    self.operator_set(value, surface.section.as_deref())?
                }
            };
            if write {
                let old = &mut lines[there];
                old.raw = format!("{}{}{}", old.head, line.value, eol_of(&old.raw));
            }
        }
        Ok(lines.into_iter().map(|line| line.raw).collect())
    }

    /// Whether the one token of a template value names a setting the operator changed: a vendor default never
    /// replaces what someone's own file says.
    fn operator_set(&self, value: &str, section: Option<&str>) -> Res<bool> {
        let tokens: Vec<_> = self.sentinel.captures_iter(value).collect();
        let [token] = tokens.as_slice() else {
            return Ok(false);
        };
        for section in ["identity"].into_iter().chain(section) {
            let Some(key) = token[1]
                .strip_prefix(section)
                .and_then(|k| k.strip_prefix('_'))
            else {
                continue;
            };
            let set = |data| at(data, section).and_then(|table| table.get(key));
            if let Some(value) = set(&self.merged) {
                let value = scalar(value, false).unwrap_or_default();
                let shipped = set(self.vendor()?).and_then(|value| scalar(value, false));
                return Ok(!value.is_empty() && value != shipped.unwrap_or_default());
            }
        }
        Ok(false)
    }

    fn cmd_render(&self, names: &[String], out: Option<&str>) -> Res<i32> {
        if out.is_some() && names.len() != 1 {
            return fatal!(2, "--out needs exactly one surface name");
        }
        for (name, surface) in self.chosen(names) {
            let Some(surface) = surface else {
                return fatal!(1, "unknown surface '{name}'");
            };
            let template = &surface.template;
            if !self.has_template(surface) {
                warn!("skip {name}: no template ({template}) -- run `capture {name}`");
                continue;
            }
            let Some(text) = self.project(surface, None)? else {
                say!(
                    "skip {name}: SSOT mode projects nothing (kind={})",
                    surface.kind
                );
                continue;
            };
            let art = self.committed(surface);
            let file = art
                .starts_with("etc/mios/theme/")
                .then(|| art.rsplit('/').next());
            let bridge = variable("MIOS_THEME_OUT_DIR").zip(file.flatten());
            let path = match (out, bridge) {
                (Some(out), _) => PathBuf::from(out),
                (_, Some((dir, file))) => Path::new(&dir).join(file),
                _ => self.root.join(art),
            };
            write_atomic(&path, &text)?;
            say!("rendered {name} -> {}", out.unwrap_or(art));
        }
        Ok(0)
    }

    fn cmd_check(&self, names: &[String]) -> Res<i32> {
        let mut drift = Vec::new();
        if names.is_empty() {
            self.vscode_client_surfaces(&mut drift)?;
            self.orphan_templates(&mut drift)?;
        }
        let enforce = at(&self.merged, "theme.edge.enforce").and_then(Value::as_bool) == Some(true);
        for (name, surface) in self.chosen(names) {
            let Some(surface) = surface else {
                return fatal!(1, "unknown surface '{name}'");
            };
            let (template, art) = (self.root.join(&surface.template), self.committed(surface));
            if !self.has_template(surface) {
                if !surface.edges.is_empty() {
                    drift.push(format!(
                        "{name}: edge surface template missing ({})",
                        surface.template
                    ));
                }
                continue;
            }
            if enforce && !surface.edges.is_empty() {
                edge_literals(surface, &read(&template)?, &mut drift)?;
            }
            if !self.root.join(art).is_file() {
                drift.push(format!("{name}: artifact missing ({art})"));
                continue;
            }
            let Some(want) = self.project(surface, None)? else {
                continue;
            };
            let got = read(&self.root.join(art))?;
            if want != got {
                let (want, got): (Vec<_>, Vec<_>) = (want.lines().collect(), got.lines().collect());
                let line = (0..want.len().max(got.len()))
                    .find(|n| want.get(*n) != got.get(*n))
                    .unwrap_or(0);
                let [got, want] = [&got, &want].map(|l| l.get(line).map_or("<eof>", |l| l.trim()));
                let line = line + 1;
                drift.push(format!("{name}: {art} drifted from SSOT projection (line {line}: committed={} projected={})", repr(got)?, repr(want)?));
            }
        }
        for line in &drift {
            let _ = writeln!(std::io::stderr(), "    {line}");
        }
        if !drift.is_empty() {
            warn!("FAIL: {} surface(s) drifted -- re-run `mios-sync-theme` / `mios-gen sync-dotfiles` (or fix the template) so every surface projects from the SSOT", drift.len());
            return Ok(1);
        }
        let count = self
            .surfaces
            .iter()
            .filter(|s| self.has_template(s))
            .count();
        say!("PASS: {count} theme surface(s) match the SSOT projection");
        Ok(0)
    }

    /// A template no surface names: a surface left the registry and nothing checks its file any more.
    fn orphan_templates(&self, drift: &mut Vec<String>) -> Res<()> {
        let templates = self.surfaces.iter().map(|s| Path::new(&s.template));
        let known: BTreeSet<&Path> = templates.collect();
        let dirs: BTreeSet<&Path> = known.iter().filter_map(|path| path.parent()).collect();
        for dir in dirs {
            let place = self.root.join(dir);
            if !place.is_dir() {
                continue;
            }
            let mut found: Vec<PathBuf> = wrote(&place, fs::read_dir(&place))?
                .flatten()
                .map(|entry| dir.join(entry.file_name()))
                .filter(|path| {
                    path.to_string_lossy().ends_with(".tmpl") && !known.contains(path.as_path())
                })
                .collect();
            found.sort();
            drift.extend(found.iter().map(|path| format!("ORPHAN TEMPLATE {}: no [dotfiles.registry.*] surface references it -- a surface was de-registered (silent de-gate)", path.display())));
        }
        Ok(())
    }

    /// ADR-0024: no [dotfiles.vscode] key that only a desktop may hold reaches a file every client reads.
    fn vscode_client_surfaces(&self, drift: &mut Vec<String>) -> Res<()> {
        let policy = |key: &str| {
            strings(&self.merged, &format!("dotfiles.vscode.{key}")).collect::<Vec<_>>()
        };
        let banned: BTreeMap<&str, &str> = [
            ("unregistered_keys", "unregistered"),
            ("user_only_keys", "User-settings-only"),
            ("desktop_only_keys", "desktop-only"),
        ]
        .into_iter()
        .flat_map(|(list, why)| policy(list).into_iter().map(move |key| (key, why)))
        .collect();
        if banned.is_empty() {
            return Ok(());
        }
        let bootstrap = variable("MIOS_BOOTSTRAP_ROOT")
            .map_or_else(|| self.root.join("../mios-bootstrap"), PathBuf::from);
        for (root, list) in [
            (&self.root, "client_portable_surfaces"),
            (&bootstrap, "bootstrap_client_portable_surfaces"),
        ] {
            let root = abspath(root);
            let repo = root.file_name().unwrap_or_default().to_string_lossy();
            for file in policy(list) {
                let steps: &[&str] = if file.ends_with(".code-workspace") {
                    &["settings"]
                } else if file.rsplit('/').next() == Some("devcontainer.json") {
                    &["customizations", "vscode", "settings"]
                } else {
                    continue;
                };
                let path = root.join(file);
                if !path.is_file() {
                    continue;
                }
                let whole = match Json::parse(&jsonc_to_json(&read(&path)?)?) {
                    Ok(whole) => whole,
                    Err(e) => {
                        drift.push(format!(
                            "vscode-client-surface {repo}/{file}: did not parse as JSON ({e})"
                        ));
                        continue;
                    }
                };
                let settings = steps.iter().try_fold(&whole, |node, step| node.get(step));
                let Some(Json::Dict(settings)) = settings else {
                    continue;
                };
                for (key, _) in settings {
                    if let Some(why) = banned.get(key.as_str()) {
                        drift.push(format!("vscode-client-surface {repo}/{file}: {why} key {key} must not reach a client-portable surface (ADR-0024, mios.toml [dotfiles.vscode]) -- re-run mios-gen sync-dotfiles"));
                    }
                }
            }
        }
        Ok(())
    }

    /// Turn a committed file into its template, and write it only when it renders back byte for byte.
    fn cmd_capture(&self, names: &[String]) -> Res<i32> {
        if names.is_empty() {
            warn!("capture needs a surface name (or 'all')");
            return Ok(2);
        }
        let tokens = self.tokens(None)?;
        let mut order: Vec<&str> = tokens.keys().map(String::as_str).collect();
        order.retain(|name| name.starts_with("ansi_"));
        order.sort_by_key(|name| name.split('_').nth(1).and_then(|n| n.parse::<u32>().ok()));
        let mut colours: BTreeMap<String, &str> = BTreeMap::new();
        for name in SEMANTIC.into_iter().chain(order) {
            let colour = tokens.get(name).map(|value| value.to_uppercase());
            let colour = colour.filter(|c| c != "#FFFFFF" && c != "#000000");
            colours.entry(colour.unwrap_or_default()).or_insert(name);
        }
        let mut code = 0;
        let names = if names == ["all"] { &[] } else { names };
        for (name, surface) in self.chosen(names) {
            let Some(surface) = surface else {
                warn!("capture: unknown surface '{name}'");
                code = 2;
                continue;
            };
            if surface.kind != "template" {
                warn!("capture {name}: kind={} surface is not hex-captured (template-only) -- skipping", surface.kind);
                continue;
            }
            if let Some(section) = &surface.section {
                warn!("capture {name}: settings surface ([{section}] projection) is hand-authored, not hex-captured -- skipping");
                continue;
            }
            let art = self.root.join(&surface.target);
            if !art.is_file() {
                warn!("capture {name}: artifact absent ({})", surface.target);
                code = 1;
                continue;
            }
            let original = read(&art)?;
            let mut count = 0;
            let text = self.hex.replace_all(&original, |found: &regex::Captures| {
                match colours.get(&found[0].to_uppercase()) {
                    Some(token) => {
                        count += 1;
                        format!("@MIOS:{token}@")
                    }
                    None => found[0].to_owned(),
                }
            });
            if self.render(&text, &tokens, false)? != original {
                warn!("capture {name}: LOSSY round-trip (likely lowercase hex or a non-canonical palette form) -- NOT writing template. Normalize the artifact's palette hex to the SSOT canonical form and retry.");
                code = 1;
                continue;
            }
            write_plain(&self.root.join(&surface.template), &text)?;
            say!(
                "captured {name}: {count} token(s) -> {} (round-trip verified)",
                surface.template
            );
        }
        Ok(code)
    }

    /// Write each surface to its place in HOME, or say what would be written. A file that is there is copied first.
    fn cmd_apply(&self, names: &[String], dry: bool) -> Res<i32> {
        let verb = if dry { "diff" } else { "apply" };
        let mut code = 0;
        for (name, surface) in self.chosen(names) {
            let Some(surface) = surface else {
                warn!("{verb}: unknown surface '{name}'");
                code = 2;
                continue;
            };
            let target = format!("dotfiles.registry.{name}.apply.target.linux");
            let Some(raw) = text_of(&self.merged, &target) else {
                say!("{verb} {name}: no linux HOME target -- skipping");
                continue;
            };
            if surface.kind == "registry" {
                say!("apply {name}: registry surface is Windows-only -- skipping");
                continue;
            }
            if !self.has_template(surface) {
                warn!(
                    "{verb} {name}: no template ({}) -- skipping",
                    surface.template
                );
                continue;
            }
            let dest = match home_target(raw) {
                Ok(dest) => dest,
                Err(why) => {
                    warn!("{verb} {name}: REFUSED -- {why}");
                    code = 2;
                    continue;
                }
            };
            let shown = dest.display();
            let current = dest.is_file().then(|| read(&dest)).transpose()?;
            let text = self.project(surface, Some(current.as_deref()))?;
            let Some(text) = text.filter(|text| Some(text) != current.as_ref()) else {
                say!("{verb} {name}: up-to-date ({shown})");
                continue;
            };
            if dry {
                let how = current.map_or("create", |_| "update (existing backed up first)");
                say!("{verb} {name}: WOULD-write {shown} [{how}]");
                continue;
            }
            if dest.exists() {
                let now = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
                let copy = PathBuf::from(format!("{shown}.mios-bak.{now}"));
                let kept = fs::copy(&dest, &copy).and_then(|_| {
                    let changed = fs::metadata(&dest)?.modified()?;
                    fs::File::open(&copy)?.set_modified(changed)
                });
                wrote(&copy, kept)?;
                say!("apply {name}: backed up existing -> {}", copy.display());
            }
            write_plain(&dest, &text)?;
            say!("apply {name}: wrote {shown}");
        }
        Ok(code)
    }

    /// `portal-*` names every surface with that prefix; one that names none is an error.
    fn expand_names(&self, names: Vec<String>) -> Res<Vec<String>> {
        let mut out = Vec::new();
        for name in names {
            let Some(prefix) = name.strip_suffix('*') else {
                out.push(name);
                continue;
            };
            let before = out.len();
            let all = self.surfaces.iter().map(|s| &s.name);
            out.extend(all.filter(|n| n.starts_with(prefix)).cloned());
            if out.len() == before {
                return fatal!(2, "'{name}' selects no registered surface");
            }
        }
        Ok(out)
    }
}

/// theme.json: what the shell, the stylesheets and the search box read of the settings.
fn bridge(merged: &Value) -> Res<(Json, Option<String>)> {
    let (theme, desktop) = (need(merged, "theme")?, need(merged, "desktop")?);
    let (shell, hypr) = (need(theme, "shell")?, need(desktop, "hyprland")?);
    let palette = palette::resolve(merged);
    let mut out: Vec<(String, Json)> = SEMANTIC
        .iter()
        .filter_map(|name| Some(((*name).into(), Json::Str(palette.get(*name)?.clone()))))
        .collect();
    let radius = need(hypr, "config.decoration.rounding")?;
    let round = as_number(radius, "desktop.hyprland.config.decoration.rounding")?;
    let of_shell = |key: &str| need_number(shell, key);
    let (bar, inset) = (of_shell("top_height_px")?, of_shell("inset_px")?);
    let (gap, power) = (of_shell("edge_margin_px")?, of_shell("corner_power")?);
    if bar < 2.0 * inset + 2.0 || !(2.0..=10.0).contains(&power) {
        return fatal!(
            1,
            "theme.shell inset_px / corner_power out of range (design language)"
        );
    }
    let design: Vec<(String, Json)> = [
        ("bar_px", number(bar)),
        ("inset_px", number(inset)),
        ("gap_px", number(gap)),
        ("control_px", number(bar - 2.0 * inset)),
        ("radius_px", number(round)),
        ("panel_pad_px", number(inset.max(round - bar / 2.0))),
        (
            "tab_offset_px",
            number(round + round.min(bar) / 2.0 + inset),
        ),
        ("bar_centre_px", number(gap + bar / 2.0)),
        ("hairline_px", Json::Int(1)),
        ("corner_power", Json::Float(power)),
    ]
    .map(|(name, value)| (name.into(), value))
    .into();

    // A size of the title bar is a number, or names a design or theme.shell value.
    let size = |value: Option<&Value>| -> Res<Json> {
        let name = value.and_then(Value::as_str).unwrap_or_default();
        let found = if let Some(key) = name.strip_prefix("design.") {
            match design.iter().find(|row| row.0 == key).map(|row| &row.1) {
                Some(Json::Int(size)) => *size as f64,
                Some(Json::Float(size)) => *size,
                _ => return fatal!(1, "{name} is not a design value"),
            }
        } else if let Some(key) = name.strip_prefix("theme.shell.") {
            of_shell(key)?
        } else {
            value.map_or(Ok(0.0), |value| {
                as_number(value, "desktop.hyprland.hyprbars size")
            })?
        };
        Ok(Json::Int(found as i64))
    };
    let bars = |key: &str| at(hypr, &format!("hyprbars.{key}"));
    let on = |key: &str| bars(key).is_some_and(is_true);
    let mut titles = vec![
        (
            "enabled".to_owned(),
            Json::Bool(on("enabled") && on("config.bar_overlay")),
        ),
        (
            "alignment".into(),
            bars("config.bar_buttons_alignment").map_or(Json::Str("left".into()), json),
        ),
    ];
    for key in [
        "bar_height",
        "bar_padding",
        "bar_button_padding",
        "pill_padding",
    ] {
        titles.push((key.into(), size(bars(&format!("config.{key}")))?));
    }
    let buttons = bars("buttons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let buttons = buttons
        .map(|button| size(button.get("size")))
        .collect::<Res<_>>()?;
    titles.push(("buttons".into(), Json::List(buttons)));

    let (mut actions, mut terminal) = (Vec::new(), None);
    for action in need(merged, "keybindings.actions")?
        .as_array()
        .into_iter()
        .flatten()
    {
        let mut row = Vec::new();
        for key in ["id", "label", "desktop_command"] {
            row.push((key.to_owned(), json(need(action, key)?)));
        }
        if terminal.is_none() && row[0].1.as_str() == Some("terminal") {
            terminal = Some(row[2].1.clone());
        }
        actions.push(Json::Dict(row));
    }
    let Some(terminal) = terminal else {
        return fatal!(1, "mios.toml keybindings.actions has no terminal action");
    };
    let (keymap, no_keymap) = match keymap_overlay(merged) {
        Ok(rows) => (rows, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let or = |key: &str, other: Json| at(theme, key).map_or(other, json);
    out.extend(
        [
            (
                "font_family",
                or("font.family", Json::Str("GeistMono Nerd Font Mono".into())),
            ),
            ("font_size", or("font.size", Json::Int(12))),
            (
                "acrylic",
                Json::Bool(theme.get("acrylic").is_none_or(is_true)),
            ),
            (
                "opacity_pct",
                Json::Int(
                    theme
                        .get("opacity")
                        .map_or(Ok(50.0), |v| as_number(v, "theme.opacity"))?
                        as i64,
                ),
            ),
            ("shell", json(shell)),
            ("search", json(need(theme, "search")?)),
            ("topbar", json(need(desktop, "topbar")?)),
            ("design", Json::Dict(design.clone())),
            ("hyprbars", Json::Dict(titles)),
            ("keymap", Json::List(keymap)),
            ("search_actions", Json::List(actions)),
            ("workspace_count", json(need(hypr, "workspace_count")?)),
            ("launcher", json(need(hypr, "launcher")?)),
            ("terminal_command", terminal),
            (
                "agent_poll_ms",
                Json::Int(
                    (need_number(merged, "terminal.desktop.views.agents.poll_s")? * 1000.0) as i64,
                ),
            ),
            ("radius_px", json(radius)),
        ]
        .map(|(name, value)| (name.to_owned(), value)),
    );
    Ok((Json::Dict(out), no_keymap))
}

/// The rows of the Super+Escape overlay, or why the generator gave none. For root only the environment may name
/// the generator, since a person's own settings must not choose what root runs.
fn keymap_overlay(merged: &Value) -> Result<Vec<Json>, String> {
    // SAFETY: geteuid takes nothing and cannot fail.
    let root = unsafe { libc::geteuid() } == 0;
    let own = text_of(merged, "desktop.controls.mios_gen").filter(|_| !root);
    let program = variable("MIOS_GEN").unwrap_or(own.unwrap_or("/usr/bin/mios-gen").to_owned());
    let rows = || -> Result<Vec<Json>, String> {
        if !program.starts_with('/') {
            return Err("is not an absolute path; keymap overlay skipped".into());
        }
        let input = json(merged).dumps(false, true);
        let argv = [program.as_str(), "keymap-overlay", "--from-json", "-"];
        let done = run(&argv, Some(input.as_bytes()), Some(Duration::from_secs(30))).map_err(
            |e| match e.raw_os_error() {
                Some(code) => {
                    let said = e.to_string();
                    let said = said.trim_end_matches(&format!(" (os error {code})"));
                    format!("keymap-overlay: [Errno {code}] {said}: '{program}'")
                }
                None => format!("keymap-overlay: {e}"),
            },
        )?;
        let is_row = |row: &Json| row.get("keys").is_some() && row.get("label").is_some();
        match Json::parse(&String::from_utf8_lossy(&done.stdout)) {
            Ok(Json::List(rows)) if done.code == 0 && rows.iter().all(is_row) => Ok(rows),
            _ => {
                let said = String::from_utf8_lossy(&done.stderr).trim().to_owned();
                let cut = said.char_indices().rev().nth(299).map_or(0, |(at, _)| at);
                let (code, said) = (done.code, &said[cut..]);
                Err(format!("keymap-overlay failed (rc={code}): {said}"))
            }
        }
    };
    rows().map_err(|why| format!("{program} {why}"))
}

/// Marks a number beyond 64 bits while it is text.
const LONG: &str = "\u{f8ff}long:";

/// Comments and trailing commas out, strings untouched.
fn jsonc_to_json(text: &str) -> Res<String> {
    let comment = r#"(?s)("(?:[^"\\]|\\.)*"?)|//[^\r\n]*|/\*.*?(?:\*/|\z)"#;
    let comma = r#"(?s)("(?:[^"\\]|\\.)*"?)|,([ \t\r\n]*[}\]])"#;
    let plain = Regex::new(comment)?.replace_all(text, "$1");
    Ok(Regex::new(comma)?.replace_all(&plain, "$1$2").into())
}

/// `owned` over `base`: tables merge, base keeps its order and its other keys, and a list is replaced whole
/// unless its place is KEYED and every element of both has the key.
fn deep_merge(base: Json, owned: Json, place: &str) -> Json {
    let (mut rows, owned) = match (base, owned) {
        (Json::Dict(rows), Json::Dict(owned)) => (rows, owned),
        (_, owned) => return owned,
    };
    for (key, value) in owned {
        let child = format!("{place}/{key}");
        let Some(at) = rows.iter().position(|row| row.0 == key) else {
            rows.push((key, value));
            continue;
        };
        let old = std::mem::replace(&mut rows[at].1, Json::Null);
        rows[at].1 = match (old, value) {
            (old @ Json::Dict(_), value @ Json::Dict(_)) => deep_merge(old, value, &child),
            (Json::List(old), Json::List(new))
                if child == KEYED.0
                    && old.iter().chain(&new).all(|row| row.get(KEYED.1).is_some()) =>
            {
                let mut list = old;
                for row in new {
                    let mut there = false;
                    for old in list
                        .iter_mut()
                        .filter(|old| old.get(KEYED.1) == row.get(KEYED.1))
                    {
                        *old = deep_merge(std::mem::replace(old, Json::Null), row.clone(), "");
                        there = true;
                    }
                    if !there {
                        list.push(row);
                    }
                }
                Json::List(list)
            }
            (_, value) => value,
        };
    }
    Json::Dict(rows)
}

fn json_merge(owned: &str, base: &str) -> Res<String> {
    let owned = Json::parse(&jsonc_to_json(owned)?).map_err(|e| {
        fail!(
            3,
            "MiOS-owned json-merge subtree did not parse as JSON (template bug): {e}"
        )
    })?;
    let refused = |why: String| {
        Fail(2, format!("[{NAME}] REFUSED: json-merge base did not parse as JSON(C) ({why}) -- writing NOTHING (never corrupt an unreadable file)"))
    };
    // Json holds 64-bit numbers and whole characters: a longer number travels as marked text, and half a
    // surrogate pair is refused, so that nothing of the foreign file changes.
    let number =
        Regex::new(r#"(?s)("(?:[^"\\]|\\.)*"?)|-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?"#)?;
    let plain = jsonc_to_json(base)?;
    let plain = number.replace_all(&plain, |found: &regex::Captures| {
        let text = &found[0];
        let whole = !text.contains(['"', '.', 'e', 'E']);
        if whole && text.parse::<i64>().is_err() {
            format!("\"{LONG}{text}\"")
        } else {
            text.to_owned()
        }
    });
    let foreign = Json::parse(&plain).map_err(|e| refused(e.to_string()))?;
    let lost = |text: &str| text.matches('\u{fffd}').count();
    if lost(&foreign.dumps(false, false))
        > lost(&plain) + plain.to_lowercase().matches(r"\ufffd").count()
    {
        return Err(refused("half a surrogate pair".into()));
    }
    let long = Regex::new(&format!("\"{LONG}(-?[0-9]+)\""))?;
    let show = |width| {
        let text = deep_merge(foreign, owned, "").pretty(width, false, false) + "\n";
        long.replace_all(&text, "$1").into_owned()
    };
    // The indent of the first indented line, as the file has it.
    let lead = base
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| &line[..line.len() - line.trim_start().len()])
        .find(|lead| !lead.is_empty())
        .unwrap_or("  ");
    if !lead.starts_with('\t') {
        return Ok(show(lead.chars().count()));
    }
    // A string holds no raw line break, so leading spaces are only ever the indent.
    let mut out = String::new();
    for line in show(1).lines() {
        let body = line.trim_start_matches(' ');
        out.push_str(&"\t".repeat(line.len() - body.len()));
        out.push_str(body);
        out.push('\n');
    }
    Ok(out)
}

/// The registry values a template declares, in one order. Only HKCU may be written.
fn registry_values(name: &str, text: &str) -> Res<String> {
    let rows = match Json::parse(text) {
        Ok(Json::Dict(rows)) => rows,
        Ok(_) => return fatal!(3, "Registry json manifest did not parse: not an object"),
        Err(e) => return fatal!(3, "Registry json manifest did not parse: {e}"),
    };
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|row| !row.0.starts_with("//"))
        .collect();
    for (key, _) in &rows {
        let upper = key.to_uppercase();
        if !upper.starts_with("HKCU\\") && !upper.starts_with("HKEY_CURRENT_USER\\") {
            return fatal!(3, "[dotfiles.registry.{name}] registry path '{key}' is not under HKCU -- only HKCU paths allowed");
        }
    }
    Ok(Json::Dict(rows).pretty(2, true, false) + "\n")
}

/// One line of a git-config or ssh-config file.
#[derive(Clone, Default)]
struct Line {
    raw: String,
    /// The section (and subsection) or host it stands in; a line with a place and no key is that header.
    place: Option<(String, Option<String>)>,
    key: Option<String>,
    value: String,
    /// What stands before the value.
    head: String,
}

fn eol_of(raw: &str) -> &str {
    &raw[raw.trim_end_matches(['\r', '\n']).len()..]
}

/// The last line that sets the same key at the same place.
fn find(lines: &[Line], like: &Line) -> Option<usize> {
    let key = like.key.as_ref()?;
    lines.iter().rposition(|line| {
        line.place == like.place
            && line
                .key
                .as_ref()
                .is_some_and(|k| k.eq_ignore_ascii_case(key))
    })
}

fn parse_lines(text: &str, ssh: bool) -> Res<Vec<Line>> {
    let section = Regex::new(r#"^\s*\[\s*([A-Za-z0-9.-]+)\s*(?:"(.*)")?\s*\]\s*$"#)?;
    let setting = Regex::new(if ssh {
        r"^\s*([^\s#;]\S*)(?:\s+(.*?))?\s*$"
    } else {
        r"^\s*([A-Za-z][A-Za-z0-9-]*)\s*=\s*(.*)$"
    })?;
    let mut place = None;
    let mut out = Vec::new();
    for raw in text.split_inclusive('\n') {
        let content = &raw[..raw.len() - eol_of(raw).len()];
        let mut line = Line {
            raw: raw.into(),
            ..Line::default()
        };
        if let Some(found) = section.captures(content).filter(|_| !ssh) {
            place = Some((
                found[1].to_lowercase(),
                found.get(2).map(|sub| sub.as_str().to_owned()),
            ));
            line.place.clone_from(&place);
        } else if let Some(found) = setting.captures(content) {
            let value = found.get(2);
            if ssh && found[1].eq_ignore_ascii_case("host") {
                place = Some((value.map_or("", |v| v.as_str()).to_lowercase(), None));
                line.place.clone_from(&place);
            } else if place.is_some() {
                line.place.clone_from(&place);
                line.key = Some(found[1].into());
                line.value = value.map_or("", |v| v.as_str()).into();
                line.head = if ssh {
                    format!(
                        "{}{} ",
                        &raw[..found.get(1).map_or(0, |k| k.start())],
                        &found[1]
                    )
                } else {
                    raw[..value.map_or(0, |v| v.start())].into()
                };
            }
        }
        out.push(line);
    }
    Ok(out)
}

/// The edge values of a template that are not built from tokens, and the patterns that match nothing in it.
fn edge_literals(surface: &Surface, template: &str, drift: &mut Vec<String>) -> Res<()> {
    let token = Regex::new(r"@MIOS:[a-z0-9_.-]+@(?:px)?")?;
    let glue = Regex::new(r"!important|calc\(-1 \*|\)|\s")?;
    let built = |value: &str| {
        token.is_match(value)
            && glue
                .replace_all(&token.replace_all(value, ""), "")
                .is_empty()
    };
    let css = Regex::new(r"(?s)/\*.*?\*/")?.replace_all(template, "");
    let rule = Regex::new(r"([^{}]+)\{([^{}]*)\}")?;
    for (prop, edge) in &surface.edges {
        let literal = format!("edge-literal {}: {prop}", surface.name);
        let (scope, props) = match edge {
            Edge::Value(pattern, pin) => {
                let values = values(pattern, template);
                if values.is_empty() {
                    drift.push(format!(
                        "{literal}: <absent> (edge_props regex matches nothing in {})",
                        surface.template
                    ));
                }
                let good = |value: &String| {
                    pin.as_ref()
                        .map_or_else(|| built(value), |pin| pin == value)
                };
                drift.extend(
                    values
                        .iter()
                        .filter(|v| !good(v))
                        .map(|v| format!("{literal}: {v}")),
                );
                continue;
            }
            Edge::Scope(scope, props) => (scope, props),
        };
        let mut seen = false;
        for found in rule.captures_iter(&css) {
            let selectors = found[1].split(',').map(str::trim).filter(|s| !s.is_empty());
            let (inside, outside): (Vec<_>, Vec<_>) = selectors.partition(|s| scope.is_match(s));
            // An edge rule never reaches the rest of the page.
            if !inside.is_empty() || found[2].contains("@MIOS:edge.") {
                drift.extend(
                    outside
                        .iter()
                        .map(|s| format!("edge-scope {}: {prop}: {s}", surface.name)),
                );
            }
            if inside.is_empty() {
                continue;
            }
            seen = true;
            for (name, value) in found[2].split(';').filter_map(|part| part.split_once(':')) {
                let (name, value) = (name.trim(), value.trim());
                if props.is_match(name) && !built(value) {
                    drift.push(format!("{literal}: {name}: {value}"));
                }
            }
        }
        if !seen {
            drift.push(format!(
                "{literal}: <absent> (no rule matches its scope in {})",
                surface.template
            ));
        }
    }
    Ok(())
}

/// A temporary file beside the target, then rename. A target that is there keeps its mode.
fn write_atomic(path: &Path, text: &str) -> Res<()> {
    let dir = path
        .parent()
        .filter(|dir| *dir != Path::new(""))
        .unwrap_or(Path::new("."));
    let done = (|| {
        fs::create_dir_all(dir)?;
        let prefix = format!(
            ".{}.",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        let mut builder = tempfile::Builder::new();
        builder.prefix(&prefix);
        let old = match fs::metadata(path) {
            Ok(old) => Some(old.permissions()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if old.is_none() {
            // The umask applies, as to any new file.
            builder.permissions(fs::Permissions::from_mode(0o666));
        }
        let mut file = builder.tempfile_in(dir)?;
        file.write_all(text.as_bytes())?;
        if let Some(old) = old {
            file.as_file().set_permissions(old)?;
        }
        file.persist(path)?;
        Ok(())
    })();
    wrote(path, done)
}

/// Write in place, so that a file keeps its owner and mode.
fn write_plain(path: &Path, text: &str) -> Res<()> {
    let made = path.parent().map_or(Ok(()), fs::create_dir_all);
    wrote(path, made.and_then(|()| fs::write(path, text)))
}

/// The place in HOME that `raw` names, or why nothing may be written there: a variable that is not set, a
/// link, or a place outside HOME, by name or through links.
fn home_target(raw: &str) -> Result<PathBuf, String> {
    let name = Regex::new(r"\$(?:([0-9A-Za-z_]+)|\{([^}]*)\})").map_err(|e| e.to_string())?;
    let path = name.replace_all(raw, |found: &regex::Captures| {
        let name = found
            .get(1)
            .or(found.get(2))
            .map_or("", |name| name.as_str());
        env::var(name).unwrap_or_else(|_| found[0].to_owned())
    });
    // Falls back to the password database when HOME is unset.
    let home = env::home_dir().filter(|home| home.is_absolute());
    let home = home.ok_or(format!("'{raw}': no home directory"))?;
    let below = path
        .strip_prefix('~')
        .filter(|below| below.is_empty() || below.starts_with('/'));
    let path = below.map_or(path.to_string(), |below| {
        format!("{}{below}", home.display())
    });
    if path.starts_with('~') || path.contains(['%', '$']) {
        return Err(format!(
            "'{raw}': a ~ or an environment variable did not expand -> '{path}'"
        ));
    }
    let dest = abspath(Path::new(&path));
    let shown = dest.display();
    if dest.is_symlink() {
        return Err(format!(
            "{shown}: destination is a symlink -- refusing (never written through)"
        ));
    }
    if !dest.starts_with(abspath(&home)) {
        return Err(format!("{shown}: resolves outside HOME ({shown})"));
    }
    let real = realpath(&dest, &mut Vec::new());
    if !real.starts_with(realpath(&abspath(&home), &mut Vec::new())) {
        let real = real.display();
        return Err(format!(
            "{shown}: resolves outside HOME via a symlink ({real})"
        ));
    }
    Ok(dest)
}

/// Where an absolute path leads through every link, also when what a link names does not exist yet.
/// `open` holds the links being followed: one that leads back to itself stays as it is.
fn realpath(path: &Path, open: &mut Vec<PathBuf>) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            out.pop();
            continue;
        }
        let next = out.join(part);
        out = match fs::read_link(&next) {
            Ok(link) if !open.contains(&next) => {
                let link = out.join(link);
                open.push(next);
                let real = realpath(&link, open);
                open.pop();
                real
            }
            _ => next,
        };
    }
    out
}

/// An absolute path without `.` and `..`, by name alone.
fn abspath(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in env::current_dir()
        .unwrap_or_default()
        .join(path)
        .components()
    {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

/// The tree this program is installed in, unless MIOS_THEME_ROOT names one.
fn tree_root() -> PathBuf {
    if let Some(root) = env::var_os("MIOS_THEME_ROOT").filter(|root| !root.is_empty()) {
        return root.into();
    }
    let program = env::args_os().next().map(PathBuf::from).unwrap_or_default();
    if program.file_name().is_some_and(|name| name == NAME) && program.components().count() > 1 {
        return abspath(&program.join("../../../.."));
    }
    "/".into()
}

fn main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags(NAME, DOC, args) {
        return code;
    }
    start(args).unwrap_or_else(|Fail(code, why)| {
        let _ = writeln!(std::io::stderr(), "{why}");
        code
    })
}

fn start(args: &[String]) -> Res<i32> {
    let root = tree_root();
    if env::var_os("MIOS_TOML_ROOT").is_none() {
        env::set_var("MIOS_TOML_ROOT", &root);
    }
    let paths = layers::resolve_layer_paths(None);
    let (mut merged, _) =
        layers::merge_readable_layer_files(&paths).map_err(|e| fail!(1, "{e}"))?;
    ports::derive_ports(&mut merged);
    let mut tool = Render::new(root, merged)?;
    let (verb, rest) = match args.split_first() {
        Some((verb, rest)) if verb != "-h" => (verb.as_str(), rest),
        _ => return Err(Fail(2, USAGE.into())),
    };
    match verb {
        "render" => {
            let (mut names, mut out) = (rest.to_vec(), None);
            for flag in ["--out", "--mode"] {
                let Some(at) = names.iter().position(|arg| arg == flag) else {
                    continue;
                };
                if at + 1 >= names.len() {
                    return fatal!(2, "{flag} needs a value");
                }
                let value = names.drain(at..at + 2).nth(1);
                *if flag == "--out" {
                    &mut out
                } else {
                    &mut tool.mode
                } = value;
            }
            tool.cmd_render(&tool.expand_names(names)?, out.as_deref())
        }
        "check" => tool.cmd_check(&tool.expand_names(rest.to_vec())?),
        "capture" => tool.cmd_capture(rest),
        "diff" => tool.cmd_apply(rest, true),
        "apply" => {
            let names: Vec<String> = rest
                .iter()
                .filter(|arg| *arg != "--dry-run")
                .cloned()
                .collect();
            tool.cmd_apply(&names, names.len() != rest.len())
        }
        _ => {
            warn!("unknown command '{verb}'");
            Ok(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::symlink;

    const SETTINGS: &str = "usr/share/mios/mios.toml";

    /// Every expected text here is what the Python wrote for the same input.
    fn tool(root: &Path, registry: &str) -> Res<Render> {
        let settings = format!(
            "[theme]\nopacity = 50\nacrylic = true\npadding = \"8, 4\"\nscrollbar_state = \"hidden\"\n\
             edge.enforce = true\n[colors]\nbg = \"#101010\"\naccent = \"#ABCDEF\"\nearth = \"#ABCDEF\"\n\
             [identity]\nname = \"Ann\"\n[git]\neditor = \"vi\"\npager = false\n[a]\nb = \"${{MIOS_NOPE}}\"\n{registry}"
        );
        let tool = Render::new(root.into(), settings.parse().unwrap())?;
        let _ = tool.vendor.set(
            "[identity]\nname = \"User\"\n[git]\neditor = \"vi\""
                .parse()
                .unwrap(),
        );
        Ok(tool)
    }

    fn surface(more: &str) -> String {
        format!("[dotfiles.registry.s]\ntemplate = \"t\"\ntarget = \"out/s\"\n{more}")
    }

    fn repository() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn shipped() -> Value {
        read(&repository().join(SETTINGS)).unwrap().parse().unwrap()
    }

    /// `text` with the first `from` in it changed.
    fn swap(text: &str, from: &str, to: &str) -> String {
        assert!(text.contains(from), "no {from:?} in {text}");
        text.replacen(from, to, 1)
    }

    /// Whether any `args` list in these settings starts with `word`.
    fn args_start_with(value: &Value, word: &str) -> bool {
        match value {
            Value::Table(table) => table.iter().any(|(key, value)| {
                let first = value.as_array().and_then(|args| args.first());
                (key == "args" && first.and_then(Value::as_str) == Some(word))
                    || args_start_with(value, word)
            }),
            Value::Array(items) => items.iter().any(|item| args_start_with(item, word)),
            _ => false,
        }
    }

    /// What it does, files to write, verb, names, result, files after it.
    type Call<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a str,
        &'a [&'a str],
        Result<i32, i32>,
        &'a [(&'a str, &'a str)],
    );

    #[test]
    fn surfaces_render_check_capture_and_merge_as_registered() {
        let nowhere = Path::new("/nonexistent");
        for (label, why, registry) in [
            ("unknown kind", "unknown kind 'wat'", "kind = \"wat\""),
            (
                "json-merge alone",
                "MUST declare fixture.base + fixture.expected",
                "kind = \"json-merge\"",
            ),
            (
                "mode-select alone",
                "MUST declare mode_key",
                "kind = \"mode-select\"",
            ),
            ("unknown literals", "literals='x'", "literals = \"x\""),
            ("edge without props", "non-empty edge_props", "edge = true"),
            (
                "edge prop without a group",
                "s] edge = true edge_props.a",
                "edge = true\nedge_props.a = \"no group\"",
            ),
            (
                "edge prop with a look-behind",
                "s] edge = true edge_props.a",
                "edge = true\nedge_props.a = \"(?<!x)(y)\"",
            ),
            ("no surfaces", "is empty/absent", ""),
        ] {
            let registry = match registry {
                "" => String::new(),
                more => surface(more),
            };
            let Fail(code, said) = tool(nowhere, &registry).err().unwrap();
            assert_eq!(code, 3, "registry: {label}");
            assert!(said.contains(why), "registry: {label}: {said}");
        }

        let every = "@MIOS:bg_alpha@ @MIOS:accent.hex@ @MIOS:git_pager@ @MIOS:git.pager@ @MIOS:edge.left_px@ \
                     @MIOS:edge.scrollbar_display@\n";
        let rendered = "#10101080 ABCDEF false false 8 none\n";
        let named = "a @MIOS:accent@ #FFFFFF #ABCDEF0\n";
        #[rustfmt::skip]
        let trees: [(&str, &[Call]); 3] = [
            ("literals = \"js\"\n", &[
                ("check, nothing rendered", &[("t", every)], "check", &[], Ok(1), &[]),
                ("render all", &[], "render", &[], Ok(0), &[("out/s", rendered)]),
                ("render one again", &[], "render", &["s"], Ok(0), &[]),
                ("check, rendered", &[], "check", &[], Ok(0), &[]),
                ("check, orphan template", &[("lost.tmpl", "")], "check", &[], Ok(1), &[]),
                ("glob without a match", &[], "expand", &["x*"], Err(2), &[]),
                ("no such key", &[("t", "@MIOS:a@")], "render", &[], Err(1), &[]),
                ("unset variable", &[("t", "@MIOS:a.b@")], "render", &[], Err(1), &[]),
                ("no such token", &[("t", "@MIOS:nope@")], "render", &[], Err(1), &[]),
                ("no such bridge", &[("t", "@MIOS:bridge.zz@")], "render", &[], Err(1), &[]),
            ]),
            ("", &[
                ("capture prefers the named colour", &[("out/s", "a #ABCDEF #FFFFFF #ABCDEF0\n")],
                    "capture", &["all"], Ok(0), &[("t", named)]),
                ("capture refuses a lossy file", &[("out/s", "#abcdef")],
                    "capture", &["s"], Ok(1), &[("t", named)]),
            ]),
            ("kind = \"kargs-flatten\"\n", &[
                ("kernel arguments by file name",
                    &[("t/20.toml", "kargs = [\"c\"]"), ("t/10.toml", "kargs = [\"a=1\", \"\", \"b\"]"),
                        ("t/30.toml", "x = 1"), ("t/note", "kargs")],
                    "render", &[], Ok(0), &[("out/s", "a=1 b c\n")]),
                ("kernel arguments, rendered", &[], "check", &[], Ok(0), &[]),
                ("kernel arguments, changed", &[("t/20.toml", "kargs = []")], "check", &[], Ok(1), &[]),
                ("a kernel argument that is no text", &[("t/20.toml", "kargs = [1]")],
                    "render", &[], Err(1), &[]),
            ]),
        ];
        for (more, calls) in trees {
            let dir = tempfile::tempdir().unwrap();
            let (tool, out) = (
                tool(dir.path(), &surface(more)).unwrap(),
                dir.path().join("out/s"),
            );
            for (label, writes, verb, names, want, reads) in calls {
                for (file, text) in *writes {
                    let file = dir.path().join(file);
                    if *verb == "capture" || file.parent().is_some_and(|dir| dir.ends_with("t")) {
                        fs::create_dir_all(file.parent().unwrap()).unwrap();
                    }
                    fs::write(file, text).unwrap();
                }
                let old = out.exists();
                if old {
                    fs::set_permissions(&out, fs::Permissions::from_mode(0o640)).unwrap();
                }
                let names: Vec<String> = names.iter().map(|name| (*name).into()).collect();
                let got = match *verb {
                    "check" => tool.cmd_check(&names),
                    "render" => tool.cmd_render(&names, None),
                    "capture" => tool.cmd_capture(&names),
                    _ => tool.expand_names(names).map(|_| 0),
                };
                assert_eq!(got.map_err(|error| error.0), *want, "{label}");
                for (file, text) in *reads {
                    assert_eq!(
                        read(&dir.path().join(file)).unwrap(),
                        *text,
                        "{label}: {file}"
                    );
                }
                if old {
                    let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o7777;
                    assert_eq!(mode, 0o640, "{label}: mode kept");
                    let count = fs::read_dir(out.parent().unwrap()).unwrap().count();
                    assert_eq!(count, 1, "{label}: nothing left beside it");
                }
            }
        }

        for (inset, want) in [("4", "14 14"), ("14.0", "14.0 14.0"), ("30", "30 0")] {
            let mut tool = tool(nowhere, &surface("")).unwrap();
            let more = format!("[theme.shell]\ntop_height_px = 28\ninset_px = {inset}\n[desktop.hyprland.config.decoration]\nrounding = 28");
            tool.merged = more.parse().unwrap();
            let text = "@MIOS:panel.pad_px@ @MIOS:panel.inner_radius_px@";
            let got = tool.render(text, &BTreeMap::new(), false).unwrap();
            assert_eq!(got, want, "panel inset {inset}");
        }

        let git = "[user]\n\tname = @MIOS:identity_name@\n[core]\n\teditor = @MIOS:git_editor@\n[init]\n\tdefaultBranch = main\n";
        let ssh = "Host M-*\n\tUser @MIOS:identity_name@\n\tPort 7\n";
        let ours = "[user]\r\n  NAME=Bob\r\n\r\n[core]\r\n# c\r\neditor = nano";
        let gits = |name, editor| {
            format!("[user]\r\n  NAME={name}\r\n\r\n[core]\r\n# c\r\neditor = {editor}\r\n\r\n[init]\r\n\tdefaultBranch = main\r\n")
        };
        #[rustfmt::skip]
        let merges = [
            ("git seed-or-enforce", "policy = \"seed-or-enforce\"\nkind = \"ini-merge\"", git, ours, gits("Ann", "nano")),
            ("git seed-only", "policy = \"seed-only\"\nkind = \"ini-merge\"", git, ours, gits("Bob", "nano")),
            ("git enforce", "policy = \"enforce\"\nkind = \"ini-merge\"", git, ours, gits("Ann", "vi")),
            ("ssh, a host there already", "kind = \"ssh-merge\"", ssh, "Host m-*\n  user   bob\n\nHost b\n",
                "Host m-*\n  user Ann\n\tPort 7\n\nHost b\n".into()),
            ("ssh, a new host", "kind = \"ssh-merge\"", ssh, "Host b", "Host b\n\nHost M-*\n\tUser Ann\n\tPort 7\n".into()),
        ];
        for (label, more, template, live, want) in merges {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("t"), template).unwrap();
            let more = format!(
                "section = \"git\"\nfixture = {{ base = \"b\", expected = \"e\" }}\n{more}"
            );
            let tool = tool(dir.path(), &surface(&more)).unwrap();
            let got = tool.project(&tool.surfaces[0], Some(Some(live))).unwrap();
            assert_eq!(got.unwrap(), want, "{label}");
        }

        let base = "// c\n{\n\t\"u\": \"http://x, ]\", /* z */\n\t\"o\": {\"q\": 1,},\n\t\"schemes\": [{\"name\": \"A\", \"k\": 1}, {\"name\": \"B\"}]\n}\n";
        let owned = "{\"o\": {\"r\": [2]}, \"schemes\": [{\"name\": \"B\", \"x\": 1.0}, {\"name\": \"C\"}]}";
        #[rustfmt::skip]
        let merges = [
            ("foreign keys stay", json_merge(owned, base),
                Ok("{\n\t\"u\": \"http://x, ]\",\n\t\"o\": {\n\t\t\"q\": 1,\n\t\t\"r\": [\n\t\t\t2\n\t\t]\n\t},\n\t\"schemes\": [\n\t\t{\n\t\t\t\"name\": \"A\",\n\t\t\t\"k\": 1\n\t\t},\n\t\t{\n\t\t\t\"name\": \"B\",\n\t\t\t\"x\": 1.0\n\t\t},\n\t\t{\n\t\t\t\"name\": \"C\"\n\t\t}\n\t]\n}\n")),
            ("long numbers", json_merge("{}", "{\"n\": -123456789012345678901, \"s\": \"99999999999999999999\"}"),
                Ok("{\n  \"n\": -123456789012345678901,\n  \"s\": \"99999999999999999999\"\n}\n")),
            ("half a surrogate pair", json_merge("{}", r#"{"s": "\ud800"}"#), Err(2)),
            ("broken file", json_merge(owned, "{bad"), Err(2)),
            ("broken template", json_merge("{bad", base), Err(3)),
            ("registry key without values", registry_values("s", "{\"HKLM\\\\x\": {}}"), Err(3)),
        ];
        for (label, got, want) in merges {
            let got = got.map_err(|error| error.0);
            assert_eq!(got, want.map(str::to_owned), "json: {label}");
        }

        let more = r#"edge = true
[dotfiles.registry.s.edge_props]
pad = '\.x(?![-\w])[^{}]*\{[^}]*?(?<![-\w])padding(?:-left)?\s*:\s*([^;}]+)'
pin = { re = 'margin:([^;}]+)', pin = "0" }
chrome = { scope = 'term', props = 'left' }"#;
        let edge = tool(nowhere, &surface(more)).unwrap();
        #[rustfmt::skip]
        let templates: [(&str, &[&str]); 2] = [
            (".x{a-padding: 1px; padding: @MIOS:p@px !important;margin:0} .term{left:@MIOS:a.b@}", &[]),
            (".x-y{padding: 1px} .x {-padding:2px;padding-left: 3-px;margin:1} .term, p{left: 1px}", &[
                "edge-literal s: pad: 3-px",
                "edge-literal s: pin: 1",
                "edge-scope s: chrome: p",
                "edge-literal s: chrome: left: 1px",
            ]),
        ];
        for (template, want) in templates {
            let mut drift = Vec::new();
            edge_literals(&edge.surfaces[0], template, &mut drift).unwrap();
            assert_eq!(drift, want, "edge values come from tokens: {template}");
        }

        for (text, want) in [
            ("plain é \u{301}", "'plain é \u{301}'"),
            ("it's", "\"it's\""),
            ("it's \"x\"", "'it\\'s \"x\"'"),
            ("\"x\"", "'\"x\"'"),
            ("a\\b\t\0\x1b\x7f\u{a0}", r"'a\\b\t\x00\x1b\x7f\xa0'"),
            ("\u{200b}\u{f0a0}\u{f0001}", r"'\u200b\uf0a0\U000f0001'"),
        ] {
            assert_eq!(repr(text).unwrap(), want, "quoted as Python does: {text:?}");
        }

        let vendor = shipped();
        let prepare = "usr/lib/ostree/prepare-root.conf";
        #[rustfmt::skip]
        let entries = [
            ("cockpit.template", "usr/share/mios/theme/templates/cockpit.conf.tmpl"),
            ("cockpit.target", "etc/cockpit/cockpit.conf"),
            ("cockpit.section", "cockpit"),
            ("ipa-enroll.target", "etc/mios/ipa-enroll.env"),
            ("prepare-root.kind", "mode-select"),
            ("prepare-root.target", prepare),
            ("prepare-root.mode_key", "security.composefs_mode"),
            ("wslconfig.apply.target.windows", "%USERPROFILE%/.wslconfig"),
        ];
        for (key, want) in entries {
            let got = text_of(&vendor, &format!("dotfiles.registry.{key}"));
            assert_eq!(got, Some(want), "shipped registry: {key}");
        }
        let committed = read(&repository().join(prepare)).unwrap();
        let yes = committed.replace("enabled = verity", "enabled = yes");
        let modes: Vec<_> = table(&vendor, "dotfiles.registry.prepare-root.modes")
            .map(|(mode, body)| (mode.as_str(), body.as_str().unwrap()))
            .collect();
        // off has no body: it projects nothing.
        let want = [("verity", committed.as_str()), ("yes", yes.as_str())];
        assert_eq!(modes, want, "shipped registry: prepare-root mode bodies");

        // The unit generator can write ipa-enroll.env too: the sync plan must not ask it to.
        let plan: Vec<_> = strings(&vendor, "generation.sync.unit_projections").collect();
        assert!(!plan.is_empty(), "no second writer: unit_projections");
        assert!(!plan.contains(&"ipa-enroll"), "no second writer: {plan:?}");
        let step = "s = [{ calls = [{ args = [\"ipa-enroll\", \"x\"] }] }]";
        for (label, settings, want) in [
            ("shipped args", &vendor, false),
            ("such a step is found", &step.parse().unwrap(), true),
        ] {
            let got = args_start_with(settings, "ipa-enroll");
            assert_eq!(got, want, "no second writer: {label}");
        }

        let (mut sections, mut rows) = (Vec::new(), BTreeMap::new());
        let wslconfig = read(&repository().join("usr/share/mios/wsl/wslconfig")).unwrap();
        for line in wslconfig.lines().filter(|line| !line.starts_with('#')) {
            if let Some(name) = line.strip_prefix('[') {
                sections.push(name.trim_end_matches(']'));
            } else if let Some((key, value)) = line.split_once('=') {
                rows.insert(format!("{}.{key}", sections.last().unwrap()), value);
            }
        }
        let want = ["wsl2", "general", "experimental"];
        assert_eq!(sections, want, "wslconfig: sections");
        for (key, want) in [
            ("general.instanceIdleTimeout", Some("-1")),
            ("wsl2.networkingMode", Some("NAT")),
            ("wsl2.firewall", Some("true")),
            ("experimental.networkingMode", None),
        ] {
            assert_eq!(rows.get(key).copied(), want, "wslconfig: {key}");
        }
        let path = rows["general.distributionInstallPath"];
        assert_ne!(path, "", "wslconfig: distributionInstallPath");
        let loopback = rows.contains_key("experimental.hostAddressLoopback");
        assert!(loopback, "wslconfig: hostAddressLoopback");

        let bound = |end: usize| at(&vendor, "accounts.people.uids")?.get(end)?.as_integer();
        let (first, last) = (bound(0).unwrap(), bound(1).unwrap());
        let apps = at(&vendor, "security.fapolicyd_apps").unwrap();
        let rules = |users: String| -> Vec<String> {
            let mut settings = vendor.clone();
            let table = settings.as_table_mut().unwrap();
            table.insert("users".into(), users.parse().unwrap());
            let tool = Render::new(repository(), settings).unwrap();
            let rules = tool.home_app_rules().unwrap();
            rules.lines().map(Into::into).collect()
        };
        // Without people only the owner's rules are left, one for each folder.
        let owner = rules(String::new());
        let folders = strings(apps, "folders").count();
        assert_eq!(owner.len(), folders, "home apps: owner only");
        let owned = owner.iter().all(|rule| rule.contains(" uid=1000 "));
        assert!(owned, "home apps: owner only: {owner:?}");
        for (label, uid, entry, runs) in [
            ("first uid", first, "os = [\"linux\"]", true),
            ("last uid", last, "os = [\"linux\"]", true),
            (
                "disabled",
                first + 1,
                "os = [\"linux\"]\nenabled = false",
                false,
            ),
            ("no linux", last, "os = []", false),
        ] {
            // The second person must never show up in the first one's rules.
            let other = first + 2;
            let all = rules(format!(
                "[ann]\nuid = {uid}\n{entry}\n[bob]\nuid = {other}\nos = [\"linux\"]"
            ));
            let of = |uid: i64| -> Vec<&String> {
                let start = format!("allow perm=execute uid={uid} : path=");
                all.iter().filter(|rule| rule.starts_with(&start)).collect()
            };
            let same = owner.iter().collect::<Vec<_>>();
            assert_eq!(of(1000), same, "home apps: {label}: owner");
            let folders = if runs { owner.len() } else { 0 };
            assert_eq!(of(uid).len(), folders, "home apps: {label}: ann");
            let count = 2 * owner.len() + folders;
            assert_eq!(all.len(), count, "home apps: {label}: all");
            for (uid, name) in [(uid, "ann"), (other, "bob")] {
                for rule in of(uid) {
                    let globs = rule.split_once(" : path=").unwrap().1;
                    assert!(
                        globs.split(',').all(|glob| strings(apps, "homes")
                            .any(|home| glob.starts_with(&format!("glob:{home}/{name}/")))),
                        "home apps: {label}: {rule}"
                    );
                }
            }
        }
    }

    /// The program in a process of its own, started by `program`.
    #[test]
    #[ignore = "another test starts it"]
    fn child() {
        let line = env::var("MIOS_TEST_ARGS").unwrap();
        let args: Vec<String> = line.lines().map(str::to_owned).collect();
        std::process::exit(main(&args));
    }

    /// The exit status, stdout and stderr of the program on the tree at `root`, with vendor settings only.
    fn program(root: &Path, more: &[(&str, &str)], args: &[&str]) -> (i32, String, String) {
        let done = std::process::Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", "--test-threads=2"])
            .arg("port::mios_dotfiles_render::tests::child")
            .current_dir(root)
            .env_clear()
            .envs(["MIOS_THEME_ROOT", "MIOS_TOML_ROOT", "HOME"].map(|name| (name, root)))
            .env("MIOS_VENDOR_TOML", root.join(SETTINGS))
            .env("MIOS_VENDOR_TOML_D", root.join("usr/lib/mios/mios.d"))
            .envs(
                [
                    "MIOS_HOST_TOML",
                    "MIOS_HOST_TOML_D",
                    "MIOS_USER_TOML",
                    "MIOS_USER_TOML_D",
                    "MIOS_BOOTSTRAP_ROOT",
                    "MIOS_GEN",
                ]
                .map(|name| (name, root.join("missing"))),
            )
            .envs(more.iter().copied())
            .env("MIOS_TEST_ARGS", args.join("\n"))
            .output()
            .unwrap();
        let [out, said] = [done.stdout, done.stderr].map(|text| String::from_utf8(text).unwrap());
        let (_, out) = out.split_once("running 1 test\n").unwrap();
        (done.status.code().unwrap(), out.into(), said)
    }

    /// The committed settings with what their surfaces read and write, in a tree a test may change.
    fn scratch() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let mut files: BTreeSet<String> =
            [SETTINGS, "usr/share/mios/reference/alias-derivation.tsv"]
                .map(str::to_owned)
                .into();
        for surface in surfaces(&shipped()).unwrap() {
            let art = if is_merge(&surface.kind) {
                [surface.base, surface.expected]
            } else {
                [surface.template.clone(), surface.target]
            };
            files.extend(art.into_iter().chain([surface.template]));
        }
        for file in files {
            let to = dir.path().join(&file);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(repository().join(&file), to).unwrap();
        }
        dir
    }

    /// A tree with the one surface `s`, for the whole program.
    fn small_tree(more: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for made in ["out", "usr/share/mios"] {
            fs::create_dir_all(dir.path().join(made)).unwrap();
        }
        let settings = format!("[theme]\nopacity = 50\nacrylic = true\n{}", surface(more));
        fs::write(dir.path().join(SETTINGS), settings).unwrap();
        fs::write(dir.path().join("t"), "x\n").unwrap();
        dir
    }

    /// What it shows, edits (file, from, to; an empty `from` removes the file), arguments, status, a part of
    /// stderr, whole files after it (None: absent).
    type Step<'a> = (
        &'a str,
        &'a [(&'a str, &'a str, &'a str)],
        &'a [&'a str],
        i32,
        &'a str,
        &'a [(&'a str, Option<&'a str>)],
    );

    #[test]
    fn the_program_reports_drift_and_writes_only_where_it_may() {
        let help = "usage: mios-dotfiles-render [--help] [--version] [args...]\n\nGlobal runtime theme + dotfiles projection: render/check/capture/apply theme+dotfile surfaces from the mios.toml SSOT.\n";
        let usage = "usage: mios-dotfiles-render <render|check|capture|apply|diff> [surface...]\n  render [names]   write build-tree artifacts from templates (default: all registered)\n                   [--out PATH] one surface to PATH; [--mode M] force a mode-select mode\n  check  [names]   diff committed artifact vs SSOT projection (drift-gate; exit 1 on drift)\n  capture <names|all>  templatize existing artifact(s), self-verifying the round-trip\n  apply  [names] [--dry-run]  write rendered surface(s) to LIVE HOME (backs up existing)\n  diff   [names]   show what `apply` WOULD write to live HOME (writes nothing)\n";
        let unknown = "[mios-dotfiles-render] unknown command 'bogus'\n";
        let nothing =
            "[mios-dotfiles-render] FATAL: 'zz-no-such-*' selects no registered surface\n";
        for (label, args, code, out, said) in [
            ("usage", &[][..], 2, "", usage),
            ("help", &["--help"], 0, help, ""),
            ("unknown-command", &["bogus"], 2, "", unknown),
            ("glob", &["check", "zz-no-such-*"], 2, "", nothing),
        ] {
            let got = program(&repository(), &[], args);
            assert_eq!(got, (code, out.into(), said.into()), "{label}");
        }

        // A HOME may be absent, but no link may leave it. The last four links name nothing that exists.
        #[rustfmt::skip]
        let homes = [
            ("no HOME yet", "", "", None),
            ("a link out of HOME", "home/in", "ROOT/out", Some("out/s")),
            ("a link to nothing into HOME", "home/in", "real/later", None),
            ("a link to nothing into HOME by ..", "home/in", "../home/real", None),
            ("a link to itself", "home/in", "in", None),
            ("a link to nothing out of HOME", "home/in", "ROOT/gone", Some("gone/s")),
            ("a link to nothing out of HOME by ..", "home/in", "../gone", Some("gone/s")),
            ("HOME is a link to nothing", "home", "ROOT/later", None),
        ];
        for (label, link, to, leaves) in homes {
            let dir = small_tree("apply.target.linux = \"~/in/s\"\n");
            let root = dir.path().canonicalize().unwrap();
            let shown = root.display().to_string();
            if !link.is_empty() {
                let link = root.join(link);
                fs::create_dir_all(link.parent().unwrap()).unwrap();
                symlink(to.replace("ROOT", &shown), link).unwrap();
            }
            let home = format!("{shown}/home");
            let got = program(&root, &[("HOME", &home)], &["diff", "s"]);
            let want = match leaves {
                None => (0, format!("[{NAME}] diff s: WOULD-write {home}/in/s [create]\n"), String::new()),
                Some(at) => (2, String::new(), format!(
                    "[{NAME}] diff s: REFUSED -- {home}/in/s: resolves outside HOME via a symlink ({shown}/{at})\n"
                )),
            };
            assert_eq!(got, want, "{label}");
        }

        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let (home, outside) = (top.join("home"), top.join("outside"));
        for made in [&home, &outside, &top.join("usr/share/mios")] {
            fs::create_dir_all(made).unwrap();
        }
        fs::write(outside.join("f"), "keep").unwrap();
        symlink(outside.join("f"), home.join("link")).unwrap();
        symlink(&outside, home.join("dir")).unwrap();
        let stamp = Regex::new(r"\d{8}T\d{6}Z").unwrap();
        let run = |verb: &str, target: &str, text: &str| {
            fs::write(top.join("t"), text).unwrap();
            let settings = format!(
                "[theme]\nopacity = 50\nacrylic = true\npadding = \"8, 4\"\nscrollbar_state = \"hidden\"\n\
                 edge.enforce = true\n[colors]\nbg = \"#101010\"\n{}",
                surface(&format!("apply.target.linux = '{target}'"))
            );
            fs::write(top.join(SETTINGS), settings).unwrap();
            let (code, out, said) = program(&top, &[("HOME", home.to_str().unwrap())], &[verb]);
            let [out, said] = [out, said].map(|text| {
                let text = text.replace(top.to_str().unwrap(), "");
                let text = text.replace("[mios-dotfiles-render] ", "");
                stamp.replace(&text, "STAMP").into_owned()
            });
            (code, out, said)
        };
        #[rustfmt::skip]
        let applied = [
            ("diff", "~/.cfg/a", "one", "diff s: WOULD-write /home/.cfg/a [create]\n"),
            ("apply", "$HOME/.cfg/a", "one", "apply s: wrote /home/.cfg/a\n"),
            ("apply", "${HOME}/.cfg/a", "one", "apply s: up-to-date (/home/.cfg/a)\n"),
            ("diff", "~/.cfg/a", "two", "diff s: WOULD-write /home/.cfg/a [update (existing backed up first)]\n"),
            ("apply", "~/.cfg/a", "two",
                "apply s: backed up existing -> /home/.cfg/a.mios-bak.STAMP\napply s: wrote /home/.cfg/a\n"),
        ];
        for (verb, target, text, want) in applied {
            let got = run(verb, target, text);
            assert_eq!(
                got,
                (0, want.into(), String::new()),
                "{verb} {target} {text}"
            );
        }
        #[rustfmt::skip]
        let refused = [
            ("~/link", "/home/link: destination is a symlink -- refusing (never written through)"),
            ("~/dir/f", "/home/dir/f: resolves outside HOME via a symlink (/outside/f)"),
            ("/etc/x", "/etc/x: resolves outside HOME (/etc/x)"),
            ("~/../outside/f", "/outside/f: resolves outside HOME (/outside/f)"),
            ("$NOPE/x", "did not expand"),
            ("~bob/x", "did not expand"),
        ];
        for (target, why) in refused {
            for verb in ["diff", "apply"] {
                let (code, out, said) = run(verb, target, "pwn");
                assert_eq!((code, out.as_str()), (2, ""), "{verb} {target}");
                let start = format!("{verb} s: REFUSED -- ");
                assert!(
                    said.starts_with(&start) && said.contains(why),
                    "{verb} {target}: {said}"
                );
            }
        }
        let mut kept = fs::read_dir(home.join(".cfg")).unwrap().flatten();
        let kept = kept.find(|file| file.file_name() != "a").unwrap();
        for (label, file, want) in [
            ("outside HOME", outside.join("f"), "keep"),
            ("applied", home.join(".cfg/a"), "two"),
            ("backup", kept.path(), "one"),
        ] {
            assert_eq!(read(&file).unwrap(), want, "after apply: {label}");
        }

        let dir = small_tree("");
        fs::write(dir.path().join("t"), "C:\\x\n").unwrap();
        fs::write(dir.path().join("out/s"), "it's\n").unwrap();
        let (code, _, said) = program(dir.path(), &[], &["check", "s"]);
        let want = r#"    s: out/s drifted from SSOT projection (line 1: committed="it's" projected='C:\\x')"#;
        let line = said.lines().next().unwrap();
        assert_eq!((code, line), (1, want), "a drift report quotes both lines");

        let ipa_file = "etc/mios/ipa-enroll.env";
        let ipa = read(&repository().join(ipa_file)).unwrap();
        let lab = swap(
            &ipa,
            "MIOS_IPA_REALM=\"MIOS.INTERNAL\"\n",
            "MIOS_IPA_REALM=\"LAB.EXAMPLE\"\n",
        );
        let lab = swap(
            &lab,
            "MIOS_IPA_ENABLED=\"false\"\n",
            "MIOS_IPA_ENABLED=\"true\"\n",
        );
        let verity = read(&repository().join("usr/lib/ostree/prepare-root.conf")).unwrap();
        let yes = swap(&verity, "enabled = verity", "enabled = yes");
        let wsl_file = "usr/share/mios/wsl/wslconfig";
        let wsl = read(&repository().join(wsl_file)).unwrap();
        let mirrored = swap(
            &wsl,
            "\nnetworkingMode=NAT\n",
            "\nnetworkingMode=mirrored\n",
        );
        let encrypted = "[cockpit]\nallow_unencrypted = false\n";
        let plain = "[cockpit]\nallow_unencrypted = true\n";
        let orphan = "ORPHAN TEMPLATE usr/share/mios/theme/templates/wslconfig.tmpl:";
        #[rustfmt::skip]
        let trees: [(&str, &[Step]); 4] = [
            ("cockpit", &[
                ("committed file", &[], &["check", "cockpit"], 0, "", &[]),
                ("login_to changed", &[(SETTINGS, "\nlogin_to = false\n", "\nlogin_to = true\n")],
                    &["check", "cockpit"], 1, "drift", &[]),
                ("allow_unencrypted changed", &[
                    (SETTINGS, "\nlogin_to = true\n", "\nlogin_to = false\n"),
                    (SETTINGS, plain, encrypted),
                ], &["check", "cockpit"], 1, "drift", &[]),
            ]),
            ("ipa-enroll", &[
                ("committed file", &[], &["check", "ipa-enroll"], 0, "", &[]),
                ("missing file", &[(ipa_file, "", "")], &["check", "ipa-enroll"], 1, "", &[]),
                ("render", &[], &["render", "ipa-enroll"], 0, "", &[(ipa_file, Some(&ipa))]),
                ("hand edit", &[(ipa_file, "\"admin\"", "\"root\"")], &["check", "ipa-enroll"], 1, "", &[]),
                ("settings edit makes the file stale", &[
                    (ipa_file, "\"root\"", "\"admin\""),
                    (SETTINGS, "realm = \"MIOS.INTERNAL\"", "realm = \"LAB.EXAMPLE\""),
                ], &["check", "ipa-enroll"], 1, "", &[(ipa_file, Some(&ipa))]),
                ("settings edit", &[(SETTINGS, "[identity.ipa]\nenabled = false", "[identity.ipa]\nenabled = true")],
                    &["render", "ipa-enroll"], 0, "", &[(ipa_file, Some(&lab))]),
                ("settings edit, rendered", &[], &["check", "ipa-enroll"], 0, "", &[]),
            ]),
            ("prepare-root", &[
                ("committed file", &[], &["check", "prepare-root"], 0, "", &[]),
                ("the mode off writes nothing",
                    &[(SETTINGS, "\ncomposefs_mode = \"verity\"", "\ncomposefs_mode = \"off\"")],
                    &["render", "prepare-root", "--out", "o"], 0, "", &[("o", None)]),
                ("--mode verity", &[], &["render", "prepare-root", "--mode", "verity", "--out", "o"], 0, "",
                    &[("o", Some(&verity))]),
                ("--mode yes", &[], &["render", "prepare-root", "--mode", "yes", "--out", "o"], 0, "",
                    &[("o", Some(&yes))]),
                ("no mode_key", &[(SETTINGS, "mode_key = \"security.composefs_mode\"\n", "")],
                    &["check"], 3, "mode-select", &[]),
            ]),
            ("wslconfig", &[
                ("check of the committed file", &[], &["check", "wslconfig"], 0, "", &[]),
                ("diff of the committed file", &[], &["diff", "wslconfig"], 0, "", &[]),
                ("a misplaced key is drift", &[
                    (wsl_file, "networkingMode=NAT\n", ""),
                    (wsl_file, "[experimental]\n", "[experimental]\nnetworkingMode=NAT\n"),
                ], &["check", "wslconfig"], 1, "wslconfig", &[]),
                ("the key put back", &[
                    (wsl_file, "[experimental]\nnetworkingMode=NAT\n", "[experimental]\n"),
                    (wsl_file, "[wsl2]\n", "[wsl2]\nnetworkingMode=NAT\n"),
                ], &["check", "wslconfig"], 0, "", &[(wsl_file, Some(&wsl))]),
                ("render follows mios.toml",
                    &[(SETTINGS, "networking_mode      = \"NAT\"", "networking_mode      = \"mirrored\"")],
                    &["render", "wslconfig"], 0, "", &[(wsl_file, Some(&mirrored))]),
                ("a template without a surface", &[(SETTINGS,
                    "template = \"usr/share/mios/theme/templates/wslconfig.tmpl\"",
                    "template = \"usr/share/mios/theme/templates/btop-mios.theme.tmpl\"",
                )], &["check"], 1, orphan, &[]),
            ]),
        ];
        for (tree, steps) in trees {
            let dir = scratch();
            for (label, edits, args, code, part, files) in steps {
                for (file, from, to) in *edits {
                    let file = dir.path().join(file);
                    if from.is_empty() {
                        fs::remove_file(file).unwrap();
                    } else {
                        fs::write(&file, swap(&read(&file).unwrap(), from, to)).unwrap();
                    }
                }
                let (got, _, said) = program(dir.path(), &[], args);
                assert_eq!(got, *code, "{tree}: {label}: {said}");
                assert!(said.contains(part), "{tree}: {label}: {said}");
                for (file, want) in *files {
                    let got = fs::read_to_string(dir.path().join(file)).ok();
                    assert_eq!(got.as_deref(), *want, "{tree}: {label}: {file}");
                }
            }
        }

        let dir = scratch();
        let run = |args: &[&str]| program(dir.path(), &[], args);
        for (args, want) in [
            (&["render"][..], 0),
            (&["check"], 0),
            (&["capture", "no-such-surface"], 2),
            (&["render", "zz*"], 2),
        ] {
            assert_eq!(run(args).0, want, "all surfaces: {args:?}");
        }
        // A colour that two names share is captured as the first of them: `cursor`, not `warning`.
        let file = dir.path().join("etc/btop/themes/mios.theme");
        let template = "usr/share/mios/theme/templates/btop-mios.theme.tmpl";
        let committed = read(&repository().join(template)).unwrap();
        let capture = || {
            let (code, _, said) = run(&["capture", "btop"]);
            assert_eq!((code, said.as_str()), (0, ""), "capture btop");
            read(&dir.path().join(template)).unwrap()
        };
        let got = capture();
        let want = committed.replace("@MIOS:warning@", "@MIOS:cursor@");
        assert_eq!(got, want, "capture btop: template");
        assert_eq!(
            format!("{:x}", Sha256::digest(&got)),
            "0530a11b630ce60464e087975ed7478f59117534be530b885ea028062f73fd6b",
            "capture btop: recorded template"
        );
        let rendered = read(&file).unwrap();
        let settings = shipped();
        for (token, twins) in [
            ("bg", &["ansi_0_black"][..]),
            ("fg", &["ansi_7_white"]),
            ("accent", &["info", "ansi_4_blue"]),
            ("cursor", &["warning", "ansi_3_yellow"]),
            ("success", &["ansi_2_green"]),
            ("error", &["ansi_1_red"]),
            ("muted", &["ansi_8_bright_black"]),
            ("subtle", &["ansi_6_cyan"]),
            ("earth", &["ansi_5_magenta"]),
            ("silver", &["ansi_14_bright_cyan"]),
        ] {
            let colour = |name| text_of(&settings, &format!("colors.{name}")).unwrap();
            for twin in twins {
                let (one, two) = (colour(token), colour(twin));
                assert_eq!(one, two, "{token} and {twin} share a colour");
            }
            fs::write(&file, colour(token)).unwrap();
            let want = format!("@MIOS:{token}@");
            assert_eq!(capture(), want, "capture btop: {token} before {twins:?}");
        }
        fs::write(dir.path().join(template), committed).unwrap();
        fs::write(&file, rendered + "\n# hand edit\n").unwrap();
        let (code, _, said) = run(&["check", "btop"]);
        assert_eq!(code, 1, "hand edit is drift: {said}");
        let want = "drifted from SSOT projection";
        assert!(said.contains(want), "hand edit is drift: {said}");

        // A render depends on the settings only, not on zone, language, session or day.
        let rows = at(&settings, "determinism.matrix").unwrap();
        let rows = rows.as_array().unwrap();
        assert!(rows.len() >= 3, "matrix is varied");
        for key in ["tz", "lang"] {
            let set: BTreeSet<_> = rows.iter().map(|row| text_of(row, key).unwrap()).collect();
            assert!(set.len() > 1, "matrix is varied: {key}");
        }
        // What a session usually sets and a surface must not read.
        #[rustfmt::skip]
        let session = ["USER", "LOGNAME", "USERNAME", "HOSTNAME", "SHELL", "EDITOR", "VISUAL", "PAGER",
            "BROWSER", "TERM", "COLORTERM", "NO_COLOR", "COLUMNS", "LINES", "LANGUAGE", "DISPLAY",
            "WAYLAND_DISPLAY", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR", "XDG_CURRENT_DESKTOP", "SOURCE_DATE_EPOCH"];
        for name in session {
            let own = strings(&settings, "determinism.env_allowed_prefixes")
                .any(|prefix| name.starts_with(prefix));
            let own = own || strings(&settings, "determinism.env_allowed_names").any(|n| n == name);
            assert!(!own, "{name} is an input of the renderer");
        }

        let surfaces = surfaces(&settings).unwrap();
        let (mut sources, mut files) = (vec![settings.to_string()], BTreeSet::new());
        for surface in &surfaces {
            sources.push(read(&repository().join(&surface.template)).unwrap());
            files.insert(if is_merge(&surface.kind) {
                surface.expected.clone()
            } else {
                surface.target.clone()
            });
        }
        // Every file rendered from nothing, by path. One surface is its own template and stays.
        let render = |row: &Value, more: &[(&str, &str)]| {
            let dir = scratch();
            for file in &files {
                if surfaces.iter().all(|surface| surface.template != *file) {
                    fs::remove_file(dir.path().join(file)).unwrap();
                }
            }
            let lang = text_of(row, "lang").unwrap();
            let zone = [
                ("TZ", text_of(row, "tz").unwrap()),
                ("LANG", lang),
                ("LC_ALL", lang),
            ];
            let (code, out, said) = program(dir.path(), &[&zone, more].concat(), &["render"]);
            assert_eq!(code, 0, "{row}: {said}");
            let rendered: BTreeSet<String> = out
                .lines()
                .filter_map(|line| Some(line.split_once("] rendered ")?.1.split_once(" -> ")?.1))
                .map(str::to_owned)
                .collect();
            assert_eq!(rendered, files, "{row}: the registered files are rendered");
            let tree: BTreeMap<String, String> = files
                .iter()
                .map(|file| (file.clone(), read(&dir.path().join(file)).unwrap()))
                .collect();
            tree
        };
        let days = || {
            [-12, 0, 14]
                .map(|hours| (chrono::Utc::now() + chrono::TimeDelta::hours(hours)).date_naive())
        };
        let before = days();
        let first = render(&rows[0], &[]);
        let days: BTreeSet<_> = before.into_iter().chain(days()).collect();
        let empty = first.values().all(String::is_empty);
        assert!(!empty, "some rendered file has text");

        let session = session.map(|name| (name, "/ambient"));
        let mut again = vec![
            ("twice in one environment", &rows[0], &[][..]),
            ("session environment", &rows[0], &session),
        ];
        let others = rows[1..].iter();
        again.extend(others.map(|row| ("other zone or language", row, &[][..])));
        for (label, row, more) in again {
            let tree = render(row, more);
            let differ: Vec<_> = files.iter().filter(|f| first[*f] != tree[*f]).collect();
            assert_eq!(differ, [""; 0], "{label}: {row}");
        }

        for day in days {
            for form in ["%Y-%m-%d", "%Y%m%d", "%Y/%m/%d", "%d %b %Y", "%b %d %Y"] {
                let form = day.format(form).to_string();
                if sources.iter().any(|source| source.contains(&form)) {
                    continue;
                }
                let dated: Vec<_> = files.iter().filter(|f| first[*f].contains(&form)).collect();
                assert_eq!(dated, [""; 0], "carries the render date {form}");
            }
        }
    }
}
