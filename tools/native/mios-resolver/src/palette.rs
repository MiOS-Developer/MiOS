// AI-hint: Palette resolution -- layers mios.toml [colors] over the semantic and ansi defaults to produce the MIOS_COLOR_* map.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-theme-render
use std::collections::BTreeMap;
use toml::Value;

pub fn palette_defaults() -> BTreeMap<&'static str, &'static str> {
    let mut map = BTreeMap::new();
    map.insert("bg", "#282262");
    map.insert("fg", "#E7DFD3");
    map.insert("accent", "#1A407F");
    map.insert("cursor", "#F35C15");
    map.insert("success", "#3E7765");
    map.insert("warning", "#F35C15");
    map.insert("error", "#DC271B");
    map.insert("info", "#1A407F");
    map.insert("muted", "#948E8E");
    map.insert("subtle", "#B7C9D7");
    map.insert("earth", "#734F39");
    map.insert("silver", "#E0E0E0");

    map.insert("ansi_0_black", "#282262");
    map.insert("ansi_1_red", "#DC271B");
    map.insert("ansi_2_green", "#3E7765");
    map.insert("ansi_3_yellow", "#F35C15");
    map.insert("ansi_4_blue", "#1A407F");
    map.insert("ansi_5_magenta", "#734F39");
    map.insert("ansi_6_cyan", "#B7C9D7");
    map.insert("ansi_7_white", "#E7DFD3");
    map.insert("ansi_8_bright_black", "#948E8E");
    map.insert("ansi_9_bright_red", "#FF6B5C");
    map.insert("ansi_10_bright_green", "#5FAA8E");
    map.insert("ansi_11_bright_yellow", "#FF8540");
    map.insert("ansi_12_bright_blue", "#3D6BA8");
    map.insert("ansi_13_bright_magenta", "#9D7660");
    map.insert("ansi_14_bright_cyan", "#E0E0E0");
    map.insert("ansi_15_bright_white", "#FFFFFF");
    map
}

