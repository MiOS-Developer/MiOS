// AI-hint: Projects the mios.toml palette to a Windows registry export and GTK 3/4 stylesheets, and renders the layered shell prompt JSON.
// AI-related: usr/libexec/mios/ux/theme_sync.py, usr/share/mios/theme/templates/oh-my-posh.omp.json.tmpl, usr/share/mios/windows/mios-native-client-setup.ps1
use crate::support::{at, config, quiet_pipe, Json, Outcome};
use mios_resolver::layers::resolve_layer_paths;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const TOOLS: &[crate::Tool] = &[("theme_sync.py", main)];

const USAGE: &str = "\
usage: theme_sync.py [-h] [--sync] [--target {windows,gtk,gtk3,gtk4,all}]
                     [--export-reg EXPORT_REG] [--export-gtk3 EXPORT_GTK3]
                     [--export-gtk4 EXPORT_GTK4] [--out OUT] [--light-theme]
                     [--check] [--dry-run] [--mock] [--json] [--verbose]
                     [--render-prompt] [--remote]
";
const HELP: &str = "
MiOS Cross-Platform Theme & Palette Synchronizer

options:
  -h, --help            show this help message and exit
  --sync                Execute full theme synchronization
  --target {windows,gtk,gtk3,gtk4,all}
                        Theme output target
  --export-reg EXPORT_REG
                        Export Windows Registry file (.reg)
  --export-gtk3 EXPORT_GTK3
                        Export GTK3 CSS file
  --export-gtk4 EXPORT_GTK4
                        Export GTK4 CSS file
  --out OUT             Generic output path
  --light-theme         Sync light theme values
  --check               Accepted; compares nothing
  --dry-run             Simulate execution without writing files
  --mock                Deterministic mock execution for CI
  --json                Format output as JSON dictionary
  --verbose             Accepted; adds no output
  --render-prompt       Print the layered Oh My Posh prompt JSON to stdout
  --remote              With --render-prompt: render the remote-terminal glyph
                        mode
";
const VALUED: &str = "--target --export-reg --export-gtk3 --export-gtk4 --out";
const SWITCHES: &str =
    "--help --sync --light-theme --check --dry-run --mock --json --verbose --render-prompt \
    --remote";
const SEMANTIC: &str = "bg fg accent cursor success warning error info muted subtle earth silver";
const ANSI: &str = "ansi_0_black ansi_1_red ansi_2_green ansi_3_yellow ansi_4_blue ansi_5_magenta \
    ansi_6_cyan ansi_7_white ansi_8_bright_black ansi_9_bright_red ansi_10_bright_green \
    ansi_11_bright_yellow ansi_12_bright_blue ansi_13_bright_magenta ansi_14_bright_cyan \
    ansi_15_bright_white";

type Palette = BTreeMap<String, String>;
/// Long option to its value; a switch maps to "".
type Options = BTreeMap<&'static str, String>;

/// Options as argparse reads them, unambiguous prefixes included. Stops at --help.
fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::new();
    let mut unknown = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let name = if name == "-h" { "--help" } else { name };
        let known = || VALUED.split(' ').chain(SWITCHES.split(' '));
        let matches: Vec<_> = match known().find(|option| *option == name) {
            Some(exact) => vec![exact],
            None if name.len() > 2 && name.starts_with("--") => {
                known().filter(|option| option.starts_with(name)).collect()
            }
            None => vec![],
        };
        let option = match matches[..] {
            [] => {
                unknown.push(arg.as_str());
                continue;
            }
            [option] => option,
            _ => {
                let all = matches.join(", ");
                return Err(format!("ambiguous option: {name} could match {all}"));
            }
        };
        let value = if VALUED.split(' ').any(|valued| valued == option) {
            let mut next = || args.next().filter(|v| !v.starts_with('-') || *v == "-");
            inline
                .or_else(|| next().cloned())
                .ok_or_else(|| format!("argument {option}: expected one argument"))?
        } else if let Some(value) = inline {
            return Err(format!(
                "argument {option}: ignored explicit argument '{value}'"
            ));
        } else {
            String::new()
        };
        if option == "--target"
            && !["windows", "gtk", "gtk3", "gtk4", "all"].contains(&value.as_str())
        {
            return Err(format!("argument --target: invalid choice: '{value}' (choose from 'windows', 'gtk', 'gtk3', 'gtk4', 'all')"));
        }
        options.insert(option, value);
        if option == "--help" {
            return Ok(options);
        }
    }
    if unknown.is_empty() {
        Ok(options)
    } else {
        Err(format!("unrecognized arguments: {}", unknown.join(" ")))
    }
}

