// AI-hint: The look of the Portal's pages, resolved from the desktop's own glass preset, and the wallpaper's palette and motion.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, tools/native/mios-gen/src/render.rs, usr/lib/mios/ts/portal/styles.ts
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use super::{entries, on, pattern, rows, str_of};

/// The page's glass terms; the toned ones (the last three) usually live in a theme table.
const GLASS_KEYS: [&str; 12] = [
    "blur_strength",
    "blur_iterations",
    "specular_strength",
    "specular_angle",
    "bevel_strength",
    "bevel_shadow",
    "bevel_size",
    "bevel_angle",
    "fresnel_strength",
    "brightness",
    "contrast",
    "saturation",
];

/// A palette role of a theme table (palette_<role>, <role>_alpha) and what it falls back to, as the browser chrome and
/// the desktop shell read it.
const GLASS_ROLES: [(&str, &str, f64); 3] = [
    ("tint", "bg", 0.0),
    ("bevel", "fg", 1.0),
    ("fresnel", "subtle", 1.0),
];

/// Hyprglass' own fallback for a term, the same as mios-gen's HYPRGLASS_{DARK,LIGHT,GLOBAL}_DEFAULTS.
fn hyprglass_default(theme: &str, key: &str) -> f64 {
    match (theme, key) {
        ("dark", "brightness") => 0.82,
        ("dark", "contrast") => 0.90,
        ("dark", "saturation") => 0.80,
        ("light", "brightness") => 1.12,
        ("light", "contrast") => 0.92,
        ("light", "saturation") => 0.85,
        (_, "blur_strength") => 2.0,
        (_, "blur_iterations") => 3.0,
        (_, "fresnel_strength") => 0.6,
        (_, "specular_strength") => 0.8,
        (_, "bevel_size") => 6.0,
        (_, "bevel_angle") => 315.0,
        _ => 0.0,
    }
}

/// Hyprglass' built-in preset `glass`, the same as mios-gen's HYPRGLASS_BUILTIN_GLASS.
fn hyprglass_glass(key: &str) -> Option<f64> {
    match key {
        "blur_strength" => Some(1.0),
        "blur_iterations" => Some(2.0),
        "fresnel_strength" => Some(0.4),
        "specular_strength" => Some(0.8),
        _ => None,
    }
}

fn round4(value: f64) -> f64 {
    format!("{value:.4}").parse().unwrap_or(value)
}

/// The default preset's `inherits` chain, and whether it ends in hyprglass' built-in `glass`.
fn preset_chain(glass: &Value) -> (Vec<&Value>, bool) {
    let mut chain = Vec::new();
    let mut name = glass["config"]["default_preset"].as_str().or(Some("mios"));
    while let Some(preset) = name.filter(|_| chain.len() < 8) {
        let table = &glass["presets"][preset];
        if !table.is_object() {
            return (chain, preset == "glass");
        }
        chain.push(table);
        name = table["inherits"].as_str();
    }
    (chain, false)
}

/// One glass theme: every term the page draws, and the palette roles as [colors] names.
fn glass_theme(
    chain: &[&Value],
    builtin: bool,
    config: &Value,
    colors: &Value,
    theme: &str,
) -> Value {
    static COLOR_NAME: LazyLock<Regex> = LazyLock::new(|| pattern("^[a-z][a-z0-9_]{0,40}$"));
    let own = |table: &Value, key: &str| table[theme][key].as_f64().or_else(|| table[key].as_f64());
    let term = |key: &str| {
        let set = chain.iter().find_map(|preset| own(preset, key));
        set.or_else(|| hyprglass_glass(key).filter(|_| builtin))
            .or_else(|| own(config, key))
            .unwrap_or_else(|| hyprglass_default(theme, key))
    };
    let mut out: Map<String, Value> = GLASS_KEYS
        .iter()
        .map(|key| (key.to_string(), round4(term(key)).into()))
        .collect();
    for (role, fallback, full) in GLASS_ROLES {
        let look = chain.iter().map(|preset| &preset[theme]);
        let look = look
            .filter_map(|look| Some((look[format!("palette_{role}")].as_str()?, look)))
            .next();
        let (name, alpha) = look.map_or((fallback, full), |(name, look)| {
            (name, look[format!("{role}_alpha")].as_f64().unwrap_or(full))
        });
        let known = colors[name].is_string() && COLOR_NAME.is_match(name);
        let name = if known { name } else { fallback };
        out.insert(
            role.into(),
            json!({"name": name, "alpha": round4(alpha.clamp(0.0, 1.0))}),
        );
    }
    let frost = glass_frost(term("blur_strength"), term("blur_iterations"));
    out.insert("frost".into(), frost.into());
    out.into()
}

/// Hyprglass' frost as one gaussian, in device pixels: `blur_iterations` passes of a kernel `blur_strength` x 12 wide,
/// sigma a third of it. mios-gen and the browser chrome use the same formula.
fn glass_frost(strength: f64, iterations: f64) -> f64 {
    round4(4.0 * round4(strength).max(0.0) * round4(iterations).clamp(1.0, 5.0).sqrt())
}

