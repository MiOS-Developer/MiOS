// AI-hint: Projects the mios.toml palette, fonts and browser prefs into GTK, Qt, terminal and Gecko profile files, and gates unregistered colour literals.
// AI-related: usr/libexec/mios/mios-theme-render, usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/flatpak-launch, usr/libexec/mios/mios-flatpak-run
use crate::support::{self, Json, Outcome};
use mios_resolver::{db_overlay, emit, layers, merge, names, palette, ports, stack_offset_of};
use regex::Regex;
use std::{
    collections::BTreeMap,
    env, fs,
    io::{ErrorKind, Write},
    net::IpAddr,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-theme-render", main)];

type Colors = BTreeMap<String, String>;

const HELP: &str = "\
usage: mios-theme-render [options]
       mios-theme-render render|check|capture|apply|diff [args...]

Multi-surface live theme renderer and PTY injector

options:
  -h, --help            show this help message and exit
  --gtk                 Generate GTK3/4 CSS overrides
  --qt                  Generate QT5/6 QSS overrides
  --pty                 Inject ANSI OSC escapes to active PTYs
  --web                 Project web/chrome CSS and prefs into Zen/Firefox profiles
  --all                 Apply theme to all surfaces (default)
  --check-surfaces      Fail when a colour literal sits in a surface outside the registry ([theme.surface_gate])
  --root ROOT           Repository root for --check-surfaces
  --dry-run             Simulate without modifying files or PTYs
  --json                Output results in JSON format
  --flatpak FLATPAK     Also project into this app's sandbox config directory; with --web, only into its profiles
  --config-root DIR     Project into these config roots (image build/skel)
";
const FLAGS: &str = "--gtk --qt --pty --web --all --check-surfaces --dry-run --json";

#[derive(Default)]
struct Args {
    flags: Vec<String>,
    root: Option<String>,
    flatpak: Option<String>,
    config_root: Vec<PathBuf>,
}

impl Args {
    fn parse(args: &[String]) -> Result<Args, String> {
        let mut out = Args::default();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if FLAGS.split(' ').any(|flag| flag == arg) {
                out.flags.push(arg.clone());
                continue;
            }
            let (name, inline) = arg.split_once('=').unzip();
            let name = name.unwrap_or(arg);
            if !matches!(name, "--root" | "--flatpak" | "--config-root") {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            let value = inline
                .or_else(|| {
                    rest.next()
                        .map(String::as_str)
                        .filter(|v| !v.starts_with('-'))
                })
                .ok_or(format!("argument {name}: expected one argument"))?
                .to_owned();
            match name {
                "--root" => out.root = Some(value),
                "--flatpak" => out.flatpak = Some(value),
                _ => out.config_root.push(value.into()),
            }
        }
        Ok(out)
    }

    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|given| given == flag)
    }
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let root = env::var("MIOS_TOML_ROOT")
        .ok()
        .filter(|root| !root.is_empty());
    let root = root.unwrap_or_else(|| "/".into());
    let verb = args.first().map(String::as_str);
    if let Some("render" | "check" | "capture" | "apply" | "diff") = verb {
        let engine = Path::new(&root).join("usr/libexec/mios/mios-dotfiles-render");
        if engine.is_file() {
            let error = Command::new(&engine).args(args).exec();
            eprintln!("mios-theme-render: {}: {error}", engine.display());
            return 1;
        }
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{HELP}");
        return 0;
    }
    let args = match Args::parse(args) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("usage: mios-theme-render [options]\nmios-theme-render: error: {error}");
            return 2;
        }
    };
    let done = if args.has("--check-surfaces") {
        check_surfaces(Path::new(args.root.as_ref().unwrap_or(&root)))
    } else {
        apply(&args, Path::new(&root))
    };
    done.unwrap_or_else(|error| {
        eprintln!("mios-theme-render: {error}");
        1
    })
}

/// A host or user layer that does not parse is skipped: this runs before every Flatpak start and must
/// not stop it. One that parses counts whole, even with a colour the strict resolver would refuse.
fn load(root: &Path) -> Outcome<Value> {
    let (vendor, ..) = layers::resolve_tier_dirs(Some(root));
    let mut data = Value::Table(layer(&vendor)?);
    merge::normalize_mons_layer(&mut data);
    for path in layers::resolve_layer_paths(Some(root)) {
        if let Some(table) = (path != vendor).then(|| layer(&path).ok()).flatten() {
            let mut table = Value::Table(table);
            merge::normalize_mons_layer(&mut table);
            merge::deep_merge(&mut data, table);
        }
    }
    palette::apply_named(&mut data);
    db_overlay::maybe_apply_db_overlay(&mut data, false);
    ports::derive_ports(&mut data);
    Ok(data)
}

fn layer(path: &Path) -> Outcome<toml::Table> {
    let shown = path.display();
    let text = fs::read_to_string(path).map_err(|error| format!("{shown}: {error}"))?;
    Ok(text.parse().map_err(|error| format!("{shown}: {error}"))?)
}

fn apply(args: &Args, root: &Path) -> Outcome<i32> {
    let data = load(root)?;
    let colors = palette::resolve(&data);
    let named = ["--gtk", "--qt", "--pty", "--web"]
        .iter()
        .any(|flag| args.has(flag));
    let wants = |flag| args.has(flag) || args.has("--all") || !named;
    let dry = args.has("--dry-run");
    let flatpak = args.flatpak.as_deref();
    let roots = if args.config_root.is_empty() {
        config_dirs(flatpak)?
    } else {
        args.config_root.clone()
    };
    let mut surfaces = Vec::new();
    if wants("--gtk") {
        surfaces.push(("gtk", apply_gtk(&data, &colors, root, &roots, dry)?));
    }
    if wants("--qt") {
        surfaces.push(("qt", apply_qt(&data, &colors, &roots, dry)?));
    }
    if wants("--pty") {
        surfaces.push(("pty", apply_ptys(&colors, dry)));
    }
    if wants("--web") {
        surfaces.push(("web", apply_web(&data, root, flatpak, dry)?));
    }
    let shown = |path: &PathBuf| path.display().to_string();
    if args.has("--json") {
        let list = |paths: &Vec<PathBuf>| {
            Json::List(paths.iter().map(|path| Json::Str(shown(path))).collect())
        };
        let colors = colors
            .into_iter()
            .filter(|(name, _)| !name.starts_with("ansi_"));
        let colors = colors
            .map(|(name, value)| (name, Json::Str(value)))
            .collect();
        let surfaces = surfaces
            .iter()
            .map(|(name, paths)| (name.to_string(), list(paths)));
        let results = Json::Dict(vec![
            ("status".into(), Json::Str("success".into())),
            ("dry_run".into(), Json::Bool(dry)),
            ("colors".into(), Json::Dict(colors)),
            ("surfaces".into(), Json::Dict(surfaces.collect())),
        ]);
        println!("{}", results.pretty(2, false, true));
        return Ok(0);
    }
    let dry = if dry { "True" } else { "False" };
    println!("[mios-theme-render] Theme applied successfully (dry_run={dry})");
    for (name, paths) in &surfaces {
        let (name, count) = (name.to_uppercase(), paths.len());
        println!("  [{name}] Updated {count} surface(s):");
        for path in paths {
            println!("    - {}", shown(path));
        }
    }
    Ok(0)
}