/// `#RRGGBB` as 0x00BBGGRR; None for any other length.
fn bgr(hex: &str) -> Outcome<Option<u32>> {
    let digits = hex.trim_start_matches('#');
    if digits.chars().count() != 6 {
        return Ok(None);
    }
    let rgb =
        u32::from_str_radix(digits, 16).map_err(|_| format!("not a #RRGGBB colour: {hex}"))?;
    Ok(Some(rgb.swap_bytes() >> 8))
}

fn windows_reg(palette: &Palette, merged: &toml::Value, dark: bool) -> Outcome<String> {
    let ansi_keys: Vec<_> = ANSI.split(' ').collect();
    let accent = bgr(&palette["accent"])?.unwrap_or(0) | 0xff00_0000;
    let light = u8::from(!dark);
    let font = |key| at(merged, "theme.font").and_then(|font| font.get(key));
    let family = font("family")
        .and_then(toml::Value::as_str)
        .unwrap_or("GeistMono Nerd Font Mono");
    let size = match font("size") {
        Some(toml::Value::Float(size)) => *size as i64,
        Some(toml::Value::String(size)) => size.trim().parse().unwrap_or(12),
        size => size.and_then(toml::Value::as_integer).unwrap_or(12),
    } << 16;
    let mut out = format!(
        r#"Windows Registry Editor Version 5.00

; MiOS Canonical Palette Sync - Windows Personalize & DWM
[HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize]
"AppsUseLightTheme"=dword:0000000{light}
"SystemUsesLightTheme"=dword:0000000{light}
"ColorPrevalence"=dword:00000001
"EnableTransparency"=dword:00000001

[HKEY_CURRENT_USER\Software\Microsoft\Windows\DWM]
"AccentColor"=dword:{accent:08x}
"ColorizationColor"=dword:{accent:08x}
"ColorizationAfterglow"=dword:00000000
"ColorizationBlurBalance"=dword:00000001
"#
    );
    for key in ["", r"\%SystemRoot%_System32_cmd.exe", r"\MiOS"] {
        out += &format!(
            r#"
[HKEY_CURRENT_USER\Console{key}]
"FaceName"="{family}"
"FontFamily"=dword:00000036
"FontSize"=dword:{size:08x}
"PopupColors"=dword:000000f5
"ScreenColors"=dword:00000007
"VirtualTerminalLevel"=dword:00000001
"#
        );
        for slot in 0..16 {
            // The console numbers blue as bit 0 and red as bit 2, the reverse of ANSI.
            let ansi = slot & 0b1010 | (slot & 1) << 2 | (slot & 4) >> 2;
            let color = bgr(&palette[ansi_keys[ansi]])?.unwrap_or(0);
            out += &format!("\"ColorTable{slot:02}\"=dword:{color:08x}\n");
        }
    }
    Ok(out.replace('\n', "\r\n"))
}

fn gtk3_css(palette: &Palette) -> String {
    let define = |name: &str, key: &str| format!("@define-color {name} {};\n", palette[key]);
    let mut out =
        String::from("/* MiOS GTK3 Theme Definitions (Generated from mios.toml SSOT) */\n");
    for key in SEMANTIC.split(' ').take(10) {
        out += &define(&format!("mios_{key}"), key);
    }
    out += "\n/* GTK Semantic Bindings */\n";
    for (name, key) in [
        ("theme_bg_color", "bg"),
        ("theme_fg_color", "fg"),
        ("theme_base_color", "bg"),
        ("theme_text_color", "fg"),
        ("theme_selected_bg_color", "accent"),
        ("theme_selected_fg_color", "fg"),
        ("borders", "muted"),
        ("link_color", "cursor"),
    ] {
        out += &define(name, key);
    }
    out + "
window {
    background-color: @theme_bg_color;
    color: @theme_fg_color;
}

button.suggested-action {
    background-color: @theme_selected_bg_color;
    color: @theme_selected_fg_color;
}
"
}

