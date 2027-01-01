// AI-hint: Renders the application glyph catalog as Portal TypeScript, XDG symbolic icons and the agent-pipe glyph module, and exports the Android Terminal colour themes from the vendor palette.
// AI-related: usr/share/mios/theme/application-glyphs.json, usr/share/mios/mios.toml, tools/native/mios-resolver/src/layers.rs
use super::support;
use crate::pyfmt;
use clap::Parser;
use mios_resolver::layers;
use regex::Regex;
use serde::de::{Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Map, Value};
use std::path::{Component, Path, PathBuf};

pub const TOOLS: &[super::Tool] = &[
    ("render-application-glyphs.py", application_glyphs),
    ("render-android-terminal-themes.py", terminal_themes),
];

const CATALOG: &str = "usr/share/mios/theme/application-glyphs.json";
const WEB: &str = "usr/lib/mios/ts/portal/application-glyphs-generated.ts";
const XDG: &str = "usr/share/icons/hicolor/scalable/actions";
const PIPE: &str = "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glyphs_generated.py";
const CRATE: &str = "src/mios-rs/mios-agent-pipe/src/routing/portal_glyphs_generated.rs";
const REQUIRED: [&str; 19] = [
    "camera",
    "camera-off",
    "switch-lens",
    "mic",
    "mic-off",
    "fill",
    "frame",
    "settings",
    "close",
    "capture-photo",
    "record",
    "stop",
    "menu",
    "search",
    "home",
    "back",
    "forward",
    "tabs",
    "reload",
];
const TOKEN: &str = r"[MLHVCAZ]|-?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)";
const ANSI: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];

/// JSON that refuses an object key given twice.
struct Unique(Value);