fn need<'a>(data: &'a Value, key: &str) -> Outcome<&'a Value> {
    support::at(data, key).ok_or_else(|| format!("{key} is not set in mios.toml").into())
}

fn flag(data: &Value, key: &str) -> bool {
    support::at(data, key).and_then(Value::as_bool) == Some(true)
}

fn strings(data: &Value, key: &str) -> Vec<String> {
    let rows = support::at(data, key).and_then(Value::as_array);
    rows.into_iter()
        .flatten()
        .filter_map(|row| row.as_str().map(str::to_owned))
        .collect()
}

/// A string or number as the file text it becomes.
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Float(number) => support::float_repr(*number),
        other => other.to_string(),
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_float().or(value.as_integer().map(|n| n as f64))
}

/// Six significant digits, trailing zeros dropped.
fn short(value: f64) -> String {
    format!("{value:.5e}")
        .parse::<f64>()
        .unwrap_or(value)
        .to_string()
}

fn radius(data: &Value) -> Outcome<i64> {
    need(data, "desktop.hyprland.config.decoration.rounding")?
        .as_integer()
        .filter(|radius| *radius >= 0)
        .ok_or_else(|| "Surface radius must be a nonnegative integer".into())
}

fn home(rest: &str) -> PathBuf {
    env::home_dir().unwrap_or_default().join(rest)
}

/// Host and per-app config roots, as GTK sees them inside Flatpak.
fn config_dirs(flatpak: Option<&str>) -> Outcome<Vec<PathBuf>> {
    let mut roots = vec![env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| home(".config"), PathBuf::from)];
    let mut apps: Vec<_> = fs::read_dir(home(".var/app"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|app| !app.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|app| app.path().join("config"))
        .filter(|config| config.exists())
        .collect();
    apps.sort();
    roots.append(&mut apps);
    if let Some(app) = flatpak {
        let word = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        };
        if app.split('.').count() < 3 || !app.split('.').all(word) {
            return Err("Invalid Flatpak application ID".into());
        }
        let config = home(".var/app").join(app).join("config");
        if !roots.contains(&config) {
            roots.push(config);
        }
    }
    Ok(roots)
}

/// Replace `path` atomically; without `mode` it keeps the mode it has, 0644 when new.
fn write_atomic(path: &Path, text: &str, mode: Option<u32>) -> Outcome<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let replace = || -> std::io::Result<()> {
        fs::create_dir_all(parent)?;
        let held = fs::metadata(path).map_or(0o644, |meta| meta.mode() & 0o7777);
        let mut file = tempfile::Builder::new()
            .prefix(".mios-write.")
            .suffix(".tmp")
            .tempfile_in(parent)?;
        file.write_all(text.as_bytes())?;
        let mode = fs::Permissions::from_mode(mode.unwrap_or(held));
        file.as_file().set_permissions(mode)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        fs::File::open(parent)?.sync_all()
    };
    replace().map_err(|error| format!("{}: {error}", path.display()).into())
}

/// The file's text with \n line ends, or None when it does not exist.
fn read(path: &Path) -> Outcome<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.replace("\r\n", "\n").replace('\r', "\n"))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display()).into()),
    }
}

/// Copy a file with its mode and modification time.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::copy(from, to)?;
    fs::File::open(to)?.set_modified(fs::metadata(from)?.modified()?)
}

/// An INI file in the dialect these files were always rewritten in: comments go, keys are lower case.
#[derive(Default)]
struct Ini(Vec<(String, Vec<(String, String)>)>);

impl Ini {
    fn load(path: &Path) -> Outcome<Ini> {
        Ini::parse(&read(path)?.unwrap_or_default())
            .map_err(|error| format!("{}: {error}", path.display()).into())
    }

    fn parse(text: &str) -> Result<Ini, String> {
        let mut ini = Ini::default();
        let (mut indent, mut open) = (0, false);
        for (number, raw) in text.lines().enumerate() {
            let bad = |what| Err(format!("line {}: {what}", number + 1));
            let line = raw.trim();
            if line.starts_with(['#', ';']) {
                continue;
            }
            let depth = raw.chars().take_while(|c| c.is_whitespace()).count();
            let rows = ini.0.last_mut().map(|section| &mut section.1);
            let last = rows.and_then(|rows| rows.last_mut()).filter(|_| open);
            if let (true, Some(last)) = (line.is_empty() || depth > indent, last) {
                last.1.push('\n');
                last.1.push_str(line);
                continue;
            }
            if line.is_empty() {
                continue;
            }
            indent = depth;
            if let Some(end) = line
                .rfind(']')
                .filter(|end| line.starts_with('[') && *end > 1)
            {
                let name = &line[1..end];
                if ini.0.iter().any(|section| section.0 == name) {
                    return bad("repeated section");
                }
                ini.0.push((name.into(), Vec::new()));
                open = false;
                continue;
            }
            let Some((_, rows)) = ini.0.last_mut() else {
                return bad("no section header");
            };
            let Some((key, value)) = line.split_once(['=', ':']).filter(|row| !row.0.is_empty())
            else {
                return bad("not a key and value");
            };
            let key = key.trim_end().to_lowercase();
            if rows.iter().any(|row| row.0 == key) {
                return bad("repeated key");
            }
            rows.push((key, value.trim_start().into()));
            open = true;
        }
        for (_, value) in ini.0.iter_mut().flat_map(|section| &mut section.1) {
            value.truncate(value.trim_end().len());
        }
        Ok(ini)
    }

    fn set(&mut self, section: &str, key: &str, value: impl Into<String>) {
        let index = self.0.iter().position(|s| s.0 == section);
        let index = index.unwrap_or_else(|| {
            self.0.push((section.into(), Vec::new()));
            self.0.len() - 1
        });
        let rows = &mut self.0[index].1;
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value.into(),
            None => rows.push((key.into(), value.into())),
        }
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for (name, rows) in &self.0 {
            out.push_str(&format!("[{name}]\n"));
            for (key, value) in rows {
                out.push_str(&format!("{key} = {}\n", value.replace('\n', "\n\t")));
            }
            out.push('\n');
        }
        out
    }
}

