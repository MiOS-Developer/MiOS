// AI-hint: Projects the SSOT day/night palettes, glass physics, brand strings, launcher defaults, action glyphs and launcher icons into the Android Portal's res directory.
// AI-related: tools/mios-portal-app/, usr/share/mios/mios.toml, usr/share/mios/theme/application-glyphs.json, usr/share/mios/portal/icon-512.png
use super::{png, support};
use crate::pyfmt;
use clap::Parser;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use toml::{Table, Value};

pub const TOOLS: &[super::Tool] = &[("render-android-portal-themes.py", main)];

/// Export MiOS SSOT day/night palettes, glass tokens, brand strings, and icons for the Android Portal.
#[derive(Parser)]
#[command(
    name = "render-android-portal-themes.py",
    infer_long_args = true,
    args_override_self = true
)]
struct Args {
    /// Android res directory (e.g. tools/mios-portal-app/app/src/main/res)
    #[arg(long)]
    out: PathBuf,
    /// Verify generated resources match current SSOT without writing
    #[arg(long)]
    check: bool,
    /// Skip raster launcher icon generation
    #[arg(long)]
    no_icons: bool,
}

type Rgb = [u8; 3];
type Palette = BTreeMap<String, Rgb>;
pub(super) type Files = BTreeMap<String, Vec<u8>>;

const WHITE: Rgb = [0xFF; 3];

// The fallbacks the desktop glass uses when no preset or config sets a key.
const GLASS_DARK: &[(&str, f64)] = &[
    ("brightness", 0.82),
    ("contrast", 0.90),
    ("saturation", 0.80),
    ("adaptive_dim", 0.40),
];
const GLASS_LIGHT: &[(&str, f64)] = &[
    ("brightness", 1.12),
    ("contrast", 0.92),
    ("saturation", 0.85),
    ("adaptive_dim", 0.0),
];
const GLASS_GLOBAL: &[(&str, f64)] = &[
    ("blur_strength", 2.0),
    ("blur_iterations", 3.0),
    ("fresnel_strength", 0.6),
    ("specular_strength", 0.8),
    ("bevel_strength", 0.0),
    ("bevel_size", 6.0),
    ("bevel_angle", 315.0),
    ("bevel_shadow", 0.0),
    ("specular_angle", 0.0),
    ("refraction_strength", 0.0),
    ("refraction_flow", 0.6),
    ("refraction_spread", 0.85),
    ("lens_distortion", 0.8),
    ("edge_thickness", 0.12),
    ("chromatic_aberration", 0.0),
    ("glass_opacity", 1.0),
];
const GLASS_PRESET: &[(&str, f64)] = &[
    ("blur_strength", 1.0),
    ("blur_iterations", 2.0),
    ("fresnel_strength", 0.4),
    ("specular_strength", 0.8),
];

const ICON_DENSITIES: [(&str, usize, usize); 5] = [
    ("mdpi", 48, 108),
    ("hdpi", 72, 162),
    ("xhdpi", 96, 216),
    ("xxhdpi", 144, 324),
    ("xxxhdpi", 192, 432),
];

const ACTION_GLYPHS: [&str; 15] = [
    "camera",
    "camera-off",
    "switch-lens",
    "mic",
    "mic-off",
    "fill",
    "frame",
    "settings",
    "close",
    "back",
    "forward",
    "reload",
    "stop",
    "menu",
    "tabs",
];

const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n";

fn preset(table: &[(&str, f64)], key: &str) -> Option<f64> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn num(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Integer(i) => Some(*i as f64),
        Value::Float(f) if f.is_finite() => Some(*f),
        _ => None,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Boolean(b) => *b,
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Table(t) => !t.is_empty(),
        Value::Datetime(_) => true,
    }
}

/// `min(max(v, lo), hi)`, which keeps `v` (and its zero's sign) on a tie, unlike `f64::clamp`.
fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    let v = if lo > v { lo } else { v };
    if hi < v {
        hi
    } else {
        v
    }
}

/// `round(v, 4)`.
fn round4(v: f64) -> f64 {
    format!("{v:.4}").parse().unwrap_or(v)
}

/// `s` without the zeros, and the point, that end its fraction.
fn without_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

fn trimmed(v: f64) -> String {
    without_zeros(&format!("{v:.4}")).to_string()
}