/// The page's glass: the panel sizes, and the desktop's glass preset for the `dark` and `light` themes.
/// `theme` is absent when no preset is configured.
pub fn glass_tokens(merged: &Value) -> Value {
    let theme = &merged["theme"];
    let (shell, portal) = (&theme["shell"], &theme["portal_style"]);
    // Portal style values only fill gaps on older hosts. All viewports share the desktop window corner.
    let rounding = &merged["desktop"]["hyprland"]["config"]["decoration"]["rounding"];
    let choices: [(&str, &[&Value]); 7] = [
        (
            "radius",
            &[rounding, &portal["radius_px"], &portal["rad_px"]],
        ),
        ("inset", &[&shell["inset_px"], &portal["inset_px"]]),
        ("dock_height", &[&shell["dock_height_px"]]),
        ("edge_margin", &[&shell["edge_margin_px"]]),
        (
            "fill",
            &[
                &shell["glass_states"]["focused_pct"],
                &shell["fill_opacity_pct"],
                &portal["fill_opacity_pct"],
                &portal["fill_pct"],
            ],
        ),
        (
            "outline",
            &[
                &shell["outline_opacity_pct"],
                &portal["outline_opacity_pct"],
                &portal["outline_pct"],
            ],
        ),
        ("page", &[&theme["web"]["page_opacity_pct"]]),
    ];
    let mut out = Map::new();
    for (key, values) in choices {
        if let Some(size) = values
            .iter()
            .find_map(|v| v.as_i64().filter(|size| *size >= 0))
        {
            out.insert(key.into(), size.into());
        }
    }
    if let Some(power) = shell["corner_power"]
        .as_f64()
        .filter(|p| (2.0..=10.0).contains(p))
    {
        out.insert("corner_power".into(), power.into());
    }
    let glass = &merged["desktop"]["hyprland"]["hyprglass"];
    let (chain, builtin) = preset_chain(glass);
    if chain.is_empty() {
        return out.into();
    }
    let config = &glass["config"];
    for name in ["dark", "light"] {
        let look = glass_theme(&chain, builtin, config, &merged["colors"], name);
        out.insert(name.into(), look);
    }
    let known = |mode: &Value| {
        mode.as_str()
            .filter(|m| ["dark", "light"].contains(m))
            .map(str::to_owned)
    };
    let mode = known(&theme["mode"]).or_else(|| known(&config["default_theme"]));
    out.insert("theme".into(), mode.unwrap_or_else(|| "dark".into()).into());
    let edge = |key: &str, most: f64| round4(config[key].as_f64().unwrap_or(0.0).clamp(0.0, most));
    out.insert("edge_pass".into(), edge("edge_pass", 4.0).into());
    out.insert("edge_width".into(), edge("edge_pass_width", 256.0).into());
    out.into()
}

/// The wallpaper's palette and motion as its page takes them, never a path; {} when it is off or one value is unusable.
pub(super) fn wallpaper_params(merged: &Value) -> Value {
    wallpaper(merged).unwrap_or_default().into()
}