/// GTK named colours; GTK 4 also gets the edge import and the custom properties libadwaita reads.
fn gtk_css(colors: &Colors, gtk4: bool, opacity: f64, radius: i64) -> Outcome<String> {
    let (bg, fg) = (&colors["bg"], &colors["fg"]);
    let glass = if opacity < 1.0 {
        let channel = |at: usize| {
            bg.get(at..at + 2)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or("[colors].bg must be #RRGGBB")
        };
        let (r, g, b) = (channel(1)?, channel(3)?, channel(5)?);
        format!("rgba({r}, {g}, {b}, {})", short(opacity.max(0.0)))
    } else {
        bg.clone()
    };
    let accent = &colors["accent"];
    let mut roles = vec![
        ("accent_color".to_owned(), accent),
        ("accent_bg_color".to_owned(), accent),
        ("accent_fg_color".to_owned(), fg),
    ];
    let areas = "window view card headerbar dialog popover sidebar secondary_sidebar";
    for area in areas.split(' ') {
        roles.push((format!("{area}_bg_color"), &glass));
        roles.push((format!("{area}_fg_color"), fg));
        if area.ends_with("bar") {
            roles.push((format!("{area}_backdrop_color"), &glass));
        }
    }
    let destructive = ("destructive", "error");
    let states = ["success", "warning", "error"].map(|state| (state, state));
    for (state, key) in std::iter::once(destructive).chain(states) {
        let color = &colors[key];
        roles.push((format!("{state}_color"), color));
        roles.push((format!("{state}_bg_color"), color));
        roles.push((format!("{state}_fg_color"), fg));
    }
    let mut css = "/* Generated by mios-theme-render from mios.toml SSOT */\n".to_owned();
    if gtk4 {
        css.push_str("@import url(\"mios-edge.css\");\n");
    }
    for (name, value) in &roles {
        css.push_str(&format!("@define-color {name} {value};\n"));
    }
    css.push_str(&format!(
        "window, dialog, .background, .card, .osd, popover > contents {{ border-radius: {radius}px; }}\n"
    ));
    if gtk4 {
        css.push_str(":root {\n");
        for (name, value) in &roles {
            css.push_str(&format!("  --{}: {value};\n", name.replace('_', "-")));
        }
        css.push_str("}\n");
    }
    Ok(css)
}

fn apply_gtk(
    data: &Value,
    colors: &Colors,
    root: &Path,
    roots: &[PathBuf],
    dry: bool,
) -> Outcome<Vec<PathBuf>> {
    const IMPORT: &str = "@import url(\"mios-colors.css\");";
    let mut css = [String::new(), String::new()];
    let mut settings = Vec::new();
    if !dry {
        let opacity = if flag(data, "theme.acrylic") {
            let percent = support::at(data, "theme.opacity").map_or(Some(100.0), number);
            percent.ok_or("[theme].opacity must be a number")? / 100.0
        } else {
            1.0
        };
        for (css, gtk4) in css.iter_mut().zip([false, true]) {
            *css = gtk_css(colors, gtk4, opacity, radius(data)?)?;
        }
        let scheme = support::at(data, "desktop.color_scheme")
            .or(support::at(data, "appearance.adw_color_scheme"))
            .map_or("prefer-dark", |v| v.as_str().unwrap_or_default());
        let get = |key| need(data, key).map(text);
        let font = format!("{} {}", get("theme.font.family")?, get("theme.font.size")?);
        // MiOS owns window controls, so apps draw no header-bar buttons of their own.
        let buttons = get("appearance.client_decoration_layout").unwrap_or_else(|_| ":".into());
        let dark = u8::from(scheme == "prefer-dark").to_string();
        settings = vec![
            ("gtk-theme-name", get("appearance.gtk_theme")?),
            ("gtk-icon-theme-name", get("appearance.icon_theme")?),
            ("gtk-application-prefer-dark-theme", dark),
            ("gtk-font-name", font),
            ("gtk-cursor-theme-name", get("theme.cursor_linux.theme")?),
            ("gtk-cursor-theme-size", get("theme.cursor_linux.size")?),
            ("gtk-decoration-layout", buttons),
        ];
    }
    let edge_source = root.join("etc/skel/.config/gtk-4.0/mios-edge.css");
    let mut written = Vec::new();
    for (directory, gtk4) in roots
        .iter()
        .flat_map(|root| [(root.join("gtk-4.0"), true), (root.join("gtk-3.0"), false)])
    {
        let path = directory.join("gtk.css");
        if !dry {
            let palette = directory.join("mios-colors.css");
            write_atomic(&palette, &css[usize::from(gtk4)], None)?;
            let mut prior = read(&path)?.unwrap_or_default();
            if prior.starts_with("/* Generated by mios-theme-render")
                || prior.starts_with("/* AI-hint: Global GTK4 theme stylesheet generated")
            {
                prior.clear();
            }
            if !prior.contains(IMPORT) {
                write_atomic(&path, &format!("{IMPORT}\n{prior}"), None)?;
            }
            let ini_path = directory.join("settings.ini");
            let mut ini = Ini::load(&ini_path)?;
            for (key, value) in &settings {
                ini.set("Settings", key, value);
            }
            write_atomic(&ini_path, &ini.render(), None)?;
            written.extend([palette, ini_path]);
        }
        let edge = directory.join("mios-edge.css");
        if gtk4 && edge_source.is_file() && !edge.exists() {
            if !dry {
                fs::write(&edge, fs::read(&edge_source)?)?;
            }
            written.push(edge);
        }
        written.push(path);
    }
    Ok(written)
}

fn qt_qss(colors: &Colors, radius: i64) -> String {
    let (bg, fg, accent) = (&colors["bg"], &colors["fg"], &colors["accent"]);
    format!(
        "QDialog, QMainWindow, QMenu, QFrame, QDockWidget, QPushButton, QLineEdit, QTextEdit, QPlainTextEdit {{ border-radius: {radius}px; }}
/* Generated by mios-theme-render from mios.toml SSOT */
QWidget {{
    background-color: {bg};
    color: {fg};
    selection-background-color: {accent};
    selection-color: {fg};
}}

QLineEdit, QTextEdit, QPlainTextEdit {{
    background-color: {bg};
    color: {fg};
    border: 1px solid {accent};
}}

QPushButton {{
    background-color: {accent};
    color: {fg};
    padding: 4px 12px;
}}
"
    )
}