/// `format(v, "g")` for a positive number.
fn general(v: f64) -> String {
    let sci = format!("{v:.5e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..6).contains(&exp) {
        without_zeros(&format!("{v:.*}", (5 - exp) as usize)).to_string()
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", without_zeros(mantissa), exp.abs())
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('>', "&gt;")
        .replace('<', "&lt;")
}

fn parse_hex(value: &Value) -> Option<Rgb> {
    let digits = value.as_str()?.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

fn hex([r, g, b]: Rgb) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn with_alpha([r, g, b]: Rgb, alpha: f64) -> String {
    let a = (clamp(alpha, 0.0, 1.0) * 255.0).round_ties_even() as u8;
    format!("#{a:02X}{r:02X}{g:02X}{b:02X}")
}

/// CSS color-mix(in srgb, a pct_a%, b).
fn mix(a: Rgb, b: Rgb, pct_a: f64) -> Rgb {
    let t = clamp(pct_a / 100.0, 0.0, 1.0);
    std::array::from_fn(|i| {
        (f64::from(a[i]) * t + f64::from(b[i]) * (1.0 - t)).round_ties_even() as u8
    })
}

/// White text reads better on this colour than black text.
fn is_dark(colour: Rgb) -> bool {
    let [r, g, b] = colour.map(|c| {
        let c = f64::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b < 0.179
}

fn resolve_palette(data: &Value, mode: &str) -> Result<Palette, String> {
    let none = Table::new();
    let table = |path: &str| {
        support::at(data, path)
            .and_then(Value::as_table)
            .unwrap_or(&none)
    };
    let base = table("colors");
    let variant = table(&format!("theme.palette.{mode}"));
    if variant.is_empty() {
        return Err(format!("missing [theme.palette.{mode}]"));
    }
    let mut merged = Palette::new();
    for (key, own) in base.iter().chain(variant) {
        let value = variant.get(key).unwrap_or(own);
        let value = match value.as_str().and_then(|v| v.strip_prefix("colors.")) {
            Some(name) => base.get(name),
            None => Some(value),
        };
        if let Some(rgb) = value.and_then(parse_hex) {
            merged.insert(key.clone(), rgb);
        } else if variant.contains_key(key) {
            return Err(format!(
                "{mode} theme needs a valid #RRGGBB value for {key}"
            ));
        }
    }
    for key in [
        "bg", "fg", "canvas", "accent", "cursor", "success", "warning", "error", "info", "muted",
        "subtle", "silver",
    ] {
        if !merged.contains_key(key) {
            return Err(format!("{mode} theme missing required #RRGGBB color {key}"));
        }
    }
    if merged["bg"] == merged["fg"] {
        return Err(format!(
            "{mode} theme has identical foreground and background"
        ));
    }
    Ok(merged)
}

/// The glass settings of one mode, read where they are used.
struct Glass<'a> {
    data: &'a Value,
    light: bool,
    /// The selected preset, then what it inherits.
    chain: Vec<&'a Value>,
    /// The chain ends in the compositor's own "glass" preset.
    builtin: bool,
}

const HYPRGLASS: &str = "desktop.hyprland.hyprglass";

impl<'a> Glass<'a> {
    fn new(data: &'a Value, light: bool) -> Self {
        let hyprglass = support::at(data, HYPRGLASS);
        let presets = hyprglass.and_then(|h| h.get("presets"));
        let mut name = hyprglass
            .and_then(|h| support::at(h, "config.default_preset"))
            .and_then(Value::as_str)
            .or(Some("mios"));
        let mut chain = Vec::new();
        let mut builtin = false;
        while let Some(current) = name.filter(|_| chain.len() < 8) {
            let Some(preset) = presets
                .and_then(|p| p.get(current))
                .filter(|p| p.is_table())
            else {
                builtin = current == "glass";
                break;
            };
            chain.push(preset);
            name = preset.get("inherits").and_then(Value::as_str);
        }
        Glass {
            data,
            light,
            chain,
            builtin,
        }
    }

    fn mode(&self) -> &'static str {
        if self.light {
            "light"
        } else {
            "dark"
        }
    }

    /// One optical term: the preset chain, then the config, then the desktop's fallback.
    fn optic(&self, key: &str) -> f64 {
        let of = |table: &Value| {
            num(table.get(self.mode()).and_then(|t| t.get(key))).or_else(|| num(table.get(key)))
        };
        let toned = if self.light { GLASS_LIGHT } else { GLASS_DARK };
        let value = self
            .chain
            .iter()
            .find_map(|preset| of(preset))
            .or_else(|| preset(GLASS_PRESET, key).filter(|_| self.builtin))
            .or_else(|| {
                support::at(self.data, HYPRGLASS)?
                    .get("config")
                    .and_then(of)
            })
            .or_else(|| preset(toned, key))
            .or_else(|| preset(GLASS_GLOBAL, key))
            .unwrap_or(0.0);
        round4(value)
    }

    /// The edge pass settings: absent or zero is 0, and `max` bounds them.
    fn edge(&self, key: &str, max: f64) -> f64 {
        let value = num(support::at(self.data, &format!("{HYPRGLASS}.config.{key}")));
        round4(clamp(value.filter(|v| *v != 0.0).unwrap_or(0.0), 0.0, max))
    }

    fn frost(&self) -> f64 {
        let strength = clamp(self.optic("blur_strength"), 0.0, f64::INFINITY);
        let iterations = clamp(self.optic("blur_iterations"), 1.0, 5.0);
        round4(4.0 * strength * iterations.sqrt())
    }

    /// The colour and opacity the first preset that names this role gives it.
    fn role(&self, role: &str, fallback: &str, alpha: f64, palette: &Palette) -> (Rgb, f64) {
        let (name, alpha) = self
            .chain
            .iter()
            .filter_map(|preset| preset.get(self.mode()))
            .find_map(|look| {
                let name = look.get(format!("palette_{role}"))?.as_str()?;
                let own = num(look.get(format!("{role}_alpha")));
                Some((name, own.unwrap_or(alpha)))
            })
            .unwrap_or((fallback, alpha));
        let colour = palette.get(name).unwrap_or(&palette[fallback]);
        (*colour, round4(clamp(alpha, 0.0, 1.0)))
    }

    /// The first of `paths` that holds a non-negative integer.
    fn int(&self, paths: &[&str], default: i64) -> i64 {
        paths
            .iter()
            .filter_map(|path| support::at(self.data, path)?.as_integer())
            .find(|v| *v >= 0)
            .unwrap_or(default)
    }

    fn style(&self, key: &str, default: i64) -> i64 {
        self.int(&[&format!("theme.portal_style.{key}")], default)
    }

    fn shell(&self, key: &str, default: i64) -> i64 {
        self.int(&[&format!("theme.shell.{key}")], default)
    }

    fn number(&self, path: &str, default: f64) -> f64 {
        num(support::at(self.data, path))
            .filter(|v| *v >= 0.0)
            .unwrap_or(default)
    }

    fn fill_pct(&self) -> i64 {
        self.int(
            &[
                "theme.shell.glass_states.focused_pct",
                "theme.shell.fill_opacity_pct",
            ],
            22,
        )
    }

    fn inset_px(&self) -> i64 {
        self.int(&["theme.shell.inset_px", "theme.portal_style.inset_px"], 6)
    }
}

fn theme_colors(p: &Palette, g: &Glass) -> Vec<(&'static str, String)> {
    let light = g.light;
    let (bg, fg, panel, accent) = (p["bg"], p["fg"], p["accent"], p["cursor"]);
    let (info, subtle) = (p["info"], p["subtle"]);
    let or = |key: &str, default: Rgb| p.get(key).copied().unwrap_or(default);
    let ok2 = or("ansi_10_bright_green", p["success"]);
    let style = |key: &str, default: i64| g.style(key, default) as f64;
    let share = |pct: i64| pct as f64 / 100.0;

    let page = if light { mix(bg, WHITE, 55.0) } else { bg };
    let tint = if light { mix(page, WHITE, 35.0) } else { panel };
    let link = if light {
        mix(info, fg, 62.0)
    } else {
        mix(accent, fg, style("link_mix_pct", 62))
    };
    let (ok, warn, bad) = if light {
        (
            mix(p["success"], fg, style("light_ok_mix_pct", 82)),
            mix(p["warning"], fg, style("light_warn_mix_pct", 58)),
            mix(p["error"], fg, style("light_bad_mix_pct", 78)),
        )
    } else {
        (
            ok2,
            mix(p["warning"], fg, style("warn_mix_pct", 74)),
            mix(p["error"], fg, style("bad_mix_pct", 50)),
        )
    };
    let (glow, shade) = if light {
        (
            with_alpha(accent, share(g.style("light_glow_mix_pct", 14))),
            with_alpha(fg, share(g.style("light_shade_mix_pct", 16))),
        )
    } else {
        (
            with_alpha(accent, share(g.style("glow_mix_pct", 13))),
            with_alpha([0x0A; 3], share(g.style("shade_mix_pct", 60))),
        )
    };

    let fill = share(g.fill_pct());
    let outline = share(g.shell("outline_opacity_pct", 14));
    let hover = share(g.int(
        &[
            "theme.portal_style.hover_mix_pct",
            "theme.shell.hover_opacity_pct",
        ],
        9,
    ));
    let active = share(g.style("active_mix_pct", 26));
    let scrim = share(g.int(
        &[
            "theme.portal_style.scrim_mix_pct",
            "theme.shell.scrim_opacity_pct",
        ],
        62,
    ));

    // The light surface needs stronger edges to read, and softer washes.
    let edge = g.edge("edge_pass", 4.0);
    let (tint_hex, tint_alpha) = g.role("tint", "bg", 0.0, p);
    let (bevel_hex, bevel_alpha) = g.role("bevel", "fg", 1.0, p);
    let (fresnel_hex, fresnel_alpha) = g.role("fresnel", "subtle", 1.0, p);
    let specular = g.optic("specular_strength") * edge;
    let bevel = bevel_alpha * g.optic("bevel_strength") * edge;
    let bevel_shadow = g.optic("bevel_shadow") * edge;
    let fresnel = fresnel_alpha * g.optic("fresnel_strength") * edge;
    let (specular, bevel, bevel_shadow, fresnel) = if light {
        (
            clamp(specular * 0.72, 0.0, 0.55),
            clamp(bevel * 1.4, 0.0, 0.65),
            clamp(bevel_shadow * 0.85, 0.0, 0.35),
            clamp(fresnel * 0.9, 0.0, 0.50),
        )
    } else {
        (
            clamp(specular, 0.0, 0.55),
            clamp(bevel, 0.0, 0.55),
            clamp(bevel_shadow, 0.0, 0.45),
            clamp(fresnel, 0.0, 0.55),
        )
    };
    let bevel_hex = if light { WHITE } else { bevel_hex };
    let fresnel_hex = if light { panel } else { fresnel_hex };
    let backdrop = share(g.style("backdrop_panel_mix_pct", 30));
    let chroma = g.optic("chromatic_aberration");

    let primary_bg = mix(or("primary_surface", ok2), fg, style("primary_mix_pct", 84));
    let primary_fg = if is_dark(primary_bg) {
        "#EDE8DF"
    } else {
        "#363450"
    };

    let glow_keys = support::at(g.data, "nanokvm.ai_mode.agent_glow.palette")
        .and_then(Value::as_array)
        .filter(|keys| keys.len() >= 3);
    let agent_glow = |i: usize, key: &str, fallback: Rgb| {
        let key = glow_keys.map_or(Some(key), |keys| keys[i].as_str());
        hex(key.and_then(|k| p.get(k)).copied().unwrap_or(fallback))
    };

    let by_mode = |on_light: f64, on_dark: f64| if light { on_light } else { on_dark };
    vec![
        ("mios_page_bg", hex(page)),
        ("mios_keyboard_bg", hex(bg)),
        (
            "mios_system_bar_bg",
            hex(if light { mix(page, tint, 40.0) } else { page }),
        ),
        ("mios_surface_tint", hex(tint)),
        (
            "mios_surface_solid",
            hex(mix(tint, page, style("solid_mix_pct", 34))),
        ),
        (
            "mios_surface_raised",
            if light {
                with_alpha(tint, clamp(fill + 0.08, 0.24, f64::INFINITY))
            } else {
                with_alpha(
                    mix(page, tint, 55.0),
                    clamp(fill + 0.04, 0.22, f64::INFINITY),
                )
            },
        ),
        ("mios_text_primary", hex(fg)),
        (
            "mios_text_secondary",
            hex(mix(fg, page, style("dim_mix_pct", 74))),
        ),
        ("mios_link", hex(link)),
        ("mios_accent", hex(accent)),
        ("mios_panel", hex(panel)),
        ("mios_primary_bg", hex(primary_bg)),
        ("mios_primary_fg", primary_fg.to_string()),
        ("mios_ok", hex(ok)),
        ("mios_warn", hex(warn)),
        ("mios_error", hex(bad)),
        (
            "mios_info",
            hex(if light { info } else { mix(info, fg, 48.0) }),
        ),
        ("mios_subtle", hex(subtle)),
        ("mios_silver", hex(p["silver"])),
        (
            "mios_glass_fill",
            with_alpha(tint, fill.max(by_mode(0.32, 0.0))),
        ),
        (
            "mios_glass_tint",
            if light {
                with_alpha(WHITE, tint_alpha.max(0.10))
            } else {
                with_alpha(tint_hex, tint_alpha)
            },
        ),
        (
            "mios_glass_outline",
            with_alpha(fg, outline.max(by_mode(0.14, 0.0))),
        ),
        ("mios_glass_hover", with_alpha(fg, hover)),
        (
            "mios_glass_active",
            with_alpha(if light { panel } else { fg }, active),
        ),
        (
            "mios_glass_scrim",
            if light {
                with_alpha(fg, scrim.min(0.62))
            } else {
                with_alpha(page, scrim)
            },
        ),
        ("mios_glass_specular", with_alpha(bevel_hex, specular)),
        ("mios_glass_bevel_light", with_alpha(bevel_hex, bevel)),
        (
            "mios_glass_bevel_shadow",
            with_alpha(if light { fg } else { bg }, bevel_shadow),
        ),
        ("mios_glass_fresnel", with_alpha(fresnel_hex, fresnel)),
        (
            "mios_glass_chroma_top",
            with_alpha(
                or("ansi_6_cyan", if light { info } else { subtle }),
                chroma * by_mode(0.28, 0.34),
            ),
        ),
        (
            "mios_glass_chroma_bottom",
            with_alpha(accent, chroma * by_mode(0.22, 0.24)),
        ),
        ("mios_glass_elevation_shadow", shade),
        ("mios_backdrop_glow_accent", glow),
        (
            "mios_backdrop_glow_panel",
            with_alpha(panel, backdrop * by_mode(0.55, 1.0)),
        ),
        (
            "mios_backdrop_glow_ok",
            with_alpha(ok2, backdrop * by_mode(0.45, 0.72)),
        ),
        (
            "mios_backdrop_glow_warm",
            with_alpha(accent, backdrop * by_mode(0.45, 0.65)),
        ),
        ("mios_agent_glow_0", agent_glow(0, "cursor", accent)),
        (
            "mios_agent_glow_1",
            agent_glow(1, "ansi_12_bright_blue", info),
        ),
        ("mios_agent_glow_2", agent_glow(2, "accent", panel)),
    ]
}

/// The XML declaration, the do-not-edit note and the opening tag of a resource file.
fn resources(what: &str) -> String {
    format!("{XML_HEAD}<!-- Generated by mios-gen render-android-portal-themes.py from usr/share/mios/mios.toml{what}. Do not edit by hand. -->\n<resources>\n")
}

fn colors_xml(colors: &[(&str, String)], mode: &str) -> String {
    let mut xml = resources(&format!(" ({mode} palette)"));
    for (name, value) in colors {
        xml += &format!("    <color name=\"{name}\">{value}</color>\n");
    }
    xml + "</resources>\n"
}

fn glass_xml(g: &Glass, palette: &Palette) -> String {
    let dimen =
        |name: &str, value: String| format!("    <dimen name=\"mios_{name}\">{value}</dimen>\n");
    let integer =
        |name: &str, value: i64| format!("    <integer name=\"mios_{name}\">{value}</integer>\n");
    let boolean =
        |name: &str, value: bool| format!("    <bool name=\"mios_{name}\">{value}</bool>\n");
    let float = |name: &str, value: f64| {
        format!(
            "    <item name=\"mios_{name}\" format=\"float\" type=\"dimen\">{}</item>\n",
            trimmed(value)
        )
    };
    let integer_item = |name: &str, value: i64| {
        format!(
            "    <item name=\"mios_{name}\" format=\"integer\" type=\"integer\">{value}</item>\n"
        )
    };

    let mut xml = resources(&format!(" ({} glass)", g.mode()));
    if g.light {
        // Geometry is the same in both modes, so only the default resources carry it.
        let radius = g.int(
            &[
                "desktop.hyprland.config.decoration.rounding",
                "theme.portal_style.radius_px",
            ],
            20,
        );
        let gecko =
            |key: &str, default| g.int(&[&format!("desktop.portal.gecko.layout.{key}")], default);
        let agent_glow =
            |key: &str, default| g.int(&[&format!("nanokvm.ai_mode.agent_glow.{key}")], default);
        for (name, dp) in [
            ("corner_radius", radius),
            ("corner_radius_sm", (radius - g.inset_px()).max(0)),
            ("portal_radius", g.style("radius_px", 20)),
            ("inset", g.inset_px()),
            ("edge_margin", g.shell("edge_margin_px", 8)),
            ("focus_width", g.style("focus_px", 2)),
            ("touch_target", g.style("touch_px", 44)),
            ("field_height", g.style("field_px", 40)),
            ("control_height", g.style("control_px", 38)),
            ("row_height", g.style("row_px", 36)),
            ("compact_height", g.style("compact_px", 30)),
            ("hero_size", g.style("hero_px", 48)),
            ("shadow_y", g.style("shadow_y_px", 14)),
            ("shadow_blur", g.style("shadow_blur_px", 36)),
            ("gap", g.style("gap_px", 16)),
            ("dock_height", g.shell("dock_height_px", 56)),
            ("top_height", g.shell("top_height_px", 28)),
            ("top_width", g.shell("top_width_px", 640)),
            ("app_icon_size", g.shell("app_icon_px", 32)),
            ("app_tile_size", g.shell("app_tile_px", 88)),
            ("drawer_pane_margin", g.shell("drawer_pane_margin_px", 48)),
            ("panel_pinned_gap", gecko("panel_pinned_gap_px", 2)),
            ("panel_min_height", gecko("panel_min_height_px", 224)),
            ("agent_glow_bloom", agent_glow("bloom_px", 0)),
        ] {
            xml += &dimen(name, format!("{dp}dp"));
        }
        for (name, default) in [
            ("fs_xs", 12.0),
            ("fs_sm", 12.5),
            ("fs_md", 14.0),
            ("fs_base", 15.0),
            ("fs_lg", 16.0),
            ("fs_brand", 18.0),
            ("fs_h1", 26.0),
        ] {
            let sp = g.number(&format!("theme.portal_style.{name}_px"), default);
            xml += &dimen(name, format!("{}sp", trimmed(sp)));
        }
        for (name, value) in [
            ("motion_ms", g.style("motion_ms", 200)),
            ("panel_transition_ms", gecko("panel_transition_ms", 220)),
            (
                "agent_glow_paused_alpha_pct",
                agent_glow("paused_alpha_pct", 45),
            ),
            ("backdrop_fade_pct", g.style("backdrop_fade_pct", 64)),
        ] {
            xml += &integer(name, value);
        }
        xml += &boolean(
            "agent_glow_enabled",
            support::at(g.data, "nanokvm.ai_mode.agent_glow.enabled").is_none_or(truthy),
        );
        let corner = g.number("theme.shell.corner_power", 2.0).max(2.0);
        xml += &float("corner_power", corner);
        xml += &float("edge_pass", g.edge("edge_pass", 4.0));
        let edge_width = g.edge("edge_pass_width", 256.0);
        xml += &dimen("edge_pass_width", format!("{}dp", trimmed(edge_width)));
        xml += &dimen(
            "bevel_size",
            format!("{}dp", trimmed(g.optic("bevel_size"))),
        );
        xml += &float("bevel_angle_deg", g.optic("bevel_angle"));
        xml += &float("specular_angle_deg", g.optic("specular_angle"));
        for key in [
            "chromatic_aberration",
            "refraction_strength",
            "refraction_flow",
            "refraction_spread",
            "lens_distortion",
            "edge_thickness",
            "bevel_strength",
            "bevel_shadow",
            "fresnel_strength",
            "specular_strength",
            "glass_opacity",
        ] {
            xml += &float(key, g.optic(key));
        }
        let decoration = |key: &str, default| {
            g.number(
                &format!("desktop.hyprland.config.decoration.{key}"),
                default,
            )
        };
        for (key, default) in [
            ("noise", 0.01),
            ("vibrancy", 0.25),
            ("vibrancy_darkness", 0.08),
            ("contrast", 1.08),
            ("brightness", 0.88),
        ] {
            xml += &float(
                &format!("blur_{key}"),
                decoration(&format!("blur.{key}"), default),
            );
        }
        for (key, default) in [("inactive_opacity", 0.93), ("dim_strength", 0.05)] {
            xml += &float(key, clamp(decoration(key, default), 0.0, 1.0));
        }
        xml += &integer_item("drawer_fill_pct", g.shell("drawer_fill_opacity_pct", 55));
        xml += &integer_item("shell_scrim_pct", g.shell("scrim_opacity_pct", 60));
    }
    xml += &float("glass_frost_sigma", g.frost());
    for key in ["saturation", "brightness", "contrast"] {
        xml += &float(&format!("glass_{key}"), g.optic(key));
    }
    xml += &float("adaptive_dim", g.optic("adaptive_dim"));
    xml += &float("tint_alpha", g.role("tint", "bg", 0.0, palette).1);
    xml += &integer_item("glass_fill_pct", g.fill_pct());
    xml += &integer_item("glass_outline_pct", g.shell("outline_opacity_pct", 14));
    // The keyboard takes the shell panel's fill, not the Portal's focused-surface override.
    xml += &integer("keyboard_panel_pct", g.shell("fill_opacity_pct", 22));
    xml += &integer(
        "keyboard_selection_pct",
        g.shell("selection_opacity_pct", 65),
    );
    let acrylic = support::at(g.data, "theme.acrylic").and_then(Value::as_bool);
    xml += &boolean("keyboard_acrylic", acrylic != Some(false));
    xml += &boolean("is_dark_theme", !g.light);
    xml + "</resources>\n"
}

fn brand_xml(data: &Value) -> Result<String, String> {
    let printable = regex::Regex::new(r"^(?:[^\p{C}\p{Z}]| )*$").map_err(|e| e.to_string())?;
    let field = |key: &str| {
        support::at(data, &format!("desktop.portal.gecko.{key}"))
            .and_then(Value::as_str)
            .filter(|s| printable.is_match(s) && !s.trim().is_empty())
            .map(|s| escape(s.trim()))
            .ok_or_else(|| format!("missing or invalid [desktop.portal.gecko].{key}"))
    };
    let (name, short_name) = (field("name")?, field("short_name")?);
    Ok(resources("")
        + &format!("    <string name=\"app_name\">{name}</string>\n")
        + &format!("    <string name=\"app_short_name\">{short_name}</string>\n")
        + "</resources>\n")
}

/// Desktop status-island defaults and pinned-app order.
fn launcher_xml(data: &Value) -> Result<String, String> {
    let mut xml = format!(
        "{XML_HEAD}<!-- Generated from desktop.topbar and theme.shell.dock_pinned. -->\n<resources>\n"
    );
    for (name, path) in [
        ("show_network", "visibility.network"),
        ("show_batteries", "visibility.batteries"),
        ("show_clock", "visibility.clock"),
        ("show_date", "visibility.date"),
        ("show_notifications", "visibility.notifications"),
        ("show_power", "visibility.power"),
        ("clock_24h", "clock_24h"),
        ("show_seconds", "show_seconds"),
    ] {
        let on = support::at(data, &format!("desktop.topbar.{path}")).and_then(Value::as_bool);
        xml += &format!(
            "    <bool name=\"mios_launcher_{name}\">{}</bool>\n",
            on == Some(true)
        );
    }
    let date_format = match support::at(data, "desktop.topbar.date_format") {
        None => "ddd d MMM".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Datetime(d)) => d.to_string().replace('T', " "),
        Some(other) => pyfmt::repr(&serde_json::to_value(other).map_err(|e| e.to_string())?),
    };
    xml += &format!(
        "    <string name=\"mios_launcher_date_format\" translatable=\"false\">{}</string>\n",
        escape(&date_format.replace("ddd", "EEE"))
    );
    xml += "    <string-array name=\"mios_launcher_desktop_dock\" translatable=\"false\">\n";
    if let Some(pinned) = support::at(data, "theme.shell.dock_pinned") {
        let pinned = pinned
            .as_array()
            .ok_or("[theme.shell].dock_pinned must be a list")?;
        for app in pinned.iter().filter_map(Value::as_str) {
            xml += &format!("        <item>{}</item>\n", escape(app));
        }
    }
    Ok(xml + "    </string-array>\n</resources>\n")
}

fn action_glyphs(root: &Path) -> Result<Files, String> {
    let source = root.join("usr/share/mios/theme/application-glyphs.json");
    let spec: serde_json::Value = serde_json::from_str(&support::text(&source)?)
        .map_err(|e| format!("{}: {e}", source.display()))?;
    let schema = || format!("{}: unsupported glyph schema", source.display());
    let size = |v: &serde_json::Value| v.as_f64().filter(|v| *v > 0.0).ok_or_else(schema);
    let Some([x, y, width, height]) = spec["viewBox"].as_array().map(Vec::as_slice) else {
        return Err(schema());
    };
    let zero = json!(0);
    if !pyfmt::py_eq(&spec["version"], &json!(1))
        || !pyfmt::py_eq(x, &zero)
        || !pyfmt::py_eq(y, &zero)
    {
        return Err(schema());
    }
    let (width, height) = (general(size(width)?), general(size(height)?));
    let stroke = general(size(&spec["strokeWidth"])?);
    let glyphs = spec["glyphs"].as_object().ok_or_else(schema)?;
    let mut files = Files::new();
    for name in ACTION_GLYPHS {
        let paths: Vec<&str> = glyphs
            .get(name)
            .and_then(|paths| paths.as_array())
            .and_then(|paths| paths.iter().map(serde_json::Value::as_str).collect())
            .filter(|paths: &Vec<&str>| {
                !paths.is_empty()
                    && paths.iter().all(|p| {
                        !p.is_empty()
                            && p.chars()
                                .all(|c| "MLHVCAZmlhvcaz0123456789.,+ -".contains(c))
                    })
            })
            .ok_or_else(|| format!("{}: missing or invalid glyph {name}", source.display()))?;
        let mirrored = match name {
            "back" | "forward" => " android:autoMirrored=\"true\"",
            _ => "",
        };
        let mut xml = format!(
            "{XML_HEAD}<!-- Generated from usr/share/mios/theme/application-glyphs.json. -->\n\
             <vector xmlns:android=\"http://schemas.android.com/apk/res/android\"\n    \
             android:width=\"{width}dp\" android:height=\"{height}dp\"\n    \
             android:viewportWidth=\"{width}\" android:viewportHeight=\"{height}\"{mirrored}>\n"
        );
        for path in paths {
            xml += &format!(
                "    <path android:pathData=\"{path}\" android:fillColor=\"@android:color/transparent\" \
                 android:strokeColor=\"@android:color/white\" android:strokeWidth=\"{stroke}\" \
                 android:strokeLineCap=\"round\" android:strokeLineJoin=\"round\"/>\n"
            );
        }
        files.insert(
            format!("drawable/portal_glyph_{}.xml", name.replace('-', "_")),
            (xml + "</vector>\n").into_bytes(),
        );
    }
    Ok(files)
}

const ADAPTIVE_ICON: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by mios-gen render-android-portal-themes.py. Do not edit by hand. -->
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@color/mios_icon_bg" />
    <foreground android:drawable="@mipmap/ic_launcher_foreground" />
</adaptive-icon>
"#;

fn icons(root: &Path) -> Result<Files, String> {
    let source = root.join("usr/share/mios/portal/icon-512.png");
    if !source.is_file() {
        return Err(format!("missing Portal icon source: {}", source.display()));
    }
    let bytes = std::fs::read(&source).map_err(|e| format!("{}: {e}", source.display()))?;
    let (src, width) = png::decode(&bytes)
        .ok_or_else(|| format!("cannot identify image file '{}'", source.display()))?;
    let mut files = Files::new();
    for (density, legacy_px, foreground_px) in ICON_DENSITIES {
        let mut put = |name: &str, pixels: &[[u8; 4]], side: usize| {
            files.insert(
                format!("mipmap-{density}/{name}.png"),
                png::encode(pixels.as_flattened(), side, 4),
            );
        };
        let mut icon = png::resize(src.clone(), width, legacy_px);
        put("ic_launcher", &icon, legacy_px);

        for (row, half) in icon
            .chunks_exact_mut(legacy_px)
            .zip(circle_margins(legacy_px))
        {
            row[..half].fill([0; 4]);
            row[legacy_px - half..].fill([0; 4]);
        }
        put("ic_launcher_round", &icon, legacy_px);

        // The adaptive icon's 72dp safe zone inside its 108dp canvas.
        let inner_px = foreground_px * 72 / 108;
        let inner = png::resize(src.clone(), width, inner_px);
        let offset = (foreground_px - inner_px) / 2;
        let mut canvas = vec![[0; 4]; foreground_px * foreground_px];
        for (row, line) in canvas
            .chunks_exact_mut(foreground_px)
            .skip(offset)
            .zip(inner.chunks_exact(inner_px))
        {
            for (to, from) in row[offset..].iter_mut().zip(line) {
                *to = from.map(|c| png::div255(u32::from(c) * u32::from(from[3])) as u8);
            }
        }
        put("ic_launcher_foreground", &canvas, foreground_px);
    }
    for name in ["ic_launcher", "ic_launcher_round"] {
        files.insert(
            format!("mipmap-anydpi-v26/{name}.xml"),
            ADAPTIVE_ICON.into(),
        );
    }
    Ok(files)
}

/// For each row of a `size` square, the pixels left of its inscribed circle. The outline steps
/// inward on a half-pixel grid, always to the neighbour nearest the true curve.
fn circle_margins(size: usize) -> Vec<usize> {
    let d = size as i64 - 1;
    let miss = |x: i64, y: i64| (d * d * (x * x + y * y) - d * d * d * d).abs();
    let mut margins = vec![0; size];
    let (mut x, mut y) = (d, d % 2);
    let mut widest = -1;
    loop {
        if y != widest {
            widest = y;
            let margin = ((d - x) / 2) as usize;
            margins[((d - y) / 2) as usize] = margin;
            margins[((d + y) / 2) as usize] = margin;
        }
        if x == d % 2 && y == d {
            return margins;
        }
        let mut next = (x, y + 2);
        if x > 1 {
            for step in [(x - 2, y + 2), (x - 2, y)] {
                if miss(next.0, next.1) > miss(step.0, step.1) {
                    next = step;
                }
            }
        }
        (x, y) = next;
    }
}

pub(super) fn render_all(data: &Value, root: &Path, include_icons: bool) -> Result<Files, String> {
    let icon_bg = support::at(data, "colors.bg").map_or(Some([0x36, 0x34, 0x50]), parse_hex);
    let icon_bg = icon_bg.ok_or("missing or invalid [colors].bg for launcher icon background")?;
    let mut files = Files::new();
    for (light, qualifier) in [(true, "values"), (false, "values-night")] {
        let glass = Glass::new(data, light);
        let palette = resolve_palette(data, glass.mode())?;
        let mut colors = theme_colors(&palette, &glass);
        if light {
            colors.push(("mios_icon_bg", hex(icon_bg)));
        }
        files.insert(
            format!("{qualifier}/mios_theme_generated.xml"),
            colors_xml(&colors, glass.mode()).into_bytes(),
        );
        files.insert(
            format!("{qualifier}/mios_glass_generated.xml"),
            glass_xml(&glass, &palette).into_bytes(),
        );
    }
    files.insert(
        "values/mios_brand_generated.xml".into(),
        brand_xml(data)?.into_bytes(),
    );
    files.insert(
        "values/mios_launcher_layout_generated.xml".into(),
        launcher_xml(data)?.into_bytes(),
    );
    files.extend(action_glyphs(root)?);
    if include_icons {
        files.extend(icons(root)?);
    }
    Ok(files)
}

/// The vendor tier of the tree at `root`; MIOS_VENDOR_TOML and MIOS_VENDOR_TOML_D override it.
fn vendor_tree(root: &Path) -> Result<Value, String> {
    let path = |name: &str, default: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map_or_else(|| root.join(default), PathBuf::from)
    };
    let mut layers = vec![path("MIOS_VENDOR_TOML", "usr/share/mios/mios.toml")];
    let fragments = path("MIOS_VENDOR_TOML_D", "usr/lib/mios/mios.d");
    layers.extend(mios_resolver::layers::fragments(&fragments));
    mios_resolver::layers::merge_layer_files(&layers).map_err(|e| e.to_string())
}