fn wallpaper(merged: &Value) -> Option<Map<String, Value>> {
    static COLOR: LazyLock<Regex> = LazyLock::new(|| pattern("^#[0-9A-Fa-f]{6}$"));
    let branding = &merged["branding"];
    if !on(&branding["living_wallpaper"]) || str_of(&branding["living_wallpaper_mode"]) != "shader"
    {
        return None;
    }
    let color = |value: &Value| {
        let text = value.as_str().filter(|text| COLOR.is_match(text))?;
        Some(Value::from(&text[1..]))
    };
    let palette = &merged["colors"];
    let theme = &merged["theme"]["wallpaper"];
    let motion = &theme["motion"];
    let mut params = Map::new();
    for slot in 0..16 {
        let prefix = format!("ansi_{slot}_");
        let mut found = entries(palette).filter(|(key, _)| key.starts_with(&prefix));
        let (Some((_, value)), None) = (found.next(), found.next()) else {
            return None;
        };
        params.insert(format!("a{slot}"), color(value)?);
    }
    for role in ["bg", "fg"] {
        params.insert(role.into(), color(&palette[role])?);
    }
    for (key, value, low, high) in [
        ("fps", &theme["framerate"], 1.0, 240.0),
        ("mobileFps", &theme["edge_mobile_fps"], 1.0, 30.0),
        ("speed", &motion["speed"], 0.0, 10.0),
        ("dpr", &motion["dpr_cap"], 0.25, 8.0),
        ("sim", &motion["sim_scale"], 0.05, 2.0),
        ("nativeSim", &theme["native"]["sim_scale"], 0.05, 2.0),
        ("n", &motion["emitters"], 1.0, 24.0),
    ] {
        let number = value.as_f64().filter(|n| (low..=high).contains(n))?;
        params.insert(key.into(), number.into());
    }
    let weights = rows(&motion["weights"]);
    if weights.len() != 16 {
        return None;
    }
    for (slot, weight) in weights.iter().enumerate() {
        let weight = weight.as_f64().filter(|n| (0.0..=1.0).contains(n))?;
        params.insert(format!("w{slot}"), weight.into());
    }
    Some(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Value {
        json!({
            "theme": {"mode": "light", "shell": {"inset_px": 6, "corner_power": 4, "glass_states": {"focused_pct": 19}},
                      "portal_style": {"radius_px": 13, "fill_pct": 1}},
            "colors": {"bg": "#000000", "fg": "#ffffff", "subtle": "#888888"},
            "desktop": {"hyprland": {
                "config": {"decoration": {"rounding": -1}},
                "hyprglass": {
                    "config": {"edge_pass": 9, "edge_pass_width": 8, "contrast": 0.7},
                    "presets": {
                        "mios": {"inherits": "base", "blur_strength": 0.25, "saturation": 0.5,
                                 "dark": {"palette_tint": "nope", "tint_alpha": 3, "saturation": 0.9}},
                        "base": {"inherits": "glass", "blur_iterations": 4,
                                 "light": {"palette_tint": "fg", "tint_alpha": 0.2}},
                    }}}},
        })
    }

    #[test]
    fn the_preset_chain_ends_in_the_plugins_own_values() {
        let got = glass_tokens(&settings());
        // What the Python gives for the same settings.
        let want = json!({
            "radius": 13, "inset": 6, "fill": 19, "corner_power": 4.0,
            "dark": {"blur_strength": 0.25, "blur_iterations": 4.0, "specular_strength": 0.8, "specular_angle": 0.0,
                     "bevel_strength": 0.0, "bevel_shadow": 0.0, "bevel_size": 6.0, "bevel_angle": 315.0,
                     "fresnel_strength": 0.4, "brightness": 0.82, "contrast": 0.7, "saturation": 0.9,
                     "tint": {"name": "bg", "alpha": 1.0}, "bevel": {"name": "fg", "alpha": 1.0},
                     "fresnel": {"name": "subtle", "alpha": 1.0}, "frost": 2.0},
            "light": {"blur_strength": 0.25, "blur_iterations": 4.0, "specular_strength": 0.8, "specular_angle": 0.0,
                      "bevel_strength": 0.0, "bevel_shadow": 0.0, "bevel_size": 6.0, "bevel_angle": 315.0,
                      "fresnel_strength": 0.4, "brightness": 1.12, "contrast": 0.7, "saturation": 0.5,
                      "tint": {"name": "fg", "alpha": 0.2}, "bevel": {"name": "fg", "alpha": 1.0},
                      "fresnel": {"name": "subtle", "alpha": 1.0}, "frost": 2.0},
            "theme": "light", "edge_pass": 4.0, "edge_width": 8.0,
        });
        assert_eq!(got.to_string(), want.to_string());
        assert_eq!(glass_tokens(&json!({})), json!({}));
    }

    #[test]
    fn a_preset_that_inherits_itself_ends() {
        let mut settings = settings();
        settings["desktop"]["hyprland"]["hyprglass"]["presets"]["base"]["inherits"] = "mios".into();
        assert_eq!(glass_tokens(&settings)["dark"]["fresnel_strength"], 0.6);
    }

    #[test]
    fn the_wallpaper_gets_all_its_values_or_none() {
        let mut colors: Map<String, Value> = (0..16)
            .map(|slot| (format!("ansi_{slot}_x"), format!("#00000{slot:x}").into()))
            .collect();
        colors.insert("bg".into(), "#111111".into());
        colors.insert("fg".into(), "#222222".into());
        let weights = vec![0.5; 16];
        let on = json!({
            "branding": {"living_wallpaper": true, "living_wallpaper_mode": "shader"}, "colors": colors,
            "theme": {"wallpaper": {
                "framerate": 60, "edge_mobile_fps": 30, "html_path": "/hush", "native": {"sim_scale": 0.5},
                "motion": {"speed": 1, "dpr_cap": 2, "sim_scale": 0.25, "emitters": 7, "weights": weights}}},
        });
        let params = wallpaper_params(&on);
        assert_eq!(
            (&params["a10"], &params["bg"]),
            (&"00000a".into(), &"111111".into())
        );
        assert_eq!(
            (&params["fps"], &params["w15"]),
            (&json!(60.0), &json!(0.5))
        );
        assert!(!params.to_string().contains("hush"));
        for (path, value) in [
            ("/branding/living_wallpaper_mode", json!("video")),
            ("/colors/ansi_0_x", json!("<script>")),
            ("/theme/wallpaper/motion/speed", json!(11)),
            ("/theme/wallpaper/motion/weights/3", json!(true)),
        ] {
            let mut off = on.clone();
            *off.pointer_mut(path).unwrap() = value;
            assert_eq!(wallpaper_params(&off), json!({}), "{path}");
        }
    }
}