/// QFont's ten-field legacy format, which Qt 5 and Qt 6 both decode; Qt 6 converts its weight scale.
fn qt_font(data: &Value, fixed: bool) -> Outcome<String> {
    let family = need(data, "theme.font.family")?
        .as_str()
        .filter(|name| !name.trim().is_empty() && !name.contains([',', '\r', '\n', '\0']))
        .ok_or("[theme.font].family must be one non-empty font family")?;
    let size = number(need(data, "theme.font.size")?)
        .filter(|size| size.is_finite() && *size > 0.0)
        .ok_or("[theme.font].size must be a positive finite number")?;
    let weight = text(need(data, "theme.font.weight")?).to_lowercase();
    let weight = match weight.replace(['-', ' '], "").as_str() {
        "thin" | "100" => 0,
        "extralight" | "200" => 12,
        "light" | "300" => 25,
        "normal" | "regular" | "400" => 50,
        "medium" | "500" => 57,
        "demibold" | "semibold" | "600" => 63,
        "bold" | "700" => 75,
        "extrabold" | "800" => 81,
        "black" | "900" => 87,
        _ => return Err("[theme.font].weight is not a supported font weight".into()),
    };
    let font = format!(
        "{family},{},-1,5,{weight},0,0,0,{},0",
        short(size),
        fixed as u8
    );
    // QSettings reads bare commas as a list, so the value is quoted.
    Ok(Json::Str(font).dumps(false, false))
}

fn apply_qt(data: &Value, colors: &Colors, roots: &[PathBuf], dry: bool) -> Outcome<Vec<PathBuf>> {
    let qss_text = qt_qss(colors, radius(data)?);
    let (general, fixed) = (qt_font(data, false)?, qt_font(data, true)?);
    let icon_theme = text(need(data, "appearance.icon_theme")?);
    let (bg, fg, accent) = (&colors["bg"], &colors["fg"], &colors["accent"]);
    // QPalette roles in order, through PlaceholderText and Accent.
    let roles = [
        fg, bg, bg, bg, bg, fg, fg, fg, fg, bg, bg, bg, accent, fg, accent, accent, bg, bg, fg, bg,
        fg, accent,
    ]
    .map(String::as_str)
    .join(", ");
    let mut palette = Ini::default();
    for group in ["active_colors", "inactive_colors", "disabled_colors"] {
        palette.set("ColorScheme", group, roles.as_str());
    }
    let mut written = Vec::new();
    for (root, toolkit) in roots
        .iter()
        .flat_map(|root| ["qt6ct", "qt5ct"].map(|toolkit| (root, toolkit)))
    {
        let directory = root.join(toolkit);
        let qss_path = directory.join("qss/mios.qss");
        let palette_path = directory.join("colors/MiOS.conf");
        let settings_path = directory.join(format!("{toolkit}.conf"));
        if !dry {
            write_atomic(&qss_path, &qss_text, None)?;
            write_atomic(&palette_path, &palette.render(), None)?;
            let mut ini = Ini::load(&settings_path)?;
            for (section, key, value) in [
                ("Appearance", "style", "Fusion"),
                ("Appearance", "custom_palette", "true"),
                (
                    "Appearance",
                    "color_scheme_path",
                    &palette_path.to_string_lossy(),
                ),
                ("Appearance", "icon_theme", &icon_theme),
                ("Interface", "stylesheets", &qss_path.to_string_lossy()),
                ("Fonts", "general", &general),
                ("Fonts", "fixed", &fixed),
            ] {
                ini.set(section, key, value);
            }
            write_atomic(&settings_path, &ini.render(), None)?;
        }
        written.extend([qss_path, palette_path, settings_path]);
    }
    Ok(written)
}

fn osc_payload(colors: &Colors) -> String {
    let mut out = String::new();
    for (code, name) in [(10, "fg"), (11, "bg"), (12, "cursor")] {
        out.push_str(&format!("\x1b]{code};{}\x1b\\", colors[name]));
    }
    for index in 0..16 {
        let prefix = format!("ansi_{index}_");
        if let Some((_, value)) = colors.iter().find(|(name, _)| name.starts_with(&prefix)) {
            out.push_str(&format!("\x1b]4;{index};{value}\x1b\\"));
        }
    }
    out
}

/// Recolour every terminal this user owns; one that cannot be written is left out.
fn apply_ptys(colors: &Colors, dry: bool) -> Vec<PathBuf> {
    let payload = osc_payload(colors);
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let mut devices: Vec<_> = fs::read_dir("/dev/pts")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            name.as_encoded_bytes().iter().all(u8::is_ascii_digit)
        })
        .map(|entry| entry.path())
        .collect();
    devices.sort();
    devices.retain(|device| {
        let owned = |meta: fs::Metadata| meta.uid() == uid && meta.mode() & 0o200 != 0;
        fs::metadata(device).is_ok_and(owned)
            && (dry
                || fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOCTTY)
                    .open(device)
                    .and_then(|mut tty| tty.write(payload.as_bytes()))
                    .is_ok())
    });
    devices
}

// userChrome.css and userContent.css are shared with the user: MiOS owns only the text between these
// markers.
const CSS_BEGIN: &str = "/* BEGIN MiOS managed theme (mios-theme-render --web): edits inside this block are replaced */";
const CSS_END: &str = "/* END MiOS managed theme */";
/// How the unmarked files that earlier releases wrote whole begin.
const CSS_LEGACY: [&str; 2] = [
    "/* AI-hint: Global MiOS web stylesheet",
    "/* AI-hint: MiOS browser chrome for Zen/Firefox",
];

/// The new file text, and whether `current` must be backed up first.
/// Unmarked user CSS stays first because @import and @namespace rules have to lead the file.
fn merge_css(current: &str, mios: &str) -> (String, bool) {
    let block = format!("{CSS_BEGIN}\n{}\n{CSS_END}\n", mios.trim_end());
    if current.trim().is_empty() {
        return (block, false);
    }
    if let Some((head, rest)) = current.split_once(CSS_BEGIN) {
        return match rest.split_once(CSS_END) {
            Some((_, tail)) => {
                let tail = tail.strip_prefix('\n').unwrap_or(tail);
                (format!("{head}{block}{tail}"), false)
            }
            None => (format!("{head}{block}"), true),
        };
    }
    let start = current.trim_start();
    if CSS_LEGACY.iter().any(|sign| start.starts_with(sign)) {
        return (block, current.trim_end() != mios.trim_end());
    }
    let kept = current.trim_end_matches('\n');
    (format!("{kept}\n\n{block}"), true)
}