/// Whether `path` holds `want`. A PNG may be deflated differently, which depends on the
/// compressor that wrote it; its scanlines and every other chunk must be the same.
fn matches(path: &Path, want: &[u8]) -> bool {
    support::current(path, want)
        || path.extension().is_some_and(|e| e == "png")
            && std::fs::read(path)
                .is_ok_and(|have| png::parts(&have).is_some_and(|h| png::parts(want) == Some(h)))
}

fn write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

fn run(root: &Path, args: &Args) -> Result<(), String> {
    let files = render_all(&vendor_tree(root)?, root, !args.no_icons)?;
    let out: PathBuf = args
        .out
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    for (name, content) in files {
        let path = out.join(name);
        if !args.check {
            write(&path, &content).map_err(|e| format!("{}: {e}", path.display()))?;
        } else if !matches(&path, &content) {
            return Err(format!("{} differs from current MiOS SSOT", path.display()));
        }
        writeln!(std::io::stdout(), "{}", path.display()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn main(argv: &[String]) -> i32 {
    let name = std::iter::once("render-android-portal-themes.py");
    let args = match Args::try_parse_from(name.chain(argv.iter().map(String::as_str))) {
        Ok(args) => args,
        Err(e) => {
            // Nothing is left to tell the caller if its terminal is gone.
            let _ = e.print();
            return e.exit_code();
        }
    };
    match run(&support::root(), &args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Android Portal theme export failed: {e}");
            1
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    /// The shipped settings with `changes` (TOML) laid over them.
    pub fn shipped_with(changes: &str) -> Value {
        let mut data = vendor_tree(&repo()).unwrap();
        mios_resolver::merge::deep_merge(&mut data, changes.parse().unwrap());
        mios_resolver::palette::apply_named(&mut data);
        data
    }

    pub const NAMED_PALETTE: &str = r##"
[theme]
palette_name = "custom"
shell.corner_power = 3.2
[theme.palettes.custom]
bg = "#111827"
fg = "#F9FAFB"
canvas = "#111827"
accent = "#1F2937"
silver = "#F3F4F6"
light = { bg = "colors.silver", fg = "colors.bg", canvas = "colors.silver" }
"##;

    /// The named values of one resource folder, without their `mios_`.
    pub fn values(files: &Files, folder: &str) -> BTreeMap<String, String> {
        let entry = regex::Regex::new(r#"<\w+ name="(?:mios_)?(\w+)"[^>]*>([^<]*)</"#).unwrap();
        files
            .iter()
            .filter(|(path, _)| path.starts_with(&format!("{folder}/")))
            .flat_map(|(_, text)| {
                let text = std::str::from_utf8(text).unwrap();
                entry
                    .captures_iter(text)
                    .map(|c| (c[1].into(), c[2].into()))
            })
            .collect()
    }

    const SSOT: &str = r##"
[colors]
bg = "#363450"
fg = "#ede8df"
canvas = "#202030"
accent = "#1A407F"
cursor = "#F35C15"
success = "#3E7765"
warning = "#E0A030"
error = "#DC271B"
info = "#3D6BA8"
muted = "#948E8E"
subtle = "#B7C9D7"
silver = "#E0E0E0"

[theme.palette.dark]
bg = "#363450"

[theme.palette.light]
bg = "colors.fg"
fg = "colors.bg"

[theme.shell]
corner_power = 2.4
inset_px = 7
dock_pinned = ["mios-ai", "a&b", 3]

[theme.portal_style]
fs_sm_px = 12.25
hover_mix_pct = -1

[desktop.topbar]
clock_24h = true
visibility.clock = true

[desktop.portal.gecko]
name = " MiOS <Portal> "
short_name = "MiOS"

[desktop.hyprland.hyprglass.config]
default_preset = "frost"
edge_pass = 1.5
light.bevel_strength = 0.3

[desktop.hyprland.hyprglass.presets.frost]
inherits = "glass"
blur_iterations = 9
dark.palette_tint = "accent"
dark.tint_alpha = 0.33333
"##;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["usr/share/mios/theme", "usr/share/mios/portal"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        std::fs::write(dir.path().join("usr/share/mios/mios.toml"), SSOT).unwrap();
        let glyphs: BTreeMap<_, _> = ACTION_GLYPHS.iter().map(|n| (n, ["M0 0L4,4Z"])).collect();
        let spec = json!({"version": 1, "viewBox": [0, 0, 24, 20.5], "strokeWidth": 1.75, "glyphs": glyphs});
        std::fs::write(
            dir.path()
                .join("usr/share/mios/theme/application-glyphs.json"),
            spec.to_string(),
        )
        .unwrap();
        // 48 pixels wide, so the mdpi icon is a plain copy; every other size resamples.
        let icon: Vec<u8> = (0..48 * 48)
            .flat_map(|i| [i * 5, i / 48 * 5, i * i, i * 7].map(|c: usize| c as u8))
            .collect();
        std::fs::write(
            dir.path().join("usr/share/mios/portal/icon-512.png"),
            png::encode(&icon, 48, 4),
        )
        .unwrap();
        dir
    }

    fn args(dir: &tempfile::TempDir, check: bool) -> Args {
        Args {
            out: dir.path().join("res"),
            check,
            no_icons: false,
        }
    }

    /// Edits one source file of a clean tree and returns the finding.
    fn broken(file: &str, from: &str, to: &str) -> String {
        let dir = tree();
        let path = dir.path().join("usr/share/mios").join(file);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{from}");
        std::fs::write(&path, text.replacen(from, to, 1)).unwrap();
        let error = run(dir.path(), &args(&dir, false)).unwrap_err();
        assert!(!dir.path().join("res").exists(), "a refusal writes nothing");
        error.replace(&format!("{}/", dir.path().display()), "")
    }

    /// The checksum is that of the resources the Python generator wrote for this tree, with
    /// today's note on who generates them and each PNG as its scanlines.
    #[test]
    fn renders_what_the_python_did() {
        let dir = tree();
        let data = vendor_tree(dir.path()).unwrap();
        let mut crc = flate2::Crc::new();
        for (name, content) in render_all(&data, dir.path(), true).unwrap() {
            crc.update(name.as_bytes());
            crc.update(&png::parts(&content).map_or(content.clone(), |(_, data)| data));
        }
        assert_eq!(crc.sum(), 0x9b7e_7869);
    }

    #[test]
    fn check_accepts_what_was_written_and_refuses_a_change() {
        let dir = tree();
        run(dir.path(), &args(&dir, false)).unwrap();
        run(dir.path(), &args(&dir, true)).unwrap();
        let refused = |path: &Path| {
            assert_eq!(
                run(dir.path(), &args(&dir, true)),
                Err(format!("{} differs from current MiOS SSOT", path.display()))
            );
        };

        // Files are checked in name order, so the later one is changed first.
        let glass = dir.path().join("res/values/mios_glass_generated.xml");
        let mut text = std::fs::read(&glass).unwrap();
        text.push(b'\n');
        std::fs::write(&glass, text).unwrap();
        refused(&glass);
        let icon = dir.path().join("res/mipmap-hdpi/ic_launcher.png");
        std::fs::remove_file(&icon).unwrap();
        refused(&icon);
    }

    #[test]
    fn a_png_deflated_differently_is_the_same_icon() {
        let icon = |last: u8| {
            png::encode(
                &[[9, 8, 7, 6]; 3]
                    .concat()
                    .into_iter()
                    .chain([9, 8, 7, last])
                    .collect::<Vec<_>>(),
                2,
                4,
            )
        };
        let want = icon(6);
        let (_, data) = png::parts(&want).unwrap();
        let mut stored = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
        stored.write_all(&data).unwrap();
        let chunk = [b"IDAT", &stored.finish().unwrap()[..]].concat();
        let mut crc = flate2::Crc::new();
        crc.update(&chunk);
        let (start, end) = (&want[..33], &want[want.len() - 12..]);
        let length = (chunk.len() as u32 - 4).to_be_bytes();
        let mut other = [start, &length, &chunk, &crc.sum().to_be_bytes(), end].concat();
        assert_ne!(other, want);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("icon.png");
        std::fs::write(&path, &other).unwrap();
        assert!(matches(&path, &want));
        other.extend(end);
        std::fs::write(&path, &other).unwrap();
        assert!(!matches(&path, &want));
        std::fs::write(&path, icon(7)).unwrap();
        assert!(!matches(&path, &want));
    }

    #[test]
    fn refuses_a_broken_ssot() {
        let toml = |from, to| broken("mios.toml", from, to);
        assert_eq!(
            toml("bg = \"#363450\"", "bg = \"#abc\""),
            "missing or invalid [colors].bg for launcher icon background"
        );
        assert_eq!(
            toml("[theme.palette.light]", "[theme.palette.pale]"),
            "missing [theme.palette.light]"
        );
        assert_eq!(
            toml("bg = \"colors.fg\"", "bg = \"colors.gone\""),
            "light theme needs a valid #RRGGBB value for bg"
        );
        assert_eq!(
            toml("bg = \"colors.fg\"", "bg = \"colors.bg\""),
            "light theme has identical foreground and background"
        );
        assert_eq!(
            toml("muted = \"#948E8E\"", ""),
            "light theme missing required #RRGGBB color muted"
        );
        assert_eq!(
            toml("name = \" MiOS <Portal> \"", "name = \"Mi\\u00A0OS\""),
            "missing or invalid [desktop.portal.gecko].name"
        );
        assert_eq!(
            toml("short_name = \"MiOS\"", "short_name = \"  \""),
            "missing or invalid [desktop.portal.gecko].short_name"
        );
    }

    #[test]
    fn a_repeated_flag_is_accepted() {
        let argv = ["x", "--out", "a", "--check", "--check", "--ou", "b", "--no"];
        let args = Args::try_parse_from(argv).unwrap();
        assert_eq!(args.out, Path::new("b"));
        assert!(args.check && args.no_icons);
    }

    #[test]
    fn refuses_broken_artwork() {
        let glyphs = |from, to| broken("theme/application-glyphs.json", from, to);
        let file = "usr/share/mios/theme/application-glyphs.json";
        assert_eq!(
            glyphs("\"version\":1", "\"version\":2"),
            format!("{file}: unsupported glyph schema")
        );
        assert_eq!(
            glyphs("\"mic\":[\"M0 0L4,4Z\"]", "\"mic\":[\"M0 0<\"]"),
            format!("{file}: missing or invalid glyph mic")
        );
        let dir = tree();
        let icon = dir.path().join("usr/share/mios/portal/icon-512.png");
        std::fs::remove_file(&icon).unwrap();
        assert_eq!(
            run(dir.path(), &args(&dir, false)),
            Err(format!("missing Portal icon source: {}", icon.display()))
        );
    }

    #[test]
    fn numbers_render_as_python_formats_them() {
        for (value, want) in [
            (24.0, "24"),
            (1.75, "1.75"),
            (0.00001234567, "1.23457e-05"),
            (1234567.0, "1.23457e+06"),
            (999999.5, "1e+06"),
        ] {
            assert_eq!(general(value), want);
        }
        assert_eq!(round4(0.00015), 0.0001);
        assert_eq!(round4(0.03125), 0.0312);
        assert_eq!(trimmed(-0.0), "-0");
        assert_eq!(trimmed(100.0), "100");
    }

    #[test]
    fn the_committed_resources_match_the_ssot() {
        let args = Args {
            out: repo().join("tools/mios-portal-app/app/src/main/res"),
            check: true,
            no_icons: false,
        };
        run(&repo(), &args).unwrap();
    }

    #[test]
    fn the_shipped_look_and_glyphs() {
        const LOOK: &str = "
            corner_radius 28dp 28dp
            corner_radius_sm 22dp 22dp
            portal_radius 20dp 20dp
            dock_height 56dp 56dp
            top_height 28dp 28dp
            top_width 640dp 640dp
            app_icon_size 32dp 32dp
            app_tile_size 88dp 88dp
            drawer_pane_margin 48dp 48dp
            hero_size 48dp 48dp
            panel_pinned_gap 2dp 2dp
            panel_min_height 224dp 224dp
            agent_glow_bloom 0dp 0dp
            panel_transition_ms 220 220
            agent_glow_paused_alpha_pct 45 45
            agent_glow_enabled true true
            edge_pass_width 8dp 8dp
            blur_vibrancy_darkness 0.08 0.08
            inactive_opacity 0.93 0.93
            dim_strength 0.05 0.05
            shell_scrim_pct 60 60
            edge_pass 1 1
            refraction_flow 0.6 0.6
            glass_frost_sigma 1.4142 1.4142
            blur_contrast 1.08 1.08
            blur_brightness 0.88 0.88
            adaptive_dim 0 0.1
            tint_alpha 0 0.08
            glass_brightness 1.12 1
            glass_contrast 0.92 1
        ";
        let data = shipped_with("");
        let files = render_all(&data, &repo(), false).unwrap();
        let (light, dark) = (values(&files, "values"), values(&files, "values-night"));
        for line in LOOK.trim().lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            let day = &light[words[0]];
            let night = dark.get(words[0]).unwrap_or(day);
            assert_eq!([day, night], words[1..], "{line}");
        }
        for (name, key) in [("app_name", "name"), ("app_short_name", "short_name")] {
            let want = support::at(&data, &format!("desktop.portal.gecko.{key}"));
            assert_eq!(want.and_then(Value::as_str), Some(&*light[name]));
        }

        let colour = regex::Regex::new("^#([0-9A-F]{6}|[0-9A-F]{8})$").unwrap();
        let colours = |all: &BTreeMap<String, String>| -> Vec<String> {
            let mut names: Vec<String> = all
                .iter()
                .filter(|(_, v)| v.starts_with('#'))
                .inspect(|(name, v)| assert!(colour.is_match(v), "{name} {v}"))
                .map(|(name, _)| name.clone())
                .collect();
            names.retain(|name| name != "icon_bg");
            names
        };
        assert_eq!(colours(&light), colours(&dark));
        for name in "glass_fill glass_tint glass_outline glass_specular glass_bevel_light glass_bevel_shadow \
            glass_fresnel glass_chroma_top glass_elevation_shadow backdrop_glow_panel backdrop_glow_ok \
            agent_glow_0 agent_glow_1 agent_glow_2"
            .split_whitespace()
        {
            assert!(colours(&light).iter().any(|n| n == name), "{name}");
        }
        for name in ["page_bg", "text_primary"] {
            assert_ne!(light[name], dark[name], "{name}");
        }

        let catalog = repo().join("usr/share/mios/theme/application-glyphs.json");
        let catalog: serde_json::Value =
            serde_json::from_slice(&std::fs::read(catalog).unwrap()).unwrap();
        let path = regex::Regex::new(r#"pathData="([^"]*)""#).unwrap();
        let glyphs = files.iter().filter_map(|(file, text)| {
            let name = file
                .strip_prefix("drawable/portal_glyph_")?
                .strip_suffix(".xml")?;
            Some((name.replace('_', "-"), std::str::from_utf8(text).unwrap()))
        });
        let mut count = 0;
        for (name, xml) in glyphs {
            let paths: Vec<&str> = path
                .captures_iter(xml)
                .map(|c| c.get(1).unwrap().as_str())
                .collect();
            assert_eq!(json!(paths), catalog["glyphs"][&name], "{name}");
            assert!(xml.contains(r#"android:width="24dp" android:height="24dp""#));
            let turns = ["back", "forward"].contains(&&*name);
            assert_eq!(xml.contains(r#"autoMirrored="true""#), turns, "{name}");
            let width = format!(r#"strokeWidth="{}""#, catalog["strokeWidth"]);
            assert_eq!(xml.matches(&width).count(), paths.len(), "{name}");
            count += 1;
        }
        assert_eq!(count, 15);
    }

    /// Changed settings, and the light and dark values they must give.
    #[test]
    fn settings_reach_the_resources() {
        let frost = |strength: f64, passes: f64| {
            format!("[desktop.hyprland.hyprglass.presets.mios]\nblur_strength = {strength:?}\nblur_iterations = {passes:?}")
        };
        let both = |name: &'static str, want: &'static str| (name, want, want);
        for (changes, wanted) in [
            (
                "[desktop.topbar]\nclock_24h = false\nvisibility = { network = true, clock = false, date = false }",
                vec![
                    both("launcher_show_network", "true"),
                    both("launcher_show_date", "false"),
                    both("launcher_clock_24h", "false"),
                ],
            ),
            (
                "[theme]\nacrylic = false\n[theme.shell]\nfill_opacity_pct = 31\n\
                 selection_opacity_pct = 47\nglass_states.focused_pct = 80",
                vec![
                    both("keyboard_panel_pct", "31"),
                    both("keyboard_selection_pct", "47"),
                    both("glass_fill_pct", "80"),
                    both("keyboard_acrylic", "false"),
                ],
            ),
            (
                NAMED_PALETTE,
                vec![
                    ("keyboard_bg", "#F3F4F6", "#111827"),
                    both("corner_power", "3.2"),
                ],
            ),
            (&frost(0.0, 3.0), vec![both("glass_frost_sigma", "0")]),
            (&frost(1.0, 0.2), vec![both("glass_frost_sigma", "4")]),
            (&frost(1.0, 99.0), vec![both("glass_frost_sigma", "8.9443")]),
        ] {
            let files = render_all(&shipped_with(changes), &repo(), false).unwrap();
            let (light, dark) = (values(&files, "values"), values(&files, "values-night"));
            for (name, day, night) in wanted {
                assert_eq!(light[name], day, "{name} with {changes}");
                assert_eq!(dark.get(name).unwrap_or(&light[name]), night, "{name} at night with {changes}");
            }
        }
        let pinned = "theme.shell.dock_pinned = ['mios-ai', 'mios-portal', 'mios-terminal']";
        let files = render_all(&shipped_with(pinned), &repo(), false).unwrap();
        let layout = &files["values/mios_launcher_layout_generated.xml"];
        let items: Vec<&str> = std::str::from_utf8(layout)
            .unwrap()
            .lines()
            .filter_map(|l| l.trim().strip_prefix("<item>")?.strip_suffix("</item>"))
            .collect();
        assert_eq!(items, ["mios-ai", "mios-portal", "mios-terminal"]);
    }
}