impl<'de> serde::Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> Visitor<'de> for Visit {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_bool<E>(self, value: bool) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_f64<E>(self, value: f64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_str<E>(self, value: &str) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Unique, A::Error> {
                let mut list = Vec::new();
                while let Some(Unique(item)) = items.next_element()? {
                    list.push(item);
                }
                Ok(Unique(list.into()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut items: A) -> Result<Unique, A::Error> {
                let mut map = Map::new();
                while let Some((key, Unique(value))) = items.next_entry::<String, Unique>()? {
                    if map.contains_key(&key) {
                        return Err(A::Error::custom(format!("duplicate key: {key}")));
                    }
                    map.insert(key, value);
                }
                Ok(Unique(map.into()))
            }
        }
        from.deserialize_any(Visit)
    }
}

struct Catalog {
    view_box: Value,
    stroke_width: Value,
    glyphs: Map<String, Value>,
}

/// Whether one command letter has its arguments, exactly once.
fn group_ok(command: &str, args: &[f64]) -> bool {
    let flag = |n: f64| n == 0.0 || n == 1.0;
    match command {
        "M" | "L" => args.len() == 2,
        "H" | "V" => args.len() == 1,
        "C" => args.len() == 6,
        "A" => args.len() == 7 && args[0] > 0.0 && args[1] > 0.0 && flag(args[3]) && flag(args[4]),
        _ => args.is_empty(),
    }
}

fn check_path(token: &Regex, path: &str) -> bool {
    let known = |c| "MLHVCAZ0123456789., -".contains(c);
    let Some(rest) = path.strip_prefix('M') else {
        return false;
    };
    if path.len() > 512 || !path.chars().all(known) {
        return false;
    }
    let blank = |gap: &str| gap.trim_matches([' ', ',']).is_empty();
    let (mut command, mut args, mut pos) = ("M", Vec::new(), 0);
    for found in token.find_iter(rest) {
        if !blank(&rest[pos..found.start()]) {
            return false;
        }
        pos = found.end();
        match found.as_str().parse::<f64>() {
            Ok(value) if (-48.0..=360.0).contains(&value) => args.push(value),
            Ok(_) => return false,
            Err(_) => {
                if !group_ok(command, &args) {
                    return false;
                }
                command = found.as_str();
                args.clear();
            }
        }
    }
    blank(&rest[pos..]) && group_ok(command, &args)
}

fn glyph_ok(token: &Regex, name: &str, paths: &Value) -> bool {
    name.len() <= 31
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        && paths.as_array().is_some_and(|paths| {
            (1..=8).contains(&paths.len())
                && paths
                    .iter()
                    .all(|p| p.as_str().is_some_and(|p| check_path(token, p)))
        })
}

fn load(root: &Path) -> Result<Catalog, String> {
    let text = support::text(&root.join(CATALOG))?;
    let Unique(data) = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let four_keys = data.as_object().is_some_and(|d| d.len() == 4) && data.get("glyphs").is_some();
    let stroke = data["strokeWidth"].as_f64();
    if !four_keys
        || data["version"].as_i64() != Some(1)
        || !pyfmt::py_eq(&data["viewBox"], &json!([0, 0, 24, 24]))
        || !stroke.is_some_and(|n| (1.0..=3.0).contains(&n))
    {
        return Err("expected v1, a 24×24 viewBox and a 1–3 px stroke".into());
    }
    let glyphs = data["glyphs"]
        .as_object()
        .filter(|glyphs| REQUIRED.iter().all(|name| glyphs.contains_key(*name)))
        .ok_or("required application glyphs missing")?;
    let token = Regex::new(TOKEN).map_err(|e| e.to_string())?;
    match glyphs.iter().find(|(n, p)| !glyph_ok(&token, n, p)) {
        Some((name, _)) => Err(format!("invalid application glyph: {name}")),
        None => Ok(Catalog {
            view_box: data["viewBox"].clone(),
            stroke_width: data["strokeWidth"].clone(),
            glyphs: glyphs.clone(),
        }),
    }
}

fn outputs(root: &Path) -> Result<Vec<(String, String)>, String> {
    let mut data = load(root)?;
    data.glyphs.sort_keys();
    let numbers = data.view_box.as_array().into_iter().flatten();
    let view_box: Vec<String> = numbers.map(pyfmt::repr).collect();
    let attrs = format!(
        r#"viewBox="{}" fill="none" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round""#,
        view_box.join(" "),
        pyfmt::repr(&data.stroke_width)
    );
    let mut icons = Map::new();
    let mut result = Vec::new();
    for (name, paths) in &data.glyphs {
        let paths = paths.as_array().into_iter().flatten();
        let body: String = paths
            .filter_map(Value::as_str)
            .map(|p| format!(r#"<path d="{p}"/>"#))
            .collect();
        icons.insert(
            name.clone(),
            format!(r#"<svg {attrs} stroke="currentColor" aria-hidden="true" focusable="false">{body}</svg>"#)
                .into(),
        );
        result.push((
            format!("{XDG}/mios-app-{name}-symbolic.svg"),
            format!(
                "<!-- Generated by mios-gen render-application-glyphs.py; do not edit. -->\n\
                 <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" {attrs} stroke=\"#2e3436\">{body}</svg>\n"
            ),
        ));
    }
    let mic = pyfmt::repr(&icons["mic"]);
    let raw = icons["mic"].as_str().unwrap_or_default().to_owned();
    result.push((
        WEB.into(),
        format!(
            "// AI-hint: The Portal's action glyphs as inline SVG. Generated by mios-gen render-application-glyphs.py; do not edit.\n\
             const GLYPHS = {};\n\
             export type ApplicationGlyph = keyof typeof GLYPHS;\n\
             export function applicationGlyph(name: ApplicationGlyph): string {{ return GLYPHS[name]; }}\n",
            pyfmt::dumps(&Value::Object(icons))
        ),
    ));
    result.push((
        PIPE.into(),
        format!(
            "# AI-hint: The microphone icon of the Portal toolbar. Generated by mios-gen render-application-glyphs.py; do not edit.\nMIC_ACTIVE_GLYPH = {mic}\n"
        ),
    ));
    result.push((
        CRATE.into(),
        format!(
            "// AI-hint: The microphone icon shown in the browser desktop's toolbar while the microphone is in use.\n\
             // AI-related: usr/share/mios/theme/application-glyphs.json, tools/native/mios-gen/src/port/glyphs.rs\n\
             // Generated by mios-gen render-application-glyphs.py; do not edit.\n\
             pub const MIC_ACTIVE_GLYPH: &str = r#\"{raw}\"#;\n"
        ),
    ));
    Ok(result)
}

/// Render theme application glyphs for Portal's inline SVG and XDG symbolic icons.
#[derive(Parser)]
#[command(
    name = "render-application-glyphs.py",
    infer_long_args = true,
    args_override_self = true
)]
struct GlyphArgs {
    #[arg(long)]
    root: Option<PathBuf>,
    #[arg(long)]
    check: bool,
}

/// Writes what differs, or with `check` returns the paths that would change.
fn write_glyphs(root: &Path, check: bool) -> Result<Vec<String>, String> {
    let mut wrong = Vec::new();
    for (rel, text) in outputs(root)? {
        let path = root.join(&rel);
        if support::current(&path, text.as_bytes()) {
            continue;
        }
        if check {
            wrong.push(rel);
            continue;
        }
        path.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, text))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(wrong)
}

fn application_glyphs(args: &[String]) -> i32 {
    let args = GlyphArgs::parse_from(
        [TOOLS[0].0]
            .into_iter()
            .chain(args.iter().map(|a| a.as_str())),
    );
    match write_glyphs(&args.root.unwrap_or_else(support::root), args.check) {
        Ok(wrong) if wrong.is_empty() => return 0,
        Ok(wrong) => eprintln!("Application glyph drift: {}", wrong.join(", ")),
        Err(e) => eprintln!("Application glyphs: {e}"),
    }
    1
}

/// Whether white text reads better on this #RRGGBB colour than black text.
fn is_dark(colour: &str) -> bool {
    let linear = |at: usize| {
        let c = f64::from(u8::from_str_radix(&colour[at..at + 2], 16).unwrap_or(0)) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(1) + 0.7152 * linear(3) + 0.0722 * linear(5) < 0.179
}

/// One variant resolved against the original colours, independent of the active desktop mode.
fn render_theme(data: &toml::Value, mode: &str, title: &str) -> Result<String, String> {
    let table = |name: &str| support::at(data, name).and_then(toml::Value::as_table);
    let base = |key: &str| table("colors").and_then(|t| t.get(key));
    let variant = table(&format!("theme.palette.{mode}"))
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("missing [theme.palette.{mode}]"))?;
    let printable = Regex::new(r"^(?: |[^\p{C}\p{Z}])+$").map_err(|e| e.to_string())?;
    let name = table("theme.terminal")
        .and_then(|t| t.get("scheme_name")?.as_str())
        .filter(|name| !name.trim().is_empty() && printable.is_match(name))
        .ok_or("missing or invalid [theme.terminal].scheme_name")?;
    let color = |key: &str| {
        let value = variant.get(key).or_else(|| base(key));
        value
            .and_then(toml::Value::as_str)
            .and_then(|v| match v.strip_prefix("colors.") {
                Some(role) => base(role)?.as_str(),
                None => Some(v),
            })
            .filter(|v| {
                v.strip_prefix('#')
                    .is_some_and(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            })
            .ok_or_else(|| format!("{mode} theme needs a valid #RRGGBB value for {key}"))
    };
    let (bg, fg) = (color("bg")?, color("fg")?);
    if bg.eq_ignore_ascii_case(fg) {
        return Err(format!(
            "{mode} theme has identical foreground and background"
        ));
    }
    let ink = |surface| {
        if is_dark(surface) == is_dark(bg) {
            fg
        } else {
            bg
        }
    };
    // The selection uses the same role as the MiOS Windows Terminal profile.
    let (cursor, selection) = (color("cursor")?, color("muted")?);
    let mut out = format!(
        "name = {}\n\n[colors.primary]\nbackground = \"{bg}\"\nforeground = \"{fg}\"\n",
        Value::from(format!("{name} {title}"))
    );
    for (section, first, bright) in [("normal", 0, ""), ("bright", 8, "bright_")] {
        out += &format!("\n[colors.{section}]\n");
        for (i, key) in ANSI.iter().enumerate() {
            let value = color(&format!("ansi_{}_{bright}{key}", first + i))?;
            out += &format!("{key} = \"{value}\"\n");
        }
    }
    out += &format!(
        "\n[colors.cursor]\ncursor = \"{cursor}\"\ntext = \"{}\"\n",
        ink(cursor)
    );
    out += &format!(
        "\n[colors.selection]\nbackground = \"{selection}\"\ntext = \"{}\"\n",
        ink(selection)
    );
    Ok(out)
}

/// Generate the Alacritty color subset consumed by Android's Terminal app.
#[derive(Parser)]
#[command(
    name = "render-android-terminal-themes.py",
    infer_long_args = true,
    args_override_self = true
)]
struct ThemeArgs {
    /// Directory for MiOS-Dark.toml and MiOS-Light.toml
    #[arg(long)]
    out: PathBuf,
    /// Compare existing imports without writing files
    #[arg(long)]
    check: bool,
}

