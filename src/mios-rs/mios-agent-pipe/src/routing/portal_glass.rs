// AI-hint: The Portal's one glass and style for every page: configured style tokens, colour roles and the shared stylesheet.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py, usr/lib/mios/ts/portal/styles.ts, src/mios-rs/mios-agent-pipe/src/routing/portal_home.rs
use std::{f64::consts::PI, io::BufRead, path::Path, sync::Arc};

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::portal_home;
use crate::{
    app::{App, Part},
    kernel::config::{self, TierDirs},
    py,
};

/// A key's unit suffix, its CSS unit and the largest value it may take (styles.ts STYLE_UNITS).
const UNITS: [(&str, &str, f64); 7] = [
    ("_px", "px", 4096.0),
    ("_rem", "rem", 256.0),
    ("_pct", "%", 100.0),
    ("_vw", "vw", 100.0),
    ("_dvh", "dvh", 100.0),
    ("_ch", "ch", 256.0),
    ("_ms", "ms", 10000.0),
];
const MAX_LIST: usize = 32;
/// How the bundle's first lines carry the [theme.portal_style] it was built from.
const SNAPSHOT: &str = "const MIOS_VENDOR_STYLE = ";

/// `mios_toml.PALETTE_DEFAULTS`.
const PALETTE: [(&str, &str); 28] = [
    ("bg", "#282262"),
    ("fg", "#E7DFD3"),
    ("accent", "#1A407F"),
    ("cursor", "#F35C15"),
    ("success", "#3E7765"),
    ("warning", "#F35C15"),
    ("error", "#DC271B"),
    ("info", "#1A407F"),
    ("muted", "#948E8E"),
    ("subtle", "#B7C9D7"),
    ("earth", "#734F39"),
    ("silver", "#E0E0E0"),
    ("ansi_0_black", "#282262"),
    ("ansi_1_red", "#DC271B"),
    ("ansi_2_green", "#3E7765"),
    ("ansi_3_yellow", "#F35C15"),
    ("ansi_4_blue", "#1A407F"),
    ("ansi_5_magenta", "#734F39"),
    ("ansi_6_cyan", "#B7C9D7"),
    ("ansi_7_white", "#E7DFD3"),
    ("ansi_8_bright_black", "#948E8E"),
    ("ansi_9_bright_red", "#FF6B5C"),
    ("ansi_10_bright_green", "#5FAA8E"),
    ("ansi_11_bright_yellow", "#FF8540"),
    ("ansi_12_bright_blue", "#3D6BA8"),
    ("ansi_13_bright_magenta", "#9D7660"),
    ("ansi_14_bright_cyan", "#E0E0E0"),
    ("ansi_15_bright_white", "#FFFFFF"),
];

/// `mios_toml.colors(merged)`: the [colors] palette as text over its defaults.
/// Without `merged` it comes from the layered configuration.
pub fn colors(app: &App, merged: Option<&Value>) -> Map<String, Value> {
    let own = match merged {
        Some(merged) => config::section(merged, "colors"),
        None => config::section(&config::merged(app), "colors"),
    };
    PALETTE
        .iter()
        .map(|(role, default)| {
            let value = own.get(role).map_or_else(|| default.to_string(), py::str);
            (role.to_string(), value.into())
        })
        .collect()
}

/// The shipped colour of a [colors] role.
pub(super) fn default_color(role: &str) -> &'static str {
    let found = PALETTE.iter().find(|(name, _)| *name == role);
    found.map_or("", |(_, color)| color)
}

/// `#` and `digits` hexadecimal digits.
pub(super) fn is_hex(text: &str, digits: std::ops::RangeInclusive<usize>) -> bool {
    text.strip_prefix('#').is_some_and(|hex| {
        digits.contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// The shipped configuration alone: the vendor file and its drop-ins, without the host's and the person's.
pub(super) fn vendor(app: &App) -> Value {
    if let Some(test) = app.test_toml() {
        return test.clone();
    }
    let tiers = TierDirs::of(app);
    let only_vendor = TierDirs {
        user: tiers.vendor.clone(),
        user_d: tiers.vendor_d.clone(),
        ..tiers
    };
    config::merge_layers(only_vendor.own())
}

// ---- style tokens ------------------------------------------------------------------------------

/// A number as JavaScript prints it in a template: 2 not 2.0, 0 not -0.
fn js_num(n: f64) -> String {
    if n == 0.0 {
        "0".into()
    } else if n.fract() == 0.0 && n.abs() < 1e21 {
        format!("{n:.0}")
    } else {
        py::str(&n.into())
    }
}

/// JavaScript's Math.round.
fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|n| n.is_finite()),
        _ => None,
    }
}

/// The key without its unit suffix, the suffix, the CSS unit and the largest value; without a suffix a plain number up to 16.
fn unit(key: &str) -> (&str, &str, &str, f64) {
    UNITS
        .iter()
        .find_map(|(suffix, unit, high)| Some((key.strip_suffix(suffix)?, *suffix, *unit, *high)))
        .unwrap_or((key, "", "", 16.0))
}

/// A lower-case name of at most 41 characters.
fn is_name(key: &str) -> bool {
    key.len() <= 41
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_text(text: &str) -> bool {
    (1..=160).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ,.'\"%()+-/".contains(&b))
}

/// One token as (custom property, value), or None for a key or value the page does not take.
fn style_var(key: &str, value: &Value) -> Option<(String, String)> {
    if !is_name(key) {
        return None;
    }
    let (stem, suffix, unit, high) = unit(key);
    let value = match value {
        Value::String(text) => (suffix.is_empty() && is_text(text)).then(|| text.clone())?,
        _ => {
            let n = number(value).filter(|n| (0.0..=high).contains(n))?;
            js_num(n) + unit
        }
    };
    Some((format!("--mh-{}", stem.replace('_', "-")), value))
}

/// A token's (key, value) pairs: a list is one key per item, `sp_px` giving `sp_1_px`, `sp_2_px`, ...
fn items<'a>(key: &str, value: &'a Value) -> Vec<(String, &'a Value)> {
    let Value::Array(rows) = value else {
        return vec![(key.to_owned(), value)];
    };
    let (stem, suffix, ..) = unit(key);
    let rows = rows.iter().enumerate();
    rows.map(|(i, row)| (format!("{stem}_{}{suffix}", i + 1), row))
        .collect()
}