/// Write the MiOS block into `path` without losing user CSS; returns the backup it made.
fn write_css(path: &Path, mios: &str) -> Outcome<Option<PathBuf>> {
    let current = match fs::read(path) {
        Ok(bytes) if std::str::from_utf8(&bytes).is_err() => {
            let path = path.display();
            eprintln!("mios-theme-render: {path} is not UTF-8; left untouched");
            return Ok(None);
        }
        _ => read(path)?,
    };
    let (text, keep) = merge_css(current.as_deref().unwrap_or_default(), mios);
    if current.as_deref() == Some(&text) {
        return Ok(None);
    }
    let mut backup = None;
    if keep {
        let stamp = chrono::Local::now().format("%Y%m%dT%H%M%S");
        let base = format!("{}.mios-backup-{stamp}", path.display());
        let mut copy_to = PathBuf::from(&base);
        let mut n = 0;
        while copy_to.exists() {
            n += 1;
            copy_to = format!("{base}.{n}").into();
        }
        copy(path, &copy_to)?;
        backup = Some(copy_to);
    }
    write_atomic(path, &text, None)?;
    Ok(backup)
}

const USERJS_BEGIN: &str = "// BEGIN MiOS [browser.zen].prefs (mios-theme-render --web)";
const USERJS_END: &str = "// END MiOS [browser.zen].prefs";

fn user_js_block<'a>(prefs: impl Iterator<Item = &'a String>) -> Outcome<String> {
    let mut out = format!("{USERJS_BEGIN}\n");
    for entry in prefs {
        let mut parts = entry.splitn(3, '|');
        let (Some(name), Some(kind), Some(value)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err("a browser pref is not name|type|value".into());
        };
        let literal = match kind {
            "bool" => value.to_lowercase(),
            "int" => {
                let number = value.trim().parse::<i64>();
                number
                    .map_err(|_| format!("browser pref {name} is not an integer"))?
                    .to_string()
            }
            _ => Json::Str(value.into()).dumps(false, true),
        };
        out.push_str(&format!("user_pref(\"{name}\", {literal});\n"));
    }
    out.push_str(USERJS_END);
    out.push('\n');
    Ok(out)
}

/// `current` with its MiOS blocks replaced by `block` at the end.
fn merge_user_js(current: &str, block: &str) -> String {
    let (mut kept, mut rest) = (String::new(), current);
    while let Some((head, tail)) = rest.split_once(USERJS_BEGIN) {
        let Some((_, after)) = tail.split_once(USERJS_END) else {
            break;
        };
        kept.push_str(head);
        rest = after.strip_prefix('\n').unwrap_or(after);
    }
    kept.push_str(rest);
    if kept.trim().is_empty() {
        return block.into();
    }
    format!("{}\n{block}", kept.trim_end_matches('\n'))
}

/// Profile directories that each root's profiles.ini lists.
fn gecko_profiles<'a>(roots: impl Iterator<Item = &'a String>) -> Outcome<Vec<PathBuf>> {
    let mut found = Vec::new();
    for root in roots {
        let root = match root.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                home(rest.trim_start_matches('/'))
            }
            _ => PathBuf::from(root),
        };
        for (name, rows) in Ini::load(&root.join("profiles.ini"))?.0 {
            let value = |key| rows.iter().find(|row| row.0 == key).map(|row| &row.1);
            let Some(path) = value("path").filter(|_| name.starts_with("Profile")) else {
                continue;
            };
            let path = if value("isrelative").is_none_or(|v| v == "1") {
                root.join(path)
            } else {
                path.into()
            };
            if path.is_dir() && !found.contains(&path) {
                found.push(path);
            }
        }
    }
    Ok(found)
}

/// Let the browser's Flatpak export its menubar for the top-bar app-menu pills. Gecko loads
/// libdbusmenu, which the Freedesktop runtime lacks, so the host's copies are staged in the app's
/// data directory and a per-user override points LD_LIBRARY_PATH at them.
fn global_menu(app: &str, enable: bool, dry: bool) -> Outcome<Vec<PathBuf>> {
    const LIBS: [&str; 2] = ["libdbusmenu-glib.so.4", "libdbusmenu-gtk3.so.4"];
    const HOST_DIRS: [&str; 3] = ["/usr/lib64", "/usr/lib/x86_64-linux-gnu", "/usr/lib"];
    let installed = env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|dir| {
            let program = fs::metadata(dir.join("flatpak"));
            program.is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
        })
    });
    if app.is_empty() || !installed {
        return Ok(Vec::new());
    }
    let directory = home(".var/app").join(app).join("mios-dbusmenu");
    if dry {
        return Ok(vec![directory]);
    }
    let change = |environment: &str, bus: &str| {
        let _ = Command::new("flatpak")
            .args(["override", "--user", environment, bus, app])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    if !enable {
        change(
            "--unset-env=LD_LIBRARY_PATH",
            "--no-talk-name=com.canonical.AppMenu.Registrar",
        );
        return Ok(Vec::new());
    }
    let find = |lib| {
        let paths = HOST_DIRS.iter().map(|dir| Path::new(dir).join(lib));
        paths.into_iter().find(|path| path.is_file())
    };
    let [Some(glib), Some(gtk)] = LIBS.map(find) else {
        eprintln!(
            "mios-theme-render: host libdbusmenu-glib/-gtk3 missing; Zen global menu not staged"
        );
        return Ok(Vec::new());
    };
    fs::create_dir_all(&directory)?;
    for (lib, source) in LIBS.iter().zip([glib, gtk]) {
        let target = directory.join(lib);
        let new = fs::metadata(&source)?;
        let current = fs::metadata(&target)
            .is_ok_and(|old| old.len() == new.len() && old.modified().ok() >= new.modified().ok());
        if !current {
            let staged = directory.join(format!("{lib}.tmp"));
            copy(&source, &staged)?;
            fs::rename(&staged, &target)?;
        }
    }
    change(
        &format!("--env=LD_LIBRARY_PATH={}", directory.display()),
        "--talk-name=com.canonical.AppMenu.Registrar",
    );
    Ok(vec![directory])
}

/// Whether `endpoint` is this machine's own /v1, with no credentials, query or fragment.
fn is_local_v1(endpoint: &str) -> Outcome<bool> {
    let host = r"(localhost|[0-9.]+|\[[0-9a-f.:]*:[0-9a-f.:]*\])";
    let shape = Regex::new(&format!(r"^(?i:https?://{host})(?::([0-9]*))?/v1/*$"))?;
    let Some(parts) = shape.captures(endpoint) else {
        return Ok(false);
    };
    let local = parts[1].eq_ignore_ascii_case("localhost") || {
        let ip = parts[1].trim_matches(['[', ']']).parse::<IpAddr>();
        ip.is_ok_and(|ip| ip.to_canonical().is_loopback())
    };
    let port = parts.get(2).map_or("", |port| port.as_str());
    Ok(local && (port.is_empty() || port.parse::<u16>().is_ok_and(|port| port > 0)))
}