fn export_themes(data: &toml::Value, out: &Path, check: bool) -> Result<(), String> {
    // Both variants render before either is published.
    let files = [
        ("MiOS-Dark.toml", render_theme(data, "dark", "Dark")?),
        ("MiOS-Light.toml", render_theme(data, "light", "Light")?),
    ];
    for (name, text) in files {
        let path = out.join(name);
        if check {
            let have = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if have != text.as_bytes() {
                return Err(format!(
                    "{} differs from the current MiOS palette",
                    path.display()
                ));
            }
        } else {
            std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
            crate::greeter::write_atomic(&path, &text)?;
        }
        println!("{}", path.display());
    }
    Ok(())
}

/// The vendor tier of this checkout; MIOS_VENDOR_TOML and MIOS_VENDOR_TOML_D override its paths.
fn vendor_tree() -> Result<toml::Value, String> {
    let path = |name: &str, rel: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map_or_else(|| support::root().join(rel), PathBuf::from)
    };
    let mut paths = vec![path("MIOS_VENDOR_TOML", "usr/share/mios/mios.toml")];
    paths.extend(layers::fragments(&path(
        "MIOS_VENDOR_TOML_D",
        "usr/lib/mios/mios.d",
    )));
    layers::merge_layer_files(&paths).map_err(|e| e.to_string())
}