/// Every token as custom-property declarations, in the table's order.
fn style_vars(style: &Value) -> String {
    let tokens = style.as_object().into_iter().flatten();
    tokens
        .flat_map(|(key, value)| items(key, value))
        .filter_map(|(key, value)| style_var(&key, value))
        .map(|(name, value)| format!("{name}:{value};"))
        .collect()
}

/// Whether the page takes `value` for `key`, and it has the type of `like`.
fn valid(key: &str, value: &Value, like: &Value) -> bool {
    match (value, like) {
        (Value::Array(rows), Value::Array(_)) => {
            (1..=MAX_LIST).contains(&rows.len())
                && items(key, value)
                    .iter()
                    .all(|(key, value)| style_var(key, value).is_some())
        }
        (Value::String(_), Value::String(_)) | (Value::Number(_), Value::Number(_)) => {
            style_var(key, value).is_some()
        }
        _ => false,
    }
}

/// The [theme.portal_style] the bundle was built from; {} when the bundle or the line is missing or unreadable.
fn vendor_snapshot(bundle: &Path) -> Map<String, Value> {
    let read = || -> Result<Value, std::io::Error> {
        let file = std::io::BufReader::new(std::fs::File::open(bundle)?);
        for line in file.lines().take(8) {
            let line = line?;
            let table = line
                .strip_prefix(SNAPSHOT)
                .and_then(|rest| rest.trim_end().strip_suffix(';'));
            if let Some(table) = table {
                return Ok(serde_json::from_str(table)?);
            }
        }
        Ok(Value::Null)
    };
    match read() {
        Ok(Value::Object(table)) => table,
        Ok(_) => Map::new(),
        Err(e) => {
            crate::warning!(
                "portal: no build-time style snapshot in {}: {e}",
                bundle.display()
            );
            Map::new()
        }
    }
}