fn gtk4_css(palette: &Palette) -> String {
    let mut out = String::from(
        "/* MiOS GTK4 Theme Definitions (Generated from mios.toml SSOT) */\n:root {\n",
    );
    for key in SEMANTIC.split(' ') {
        out += &format!("  --mios-{key}: {};\n", palette[key]);
    }
    for (name, key) in [
        ("accent-color", "accent"),
        ("accent-bg-color", "accent"),
        ("accent-fg-color", "fg"),
        ("window-bg-color", "bg"),
        ("window-fg-color", "fg"),
    ] {
        out += &format!("  --{name}: {};\n", palette[key]);
    }
    out + "}

window {
  background-color: var(--window-bg-color);
  color: var(--window-fg-color);
}

.accent {
  color: var(--mios-accent);
}
"
}

fn sync(options: &Options, merged: &toml::Value) -> Outcome<Json> {
    let on = |name| options.contains_key(name);
    let target = options.get("--target").map_or("all", String::as_str);
    let palette = mios_resolver::palette::resolve(merged);
    let reg = windows_reg(&palette, merged, !on("--light-theme"))?;
    let (gtk3, gtk4) = (gtk3_css(&palette), gtk4_css(&palette));
    let out = options.get("--out").map_or("", String::as_str);
    let generic = if target == "windows" || out.ends_with(".reg") {
        &reg
    } else if target == "gtk3" {
        &gtk3
    } else {
        &gtk4
    };
    let mut written = Vec::new();
    for (option, text) in [
        ("--export-reg", &reg),
        ("--export-gtk3", &gtk3),
        ("--export-gtk4", &gtk4),
        ("--out", generic),
    ] {
        let Some(path) = options.get(option).filter(|path| !path.is_empty()) else {
            continue;
        };
        if !on("--mock") && !on("--dry-run") {
            let parent = Path::new(path).parent().unwrap_or(Path::new(""));
            std::fs::create_dir_all(parent)
                .and_then(|()| std::fs::write(path, text))
                .map_err(|e| format!("{path}: {e}"))?;
        }
        written.push(Json::Str(path.clone()));
    }
    let colors = SEMANTIC.split(' ').chain(ANSI.split(' '));
    let lines = |text: &str| Json::Int(text.lines().count() as i64);
    Ok(dict([
        ("status", Json::Str("success".into())),
        ("target", Json::Str(target.into())),
        ("dark_mode", Json::Bool(!on("--light-theme"))),
        (
            "palette",
            dict(colors.map(|key| (key, Json::Str(palette[key].clone())))),
        ),
        ("windows_reg_lines", lines(&reg)),
        ("gtk3_lines", lines(&gtk3)),
        ("gtk4_lines", lines(&gtk4)),
        ("written_files", Json::List(written)),
        ("dry_run", Json::Bool(on("--dry-run"))),
        ("mock", Json::Bool(on("--mock"))),
    ]))
}

fn dict<'a>(rows: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

/// `@MIOS:token@` in the template: a palette key, or `key.hex` for its bare RRGGBB.
fn substitute(text: &str, palette: &Palette) -> Outcome<String> {
    let token = regex::Regex::new("@MIOS:([a-z0-9_.-]+)@")?;
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in token.captures_iter(text) {
        let (whole, [name]) = found.extract();
        let value = match name.strip_suffix(".hex") {
            Some(key) => palette.get(key).and_then(|color| color.strip_prefix('#')),
            None => palette.get(name).map(String::as_str),
        }
        .ok_or_else(|| format!("unknown theme token {whole} (not in [colors])"))?;
        let start = found.get(0).map_or(last, |m| m.start());
        out += &text[last..start];
        out += value;
        last = start + whole.len();
    }
    Ok(out + &text[last..])
}

fn slot<'a>(node: &'a mut Json, key: &str) -> Outcome<&'a mut Json> {
    match node {
        Json::Dict(rows) => rows
            .iter_mut()
            .find(|row| row.0 == key)
            .map(|row| &mut row.1),
        _ => None,
    }
    .ok_or_else(|| format!("prompt template lacks {key}").into())
}

fn items<'a>(node: &'a mut Json, key: &str) -> Outcome<&'a mut Vec<Json>> {
    match slot(node, key)? {
        Json::List(rows) => Ok(rows),
        _ => Err(format!("prompt template: {key} is not a list").into()),
    }
}

fn text(node: &mut Json, key: &str) -> Outcome<String> {
    let value = slot(node, key)?.as_str().map(str::to_owned);
    value.ok_or_else(|| format!("prompt template: {key} is not text").into())
}