fn terminal_themes(args: &[String]) -> i32 {
    let args = ThemeArgs::parse_from(
        [TOOLS[1].0]
            .into_iter()
            .chain(args.iter().map(|a| a.as_str())),
    );
    let out: PathBuf = args
        .out
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    match vendor_tree().and_then(|data| export_themes(&data, &out, args.check)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Android Terminal theme export failed: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(edit: impl FnOnce(&mut Value)) -> tempfile::TempDir {
        let mut glyphs: Map<String, Value> = REQUIRED
            .iter()
            .map(|name| (name.to_string(), json!(["M2 2L4 -.5 M3,3H9"])))
            .collect();
        glyphs["mic"] = json!(["M9 6A3 3 0 0 1 15 6Z", "M1 1"]);
        let mut doc =
            json!({"version": 1, "viewBox": [0, 0, 24, 24], "strokeWidth": 1.75, "glyphs": glyphs});
        edit(&mut doc);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CATALOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, doc.to_string()).unwrap();
        dir
    }

    #[test]
    fn glyphs_are_written_then_accepted_and_every_edit_is_drift() {
        let dir = tree(|_| ());
        let all = write_glyphs(dir.path(), true).unwrap();
        assert_eq!(all.len(), REQUIRED.len() + 3);
        assert_eq!(all[0], format!("{XDG}/mios-app-back-symbolic.svg"));
        write_glyphs(dir.path(), false).unwrap();
        assert!(write_glyphs(dir.path(), true).unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(PIPE)).unwrap(),
            "# AI-hint: The microphone icon of the Portal toolbar. Generated by mios-gen render-application-glyphs.py; do not edit.\n\
             MIC_ACTIVE_GLYPH = '<svg viewBox=\"0 0 24 24\" fill=\"none\" stroke-width=\"1.75\" \
             stroke-linecap=\"round\" stroke-linejoin=\"round\" stroke=\"currentColor\" aria-hidden=\"true\" \
             focusable=\"false\"><path d=\"M9 6A3 3 0 0 1 15 6Z\"/><path d=\"M1 1\"/></svg>'\n"
        );
        let edited = dir.path().join(WEB);
        let text = std::fs::read_to_string(&edited).unwrap() + "\n";
        std::fs::write(&edited, text).unwrap();
        assert_eq!(write_glyphs(dir.path(), true).unwrap(), [WEB]);
    }

    #[test]
    fn a_broken_catalog_is_refused() {
        let shape = "expected v1, a 24×24 viewBox and a 1–3 px stroke";
        let refused = |edit: fn(&mut Value)| load(tree(edit).path()).err().unwrap();
        assert_eq!(refused(|d| d["version"] = json!(1.0)), shape);
        assert_eq!(refused(|d| d["viewBox"][3] = json!(25)), shape);
        assert_eq!(refused(|d| d["strokeWidth"] = json!(3.5)), shape);
        assert_eq!(
            refused(|d| *d = d.as_object().unwrap().values().cloned().collect()),
            shape
        );
        assert_eq!(
            refused(|d| drop(d["glyphs"].as_object_mut().unwrap().remove("tabs"))),
            "required application glyphs missing"
        );
        assert_eq!(
            refused(|d| d["glyphs"]["Bad"] = json!(["M1 1"])),
            "invalid application glyph: Bad"
        );
        assert_eq!(
            refused(|d| d["glyphs"]["mic"] = json!([])),
            "invalid application glyph: mic"
        );
        assert_eq!(refused(|d| d["extra"] = json!(1)), shape);
        assert_eq!(
            refused(|d| drop(d.as_object_mut().unwrap().remove("glyphs"))),
            shape
        );
        assert_eq!(
            refused(|d| d["glyphs"] = Value::Null),
            "required application glyphs missing"
        );
        for (twice, key) in [
            (r#"{"version":1,"version":1}"#, "version"),
            (r#"{"glyphs":{"mic":[],"mic":[]}}"#, "mic"),
        ] {
            let dir = tree(|_| ());
            std::fs::write(dir.path().join(CATALOG), twice).unwrap();
            let error = load(dir.path()).err().unwrap();
            assert!(
                error.starts_with(&format!("duplicate key: {key}")),
                "{error}"
            );
        }
    }

    #[test]
    fn malformed_paths_are_refused() {
        let token = Regex::new(TOKEN).unwrap();
        for bad in [
            "",
            "L2 2",
            "M2 2\"/><script>",
            "M2 2Q3 4 5 6",
            "M2 2A3 3 0 2 1 4 4",
            "M2 2A0 3 0 0 1 4 4",
            "M2 2L4",
            "M2 2.",
            "M2 --2",
            "M2 361",
            "M2 -49",
            "M2 2C1 1 1 1 1",
            "M2 2V1 1",
            "M2 2Z1",
        ] {
            assert!(!check_path(&token, bad), "{bad}");
        }
        let padded = |n: usize| format!("M2 2{}", " ".repeat(n - 4));
        assert!(check_path(&token, "M-4 360C1 1 1 1 1 1V.5"));
        assert!(check_path(&token, &padded(512)) && !check_path(&token, &padded(513)));
        assert!(glyph_ok(&token, "mic", &json!(vec!["M2 2"; 8])));
        assert!(!glyph_ok(&token, "mic", &json!(vec!["M2 2"; 9])));
    }

    fn palette() -> toml::Value {
        let mut text = String::from(
            "[theme.terminal]\nscheme_name = \"Mi\\\"OS\"\n[theme.palette.dark]\nmuted = \"colors.fg\"\n\
             [theme.palette.light]\nbg = \"colors.fg\"\nfg = \"colors.bg\"\n\
             [colors]\nbg = \"#101010\"\nfg = \"#F0F0F0\"\ncursor = \"#202020\"\nmuted = \"#303030\"\n",
        );
        for (i, key) in ANSI.iter().enumerate() {
            text += &format!(
                "ansi_{i}_{key} = \"#00000{i}\"\nansi_{}_bright_{key} = \"#11111{i}\"\n",
                i + 8
            );
        }
        text.parse::<toml::Table>().unwrap().into()
    }

    #[test]
    fn themes_resolve_roles_and_are_checked() {
        let data = palette();
        let light = render_theme(&data, "light", "Light").unwrap();
        assert!(light.starts_with(
            "name = \"Mi\\\"OS Light\"\n\n[colors.primary]\nbackground = \"#F0F0F0\"\nforeground = \"#101010\"\n\n\
             [colors.normal]\nblack = \"#000000\"\n"
        ));
        let dark = render_theme(&data, "dark", "Dark").unwrap();
        assert!(dark.ends_with(
            "white = \"#111117\"\n\n[colors.cursor]\ncursor = \"#202020\"\ntext = \"#F0F0F0\"\n\n\
             [colors.selection]\nbackground = \"#F0F0F0\"\ntext = \"#101010\"\n"
        ));
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("new");
        export_themes(&data, &out, false).unwrap();
        export_themes(&data, &out, true).unwrap();
        let path = out.join("MiOS-Light.toml");
        let edited = light + "\n";
        std::fs::write(&path, &edited).unwrap();
        assert_eq!(
            export_themes(&data, &out, true).unwrap_err(),
            format!("{} differs from the current MiOS palette", path.display())
        );
        // The dark theme is written first, so a broken light one must be found before that.
        let dark = out.join("MiOS-Dark.toml");
        std::fs::write(&dark, "existing").unwrap();
        let mut broken = data;
        broken["theme"]["palette"]["light"]["bg"] = "broken".into();
        export_themes(&broken, &out, false).unwrap_err();
        assert_eq!(std::fs::read(&dark).unwrap(), b"existing");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    }

    /// The tables and keys are those of the two themes inside Android's Terminal app.
    #[test]
    fn the_shipped_and_a_named_palette_fill_the_import_format() {
        use super::super::android_themes::tests::shipped_with;
        const NAMED: &str = r##"
[theme]
palette_name = "example"
[theme.palettes.example]
bg = "#131357"
fg = "#F8F8FA"
ansi_2_green = "#143C5F"
light = { bg = "colors.fg", fg = "colors.bg", ansi_2_green = "#289446" }
"##;
        let read = |data: &toml::Value, mode: &str| -> toml::Table {
            render_theme(data, mode, mode).unwrap().parse().unwrap()
        };
        for changes in ["", NAMED] {
            let data = shipped_with(changes);
            let [light, dark] = ["light", "dark"].map(|mode| {
                let theme = read(&data, mode);
                assert_eq!(theme.keys().collect::<Vec<_>>(), ["name", "colors"]);
                let scheme = support::at(&data, "theme.terminal.scheme_name").unwrap();
                let title = format!("{} {mode}", scheme.as_str().unwrap());
                assert_eq!(theme["name"].as_str(), Some(&*title));
                let role = |key: &str| {
                    let base = |key: &str| support::at(&data, &format!("colors.{key}"));
                    let own = support::at(&data, &format!("theme.palette.{mode}.{key}"));
                    let value = own.or_else(|| base(key)).unwrap();
                    match value.as_str().unwrap().strip_prefix("colors.") {
                        Some(name) => base(name).unwrap().clone(),
                        None => value.clone(),
                    }
                };
                let ink = |table: &str| {
                    let text = theme["colors"][table]["text"].clone();
                    assert!([role("bg"), role("fg")].contains(&text), "{mode} {table}");
                    text
                };
                let ansi = |first: usize, bright: &str| {
                    let rows = ANSI.iter().enumerate();
                    rows.map(|(i, key)| (*key, role(&format!("ansi_{}_{bright}{key}", first + i))))
                        .collect()
                };
                let want: [(&str, Vec<(&str, toml::Value)>); 5] = [
                    (
                        "primary",
                        vec![("background", role("bg")), ("foreground", role("fg"))],
                    ),
                    ("normal", ansi(0, "")),
                    ("bright", ansi(8, "bright_")),
                    (
                        "cursor",
                        vec![("cursor", role("cursor")), ("text", ink("cursor"))],
                    ),
                    (
                        "selection",
                        vec![("background", role("muted")), ("text", ink("selection"))],
                    ),
                ];
                let colours = theme["colors"].as_table().unwrap();
                assert_eq!(
                    colours.keys().collect::<Vec<_>>(),
                    want.each_ref().map(|t| t.0)
                );
                for (table, rows) in want {
                    let have = colours[table].as_table().unwrap();
                    let have: Vec<_> = have.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                    assert_eq!(have, rows, "{mode} {table}");
                    assert_ne!(rows[0].1, rows[1].1, "{mode} {table}");
                }
                theme["colors"].clone()
            });
            assert_ne!(light["primary"], dark["primary"]);
            if changes == NAMED {
                let green = [&light, &dark].map(|c| c["normal"]["green"].as_str().unwrap());
                assert_eq!(green, ["#289446", "#143C5F"]);
                let paper = [&light, &dark].map(|c| c["primary"]["background"].as_str().unwrap());
                assert_eq!(paper, ["#F8F8FA", "#131357"]);
            }
        }
    }

    #[test]
    fn a_broken_palette_is_refused() {
        let refused = |table: &str, key: &str, value: toml::Value| {
            let mut data = palette();
            let section = table.split('.').fold(&mut data, |v, part| &mut v[part]);
            let section = section.as_table_mut().unwrap();
            section.insert(key.into(), value);
            render_theme(&data, "dark", "Dark").unwrap_err()
        };
        let red = "dark theme needs a valid #RRGGBB value for ansi_9_bright_red";
        for value in ["colors.missing", "#ABC", "#F0F0F0\"\n[other]"] {
            let key = "ansi_9_bright_red";
            assert_eq!(refused("theme.palette.dark", key, value.into()), red);
        }
        assert_eq!(
            refused("theme.palette.dark", "ansi_9_bright_red", false.into()),
            red
        );
        let mut without = palette();
        let colours = without["colors"].as_table_mut().unwrap();
        colours.remove("ansi_9_bright_red").unwrap();
        assert_eq!(render_theme(&without, "dark", "Dark").unwrap_err(), red);
        assert_eq!(
            refused("theme.palette.dark", "bg", "#f0f0f0".into()),
            "dark theme has identical foreground and background"
        );
        for name in [" ", "a\tb", "a\u{a0}b", "a\u{200b}b"] {
            assert_eq!(
                refused("theme.terminal", "scheme_name", name.into()),
                "missing or invalid [theme.terminal].scheme_name"
            );
        }
        let empty = toml::Value::Table(toml::Table::new());
        assert_eq!(
            render_theme(&empty, "dark", "Dark").unwrap_err(),
            "missing [theme.palette.dark]"
        );
    }
}
