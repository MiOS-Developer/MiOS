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
// 1.4142 is the frost as the settings write it, to four places.
#[allow(clippy::approx_constant)]
mod tests {
    use super::super::tests::{set, shipped, table};
    use super::*;
    use crate::routing::portal_glass::{glass_head, roles_css, style_tokens};
    use std::process::Command;

    const TREE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    const PRESET: &str = "/desktop/hyprland/hyprglass/presets/mios";

    #[test]
    fn the_glass_and_the_wallpaper_are_the_desktops() {
        let settings = json!({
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
        });
        // What the Python gives for the same settings: the preset chain ends in the plugin's own values.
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
        assert_eq!(
            glass_tokens(&settings).to_string(),
            want.to_string(),
            "the inherited preset"
        );
        assert_eq!(glass_tokens(&json!({})), json!({}), "no settings");
        let changed: Vec<(String, Value, String, Value)> = table(json! {[
            ["/desktop/hyprland/hyprglass/presets/base/inherits", "mios", "/dark/fresnel_strength", 0.6],
            ["/desktop/hyprland/hyprglass/presets/mios/inherits", "glass", "/dark/frost", 1.4142],
            ["/desktop/hyprland/hyprglass/presets/mios/inherits", "glass", "/dark/specular_strength", 0.8],
            ["/desktop/hyprland/hyprglass/presets/base/specular_strength", 0.5, "/dark/specular_strength", 0.5],
            ["/desktop/hyprland/config/decoration/rounding", 37, "/radius", 37],
            ["/theme/shell/corner_power", "bogus", "/corner_power", null],
            ["/theme/mode", "dark", "/theme", "dark"],
        ]});
        for (path, value, seen, want) in changed {
            let mut settings = settings.clone();
            set(&mut settings, &path, value);
            let got = glass_tokens(&settings);
            let got = got.pointer(&seen).unwrap_or(&Value::Null);
            assert_eq!(got, &want, "{path} at {seen}");
        }

        let (_, settings) = shipped();
        let (got, preset) = (glass_tokens(&settings), settings.pointer(PRESET).unwrap());
        let config = &settings["desktop"]["hyprland"]["hyprglass"]["config"];
        let (dark, light, theme) = (&got["dark"], &got["light"], &settings["theme"]);
        let mut same = json! {[
            ["edge_pass", got["edge_pass"], config["edge_pass"]],
            ["edge_width", got["edge_width"], config["edge_pass_width"]],
            ["inset", got["inset"], theme["shell"]["inset_px"]],
            ["radius", got["radius"], settings["desktop"]["hyprland"]["config"]["decoration"]["rounding"]],
            ["page", got["page"], theme["web"]["page_opacity_pct"]],
            ["theme", got["theme"], theme["mode"]],
            ["frost", dark["frost"], 1.4142],
            ["saturation", dark["saturation"], preset["dark"]["saturation"]],
            // No light table in the preset: the plugin's light defaults, and no tint.
            ["light saturation", light["saturation"], 0.85],
            ["light tint", light["tint"]["alpha"], 0],
        ]};
        for key in GLASS_KEYS.iter().filter(|key| preset.get(**key).is_some()) {
            same.as_array_mut()
                .unwrap()
                .push(json!([key, dark[key], preset[key]]));
        }
        for role in ["tint", "bevel", "fresnel"] {
            let (name, alpha) = (format!("palette_{role}"), format!("{role}_alpha"));
            let look = json!([
                [role, dark[role]["name"], preset["dark"][name]],
                [role, dark[role]["alpha"], preset["dark"][alpha]]
            ]);
            same.as_array_mut().unwrap().extend(table(look));
        }
        let alike = |rows: Value| {
            for (label, got, want) in table::<(String, Value, Value)>(rows) {
                assert!(!want.is_null(), "{label}");
                assert!(
                    got == want || got.is_number() && got.as_f64() == want.as_f64(),
                    "{label}: {got} for {want}"
                );
            }
        };
        alike(same);
        for (strength, passes, want) in [(0.25, 2.0, 1.4142), (1.0, 3.0, 6.9282), (0.5, 1.0, 2.0)] {
            assert_eq!(
                glass_frost(strength, passes),
                want,
                "frost {strength} {passes}"
            );
        }

        // The desktop's generator holds the plugin's own values too.
        let source =
            std::fs::read_to_string(format!("{TREE}/tools/native/mios-gen/src/render.rs")).unwrap();
        let values = |name: &str| -> Value {
            let (_, rest) = source
                .split_once(&format!("const {name}: &[(&str, f64)] = &["))
                .unwrap();
            let rows = pattern(r#"\("([a-z_]+)",\s*([0-9_.]+)"#);
            let rows = rows.captures_iter(rest.split("];").next().unwrap());
            rows.map(|row| {
                (
                    row[1].to_owned(),
                    json!(row[2].replace('_', "").parse::<f64>().unwrap()),
                )
            })
            .collect()
        };
        let every = values("HYPRGLASS_GLOBAL_DEFAULTS");
        let builtin = values("HYPRGLASS_BUILTIN_GLASS");
        for (theme, own) in [
            ("dark", values("HYPRGLASS_DARK_DEFAULTS")),
            ("light", values("HYPRGLASS_LIGHT_DEFAULTS")),
        ] {
            for key in GLASS_KEYS {
                let theirs = own.get(key).or(every.get(key)).and_then(Value::as_f64);
                assert_eq!(Some(hyprglass_default(theme, key)), theirs, "{theme} {key}");
                assert_eq!(hyprglass_glass(key), builtin[key].as_f64(), "glass {key}");
            }
        }

        // The wallpaper gets all its values or none, and never a path.
        let mut settings = settings;
        set(&mut settings, "/theme/wallpaper/html_path", "/hush".into());
        let (params, palette) = (wallpaper_params(&settings), &settings["colors"]);
        let theme = &settings["theme"]["wallpaper"];
        assert!(!params.to_string().contains("hush"), "{params}");
        let hex = |role: &str| str_of(&palette[role])[1..].to_owned();
        alike(json! {[
            ["a0", params["a0"], hex("ansi_0_black")], ["a10", params["a10"], hex("ansi_10_bright_green")],
            ["bg", params["bg"], hex("bg")], ["fps", params["fps"], theme["framerate"]],
            ["speed", params["speed"], theme["motion"]["speed"]], ["w15", params["w15"], theme["motion"]["weights"][15]],
            ["nativeSim", params["nativeSim"], theme["native"]["sim_scale"]],
        ]});
        assert!(params["fps"].is_f64(), "{params}");
        for slot in ["a", "w"] {
            let count = entries(&params)
                .filter(|(key, _)| key.starts_with(slot))
                .count();
            assert_eq!(count, 16, "{slot}");
        }
        for (path, value) in [
            ("/branding/living_wallpaper", json!(false)),
            ("/branding/living_wallpaper_mode", json!("static")),
            ("/branding/living_wallpaper_mode", json!("video")),
            ("/colors/ansi_0_black", json!("<script>")),
            ("/theme/wallpaper/motion/speed", json!(11)),
            ("/theme/wallpaper/motion/weights/3", json!(true)),
        ] {
            let mut off = settings.clone();
            *off.pointer_mut(path).unwrap() = value.clone();
            assert_eq!(wallpaper_params(&off), json!({}), "{path} {value}");
        }
    }

    /// What `script`, a JavaScript expression over `d`, gives in node; None without node.
    fn node(modules: &str, script: &str, d: &Value) -> Option<Value> {
        let mut node = Command::new("node");
        let strip = "--experimental-strip-types";
        match Command::new("node").args([strip, "-e", "0"]).output() {
            Err(_) => {
                eprintln!("skipped: node is not installed");
                return None;
            }
            Ok(probe) if probe.status.success() => node.arg(strip),
            Ok(_) => &mut node,
        };
        let file = tempfile::Builder::new().suffix(".mjs").tempfile().unwrap();
        let text =
            format!("{modules}\nconst d = {d};\nprocess.stdout.write(JSON.stringify({script}));");
        std::fs::write(file.path(), text).unwrap();
        let out = node.arg("--no-warnings").arg(file.path()).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(serde_json::from_slice(&out.stdout).unwrap())
    }

    /// The page's own stylesheet and this server's port of it, for the shipped settings and for changed ones.
    #[test]
    fn the_page_draws_the_same_glass_on_every_surface() {
        let (app, shipped) = shipped();
        // Each case: the settings changed, and what its sheet then has and the shipped one has not.
        let cases: Vec<(String, Map<String, Value>, Vec<String>)> = table(json! {[
            ["shipped", {}, []],
            ["blur_strength", {"glass/presets/mios/blur_strength": 0.5}, ["blur(calc(2.8284 *"]],
            ["blur_iterations", {"glass/presets/mios/blur_iterations": 4}, ["blur(calc(2 *"]],
            ["specular_angle", {"glass/presets/mios/specular_angle": 90.0}, ["--mh-g-spec:linear-gradient(270deg,"]],
            ["bevel_angle", {"glass/presets/mios/bevel_angle": 90.0}, ["--mh-g-edge:inset -2.5px 0px 5px"]],
            ["specular_strength", {"glass/presets/mios/specular_strength": 0.1}, ["var(--fg) 20%,transparent),transparent 8px"]],
            ["edge_pass", {"glass/config/edge_pass": 0}, ["inset 0 0 8px color-mix(in srgb,var(--subtle) 18%,transparent)"]],
            ["a light style of its own", {
                "/theme/mode": "light", "glass/presets/mios/specular_angle": 33.3, "glass/presets/mios/bevel_angle": 91.0,
                "glass/presets/mios/bevel_size": 7.0, "glass/presets/mios/light": {"palette_tint": "fg", "tint_alpha": 0.125},
                "/theme/portal_style/gap_px": 21.5, "/theme/portal_style/font_sans": "Inter,sans-serif", "/theme/portal_style/rim_spread_pct": 41,
                "/theme/portal_style/sp_px": [1, 3, 5]
            }, ["--mh-gap:21.5px;", "radial-gradient(ellipse var(--mh-rim-spread) 24px at 77% 8%", "--mh-rim-spread:41%;", "--mh-font-sans:Inter,sans-serif;--mh-",
                "var(--fg,var(--bg)) 12.5%,transparent)"]],
            ["window corner and fill", {"/desktop/hyprland/config/decoration/rounding": 37, "/theme/portal_style/radius_px": 13,
                                        "/theme/shell/glass_states": {"focused_pct": 19}}, ["--mh-rad:37px", "--mh-fill:19%"]],
            ["superellipse", {"/desktop/hyprland/config/decoration/rounding": 32, "/theme/shell/corner_power": 4.0},
             ["--mh-rad:32px;", "--mh-corner-k:2;"]],
            ["a corner that is no number", {"/theme/shell/corner_power": "bogus"}, []],
            ["dock", {"/theme/shell/dock_height_px": 58, "/theme/shell/edge_margin_px": 9}, ["--mh-dock-height:58px;--mh-edge-margin:9px;"]],
            ["sizes out of range", {"/desktop/hyprland/config/decoration/rounding": 1000000000, "/theme/shell/inset_px": -1,
                                    "/theme/shell/glass_states": {"focused_pct": 300}, "/theme/shell/outline_opacity_pct": 10}, []],
            ["no preset", {"glass/presets": {}}, []],
            ["no preset and no sizes", {"glass/presets": {}, "/theme/shell": {}, "/theme/web": {},
                                        "/desktop/hyprland/config/decoration": {}}, []],
        ]});
        let cases: Vec<_> = cases
            .into_iter()
            .map(|(label, changes, own)| {
                let mut settings = shipped.clone();
                for (path, value) in changes {
                    let path = path.replace("glass/", "/desktop/hyprland/hyprglass/");
                    set(&mut settings, &path, value);
                }
                let head = glass_head(&app, Some(&settings));
                let roles = format!("<style>{}", roles_css(&app, Some(&settings)));
                let port = head
                    .strip_prefix(&roles)
                    .unwrap()
                    .strip_suffix("</style>")
                    .unwrap()
                    .to_owned();
                (
                    label,
                    json!([glass_tokens(&settings), style_tokens(&app, &settings)]),
                    port,
                    own,
                )
            })
            .collect();

        // The stylesheet, and three with a fault in them.
        let portal = format!("{TREE}/usr/lib/mios/ts/portal");
        let sheet = std::fs::read_to_string(format!("{portal}/styles.ts")).unwrap();
        let folder = tempfile::tempdir().unwrap();
        std::fs::copy(format!("{portal}/facts.ts"), folder.path().join("facts.ts")).unwrap();
        let mut modules = format!(
            "import {{ glassCss, homeCss }} from {:?};\nimport {{ renderShell }} from {:?};\nimport {{ stubView }} from {:?};\n",
            format!("{portal}/styles.ts"), format!("{portal}/render.ts"), format!("{portal}/view.ts")
        );
        let faults = [
            (
                "--mh-g-filter:blur(calc(${frost} * var(--mh-device-px,1px)))",
                "--mh-g-filter:blur(18px)",
            ),
            ("${surfaces}{box-shadow:var(--mh-g-edge)}", ""),
            ("+ 180) % 360", "+ 0) % 360"),
        ];
        for (at, (right, wrong)) in faults.iter().enumerate() {
            assert!(sheet.contains(right), "{right}");
            let file = folder.path().join(format!("fault{at}.ts"));
            std::fs::write(&file, sheet.replace(right, wrong)).unwrap();
            modules += &format!("import {{ homeCss as fault{at} }} from {file:?};\n");
        }
        // The browser window's own chrome computes the frost by itself.
        let chrome = format!("{TREE}/usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl");
        let chrome = std::fs::read_to_string(chrome).unwrap();
        let frost = pattern(r"calc\(\$\{(4 \* @MIOS:[^}]+)\} \* var\(--mios-device-px");
        let frost = &frost.captures(&chrome).unwrap()[1];
        let frosts = [(0.25, 2.0), (1.0, 3.0), (0.5, 1.0)];
        let formulas = frosts.map(|(strength, passes): (f64, f64)| {
            let mios = "@MIOS:desktop.hyprland.hyprglass.presets.mios";
            frost
                .replace(&format!("{mios}.blur_strength@"), &strength.to_string())
                .replace(&format!("{mios}.blur_iterations@"), &passes.to_string())
        });
        let boot = json!({"nav": [{"id": "home", "label": "Home"}, {"id": "apps", "label": "Apps"}], "title": "MiOS", "host": "test", "user": "user"});
        let script = "{glass: d.cases.map(([g, s]) => glassCss(g, s)), home: d.cases.map(([g, s]) => homeCss(760, g, s)),
            faults: [fault0, fault1, fault2].map((css) => css(760, ...d.cases[0])), frost: d.formulas.map((f) => eval(f)),
            pages: ['home', 'apps'].map((page) => renderShell(stubView(d.boot), {host: '', page}))}";
        let inputs: Vec<_> = cases.iter().map(|case| &case.1).collect();
        let Some(out) = node(
            &modules,
            script,
            &json!({"cases": inputs, "formulas": formulas, "boot": boot}),
        ) else {
            return;
        };

        // A sheet is right when it starts with the server's glass and gives every surface its edge and its frost.
        let right = |css: &str, port: &str| {
            let dressed = |rule: &str| {
                let rule = pattern(&format!(r":where\(([^)]*)\){}", regex::escape(rule)));
                let on = rule
                    .captures(css)
                    .map_or(String::new(), |found| found[1].to_owned());
                let on: Vec<_> = on.split(',').collect();
                let surfaces = ".mh-top,.mh-side,.mh-card,.mh-wrap,.mh-banner,.mh-seg,.mh-frame,.mh-chip,.mh-set-nav summary,.mh-set-links";
                surfaces.split(',').all(|surface| on.contains(&surface))
            };
            css.starts_with(port)
                && dressed("{box-shadow:var(--mh-g-edge)}")
                && dressed("{-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}")
        };
        let port = &cases[0].2;
        let home = str_of(&out["home"][0]);
        for (at, (label, _, own_port, own)) in cases.iter().enumerate() {
            let css = str_of(&out["home"][at]);
            assert_eq!(
                out["glass"][at],
                own_port.as_str(),
                "{label}: the server's glass is the page's"
            );
            assert!(
                label.starts_with("no preset") || right(css, own_port),
                "{label}"
            );
            assert!(
                own.is_empty() || !right(css, port),
                "{label}: the shipped glass does not pass for it"
            );
            for part in own {
                assert!(
                    css.contains(part) && !home.contains(part),
                    "{label}: {part}"
                );
            }
        }
        for (at, (_, wrong)) in faults.iter().enumerate() {
            assert!(
                !right(str_of(&out["faults"][at]), port),
                "a sheet with {wrong:?}"
            );
        }
        for (at, (strength, passes)) in frosts.into_iter().enumerate() {
            let got = round4(out["frost"][at].as_f64().unwrap());
            assert_eq!(
                got,
                glass_frost(strength, passes),
                "the chrome's frost {strength} {passes}"
            );
        }
        let case = |label: &str| {
            let at = cases.iter().position(|case| case.0 == label).unwrap();
            str_of(&out["home"][at])
        };
        assert!(
            !case("no preset").contains("--mh-g-filter:"),
            "no preset, no invented glass"
        );
        assert!(case("a corner that is no number").contains("--mh-corner-k:1;"));

        for part in [
            "blur(calc(1.4142 * var(--mh-device-px,1px)))",
            "--mh-g-edge:inset 0px 2.5px 5px color-mix(in srgb,var(--fg) 24%,transparent),inset 0px -2.5px 5px \
             color-mix(in srgb,var(--bg) 24%,transparent),inset 0 0 8px color-mix(in srgb,var(--subtle) 36%,transparent)",
            "--mh-glass:var(--mh-g-spec),linear-gradient(var(--mh-g-tint),var(--mh-g-tint)),",
            "--mh-raised:linear-gradient(var(--mh-page-tint),var(--mh-page-tint)),var(--mh-glass)",
            ".mios-glass{background:var(--mh-glass)",
            "visibility:hidden;background:var(--mh-raised)",
            // The app's own backdrop and dock stay visible behind the page.
            "--mios-native-backdrop-contract:1",
            r#":root[data-mios-native-backdrop="true"] body{background:transparent"#,
            r#".mh-shell[data-embed="true"] .mh-portal-dock"#,
            r#":root[data-mios-native-dock="true"] .mh-portal-dock{display:none}"#,
            "prefers-reduced-transparency:reduce",
            "prefers-reduced-motion:reduce",
            // The bar, the question and the cards share one material and corner.
            ".mh-ask-row,.mh-card{background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}",
            ".mh-top{grid-area:top;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);",
            "min-height:max(var(--mh-hero),var(--mh-touch));border-radius:var(--mh-rad-in)",
            ".mh-ask-row:focus-within{border-color:var(--c-link)}",
            ".mh-drop{position:absolute",
        ] {
            assert!(home.contains(part), "{part}");
        }
        for part in [
            "blur(18px)",
            "background:var(--mh-solid)",
            r#"data-mios-native-backdrop="true"] body{background:var(--mh-backdrop)}"#,
        ] {
            assert!(!home.contains(part), "{part}");
        }
        let first = |rule: &str| pattern(rule).captures(home).unwrap()[1].to_owned();
        let ask = first(r"\.mh-ask-row\{([^}]*)\}");
        assert!(ask.contains("padding:var(--mh-inset)"), "{ask}");
        for own in "--mh-raised --mh-pill --mh-page-alpha --mh-elevation".split(' ') {
            assert!(!ask.contains(own), "{own} in {ask}");
        }
        let curved = first(r"@supports \(corner-shape:superellipse\(1\)\)\{:where\(([^)]*)\)");
        for surface in [".mh-top", ".mh-ask-row", ".mh-ask-row .mh-btn", ".mh-card"] {
            assert!(
                curved.split(',').any(|on| on == surface),
                "{surface} in {curved}"
            );
        }
        assert!(
            pattern(r"@media \(max-width:760px\)\{[\s\S]*\}\s*$").is_match(home),
            "the phone block stays last"
        );
        assert!(
            !pattern(r"#[0-9a-fA-F]{3,8}\b").is_match(home),
            "a colour literal"
        );

        // The dock has the search, the menu and, away from home, the way back.
        let hidden = pattern("<a data-dock-home [^>]+ hidden>");
        for (at, search, away) in [(0, "Search", false), (1, "Find", true)] {
            let page = str_of(&out["pages"][at]);
            for (part, count) in [
                (r#"class="mh-portal-dock mios-glass""#, 1),
                (r#"data-act="nav-toggle""#, 1),
                (&format!(r#"data-act="dock-find" aria-label="{search}""#), 1),
                (r#"data-dock-home aria-label="Home""#, 1),
                ("<span data-native-menu></span>", 1),
            ] {
                assert_eq!(page.matches(part).count(), count, "page {at}: {part}");
            }
            assert!(page.contains(r#"aria-controls="mh-side""#), "page {at}");
            assert_eq!(hidden.is_match(page), !away, "page {at}: the way home");
            let (_, dock) = page
                .split_once(r#"aria-label="Portal quick actions">"#)
                .unwrap();
            let dock = dock.split("</nav>").next().unwrap();
            assert_eq!(
                dock.matches(r#"stroke="currentColor" aria-hidden="true" focusable="false""#)
                    .count(),
                3,
                "page {at}"
            );
            assert!(!dock.contains(">Menu<"), "page {at}");
        }
    }
}