fn set(node: &mut Json, key: &str, value: Json) {
    if let Ok(old) = slot(node, key) {
        *old = value;
    } else if let Json::Dict(rows) = node {
        rows.push((key.into(), value));
    }
}

fn render_prompt(tree: &Path, merged: &toml::Value, remote: bool) -> Outcome<String> {
    let setting = |key: &str| {
        at(merged, key)
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{key} is not set to text in mios.toml"))
    };
    let path = tree.join(setting("dotfiles.registry.oh-my-posh.template")?);
    let template =
        std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let palette = mios_resolver::palette::resolve(merged);
    let mut prompt = Json::parse(&substitute(&template, &palette)?)?;
    let ascii = match setting(if remote {
        "theme.prompt.remote_glyph_mode"
    } else {
        "theme.prompt.glyph_mode"
    })? {
        "nerd" => false,
        "ascii" => true,
        "auto" => {
            remote
                || !setting("theme.font.family")?
                    .to_lowercase()
                    .contains("nerd")
        }
        _ => return Err("[theme.prompt] glyph modes must be auto, nerd or ascii".into()),
    };
    if ascii {
        let glyph = |key: &str| setting(&format!("theme.prompt.ascii.{key}"));
        for block in items(&mut prompt, "blocks")? {
            for segment in items(block, "segments")? {
                if text(segment, "style")? == "powerline" {
                    set(segment, "style", Json::Str("plain".into()));
                    if let Json::Dict(rows) = segment {
                        rows.retain(|row| row.0 != "powerline_symbol");
                    }
                }
                let plain = text(segment, "style")? == "plain";
                let template = match text(segment, "type")?.as_str() {
                    "text" => glyph("leader")?.to_owned(),
                    "status" => glyph("closer")?.to_owned(),
                    // The prompt program has a default for a segment without a template.
                    kind if kind != "git" && !plain => continue,
                    kind => {
                        let mut template = text(segment, "template")?;
                        if kind == "git" {
                            if slot(segment, "properties").is_err() {
                                set(segment, "properties", Json::Dict(vec![]));
                            }
                            let properties = slot(segment, "properties")?;
                            set(properties, "fetch_upstream_icon", Json::Bool(false));
                            for (icon, key) in
                                [("branch_icon", "git_branch"), ("commit_icon", "git_commit")]
                            {
                                set(properties, icon, Json::Str(glyph(key)?.into()));
                            }
                            template = template
                                .replace("{{ .UpstreamIcon }}", "")
                                .replace('✎', glyph("git_change")?);
                        }
                        if plain {
                            template += glyph("separator")?;
                        }
                        template
                    }
                };
                set(segment, "template", Json::Str(template));
            }
        }
    }
    Ok(prompt.pretty(2, false, true) + "\n")
}