/// Apply the named palette a tier selects: `[theme].palette_name = "<name>"`
/// lays `[theme.palettes.<name>]` over `[colors]` and its `dark` / `light` tables over
/// `[theme.palette.dark]` / `[theme.palette.light]`, so every reader of `[colors]` renders it. "mios",
/// an empty name or no selection keeps `[colors]`; a name with no table under
/// `[theme.palettes]` keeps it too (a typo in a person's tier never blanks a
/// desktop). Peer: usr/lib/mios/mios_toml.py apply_named_palette.
pub fn apply_named(merged: &mut Value) {
    let theme = merged.get("theme");
    let name = theme
        .and_then(|t| t.get("palette_name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if name.is_empty() || name == "mios" {
        return;
    }
    let Some(chosen) = theme
        .and_then(|t| t.get("palettes"))
        .and_then(|p| p.get(name))
        .and_then(Value::as_table)
        .cloned()
    else {
        return;
    };
    let Some(root) = merged.as_table_mut() else {
        return;
    };
    let colors = root
        .entry("colors")
        .or_insert_with(|| Value::Table(toml::Table::new()));
    if let Some(colors) = colors.as_table_mut() {
        for (key, value) in chosen.iter().filter(|(k, v)| v.is_str() && *k != "label") {
            colors.insert(key.clone(), value.clone());
        }
    }
    for variant in ["dark", "light"] {
        let Some(over) = chosen.get(variant).and_then(Value::as_table) else {
            continue;
        };
        let mut target = &mut *root
            .entry("theme")
            .or_insert_with(|| Value::Table(toml::Table::new()));
        for part in ["palette", variant] {
            let Some(table) = target.as_table_mut() else {
                return;
            };
            target = table
                .entry(part)
                .or_insert_with(|| Value::Table(toml::Table::new()));
        }
        if let Some(target) = target.as_table_mut() {
            for (key, value) in over {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Canonicalize hex color literals to uppercase `#RRGGBB` (expanding `#RGB`) or `#RRGGBBAA`.
/// Non-hex tokens (such as `colors.*` references) are returned trimmed unchanged (task_3274).
pub fn canonicalize_hex(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(hex) = trimmed.strip_prefix('#') else {
        return trimmed.to_string();
    };
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return trimmed.to_string();
    }
    match hex.len() {
        3 => {
            let mut out = String::with_capacity(7);
            out.push('#');
            for ch in hex.chars() {
                let up = ch.to_ascii_uppercase();
                out.push(up);
                out.push(up);
            }
            out
        }
        6 | 8 => format!("#{}", hex.to_ascii_uppercase()),
        _ => trimmed.to_string(),
    }
}

/// Redundant alias keys collapsed into canonical `[colors]` names when the canonical key is absent (task_3274).
fn redundant_aliases(canonical: &str) -> &'static [&'static str] {
    match canonical {
        "bg" => &["background"],
        "fg" => &["foreground"],
        "accent" => &["primary"],
        _ => &[],
    }
}

pub fn resolve(merged: &Value) -> BTreeMap<String, String> {
    let mut palette = BTreeMap::new();
    let defaults = palette_defaults();

    let colors_table = merged.get("colors").and_then(|v| v.as_table());

    for (k, default_val) in defaults {
        let raw = colors_table
            .and_then(|t| {
                t.get(k)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        redundant_aliases(k).iter().find_map(|alias| {
                            t.get(*alias)
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.trim().is_empty())
                        })
                    })
            })
            .unwrap_or(default_val);
        palette.insert(k.to_string(), canonicalize_hex(raw));
    }

    palette
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_palette_defaults() {
        let empty: Value = toml::from_str("").unwrap();
        let p = resolve(&empty);
        assert_eq!(p.get("bg").unwrap(), "#282262");
        assert_eq!(p.get("fg").unwrap(), "#E7DFD3");
        assert_eq!(p.get("ansi_15_bright_white").unwrap(), "#FFFFFF");
    }

    #[test]
    fn named_palette_lays_over_colors_and_light() {
        let mut val: Value = toml::from_str(
            r##"
[colors]
bg = "#363450"
fg = "#E7DFD3"
[theme]
palette_name = "warm"
[theme.palette.light]
bg = "colors.silver"
[theme.palettes.warm]
label = "Warm"
bg = "#3E2A22"
[theme.palettes.warm.light]
bg = "#F5EFE2"
[theme.palettes.warm.dark]
canvas = "#23384A"
"##,
        )
        .unwrap();
        apply_named(&mut val);
        let p = resolve(&val);
        assert_eq!(p.get("bg").unwrap(), "#3E2A22");
        assert!(val["colors"].get("label").is_none());
        assert_eq!(p.get("fg").unwrap(), "#E7DFD3");
        assert_eq!(
            val["theme"]["palette"]["light"]["bg"].as_str(),
            Some("#F5EFE2")
        );
        assert_eq!(
            val["theme"]["palette"]["dark"]["canvas"].as_str(),
            Some("#23384A")
        );
    }

    #[test]
    fn unknown_or_default_palette_keeps_colors() {
        for name in ["mios", "", "missing"] {
            let mut val: Value = toml::from_str(&format!(
                "[colors]\nbg = \"#363450\"\n[theme]\npalette_name = \"{name}\"\n[theme.palettes.warm]\nbg = \"#3E2A22\"\n"
            ))
            .unwrap();
            apply_named(&mut val);
            assert_eq!(resolve(&val).get("bg").unwrap(), "#363450", "{name}");
        }
    }

    #[test]
    fn test_palette_override() {
        let val: Value = toml::from_str(
            r##"
[colors]
bg = "#000000"
accent = "#FF0000"
"##,
        )
        .unwrap();

        let p = resolve(&val);
        assert_eq!(p.get("bg").unwrap(), "#000000");
        assert_eq!(p.get("accent").unwrap(), "#FF0000");
        assert_eq!(p.get("fg").unwrap(), "#E7DFD3");
    }
}