/// The browser's own AI window settings: the local endpoint, its model and key.
fn smart_window_prefs(data: &Value) -> Outcome<Vec<String>> {
    let input = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
    let mut data = data.clone();
    names::overlay_inputs(&mut data, input)?;
    let mut values = emit::build_exports_map(&data, stack_offset_of(&data));
    if let Some(model) = input("MIOS_AI_GATEWAY_MODEL").or(input("MIOS_AI_MODEL")) {
        values.insert("MIOS_AI_GATEWAY_MODEL".into(), model);
    }
    let set = |name: &str| values.get(name).filter(|v| !v.is_empty()).cloned();
    let key = input("MIOS_AI_KEY")
        .or_else(|| set("MIOS_AI_API_KEY"))
        .or_else(|| set("MIOS_AI_KEY"));
    values.insert("MIOS_AI_KEY".into(), key.unwrap_or_default());
    emit::resolve_cross_references(&mut values);
    let value = |name: &str| -> Outcome<&str> {
        let raw = values.get(name).map_or("", String::as_str);
        if raw.trim().is_empty() && name != "MIOS_AI_KEY" {
            return Err(format!("{name} must be a nonempty string").into());
        }
        if raw.contains("${") || raw.contains(|c: char| c.is_ascii_control()) {
            return Err(
                format!("{name} contains unresolved references or control characters").into(),
            );
        }
        Ok(raw)
    };
    let endpoint = value("MIOS_AI_ENDPOINT")?;
    if !is_local_v1(endpoint)? {
        return Err("Smart Window requires a loopback OpenAI /v1 endpoint".into());
    }
    let gateway = values.get("MIOS_AI_GATEWAY_MODEL");
    let model = value(if gateway.is_some_and(|model| !model.is_empty()) {
        "MIOS_AI_GATEWAY_MODEL"
    } else {
        "MIOS_AI_AGENT_MODEL"
    })?;
    let key = value("MIOS_AI_KEY")?;
    if model != model.trim() || key.contains(char::is_whitespace) {
        return Err("Smart Window model or API key has invalid whitespace".into());
    }
    let endpoint = endpoint.trim_end_matches('/');
    Ok(vec![
        format!("browser.smartwindow.customEndpoint|string|{endpoint}"),
        format!("browser.smartwindow.model|string|{model}"),
        format!("browser.smartwindow.apiKey|string|{key}"),
        "browser.smartwindow.firstrun.modelChoice|string|0".into(),
        // Preset-only features must fail here rather than reach their upstream service.
        "browser.smartwindow.endpoint|string|".into(),
    ])
}