/// The merged settings without the shared resolver's checks, which reject a whole layer for one
/// blank colour or bad port. Only a file that is not readable TOML is left out here.
fn layers_that_parse(paths: Vec<PathBuf>) -> toml::Value {
    let mut merged = toml::Table::new().into();
    for path in paths {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Ok(layer) = text.parse::<toml::Table>() {
            let mut layer = layer.into();
            mios_resolver::merge::normalize_mons_layer(&mut layer);
            mios_resolver::merge::deep_merge(&mut merged, layer);
        }
    }
    mios_resolver::palette::apply_named(&mut merged);
    mios_resolver::db_overlay::maybe_apply_db_overlay(&mut merged, false);
    merged
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let options = match parse(args) {
        Ok(options) => options,
        Err(e) => {
            eprintln!("{USAGE}theme_sync.py: error: {e}");
            return 2;
        }
    };
    if options.contains_key("--help") {
        print!("{USAGE}{HELP}");
        return 0;
    }
    let tree = std::env::var("MIOS_TOML_ROOT").unwrap_or_default();
    let tree = Path::new(if tree.is_empty() { "/" } else { &tree });
    let merged = config().unwrap_or_else(|_| layers_that_parse(resolve_layer_paths(None)));
    if options.contains_key("--render-prompt") {
        let remote = options.contains_key("--remote");
        return match render_prompt(tree, &merged, remote) {
            Ok(prompt) => {
                print!("{prompt}");
                0
            }
            Err(e) => {
                eprintln!("[theme_sync] ERROR: {e}");
                1
            }
        };
    }
    let json = options.contains_key("--json");
    match sync(&options, &merged) {
        Ok(result) if json => println!("{}", result.pretty(2, false, true)),
        Ok(result) => {
            let text = |node: Option<&Json>| node.and_then(Json::as_str).unwrap_or("").to_owned();
            let color = |key| text(result.get("palette").and_then(|palette| palette.get(key)));
            println!(
                "[theme_sync] SUCCESS: Synchronized theme for target '{}'\n  Palette: bg={}, accent={}, cursor={}",
                text(result.get("target")), color("bg"), color("accent"), color("cursor")
            );
            if let Some(Json::List(files)) = result.get("written_files") {
                if !files.is_empty() {
                    let files: Vec<_> = files.iter().filter_map(Json::as_str).collect();
                    println!("  Written files: {}", files.join(", "));
                }
            }
        }
        Err(e) if json => {
            let error = [
                ("status", Json::Str("error".into())),
                ("error", Json::Str(e.to_string())),
            ];
            println!("{}", dict(error).pretty(2, false, true));
            return 1;
        }
        Err(e) => {
            eprintln!("[theme_sync] ERROR: {e}");
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn options(args: &[&str]) -> Result<Options, String> {
        parse(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn colours_and_arguments_convert_or_are_refused() {
        for (hex, expected) in [
            ("#1A407F", Some(Some(0x7f401a))),
            ("#abc", Some(None)),
            ("#zzzzzz", None),
        ] {
            assert_eq!(bgr(hex).ok(), expected, "{hex}");
        }
        for (args, error) in [
            (
                &["--exp", "x"][..],
                "ambiguous option: --exp could match --export-reg, --export-gtk3, --export-gtk4",
            ),
            (
                &["--out", "--json"],
                "argument --out: expected one argument",
            ),
            (
                &["--mock=1"],
                "argument --mock: ignored explicit argument '1'",
            ),
            (&["zz", "--json", "q"], "unrecognized arguments: zz q"),
        ] {
            assert_eq!(options(args).unwrap_err(), error);
        }
    }

    #[test]
    fn the_palette_is_projected_to_files_and_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let merged: toml::Value = toml::Table::new().into();
        let palette = mios_resolver::palette::resolve(&merged);
        let projections = [
            windows_reg(&palette, &merged, true).unwrap(),
            gtk3_css(&palette),
            gtk4_css(&palette),
        ];
        assert_eq!(
            projections
                .each_ref()
                .map(|text| format!("{:x}", Sha256::digest(text))),
            [
                "8ab759a9a79ff66381bc76d26769d9b27131dab30df83d61526d960af89d16a8",
                "7181ff02ba5bd08636dc14ff3e7cef726abe8a2a259f4dd4642c58406ab2bd53",
                "0b46770e88add7f6adbb4342d5e6eae746dc84182e5a7921ad538b7aabc4aff9"
            ]
        );

        // A changed font and colour reach their own lines and no other; an absent colour has its default.
        let changed: toml::Value = toml::from_str(
            r##"
            colors.accent = "#1A4080"
            theme.font = { family = "TestMono Nerd Font", size = 13 }
            "##,
        )
        .unwrap();
        let palette = mios_resolver::palette::resolve(&changed);
        let edited = [
            windows_reg(&palette, &changed, true).unwrap(),
            gtk3_css(&palette),
            gtk4_css(&palette),
        ];
        for (old, new, wanted) in [
            (
                &projections[0],
                &edited[0],
                &[
                    r#""AccentColor"=dword:ff80401a"#,
                    r#""ColorizationColor"=dword:ff80401a"#,
                    r#""FaceName"="TestMono Nerd Font""#,
                    r#""FontSize"=dword:000d0000"#,
                    r#""FaceName"="TestMono Nerd Font""#,
                    r#""FontSize"=dword:000d0000"#,
                    r#""FaceName"="TestMono Nerd Font""#,
                    r#""FontSize"=dword:000d0000"#,
                ][..],
            ),
            (
                &projections[1],
                &edited[1],
                &[
                    "@define-color mios_accent #1A4080;",
                    "@define-color theme_selected_bg_color #1A4080;",
                ],
            ),
            (
                &projections[2],
                &edited[2],
                &[
                    "  --mios-accent: #1A4080;",
                    "  --accent-color: #1A4080;",
                    "  --accent-bg-color: #1A4080;",
                ],
            ),
        ] {
            assert_eq!(old.lines().count(), new.lines().count());
            let lines = old.lines().zip(new.lines());
            let moved: Vec<_> = lines.filter(|(old, new)| old != new).collect();
            let moved: Vec<_> = moved.iter().map(|(_, new)| *new).collect();
            assert_eq!(moved, wanted);
        }

        // Files are written only outside a dry run.
        let path = dir.path().join("new/a.reg");
        let name = path.to_str().unwrap();
        let project = |args: &[&str]| sync(&options(args).unwrap(), &merged);
        let planned = project(&["--dry", "--out", name]).unwrap();
        let written = Json::List(vec![Json::Str(name.into())]);
        assert_eq!(planned.get("written_files"), Some(&written));
        assert!(!path.exists());
        project(&["--out", name]).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("Windows Registry Editor Version 5.00\r\n"));
        assert!(project(&["--out", &format!("{name}/x")]).is_err());

        // A blank colour keeps the rest of its layer, and an unreadable layer is left out.
        let layers = [
            r##"colors = { bg = "#010203", fg = "#040506" }"##,
            "[broken",
            r##"colors = { bg = "#0A0B0C", fg = "" }"##,
        ];
        let paths = layers.iter().enumerate().map(|(rank, text)| {
            let path = dir.path().join(rank.to_string());
            std::fs::write(&path, text).unwrap();
            path
        });
        let palette = mios_resolver::palette::resolve(&layers_that_parse(paths.collect()));
        assert_eq!(
            (&*palette["bg"], &*palette["fg"], &*palette["accent"]),
            ("#0A0B0C", "#040506", "#1A407F")
        );

        // The prompt keeps its glyphs locally and falls back to ASCII remotely.
        let template = r#"{"blocks": [{"segments": [
            {"type": "text", "style": "powerline", "powerline_symbol": "\ue0b0", "template": "x"},
            {"type": "git", "style": "plain", "background": "@MIOS:bg@", "n": "@MIOS:fg.hex@", "template": "{{ .UpstreamIcon }}{{ .HEAD }} ✎"},
            {"type": "path", "style": "diamond", "template": "é"}, {"type": "os", "style": "diamond"},
            {"type": "status", "style": "plain", "template": "y"}]}]}"#;
        std::fs::write(dir.path().join("t.json"), template).unwrap();
        let mut settings: toml::Value = toml::from_str(
            r##"
            [dotfiles.registry.oh-my-posh]
            template = "t.json"
            [theme]
            font = { family = "GeistMono Nerd" }
            [theme.prompt]
            glyph_mode = "auto"
            remote_glyph_mode = "auto"
            ascii = { leader = "+-", closer = "> ", separator = "|", git_change = "~", git_branch = "git ", git_commit = "@" }
            "##,
        )
        .unwrap();
        for (remote, expected) in [
            (
                false,
                r##"{"blocks": [{"segments": [{"type": "text", "style": "powerline", "powerline_symbol": "\ue0b0", "template": "x"}, {"type": "git", "style": "plain", "background": "#282262", "n": "E7DFD3", "template": "{{ .UpstreamIcon }}{{ .HEAD }} \u270e"}, {"type": "path", "style": "diamond", "template": "\u00e9"}, {"type": "os", "style": "diamond"}, {"type": "status", "style": "plain", "template": "y"}]}]}"##,
            ),
            (
                true,
                r##"{"blocks": [{"segments": [{"type": "text", "style": "plain", "template": "+-"}, {"type": "git", "style": "plain", "background": "#282262", "n": "E7DFD3", "template": "{{ .HEAD }} ~|", "properties": {"fetch_upstream_icon": false, "branch_icon": "git ", "commit_icon": "@"}}, {"type": "path", "style": "diamond", "template": "\u00e9"}, {"type": "os", "style": "diamond"}, {"type": "status", "style": "plain", "template": "> "}]}]}"##,
            ),
        ] {
            let prompt = render_prompt(dir.path(), &settings, remote).unwrap();
            let compact = Json::parse(&prompt).unwrap().dumps(false, true);
            assert_eq!(compact, expected, "remote: {remote}");
        }
        settings["theme"]["prompt"]["glyph_mode"] = "odd".into();
        assert!(render_prompt(dir.path(), &settings, false).is_err());
        std::fs::write(dir.path().join("t.json"), r#"["@MIOS:nope@"]"#).unwrap();
        assert!(render_prompt(dir.path(), &settings, true).is_err());
    }
}