/// The shipped style with every key the installed file lacks, or holds in a form the page cannot take, filled from
/// the build's snapshot, in its order, then the file's own extra keys; and the names of the keys filled.
fn fill(live: &Value, snapshot: Map<String, Value>) -> (Map<String, Value>, Vec<String>) {
    let mut own: Map<String, Value> = live
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| valid(key, value, value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let mut style = Map::new();
    let mut missing = Vec::new();
    for (key, built) in snapshot {
        let value = own.shift_remove(&key).unwrap_or_else(|| {
            missing.push(key.clone());
            built
        });
        style.insert(key, value);
    }
    style.extend(own);
    (style, missing)
}

struct VendorStyle {
    style: Map<String, Value>,
    health: Option<Value>,
}

impl Part for VendorStyle {
    fn build(app: &App) -> Self {
        let live = config::section(&vendor(app), "theme.portal_style");
        let (style, missing) = fill(&live, vendor_snapshot(&portal_home::bundle(app)));
        let health = (!missing.is_empty()).then(|| {
            let file = TierDirs::of(app).vendor.display().to_string();
            crate::warning!(
                "portal: {file} lacks [theme.portal_style] keys {} (older than this Portal); using the build-time values",
                missing.join(", ")
            );
            json!({"file": file, "missing": missing})
        });
        VendorStyle { style, health }
    }
}

/// `{file, missing}` when the installed vendor mios.toml lacks style keys the Portal was built with.
pub fn style_health(app: &Arc<App>) -> Option<Value> {
    app.part::<VendorStyle>().health.clone()
}

/// [theme.portal_style] as an object: every vendor key in its order, the layered value where it is valid.
pub fn style_tokens(app: &Arc<App>, merged: &Value) -> Value {
    let given = config::section(merged, "theme.portal_style");
    let vendor = app.part::<VendorStyle>();
    let known = vendor
        .style
        .iter()
        .filter(|(key, like)| valid(key, like, like));
    known
        .map(|(key, like)| {
            let own = given.get(key).filter(|value| valid(key, value, like));
            (key.clone(), own.unwrap_or(like).clone())
        })
        .collect::<Map<_, _>>()
        .into()
}

// ---- the stylesheet ----------------------------------------------------------------------------

fn bounded(n: &Value, high: f64, fallback: i64) -> i64 {
    number(n)
        .filter(|n| (0.0..=high).contains(n))
        .map_or(fallback, |n| round(n) as i64)
}

/// `n` to four decimals, or `fallback` outside `low..=high`.
fn real(n: &Value, low: f64, high: f64, fallback: f64) -> f64 {
    number(n)
        .filter(|n| (low..=high).contains(n))
        .map_or(fallback, |n| round(n * 1e4) / 1e4)
}

/// A palette role at `alpha`, as a CSS colour; an unusable name is `fallback`.
fn pigment(name: &Value, alpha: f64, gain: f64, fallback: &str) -> String {
    let name = name.as_str().filter(|name| is_name(name));
    let name = name.map_or_else(|| fallback.to_owned(), |name| name.replace('_', "-"));
    let percent = round((real(&alpha.into(), 0.0, 16.0, 1.0) * gain).min(1.0) * 1e4) / 100.0;
    let color = if name == fallback {
        format!("var(--{name})")
    } else {
        format!("var(--{name},var(--{fallback}))")
    };
    format!(
        "color-mix(in srgb,{color} {}%,transparent)",
        js_num(percent)
    )
}

/// One glass theme's custom properties: frost, tint, specular streak, bevel ring and rim; `spread` is how far the rim
/// reaches along its side.
fn glass_look(look: &Value, edge_pass: &Value, edge_width: &Value, spread: &str) -> String {
    let gain = 1.0 + real(edge_pass, 0.0, 4.0, 0.0);
    let size = real(&look["bevel_size"], 0.0, 64.0, 0.0);
    let width = Some(real(edge_width, 0.0, 256.0, 0.0))
        .filter(|w| *w != 0.0)
        .unwrap_or(size);
    let spec = (real(&look["specular_angle"], 0.0, 360.0, 0.0) + 180.0) % 360.0;
    // The rim's radial lobe has its centre at the lighting angle, as on the desktop.
    let (light_x, light_y) = (spec * PI / 180.0).sin_cos();
    let rim_x = js_num(round(50.0 - 50.0 * light_x));
    let rim_y = js_num(round(50.0 + 50.0 * light_y));
    let thousandths = |v: f64| round(v * 1e3) / 1e3;
    let rim_depth = js_num(thousandths(width * 3.0));
    let rim_axes = if light_y.abs() >= light_x.abs() {
        format!("{spread} {rim_depth}px")
    } else {
        format!("{rim_depth}px {spread}")
    };
    let turn = real(&look["bevel_angle"], 0.0, 360.0, 0.0);
    let (turn_x, turn_y) = (turn * PI / 180.0).sin_cos();
    let dx = thousandths(-turn_x * (size / 4.0));
    let dy = thousandths(turn_y * (size / 4.0));
    let soft = js_num(thousandths(size / 2.0));
    let (bevel, fresnel, tint) = (&look["bevel"], &look["fresnel"], &look["tint"]);
    let strength = |key: &str| real(&look[key], 0.0, 4.0, 0.0);
    let lit = pigment(
        &bevel["name"],
        real(&bevel["alpha"], 0.0, 1.0, 1.0) * strength("bevel_strength"),
        gain,
        "fg",
    );
    let shade = pigment(&"bg".into(), strength("bevel_shadow"), gain, "bg");
    let rim = pigment(
        &fresnel["name"],
        real(&fresnel["alpha"], 0.0, 1.0, 1.0) * strength("fresnel_strength"),
        gain,
        "subtle",
    );
    let streak = pigment(&bevel["name"], strength("specular_strength"), gain, "fg");
    let tint = pigment(
        &tint["name"],
        real(&tint["alpha"], 0.0, 16.0, 1.0),
        1.0,
        "bg",
    );
    let frost = js_num(real(&look["frost"], 0.0, 256.0, 0.0));
    let filter = |key: &str| js_num(real(&look[key], 0.0, 4.0, 1.0));
    let (saturation, brightness, contrast) = (
        filter("saturation"),
        filter("brightness"),
        filter("contrast"),
    );
    let (spec, width) = (js_num(spec), js_num(width));
    let (lit_x, lit_y, shade_x, shade_y) = (js_num(dx), js_num(dy), js_num(-dx), js_num(-dy));
    format!(
        "--mh-g-filter:blur(calc({frost} * var(--mh-device-px,1px))) saturate({saturation}) \
         brightness({brightness}) contrast({contrast});--mh-g-tint:{tint};\
         --mh-g-spec:linear-gradient({spec}deg,{streak},transparent {width}px),\
         radial-gradient(ellipse {rim_axes} at {rim_x}% {rim_y}%,{rim},transparent);\
         --mh-g-edge:inset {lit_x}px {lit_y}px {soft}px {lit},\
         inset {shade_x}px {shade_y}px {soft}px {shade},inset 0 0 {width}px {rim}"
    )
}

/// The shared Portal stylesheet: styles.ts `glassCss(glass, style)`, character for character.
fn glass_css_of(glass: &Value, style: &Value) -> String {
    // The page's own glass first, then the style keys that stand in for it.
    let pick = |own: &str, stand_ins: [&str; 2]| {
        std::iter::once(&glass[own])
            .chain(stand_ins.map(|key| &style[key]))
            .find(|value| !value.is_null())
            .unwrap_or(&Value::Null)
    };
    let radius = bounded(pick("radius", ["radius_px", "rad_px"]), 4096.0, 20);
    let inset = bounded(pick("inset", ["inset_px", "inset_px"]), 24.0, 6);
    let fill = bounded(pick("fill", ["fill_opacity_pct", "fill_pct"]), 100.0, 22);
    let line = bounded(
        pick("outline", ["outline_opacity_pct", "outline_pct"]),
        100.0,
        14,
    );
    let page = bounded(&glass["page"], 100.0, 62);
    let dock = bounded(&glass["dock_height"], 128.0, 56);
    let margin = bounded(&glass["edge_margin"], 64.0, 8);
    // CSS's superellipse parameter is log2(p), not the desktop exponent p itself.
    let power = real(&glass["corner_power"], 2.0, 10.0, 2.0);
    let corner = js_num(round(power.log2() * 1e4) / 1e4);
    let tokens = style_vars(style);
    let mut css = format!(
        "\n:root{{color-scheme:dark;{tokens}--mh-rad:{radius}px;--mh-inset:{inset}px;--mh-fill:{fill}%;\
         --mh-outline:{line}%;--mh-page-alpha:{page}%;\n\
         --mh-dock-height:{dock}px;--mh-edge-margin:{margin}px;--mh-corner-k:{corner};"
    );
    css.push_str(SURFACES);
    let set = |theme: &str| Some(&glass[theme]).filter(|look| py::truthy(look));
    if let Some(dark) = set("dark") {
        // A style without the key has the sheet's own two thirds.
        let spread = if style.get("rim_spread_pct").is_some() {
            "var(--mh-rim-spread)"
        } else {
            "calc(100% * 2 / 3)"
        };
        let look = |look| glass_look(look, &glass["edge_pass"], &glass["edge_width"], spread);
        css.push_str(&format!(
            ":root{{{};\n\
             --mh-glass:var(--mh-g-spec),linear-gradient(var(--mh-g-tint),var(--mh-g-tint)),var(--mh-fill-tint)}}\n\
             :root[data-theme=light]{{{}}}\n",
            look(dark),
            look(set("light").unwrap_or(dark))
        ));
        css.push_str(FROST);
    }
    css.push_str(ACCESS_CSS);
    css
}

/// The colour roles, surfaces and shapes every page shares, all from the tokens before them.
const SURFACES: &str = r#"--mh-radius:var(--mh-rad);--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));
--c-page:var(--bg);--c-text:var(--fg);--c-tint:var(--panel);--c-link:color-mix(in srgb,var(--accent) var(--mh-link-mix),var(--fg));
--c-ok:var(--ok2,var(--ok));--c-bad:color-mix(in srgb,var(--bad) var(--mh-bad-mix),var(--fg));--c-warn:color-mix(in srgb,var(--warn) var(--mh-warn-mix),var(--fg));
--c-glow:color-mix(in srgb,var(--accent) var(--mh-glow-mix),transparent);--c-shade:color-mix(in srgb,var(--bg) var(--mh-shade-mix),transparent)}
:root[data-theme=light]{color-scheme:light;--c-page:var(--fg);--c-text:var(--bg);--c-tint:var(--c-page);--c-link:var(--panel);
--c-ok:color-mix(in srgb,var(--ok) var(--mh-light-ok-mix),var(--bg));--c-bad:color-mix(in srgb,var(--bad) var(--mh-light-bad-mix),var(--bg));--c-warn:color-mix(in srgb,var(--warn) var(--mh-light-warn-mix),var(--bg));
--c-glow:color-mix(in srgb,var(--info) var(--mh-light-glow-mix),transparent);--c-shade:color-mix(in srgb,var(--bg) var(--mh-light-shade-mix),transparent)}
@supports (color:oklch(from currentColor l c h)){:root[data-theme=light]{--c-page:oklch(from var(--fg) var(--mh-light-page) calc(c * var(--mh-light-page-chroma)) h);--c-tint:oklch(from var(--fg) var(--mh-light-tint) calc(c * var(--mh-light-tint-chroma)) h)}}
:root{--mh-fill-tint:color-mix(in srgb,var(--c-tint) var(--mh-fill),transparent);--mh-glass:var(--mh-fill-tint);
--mh-solid:color-mix(in srgb,var(--c-tint) var(--mh-solid-mix),var(--c-page));--mh-page-tint:color-mix(in srgb,var(--c-page) var(--mh-page-alpha),transparent);--mh-raised:linear-gradient(var(--mh-page-tint),var(--mh-page-tint)),var(--mh-glass);--mh-backdrop:radial-gradient(var(--mh-backdrop-glows-1),var(--c-glow),transparent var(--mh-backdrop-fade)),radial-gradient(var(--mh-backdrop-glows-2),color-mix(in srgb,var(--panel) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse at right var(--mh-backdrop-fade),color-mix(in srgb,var(--ok2,var(--ok)) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse at left var(--mh-solid-mix),color-mix(in srgb,var(--accent) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse farthest-side at left bottom,transparent var(--mh-solid-mix),var(--c-glow) var(--mh-backdrop-fade),transparent calc(var(--mh-backdrop-fade) + var(--mh-inset))),var(--mh-page-tint);
--mh-hover:color-mix(in srgb,var(--c-text) var(--mh-hover-mix),transparent);--mh-line:color-mix(in srgb,var(--c-text) var(--mh-outline),transparent);
--mh-dim:color-mix(in srgb,var(--c-text) var(--mh-dim-mix),var(--c-page));--mh-shadow:var(--c-shade);
--mh-elevation:0 var(--mh-shadow-y) var(--mh-shadow-blur) var(--mh-shadow)}
.mios-glass{background:var(--mh-glass);color:var(--c-text);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}
@supports (corner-shape:superellipse(1)){:where(.mios-glass,.mh-top,.mh-ask-row,.mh-ask-row .mh-btn,.mh-drop,.mh-side,.mh-card,.mh-wrap,.mh-banner,.mh-frame){corner-shape:superellipse(var(--mh-corner-k))}}
"#;

const FROST: &str = ".mios-glass{box-shadow:var(--mh-g-edge),var(--mh-elevation)}\n\
    @supports ((backdrop-filter:blur(1px)) or (-webkit-backdrop-filter:blur(1px))){\
    .mios-glass{-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}}\n";

/// The person's reduced-transparency, forced-colours and reduced-motion settings, after the glass on every page.
const ACCESS_CSS: &str = r#"@media (prefers-reduced-transparency:reduce){:root{--mh-glass:var(--mh-solid);--mh-fill-tint:var(--mh-solid);--mh-raised:var(--mh-solid);--mh-backdrop:var(--c-page);--mh-g-edge:0 0 transparent}
*,::before,::after{-webkit-backdrop-filter:none!important;backdrop-filter:none!important}}
@media (forced-colors:active){:root{--mh-glass:Canvas;--mh-solid:Canvas;--mh-line:CanvasText;--mh-hover:Canvas;--mh-raised:Canvas;--mh-backdrop:Canvas}
*,::before,::after{-webkit-backdrop-filter:none!important;backdrop-filter:none!important;box-shadow:none!important}
.mios-glass{border-color:CanvasText}:focus-visible{outline-color:Highlight}}
@media (prefers-reduced-motion:reduce){*,::before,::after{animation:none!important;transition:none!important;scroll-behavior:auto!important}}
"#;

fn glass_css(app: &Arc<App>, merged: &Value) -> String {
    glass_css_of(
        &portal_home::glass_tokens(merged),
        &style_tokens(app, merged),
    )
}

/// The [colors] roles as one `:root` rule; empty without a palette.
/// Without `merged` the palette comes from the layered configuration.
pub fn roles_css(app: &Arc<App>, merged: Option<&Value>) -> String {
    let palette = colors(app, merged);
    let first = |keys: [&str; 2]| {
        let mut named = keys.iter().filter_map(|key| palette.get(*key)?.as_str());
        named.find(|color| !color.is_empty()).unwrap_or("")
    };
    let roles = [
        ("--bg", ["bg"; 2]),
        ("--fg", ["fg"; 2]),
        ("--panel", ["accent"; 2]),
        ("--accent", ["cursor"; 2]),
        ("--ok", ["success"; 2]),
        ("--bad", ["error"; 2]),
        ("--mut", ["subtle", "muted"]),
        ("--silver", ["silver"; 2]),
        ("--earth", ["earth"; 2]),
        ("--warn", ["warning", "ansi_11_bright_yellow"]),
        ("--info", ["info", "ansi_12_bright_blue"]),
        ("--ok2", ["ansi_10_bright_green", "success"]),
        ("--rust", ["ansi_13_bright_magenta", "earth"]),
        ("--subtle", ["subtle", "muted"]),
    ];
    let rules: Vec<String> = roles
        .iter()
        .map(|(role, keys)| (role, first(*keys)))
        .filter(|(_, color)| is_hex(color, 3..=8))
        .map(|(role, color)| format!("{role}:{color}"))
        .collect();
    if rules.is_empty() {
        return String::new();
    }
    format!(":root{{{}}}", rules.join(";"))
}

/// The colour roles and the shared glass in one `<style>`, for a page without the home shell.
/// Without `merged` both come from the layered configuration.
pub fn glass_head(app: &Arc<App>, merged: Option<&Value>) -> String {
    let layered;
    let merged = match merged {
        Some(merged) => merged,
        None => {
            layered = portal_home::merged(app);
            &layered
        }
    };
    format!(
        "<style>{}{}</style>",
        roles_css(app, Some(merged)),
        glass_css(app, merged)
    )
}

/// The data-theme a page starts in: "light" or "dark" (also when it cannot be told).
pub fn theme_attr(_app: &Arc<App>, merged: &Value) -> String {
    let light = portal_home::glass_tokens(merged)["theme"] == "light";
    if light { "light" } else { "dark" }.to_owned()
}

/// Serves GET /portal/glass.css.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new().route("/portal/glass.css", get(portal_glass_css))
}

/// The palette and the shared glass as one stylesheet, revalidated by ETag. It holds no secret, so it needs no sign-in.
async fn portal_glass_css(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    // The first call reads and parses the configuration files.
    let built = tokio::task::spawn_blocking(move || {
        let merged = portal_home::merged(&app);
        roles_css(&app, Some(&merged)) + &glass_css(&app, &merged)
    });
    let Ok(css) = built.await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let digest = Sha256::digest(&css);
    let tag: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    let tag = format!("\"{tag}\"");
    let held = headers.get(header::IF_NONE_MATCH);
    if held.is_some_and(|held| held.as_bytes() == tag.as_bytes()) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag)]).into_response();
    }
    let headers = [
        (header::CONTENT_TYPE, "text/css; charset=utf-8".to_owned()),
        (header::ETAG, tag),
        (header::CACHE_CONTROL, "no-cache".to_owned()),
    ];
    (headers, css).into_response()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use regex::Regex;
    use std::{path::Path, time::Duration};
    use tower::ServiceExt;

    /// An App whose Portal was built with a small known style, over a configuration that changes some of it.
    pub fn app() -> Arc<App> {
        let built = json!({"gap_px": 16, "font_sans": "-apple-system,\"Segoe UI\"", "sp_px": [2, 4], "broken_px": "x"});
        with_style(CONFIG, &built)
    }

    fn with_style(config: &str, built: &Value) -> Arc<App> {
        let app = App::for_test(config, &[]);
        let style = built.as_object().unwrap().clone();
        let health = None;
        assert!(app.preset(VendorStyle { style, health }));
        app
    }

    /// A file of this source tree.
    pub fn tree(file: &str) -> std::path::PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        root.join(file).canonicalize().unwrap()
    }

    /// The shipped settings, and an App of a Portal built with them.
    pub fn shipped() -> (Arc<App>, Value) {
        let text = std::fs::read_to_string(tree("usr/share/mios/mios.toml")).unwrap();
        let merged = App::for_test(&text, &[]).test_toml().unwrap().clone();
        let app = with_style(&text, &merged["theme"]["portal_style"]);
        (app, merged)
    }

    pub fn sha(text: &str) -> String {
        let digest = Sha256::digest(text);
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// What `script` prints as JSON when node runs it with `input` on its standard input; None without node.
    pub fn node(script: &str, input: &Value) -> Option<Value> {
        let argv = [
            "node",
            "--experimental-strip-types",
            "--no-warnings",
            "-e",
            script,
        ];
        let limit = Some(Duration::from_secs(120));
        let Ok(ran) = mios_runtime::support::run(&argv, Some(input.to_string().as_bytes()), limit)
        else {
            eprintln!("skipped: node is not installed");
            return None;
        };
        let told = String::from_utf8_lossy(&ran.stderr);
        assert!(!ran.timed_out, "node does not end: {told}");
        let got = serde_json::from_slice(&ran.stdout);
        Some(got.unwrap_or_else(|e| panic!("{e}: {told}")))
    }

    /// The corner radii of `css` that are a fixed length instead of a token.
    fn fixed_radii(css: &str) -> Vec<String> {
        let radius = r"border(?:-(?:top|bottom)-(?:left|right))?-radius\s*:\s*([^;}\n]+)";
        let fixed = Regex::new(r"(?:^|[^-\w.])[1-9]\d*(?:\.\d+)?(?:px|rem)\b").unwrap();
        let all = Regex::new(radius).unwrap();
        let values = all.captures_iter(css).map(|found| found[1].to_owned());
        values.filter(|value| fixed.is_match(value)).collect()
    }

    const CONFIG: &str = r##"
[colors]
bg = "#123456"
subtle = ""
error = "red;}"
fg = "#abc"
[desktop.portal.gecko]
name = "MiOS  Portal"
[desktop.hyprland.hyprglass]
default_preset = "mios"
[desktop.hyprland.hyprglass.presets.mios]
blur_strength = 0.5
[portal.home]
title = "Mi\"OS"
nav = [{id = "chat", label = "Chat & talk"}, {id = "apps", label = ""}, {id = "home", label = "Höme"}]
[portal.app]
description = " One\n place "
shortcuts = ["chat", "nope", 7, "apps", "home"]
[theme]
mode = "light"
[theme.portal_style]
gap_px = 20
sp_px = []
made_up_px = 5
"##;

    #[test]
    fn the_stylesheet_follows_the_settings() {
        let look = json!({
            "specular_strength": 0.25, "specular_angle": 33.3, "bevel_strength": 0.12, "bevel_shadow": 0.12,
            "bevel_size": 7.0, "bevel_angle": 91.0, "fresnel_strength": 0.18, "brightness": 1.0, "contrast": 1.0,
            "saturation": 1.0, "tint": {"name": "bg", "alpha": 0.08}, "bevel": {"name": "fg", "alpha": 1.0},
            "fresnel": {"name": "subtle", "alpha": 1.0}, "frost": 2.5
        });
        let mut light = look.clone();
        light["brightness"] = json!(1.12);
        light["contrast"] = json!(0.92);
        light["saturation"] = json!(0.85);
        light["tint"] = json!({"name": "fg", "alpha": 0.125});
        let glass = json!({
            "radius": 28, "inset": 6, "dock_height": 56, "edge_margin": 8, "fill": 22, "outline": 14, "page": 62,
            "corner_power": 3.0, "dark": look, "light": light, "edge_pass": 1.0, "edge_width": 8.0
        });
        let style = json!({
            "gap_px": 21.5, "font_sans": "Inter,\"Segoe UI\"", "sp_px": [1, 3, 5], "line_height": 1.5,
            "side_width_rem": 16, "bad_px": -1, "fold_opacity_pct": 35.0
        });
        let css = glass_css_of(&glass, &style);
        for part in [
            "\n:root{color-scheme:dark;--mh-gap:21.5px;--mh-font-sans:Inter,\"Segoe UI\";--mh-sp-1:1px;--mh-sp-2:3px;--mh-sp-3:5px;--mh-line-height:1.5;--mh-side-width:16rem;--mh-fold-opacity:35%;--mh-rad:28px;",
            "--mh-corner-k:1.585;",
            "--mh-g-spec:linear-gradient(213.3deg,color-mix(in srgb,var(--fg) 50%,transparent),transparent 8px),radial-gradient(ellipse calc(100% * 2 / 3) 24px at 77% 8%,",
            "--mh-g-edge:inset -1.75px -0.031px 3.5px color-mix(in srgb,var(--fg) 24%,transparent),inset 1.75px 0.031px 3.5px ",
            "--mh-g-tint:color-mix(in srgb,var(--fg,var(--bg)) 12.5%,transparent)",
        ] {
            assert!(css.contains(part), "{part}");
        }
        let refused = json!({"radius": 1e9, "inset": -1, "fill": 300, "outline": 10});
        let mut stand_in = style.clone();
        stand_in["rad_px"] = json!(9);
        stand_in["fill_pct"] = json!(50);
        // Lit from the side, the rim lies along the other axis.
        let mut side = glass.clone();
        side["dark"]["specular_angle"] = json!(90.0);
        let mut reach = style.clone();
        reach["rim_spread_pct"] = json!(66);
        #[rustfmt::skip]
        let whole = [
            ("the desktop's glass", &glass, &style, "5f941fb7b10120739286d1d185e7a075661fa0c9e465c2ce0da9b46217cf8315"),
            ("lit from the side", &side, &style, "d2dec3a29e0cae5d6c25a1f4f882ae66852b3397453fd485fd5e117c3452c183"),
            ("the rim's reach is set", &glass, &reach, "3f6bf58f7383a93700406c97e08d4dcf8d8b0c9f90a46a111173081908390d79"),
            ("the same from the side", &side, &reach, "3024be9f00d4c707d5ab46b0cffa9586dc1dfec662f6d0f4dd01b8bbe6a388f3"),
            ("out of range", &refused, &json!({}), "5bf9ddd25cd2e0767ca1676e5a2af7c9464bcaeca8fc8597e684e97b33ae4eb8"),
            ("only the style", &json!({}), &stand_in, "21a79c82158882141a9147d58f6753457645bd117e3bda8014caa0c4278698c6"),
        ];
        for (row, glass, style, want) in whole {
            assert_eq!(sha(&glass_css_of(glass, style)), want, "{row}");
        }

        // An inner corner is its outer one less the inset between them, never less than none.
        let inner = "--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));";
        for (radius, inset) in [(20, 6), (16, 4), (12, 6)] {
            let css = glass_css_of(&json!({"radius": radius, "inset": inset}), &json!({}));
            let outer = format!("--mh-rad:{radius}px;");
            for part in [&outer, &format!("--mh-inset:{inset}px;"), inner] {
                assert!(css.contains(part), "{radius} less {inset}: {part}");
            }
        }
        // The shipped settings, and what one changed value does to the page.
        let (ours, vendor) = shipped();
        let own = |key: &str| vendor["theme"]["portal_style"][key].clone();
        let rounding = "desktop.hyprland.config.decoration.rounding";
        let shell = |key: &str| format!("theme.shell.{key}");
        let style = |key: &str| format!("theme.portal_style.{key}");
        let shipped_rounding = &vendor["desktop"]["hyprland"]["config"]["decoration"]["rounding"];
        #[rustfmt::skip]
        let rows = [
            ("shipped", vec![], vec![
                format!("--mh-rad:{shipped_rounding}px;"), format!("--mh-inset:{}px;", own("inset_px")), inner.into(),
                format!("--mh-pill:{}px;", own("pill_px")), format!("--mh-fill:{}%;", vendor["theme"]["shell"]["fill_opacity_pct"]),
                format!("--mh-outline:{}%;", vendor["theme"]["shell"]["outline_opacity_pct"]),
                "--mh-elevation:0 var(--mh-shadow-y) var(--mh-shadow-blur) var(--mh-shadow)".into(),
            ]),
            ("desktop corner 12", vec![(rounding.into(), json!(12))], vec!["--mh-rad:12px;".into(), inner.into()]),
            ("desktop corner 16", vec![(rounding.into(), json!(16))], vec!["--mh-rad:16px;".into(), inner.into()]),
            ("desktop corner 24", vec![(rounding.into(), json!(24))], vec!["--mh-rad:24px;".into(), inner.into()]),
            ("the desktop's corner before the style's", vec![(style("radius_px"), json!(15))], vec![format!("--mh-rad:{shipped_rounding}px;")]),
            ("the style's corner without a desktop", vec![(rounding.into(), Value::Null), (style("radius_px"), json!(15))], vec!["--mh-rad:15px;".into()]),
            ("inset", vec![(shell("inset_px"), Value::Null), (style("inset_px"), json!(4))], vec!["--mh-inset:4px;".into()]),
            ("fill and outline", vec![
                (shell("glass_states"), Value::Null), (shell("fill_opacity_pct"), Value::Null), (shell("outline_opacity_pct"), Value::Null),
                (style("fill_opacity_pct"), json!(35)), (style("outline_opacity_pct"), json!(18)),
            ], vec!["--mh-fill:35%;".into(), "--mh-outline:18%;".into()]),
        ];
        for (row, changes, parts) in rows {
            let mut merged = vendor.clone();
            for (path, value) in changes {
                let place = path.split('.').fold(&mut merged, |at, key| &mut at[key]);
                *place = value;
            }
            let css = glass_css(&ours, &merged);
            for part in parts {
                assert!(css.contains(&part), "{row}: {part}");
            }
        }

        #[rustfmt::skip]
        let values = [
            ("gap_px", json!(48.5), json!(16), true),
            ("sp_px", json!([3, 6]), json!([2, 4]), true),
            ("font_sans", json!("Inter,sans-serif"), json!("Arial"), true),
            ("gap_px", json!(-1), json!(16), false),
            ("gap_px", json!("16px"), json!(16), false),
            ("gap_px", json!(true), json!(16), false),
            ("hover_mix_pct", json!(140), json!(9), false),
            ("font_sans", json!("x;}body{display:none"), json!("Arial"), false),
            ("font_sans", json!(3), json!("Arial"), false),
            ("sp_px", json!([2, "4px"]), json!([2, 4]), false),
            ("sp_px", json!(4), json!([2, 4]), false),
            ("sp_px", json!([]), json!([2, 4]), false),
            ("sp_px", json!(vec![1; 33]), json!([2, 4]), false),
            ("line_height", json!(99), json!(1.5), false),
        ];
        for (key, value, vendor, good) in values {
            assert_eq!(valid(key, &value, &vendor), good, "{key} = {value}");
        }
        let app = app();
        let merged = config::merged(&app);
        assert_eq!(
            style_tokens(&app, &merged).to_string(),
            r#"{"gap_px":20,"font_sans":"-apple-system,\"Segoe UI\"","sp_px":[2,4]}"#,
            "a value of the wrong kind or range is the vendor's"
        );
        assert_eq!(
            roles_css(&app, None),
            ":root{--bg:#123456;--fg:#abc;--panel:#1A407F;--accent:#F35C15;--ok:#3E7765;--mut:#948E8E;--silver:#E0E0E0;--earth:#734F39;--warn:#F35C15;--info:#1A407F;--ok2:#5FAA8E;--rust:#9D7660;--subtle:#948E8E}",
            "only hex colours become roles"
        );
        assert_eq!(theme_attr(&app, &merged), "light", "configured theme");
        assert_eq!(theme_attr(&app, &json!({})), "dark", "no theme");

        // An older settings file is filled from the build.
        let folder = tempfile::tempdir().unwrap();
        let bundle = folder.path().join("home.js");
        let built = |text: &str| {
            std::fs::write(&bundle, text).unwrap();
            vendor_snapshot(&bundle)
        };
        let whole =
            format!("/* x */\n{SNAPSHOT}{{\"gap_px\":16,\"new_px\":3,\"sp_px\":[2]}};\nrest\n");
        let live = json!({"sp_px": [], "own_px": 7, "gap_px": 18});
        let (filled, missing) = fill(&live, built(&whole));
        assert_eq!(
            (Value::from(filled).to_string().as_str(), missing),
            (
                r#"{"gap_px":18,"new_px":3,"sp_px":[2],"own_px":7}"#,
                vec!["new_px".to_owned(), "sp_px".to_owned()]
            ),
            "missing and unusable keys come from the build"
        );
        let deep = format!("{}{SNAPSHOT}{{\"a\":1}};\n", "\n".repeat(8));
        for (row, text) in [
            ("broken", format!("{SNAPSHOT}{{broken;\n")),
            ("not in the first lines", deep),
        ] {
            assert!(built(&text).is_empty(), "{row}");
        }
        assert!(
            vendor_snapshot(&folder.path().join("none")).is_empty(),
            "no bundle"
        );
    }

    /// The Portal's own stylesheet in Chromium: as it is, without ACCESS_CSS, and without `split_at_px`.
    const BROWSER: &str = r#"
const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const table = (id, width) => `<div style="width:${width}px"><div class="mh-wrap"><table class="mh-table" id="${id}">` +
  '<thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>x</td><td data-label="B">y</td></tr></tbody></table></div></div>';
(async () => {
  const { homeCss } = await import(input.styles);
  const css = homeCss(760, input.glass, input.style);
  const { split_at_px, ...flat } = input.style;
  const sheets = { page: css, bare: css.replace(input.access, ''), flat: homeCss(760, input.glass, flat) };
  const out = { css, changed: sheets.bare !== css && split_at_px !== undefined, seen: null };
  let chromium;
  try { ({ chromium } = require('playwright')); } catch { out.skipped = 'playwright is not installed'; }
  const browser = chromium && await chromium.launch().catch((e) => {
    if (!String(e).includes("Executable doesn't exist")) throw e;
    out.skipped = 'no browser for playwright';
  });
  if (browser) {
    out.seen = {};
    for (const [name, sheet] of Object.entries(sheets)) for (const reduce of [false, true]) {
      const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
      if (reduce) {
        const cdp = await page.context().newCDPSession(page);
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-transparency', value: 'reduce' }] });
      }
      await page.setContent(`<!DOCTYPE html><html><head><style>${input.roles}${sheet}</style></head><body>` +
        `<div class="mios-glass" id="g">glass</div>${table('narrow', 300)}${table('wide', 1000)}</body></html>`);
      out.seen[name + (reduce ? ' reduced' : '')] = await page.evaluate(() => {
        const g = getComputedStyle(document.getElementById('g'));
        const t = (id) => [getComputedStyle(document.querySelector(`#${id} tbody tr`)).display,
          document.querySelector(`#${id} thead`).getBoundingClientRect().height];
        return { filter: g.backdropFilter, image: g.backgroundImage, narrow: t('narrow'), wide: t('wide') };
      });
      await page.close();
    }
    await browser.close();
  }
  process.stdout.write(JSON.stringify(out));
})().catch((e) => { process.stderr.write(String(e)); process.exit(3); });
"#;

    #[tokio::test]
    async fn a_browser_gets_it_once_and_shows_what_the_person_asked_for() {
        let app = app();
        let tag = "\"7a2ee0cc62839d8988516614481d7352\"";
        for (held, status) in [("\"other\"", 200), (tag, 304)] {
            let request = Request::get("/portal/glass.css").header("if-none-match", held);
            let request = request.body(Body::empty()).unwrap();
            let got = router()
                .with_state(app.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(
                (got.status().as_u16(), &got.headers()["etag"]),
                (status, &tag.parse().unwrap()),
                "{held}"
            );
            if status == 200 {
                assert_eq!(got.headers()["content-type"], "text/css; charset=utf-8");
                assert_eq!(got.headers()["cache-control"], "no-cache");
            }
        }

        let (app, merged) = shipped();
        let input = json!({
            "styles": tree("usr/lib/mios/ts/portal/styles.ts"), "glass": portal_home::glass_tokens(&merged),
            "style": style_tokens(&app, &merged), "roles": roles_css(&app, Some(&merged)), "access": ACCESS_CSS
        });
        let bundle = std::fs::read_to_string(tree("usr/share/mios/portal/home.js")).unwrap();
        assert_eq!(fixed_radii(&bundle), [""; 0], "the shipped page script");
        assert_eq!(
            fixed_radii(".card { border-radius: 14px; }"),
            ["14px"],
            "a fixed corner is found"
        );
        let Some(got) = node(BROWSER, &input) else {
            return;
        };
        assert_eq!(
            fixed_radii(got["css"].as_str().unwrap()),
            [""; 0],
            "the page's stylesheet"
        );
        assert_eq!(
            got["changed"], true,
            "ACCESS_CSS is in the page's stylesheet, split_at_px in its settings"
        );
        if let Some(why) = got["skipped"].as_str() {
            eprintln!("skipped: {why}");
            return;
        }
        let has = |view: &str, key: &str, word: &str| {
            got["seen"][view][key].as_str().unwrap().contains(word)
        };
        for (row, view, key, word) in [
            ("the glass frosts", "page", "filter", "blur"),
            ("with its specular streak", "page", "image", "gradient"),
            (
                "without ACCESS_CSS the frost stays",
                "bare reduced",
                "filter",
                "blur",
            ),
        ] {
            assert!(has(view, key, word), "{row}: {got}");
        }
        for (row, view, key, want) in [
            (
                "reduced transparency: no frost",
                "page reduced",
                "filter",
                json!("none"),
            ),
            (
                "reduced transparency: a solid fill",
                "page reduced",
                "image",
                json!("none"),
            ),
            (
                "a narrow table is cards, its header for screen readers",
                "page",
                "narrow",
                json!(["block", 1]),
            ),
        ] {
            assert_eq!(got["seen"][view][key], want, "{row}");
        }
        assert_eq!(
            got["seen"]["page"]["wide"][0], "table-row",
            "a wide table stays one"
        );
        assert!(
            got["seen"]["page"]["wide"][1].as_f64() > Some(1.0),
            "a wide table shows its header"
        );
        assert_eq!(
            got["seen"]["flat"]["narrow"][0], "table-row",
            "without split_at_px no table stacks"
        );
    }
}