/// Whether the user set up the AI window in this profile; MiOS itself always picks choice 0.
fn own_smart_window(profile: &Path, user_js: &str) -> Outcome<bool> {
    let prefs = match fs::read(profile.join("prefs.js")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let choice = Regex::new(r#""browser\.smartwindow\.firstrun\.modelChoice", "([^"]*)""#)?;
    let prefs = String::from_utf8_lossy(&prefs);
    Ok(choice.captures(&prefs).is_some_and(|found| {
        &found[1] != "0" || !user_js.contains("smartwindow.firstrun.modelChoice")
    }))
}

fn sidebar_url(data: &Value) -> Outcome<String> {
    let mut url = text(need(data, "browser_ai.provider_url")?);
    let names = Regex::new(r"\$\{MIOS_PORTS_([A-Z0-9_]+)\}")?;
    for found in names.captures_iter(&url.clone()) {
        let port = need(data, &format!("ports.{}", found[1].to_lowercase()))?;
        url = url.replace(&found[0], &text(port));
    }
    Ok(url)
}

/// Project the rendered CSS and browser prefs into every Gecko profile, or into one app's profiles as it
/// starts; an AI endpoint the browser cannot use then costs only its AI window, not the theme.
fn apply_web(data: &Value, root: &Path, flatpak: Option<&str>, dry: bool) -> Outcome<Vec<PathBuf>> {
    let mut sheets = Vec::new();
    for (name, source) in [
        ("userContent.css", "mios-web.css"),
        ("userChrome.css", "gecko-userChrome.css"),
    ] {
        let source = root.join("usr/share/mios/theme").join(source);
        let css = read(&source)?.ok_or(format!("{} is missing", source.display()))?;
        sheets.push((name, css));
    }
    need(data, "browser.zen.prefs")?;
    let mut prefs = strings(data, "browser.zen.prefs");
    let mut smart_window = Vec::new();
    if flag(data, "browser_ai.enable") {
        prefs.extend(strings(data, "browser_ai.prefs"));
        prefs.push(format!(
            "browser.ml.chat.provider|string|{}",
            sidebar_url(data)?
        ));
        if flag(data, "browser_ai.smart_window") {
            match smart_window_prefs(data) {
                Ok(prefs) => smart_window = prefs,
                Err(error) if flatpak.is_none() => return Err(error),
                Err(error) => {
                    eprintln!("mios-theme-render: Smart Window not configured: {error}")
                }
            }
        }
    }
    let menu = flag(data, "browser.zen.global_menu");
    for name in ["enabled", "wayland.enabled"] {
        prefs.push(format!("widget.gtk.global-menu.{name}|bool|{menu}"));
    }
    let app = support::at(data, "browser.zen.flatpak").and_then(Value::as_str);
    let mut written = global_menu(app.unwrap_or_default(), menu, dry)?;
    need(data, "browser.zen.profile_roots")?;
    let roots = strings(data, "browser.zen.profile_roots");
    let mine = |root: &&String| flatpak.is_none_or(|app| root.contains(&format!("/{app}/")));
    for profile in gecko_profiles(roots.iter().filter(mine))? {
        for (name, css) in &sheets {
            let path = profile.join("chrome").join(name);
            if !dry {
                if let Some(backup) = write_css(&path, css)? {
                    eprintln!(
                        "mios-theme-render: kept your CSS in {}; previous file saved as {}",
                        path.display(),
                        backup.display()
                    );
                }
            }
            written.push(path);
        }
        let user_js = profile.join("user.js");
        if !dry {
            let current = read(&user_js)?.unwrap_or_default();
            let own = own_smart_window(&profile, &current)?;
            let smart = smart_window.iter().filter(|_| !own);
            let block = user_js_block(prefs.iter().chain(smart))?;
            // The block can carry the API key.
            let mode = (!smart_window.is_empty()).then_some(0o600);
            write_atomic(&user_js, &merge_user_js(&current, &block), mode)?;
        }
        written.push(user_js);
    }
    Ok(written)
}

/// Fail when a file holds a colour literal and is neither registered, exempt nor in the legacy baseline.
fn check_surfaces(root: &Path) -> Outcome<i32> {
    // The checkout's own file, not the installed layers.
    let ssot = root.join("usr/share/mios/mios.toml");
    let ssot = fs::read_to_string(&ssot).map_err(|error| format!("{}: {error}", ssot.display()))?;
    let ssot = Value::Table(ssot.parse()?);
    let mut roots = strings(&ssot, "theme.surface_gate.roots");
    if roots.is_empty() {
        roots = vec!["etc".into(), "usr/share/mios".into()];
    }
    let suffixes = strings(&ssot, "theme.surface_gate.extensions");
    let exempt = strings(&ssot, "theme.surface_gate.exempt_prefixes");
    let mut known = strings(&ssot, "theme.surface_gate.legacy_unregistered");
    let registry = support::at(&ssot, "dotfiles.registry").and_then(Value::as_table);
    for entry in registry.into_iter().flat_map(|table| table.values()) {
        let paths = ["template", "target"].map(|key| entry.get(key).and_then(Value::as_str));
        known.extend(paths.into_iter().flatten().map(str::to_owned));
    }
    let listed = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--"])
        .args(&roots)
        .stderr(Stdio::inherit())
        .output();
    let mut files: Vec<String> = match listed {
        Ok(done) if done.status.success() => String::from_utf8_lossy(&done.stdout)
            .lines()
            .map(str::to_owned)
            .collect(),
        _ => {
            let mut files = Vec::new();
            roots.iter().for_each(|dir| walk(root, dir, &mut files));
            files
        }
    };
    files.sort();
    let literal =
        Regex::new(r"#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?\b|#[0-9a-fA-F]{3}\b|\brgba?\(\s*\d")?;
    let mut bad = 0;
    for file in files {
        if !suffixes.iter().any(|suffix| file.ends_with(suffix))
            || known.contains(&file)
            || exempt.iter().any(|prefix| file.starts_with(prefix))
        {
            continue;
        }
        let Ok(bytes) = fs::read(root.join(&file)) else {
            continue;
        };
        if let Some(found) = literal.find(&String::from_utf8_lossy(&bytes)) {
            bad += 1;
            println!(
                "VIOLATION: {file}: colour literal '{}' in an unregistered theme surface \
                 (register it under [dotfiles.registry.*] and derive it from [colors])",
                found.as_str().escape_debug()
            );
        }
    }
    println!("[mios-theme-render] surface registry: {bad} violation(s)");
    Ok(i32::from(bad > 0))
}

fn walk(root: &Path, relative: &str, files: &mut Vec<String>) {
    for entry in fs::read_dir(root.join(relative))
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = format!("{relative}/{}", entry.file_name().to_string_lossy());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            walk(root, &path, files);
        } else {
            files.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(text: &str) -> Value {
        Value::Table(text.parse().unwrap())
    }

    const THEME: &str = r##"
[desktop.hyprland.config.decoration]
rounding = 28
[appearance]
gtk_theme = "operator-dark"
icon_theme = "Operator-Icons"
[theme.font]
family = "Operator Font"
size = 15.5
weight = "Semi-Bold"
[theme.cursor_linux]
theme = "Operator-Cursor"
size = 32
[colors]
bg = "#123456"
"##;

    #[test]
    fn gtk_files_keep_what_the_user_wrote() {
        let temp = tempfile::tempdir().unwrap();
        let gtk = temp.path().join("gtk-4.0");
        fs::create_dir(&gtk).unwrap();
        fs::write(gtk.join("gtk.css"), "label { x: y; }\r\n").unwrap();
        fs::set_permissions(gtk.join("gtk.css"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(
            gtk.join("settings.ini"),
            "# c\n[Settings]\nGTK-Foo = a:b=c\ncont = 1\n   two\n\n   three\n\ngtk-font-name: old\n[Other]\nk=\n",
        )
        .unwrap();
        let data = data(THEME);
        let roots = [temp.path().to_owned()];
        for _ in 0..2 {
            apply_gtk(
                &data,
                &palette::resolve(&data),
                Path::new("/none"),
                &roots,
                false,
            )
            .unwrap();
        }
        assert_eq!(
            fs::read_to_string(gtk.join("gtk.css")).unwrap(),
            "@import url(\"mios-colors.css\");\nlabel { x: y; }\n"
        );
        assert_eq!(
            fs::metadata(gtk.join("gtk.css")).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::read_to_string(gtk.join("settings.ini")).unwrap(),
            "[Settings]\ngtk-foo = a:b=c\ncont = 1\n\ttwo\n\t\n\tthree\ngtk-font-name = Operator Font 15.5\n\
             gtk-theme-name = operator-dark\ngtk-icon-theme-name = Operator-Icons\n\
             gtk-application-prefer-dark-theme = 1\ngtk-cursor-theme-name = Operator-Cursor\n\
             gtk-cursor-theme-size = 32\ngtk-decoration-layout = :\n\n[Other]\nk = \n\n"
        );
        fs::write(gtk.join("settings.ini"), "[Settings]\na=1\nA=2\n").unwrap();
        let colors = palette::resolve(&data);
        assert!(apply_gtk(&data, &colors, Path::new("/none"), &roots, false).is_err());
        assert_eq!(
            fs::read_to_string(gtk.join("settings.ini")).unwrap(),
            "[Settings]\na=1\nA=2\n"
        );
    }

    #[test]
    fn a_bad_colour_costs_only_itself_and_a_broken_layer_only_that_layer() {
        let temp = tempfile::tempdir().unwrap();
        let put = |path: &str, text: &str| {
            let path = temp.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        assert!(load(temp.path()).is_err());
        put("usr/share/mios/mios.toml", THEME);
        put(
            "etc/mios/mios.toml",
            "[theme.font]\nsize = 9\n[colors]\naccent = \"red\"\n",
        );
        put("etc/mios/mios.d/50-x.toml", "[theme.font\nsize = 1");
        let data = load(temp.path()).unwrap();
        assert_eq!(
            support::at(&data, "theme.font.size"),
            Some(&Value::Integer(9))
        );
        assert_eq!(palette::resolve(&data)["accent"], "red");
        assert_eq!(palette::resolve(&data)["bg"], "#123456");
        put("usr/share/mios/mios.toml", "a = [");
        assert!(load(temp.path()).is_err());
    }

    #[test]
    fn glass_fades_backgrounds_only() {
        let colors = palette::resolve(&data(THEME));
        let css = gtk_css(&colors, true, 0.375, 0).unwrap();
        assert!(css.contains("@define-color window_bg_color rgba(18, 52, 86, 0.375);\n"));
        assert!(css.contains("  --secondary-sidebar-backdrop-color: rgba(18, 52, 86, 0.375);\n"));
        assert!(css.contains("  --window-fg-color: #E7DFD3;\n"));
        assert!(!gtk_css(&colors, false, 1.0, 0).unwrap().contains(":root"));
    }

    #[test]
    fn bad_fonts_and_radii_are_refused() {
        let font = |edit: &dyn Fn(&str) -> String| qt_font(&data(&edit(THEME)), true);
        assert_eq!(
            font(&|t| t.into()).unwrap(),
            "\"Operator Font,15.5,-1,5,63,0,0,0,1,0\""
        );
        for (from, to) in [
            ("Operator Font", "bad,name"),
            ("15.5", "0"),
            ("15.5", "true"),
            ("15.5", "nan"),
            ("Semi-Bold", "invented"),
        ] {
            assert!(font(&|t| t.replace(from, to)).is_err(), "{to}");
        }
        for bad in ["-1", "true", "2.5"] {
            assert!(radius(&data(&THEME.replace("28", bad))).is_err(), "{bad}");
        }
        assert!(config_dirs(Some("../outside/target")).is_err());
    }

    #[test]
    fn terminals_get_the_whole_palette() {
        let payload = osc_payload(&palette::resolve(&data(THEME)));
        assert!(payload.starts_with(
            "\x1b]10;#E7DFD3\x1b\\\x1b]11;#123456\x1b\\\x1b]12;#F35C15\x1b\\\x1b]4;0;#282262\x1b\\\x1b]4;1;#DC271B\x1b\\"
        ));
        assert!(payload.ends_with("\x1b]4;15;#FFFFFF\x1b\\"));
    }

    #[test]
    fn user_css_survives_every_state_of_the_file() {
        let block = |css: &str| format!("{CSS_BEGIN}\n{css}\n{CSS_END}\n");
        let mios = "/* AI-hint: MiOS browser chrome for Zen/Firefox */\nnew";
        let ours = block(mios);
        for (current, wanted, backup) in [
            (" \n".to_owned(), ours.clone(), false),
            (format!("{mios}\n"), ours.clone(), false),
            (format!("{mios} edited"), ours.clone(), true),
            ("@x;\n\n".into(), format!("@x;\n\n{ours}"), true),
            (
                format!("a\n{}z\n", block("old")),
                format!("a\n{ours}z\n"),
                false,
            ),
            (format!("a\n{CSS_BEGIN}\nlost"), format!("a\n{ours}"), true),
        ] {
            assert_eq!(merge_css(&current, mios), (wanted, backup), "{current}");
        }
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("userChrome.css");
        fs::write(&path, "mine").unwrap();
        let first = write_css(&path, mios).unwrap().unwrap();
        fs::write(&path, "mine 2").unwrap();
        let second = write_css(&path, mios).unwrap().unwrap();
        assert_eq!(fs::read_to_string(first).unwrap(), "mine");
        assert_eq!(fs::read_to_string(second).unwrap(), "mine 2");
        assert_eq!(write_css(&path, mios).unwrap(), None);
        fs::write(&path, b"\xff\xfe").unwrap();
        assert_eq!(write_css(&path, mios).unwrap(), None);
        assert_eq!(fs::read(&path).unwrap(), b"\xff\xfe");
    }

    #[test]
    fn user_js_block_is_replaced_in_place_of_the_old_one() {
        let prefs = ["a|bool|True", "b|int| 07", "c|string|q\"|é"].map(str::to_owned);
        let block = user_js_block(prefs.iter()).unwrap();
        let lines =
            "user_pref(\"a\", true);\nuser_pref(\"b\", 7);\nuser_pref(\"c\", \"q\\\"|\\u00e9\");\n";
        assert_eq!(block, format!("{USERJS_BEGIN}\n{lines}{USERJS_END}\n"));
        let old = format!("x\n{USERJS_BEGIN}\nold\n{USERJS_END}\ny\n\n");
        assert_eq!(merge_user_js(&old, &block), format!("x\ny\n{block}"));
        assert_eq!(merge_user_js("", &block), block);
        assert!(user_js_block(["a|int|x".to_owned()].iter()).is_err());
    }

    #[test]
    fn only_a_loopback_v1_endpoint_is_accepted() {
        for good in [
            "http://localhost:8700/v1",
            "https://127.0.0.2/v1//",
            "http://[::1]:19001/v1/",
        ] {
            assert!(is_local_v1(good).unwrap(), "{good}");
        }
        for bad in [
            "https://example.invalid/v1",
            "http://10.0.0.1/v1",
            "http://[127.0.0.1]/v1",
            "http://127.0.0.1:0/v1",
            "http://localhost:99999/v1",
            "http://user@localhost/v1",
            "http://localhost@example.invalid/v1",
            "http://localhost/v1?key=x",
            "http://localhost/chat/completions",
            "http://localhost/v1\n",
        ] {
            assert!(!is_local_v1(bad).unwrap(), "{bad}");
        }
    }

    #[test]
    fn an_ai_window_the_user_set_up_is_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        assert!(!own_smart_window(temp.path(), "").unwrap());
        let ours = "smartwindow.firstrun.modelChoice";
        for (choice, user_js, own) in [("1", ours, true), ("0", "", true), ("0", ours, false)] {
            let pref = format!("user_pref(\"browser.{ours}\", \"{choice}\");\n");
            fs::write(temp.path().join("prefs.js"), pref).unwrap();
            assert_eq!(own_smart_window(temp.path(), user_js).unwrap(), own);
        }
    }

    #[test]
    fn unregistered_colours_fail_the_gate() {
        let temp = tempfile::tempdir().unwrap();
        let put = |path: &str, text: &str| {
            let path = temp.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        put(
            "usr/share/mios/mios.toml",
            "[theme.surface_gate]\nextensions=[\".conf\"]\nexempt_prefixes=[\"etc/x/\"]\n[dotfiles.registry.a]\ntarget=\"etc/a.conf\"\n",
        );
        put("etc/a.conf", "#abcdef");
        put("etc/x/b.conf", "#abcdef");
        put("etc/c.conf", "issue = #12");
        assert_eq!(check_surfaces(temp.path()).unwrap(), 0);
        put("etc/d.conf", "rgba( 1, 2, 3)");
        assert_eq!(check_surfaces(temp.path()).unwrap(), 1);
    }
}
