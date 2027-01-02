// AI-hint: Installs the custom-CSS and theme extensions into VS Code and code-server homes, seeds their settings, and bakes, verifies or removes the terminal stylesheet, web fonts and pixel patches in code-server's workbench.
// AI-related: usr/libexec/mios/mios-vscode-custom-css, usr/share/mios/themes/code-server-terminal.css
use crate::support::{at, config, Json};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    fmt::Display,
    fs, io,
    io::Write,
    ops::Range,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub const TOOLS: &[crate::Tool] = &[(PROGRAM, main)];

const PROGRAM: &str = "mios-vscode-custom-css";
const CSS_FILE: &str = "/usr/share/mios/themes/code-server-terminal.css";
const CSS_EXTENSION: &str = "/usr/share/mios/extensions/be5invis.vscode-custom-css";
const THEME_EXTENSION: &str = "/usr/share/mios/extensions/mios-theme-mobile";
const VSIX: &str = "/usr/share/mios/extensions/vscode-custom-css-7.5.1.vsix";
/// The packaged terminal font by weight: a browser cannot see fonts installed on the server.
const FACES: [(&str, u16); 2] = [
    (
        "/usr/share/fonts/geist-nerd/GeistMonoNerdFontMono-Regular.otf",
        400,
    ),
    (
        "/usr/share/fonts/geist-nerd/GeistMonoNerdFontMono-Bold.otf",
        700,
    ),
];
/// The versioned static route of the workbench's own directory, which its `font-src 'self'` allows.
const FONT_URL: &str = "{{WORKBENCH_WEB_BASE_URL}}/out/vs/code/browser/workbench/";

/// Below each home, one per line.
const HOME_EXTENSION_DIRS: &str = "\
.vscode/extensions
.vscode-server/extensions
.vscode-server-insiders/extensions
.vscode-remote/extensions
.vscode-remote-insiders/extensions
.local/share/code-server/extensions";
// Used only when they exist: code-server never reads an invented one, and creating it needs root.
const GLOBAL_EXTENSION_DIRS: &str =
    "/usr/lib/code-server/extensions /usr/share/code-server/extensions";
const HOME_SETTINGS: &str = "\
.vscode-remote/data/Machine/settings.json
.vscode-remote/data/User/settings.json
.vscode-remote-insiders/data/Machine/settings.json
.vscode-remote-insiders/data/User/settings.json
.vscode-server/data/Machine/settings.json
.vscode-server/data/User/settings.json
.vscode-server-insiders/data/Machine/settings.json
.vscode-server-insiders/data/User/settings.json
.config/Code/User/settings.json
.config/Code - Insiders/User/settings.json
.local/share/code-server/User/settings.json";
const WORKBENCH_ROOTS: &str = "/usr/lib/code-server /usr/share/code-server \
    /opt/visual-studio-code /usr/share/code /usr/share/code-insiders";
/// Below each root; a root with none of these is searched, except in the skipped directories.
const WORKBENCH_PATHS: &str = "\
lib/vscode/out/vs/code/browser/workbench/workbench.html
out/vs/code/browser/workbench/workbench.html
out/vs/code/electron-sandbox/workbench/workbench.html
resources/app/out/vs/code/electron-sandbox/workbench/workbench.html
resources/app/out/vs/code/browser/workbench/workbench.html";
const SKIPPED_DIRS: &str = "node_modules .git test tests docs documentation cache .cache";

const IMPORTS: &str = "vscode_custom_css.imports";
const THEME: &str = "workbench.colorTheme";
const COLORS: &str = "workbench.colorCustomizations";
const ENVIRONMENT: &str = "containers.environment";
/// The socket an earlier release wrote; login DOCKER_HOST now resolves the active user's socket.
const RETIRED_SOCKET: &str = "unix:///run/user/1000/podman/podman.sock";
/// Seeded into settings files; the imports list is merged with the file's own.
const DEFAULT_SETTINGS: &str = r#"{
    "containers.containerCommand": "podman",
    "dev.containers.dockerPath": "podman",
    "dev.containers.dockerComposePath": "podman-compose",
    "workbench.colorTheme": "MiOS-Dev",
    "vscode_custom_css.imports": [],
    "terminal.integrated.lineHeight": 1.0,
    "terminal.integrated.letterSpacing": 0,
    "terminal.integrated.shellIntegration.decorationsEnabled": "never",
    "terminal.integrated.shellIntegration.enabled": false,
    "terminal.integrated.tabs.enabled": false,
    "terminal.integrated.tabs.showActiveTerminal": "never",
    "terminal.integrated.tabs.showActions": "never",
    "terminal.integrated.tabs.hideCondition": "never",
    "terminal.integrated.cursorBlinking": "never",
    "terminal.integrated.cursorStyle": "line",
    "terminal.integrated.cursorWidth": 1,
    "terminal.integrated.gpuAcceleration": "on",
    "terminal.integrated.smoothScrolling": false,
    "terminal.integrated.customGlyphs": true,
    "terminal.integrated.rescaleOverlappingGlyphs": true,
    "terminal.integrated.minimumContrastRatio": 1,
    "terminal.integrated.defaultLocation": "view",
    "workbench.panel.opensMaximized": "always",
    "terminal.integrated.fontSize": 14,
    "window.density.layout": "compact",
    "workbench.layoutControl.enabled": false,
    "editor.glyphMargin": false,
    "editor.minimap.enabled": false
}"#;
/// Frameless defaults, added only where the file names no colour of its own.
const FRAMELESS_COLORS: &str = "window.border window.activeBorder window.inactiveBorder \
    titleBar.border editorGroup.border editorGroupHeader.tabsBorder editorGroupHeader.noTabsBorder \
    tab.border tab.activeBorder tab.unfocusedActiveBorder sideBar.border \
    sideBarSectionHeader.border activityBar.border activityBar.activeBorder statusBar.border \
    statusBar.debuggingBorder statusBar.noFolderBorder panel.border panel.dropBorder \
    panelTitle.border panelTitle.activeBorder panelTitle.inactiveBorder panelSection.border \
    panelSectionHeader.border panelSectionHeader.background terminal.border terminal.separator \
    terminal.tab.activeBorder terminalOverviewRuler.border terminalStickyScroll.border \
    terminalStickyScrollHover.border terminalStickyScroll.background panelStickyScroll.background \
    panelStickyScroll.border terminal.findMatchBorder terminal.findMatchHighlightBorder \
    sash.hoverBorder focusBorder contrastBorder contrastActiveBorder scrollbarSlider.background \
    scrollbarSlider.hoverBackground scrollbarSlider.activeBackground scrollbar.shadow";

const BLOCK_START: &str = "<!-- !! VSCODE-CUSTOM-CSS-START !! -->";
const BLOCK_END: &str = "<!-- !! VSCODE-CUSTOM-CSS-END !! -->";
const BLOCK: &str = r"(?:<!-- !! VSCODE-CUSTOM-CSS-SESSION-ID [0-9a-fA-F-]+ !! -->\n)?<!-- !! VSCODE-CUSTOM-CSS-START !! -->[\s\S]*?<!-- !! VSCODE-CUSTOM-CSS-END !! -->\n?";
const CONTENT_POLICY: &str = r#"<meta\s+http-equiv="Content-Security-Policy"[\s\S]*?/>"#;
const SCROLLBAR: &str = r#"get scrollbarWidth\(\)\{return this\._configurationService\.getValue\("workbench\.experimental\.modernUI"\)===!0\?([0-9]+):14\}"#;
const PERIMETER: &str = concat!(
    r"var ([\w$]+)=4,([\w$]+)=0,([\w$]+)=([0-9]+),[\w$]+=0;",
    r"function [\w$]+\(s\)\{return s\.isModernUICompact\(\)\?([\w$]+):([\w$]+)\}",
    r"function [\w$]+\(s\)\{return s\.isModernUICompact\(\)\?([\w$]+):([\w$]+)\}"
);

/// Every command with the options it takes; the parser reads this too.
const COMMANDS: &str = "\
install [--all] [--extensions-dir DIR] [--settings-file FILE] [--dry-run] [--verbose]
patch [--target HTML] [--css FILE] [--scrollbar-px N] [--perimeter-px N] [--dry-run] [--verbose]
verify [--target HTML] [--css FILE] [--scrollbar-px N] [--perimeter-px N] [--dry-run] [--verbose]
unpatch [--target HTML] [--dry-run] [--verbose]
status [--verbose]";
const HELP: &str = "
install  copy the extensions and seed the settings of every detected home, or of the paths given
patch    bake the stylesheet and the two bundle patches into code-server's workbench
verify   exit 1 when the baked workbench differs from the stylesheet or the pixel values
unpatch  take the bake back out
status   show the sources, extension directories, settings files and workbenches found

--target defaults to every detected workbench.html, --css to the installed stylesheet, and the
pixel values to [theme.edge].code_server_scrollbar_px and code_server_perimeter_px.";

/// Exit status and what to tell the operator.
type Failure = (i32, String);

/// A closed stdout must not stop a bake between its two files, so write errors are ignored.
fn say(line: impl Display) {
    let _ = writeln!(io::stdout(), "{line}");
}

fn log(line: impl Display) {
    say(format_args!("[{PROGRAM}] {line}"));
}

fn at_path<T, E: Display>(path: &Path, result: Result<T, E>) -> Result<T, Failure> {
    result.map_err(|e| (1, format!("{}: {e}", path.display())))
}

fn regex(pattern: &str) -> Result<Regex, Failure> {
    Regex::new(pattern).map_err(|e| (1, e.to_string()))
}

struct Args {
    command: &'static str,
    given: Vec<(&'static str, String)>,
}

impl Args {
    fn has(&self, flag: &str) -> bool {
        self.value(flag).is_some()
    }
    fn value(&self, flag: &str) -> Option<&str> {
        let row = self.given.iter().rev().find(|row| row.0 == flag);
        row.map(|row| row.1.as_str())
    }
    /// The one path a flag names, else what `detected` finds.
    fn paths(&self, flag: &str, detected: impl FnOnce() -> Vec<PathBuf>) -> Vec<PathBuf> {
        let named = self.value(flag).filter(|path| !path.is_empty());
        named.map_or_else(detected, |path| vec![absolute(path)])
    }
}

/// Ok(None) when help is asked for.
fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let asks_help = |arg: &str| arg == "-h" || (arg.len() > 2 && "--help".starts_with(arg));
    let name = args.first().ok_or("a command is required")?;
    if asks_help(name) {
        return Ok(None);
    }
    let (command, options) = COMMANDS
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|row| row.0 == name)
        .ok_or_else(|| format!("invalid choice: '{name}'"))?;
    // "--css FILE" or "--all"
    let options = options.split(['[', ']']).filter(|o| o.starts_with("--"));
    let options: Vec<_> = options
        .map(|o| o.split_once(' ').unwrap_or((o, "")))
        .collect();
    let mut given = Vec::new();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        if asks_help(arg) {
            return Ok(None);
        }
        let (typed, joined) = match arg.split_once('=') {
            Some((typed, value)) => (typed, Some(value)),
            None => (arg.as_str(), None),
        };
        let typed = if typed == "-v" { "--verbose" } else { typed };
        let mut matches = options
            .iter()
            .filter(|o| typed.len() > 2 && o.0.starts_with(typed));
        let (Some(&(flag, value_name)), None) = (matches.next(), matches.next()) else {
            return Err(format!("unrecognized or ambiguous argument: {arg}"));
        };
        let value = match (value_name, joined) {
            ("", None) => String::new(),
            ("", Some(_)) => return Err(format!("{flag} takes no value")),
            (_, Some(value)) => value.into(),
            // A dash starts another option, unless it is the sign of a number.
            _ => rest
                .next()
                .filter(|v| !v.starts_with('-') || v.parse::<f64>().is_ok())
                .ok_or_else(|| format!("{flag}: expected one argument"))?
                .clone(),
        };
        let value = match value_name {
            "N" => pixels(&value).map_err(|why| format!("{flag}: {why}"))?,
            _ => value,
        };
        given.push((flag, value));
    }
    Ok(Some(Args { command, given }))
}

fn pixels(text: &str) -> Result<String, String> {
    match text.trim().parse::<i64>() {
        Err(_) => Err(format!("not a whole pixel count: '{text}'")),
        Ok(n) if n < 0 => Err(format!("negative pixel count: {n}")),
        Ok(n) => Ok(n.to_string()),
    }
}

/// The pixel value a flag gave, else `[theme.edge].<key>`.
fn edge_pixels(args: &Args, flag: &str, key: &str) -> Result<String, Failure> {
    if let Some(value) = args.value(flag) {
        return Ok(value.into());
    }
    let dotted = format!("theme.edge.{key}");
    let found = match config() {
        Ok(merged) => at(&merged, &dotted).cloned(),
        // A broken or unreadable layer costs only its own values, not the bake.
        Err(why) => {
            log(format_args!("WARNING: skipping a config layer: {why}"));
            let layers = mios_resolver::layers::resolve_layer_paths(None);
            let layers = layers.iter().rev();
            layers
                .filter_map(|path| mios_resolver::layers::merge_layer_files(&[path]).ok())
                .find_map(|layer| {
                    at(&layer, &dotted)
                        .filter(|v| v.as_str() != Some(""))
                        .cloned()
                })
        }
    };
    let text = match found {
        Some(toml::Value::String(text)) => text,
        Some(value) => value.to_string(),
        None => "unset".into(),
    };
    pixels(&text).map_err(|why| (2, format!("[theme.edge].{key}: {why}")))
}

fn absolute(path: &str) -> PathBuf {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.into());
    full.components().collect()
}

fn pristine(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".mios-orig");
    name.into()
}

fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    paths.dedup();
    paths
}

/// A shipped file: the installed path, else the same path in the checkout we stand in.
fn shipped(path: &str) -> Option<PathBuf> {
    let checkout = std::env::current_dir().unwrap_or_default();
    [path.into(), checkout.join(path.trim_start_matches('/'))]
        .into_iter()
        .find(|p| p.exists())
}

/// Where an extension from the sources goes in `dir`.
fn installed(dir: &Path, extension: &str) -> PathBuf {
    dir.join(extension.rsplit('/').next().unwrap_or(extension))
}

fn homes() -> Result<Vec<PathBuf>, Failure> {
    let variable = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let mut found: Vec<PathBuf> = ["/root", "/etc/skel", "/var/lib/mios/agents"]
        .map(PathBuf::from)
        .into();
    found.extend(variable("HOME").map(|home| absolute(&home)));
    for base in ["/home", "/var/home"].map(Path::new) {
        if base.is_dir() {
            for entry in at_path(base, fs::read_dir(base))? {
                found.push(at_path(base, entry)?.path());
            }
        }
    }
    let workspace = variable("MIOS_ROOT").map(PathBuf::from);
    let workspace = workspace.unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    found.push(workspace.join(".dotfiles"));
    found.retain(|path| path.is_dir());
    Ok(sorted(found))
}

/// Each home's `patterns` that exist (as `present` judges) or whose parent directory does.
fn in_homes(homes: &[PathBuf], patterns: &str, present: fn(&Path) -> bool) -> Vec<PathBuf> {
    let all = homes
        .iter()
        .flat_map(|home| patterns.lines().map(move |pattern| home.join(pattern)));
    all.filter(|path| present(path) || path.parent().is_some_and(Path::is_dir))
        .collect()
}

fn extension_dirs(homes: &[PathBuf], global: &str) -> Vec<PathBuf> {
    let mut dirs = in_homes(homes, HOME_EXTENSION_DIRS, Path::is_dir);
    let global = global.split(' ').map(PathBuf::from);
    dirs.extend(global.filter(|dir| dir.is_dir()));
    sorted(dirs)
}

fn settings_files(homes: &[PathBuf]) -> Vec<PathBuf> {
    sorted(in_homes(homes, HOME_SETTINGS, Path::is_file))
}

fn workbenches() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in WORKBENCH_ROOTS.split_whitespace().map(Path::new) {
        let before = found.len();
        let known = WORKBENCH_PATHS.lines().map(|path| root.join(path));
        found.extend(known.filter(|path| path.is_file()));
        if found.len() == before {
            search(root, &mut found);
        }
    }
    sorted(found)
}

fn search(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if !SKIPPED_DIRS.split(' ').any(|skipped| skipped == name) {
                search(&path, found);
            }
        } else if name.starts_with("workbench") && name.ends_with(".html") && path.is_file() {
            found.push(path);
        }
    }
}

/// Copy a file or a tree with its modes and times, following links.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::metadata(from)?;
    if meta.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        fs::copy(from, to)?;
    }
    let times = fs::FileTimes::new().set_accessed(meta.accessed()?);
    fs::File::open(to)?.set_times(times.set_modified(meta.modified()?))?;
    fs::set_permissions(to, meta.permissions())
}

fn replace_tree(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target.parent().unwrap_or(target))?;
    if target.is_symlink() && target.exists() {
        fs::remove_file(target)?;
    } else if target.is_dir() {
        fs::remove_dir_all(target)?;
    }
    copy(source, target)
}

fn install(dirs: &[PathBuf], files: &[PathBuf], dry_run: bool, verbose: bool) -> i32 {
    let mut failed = false;
    let mut report = |done: Result<(), String>, path: &Path, good: &str, bad: &str| match done {
        Ok(()) => log(format_args!("  {good} {}", path.display())),
        Err(e) => {
            log(format_args!("  {bad} {}: {e}", path.display()));
            failed = true;
        }
    };
    let sources = [CSS_EXTENSION, THEME_EXTENSION].map(shipped);
    let found = sources.iter().any(Option::is_some);
    for dir in dirs {
        for source in sources.iter().flatten() {
            let target = installed(dir, &source.to_string_lossy());
            if verbose {
                log(format_args!(
                    "Installing extension to: {}",
                    target.display()
                ));
            }
            if !dry_run {
                let done = replace_tree(source, &target).map_err(|e| e.to_string());
                report(done, &target, "Installed", "Failed installing to");
            }
        }
    }
    if !found {
        log("ERROR: No extension source directories found.");
    }
    for file in files {
        if verbose {
            log(format_args!("Configuring settings in: {}", file.display()));
        }
        if !dry_run {
            let done = configure(file);
            report(
                done,
                file,
                "Updated settings in",
                "Failed writing settings to",
            );
        }
    }
    i32::from(failed || !found)
}

fn set(rows: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.into(), value)),
    }
}

fn merge_settings(rows: &mut Vec<(String, Json)>) -> Result<(), String> {
    if let Some((_, Json::Dict(environment))) = rows.iter_mut().find(|row| row.0 == ENVIRONMENT) {
        environment.retain(|row| row.0 != "DOCKER_HOST" || row.1.as_str() != Some(RETIRED_SOCKET));
        if environment.is_empty() {
            rows.retain(|row| row.0 != ENVIRONMENT);
        }
    }
    let Json::Dict(defaults) = Json::parse(DEFAULT_SETTINGS).map_err(|e| e.to_string())? else {
        return Err("the default settings are not an object".into());
    };
    let own = |key| rows.iter().find(|r| r.0 == key).map(|r| r.1.clone());
    let (imports, colors) = (own(IMPORTS), own(COLORS));
    for (key, value) in defaults {
        set(rows, &key, value);
    }
    let mut imports = match imports {
        Some(Json::List(imports)) => imports,
        _ => Vec::new(),
    };
    let stylesheet = Json::Str(format!("file://{CSS_FILE}"));
    if !imports.contains(&stylesheet) {
        imports.push(stylesheet);
    }
    set(rows, IMPORTS, Json::List(imports));
    let mut colors = match colors {
        Some(Json::Dict(colors)) => colors,
        _ => Vec::new(),
    };
    for name in FRAMELESS_COLORS.split_whitespace() {
        let color = match name {
            "panelSectionHeader.background"
            | "terminalStickyScroll.background"
            | "panelStickyScroll.background" => "#000000",
            _ => "#00000000",
        };
        if !colors.iter().any(|row| row.0 == name) {
            set(&mut colors, name, Json::Str(color.into()));
        }
    }
    set(rows, COLORS, Json::Dict(colors));
    Ok(())
}

fn configure(file: &Path) -> Result<(), String> {
    let mut settings = Json::Dict(Vec::new());
    if file.is_file() {
        let text = fs::read_to_string(file);
        // Valid JSON that Json cannot hold (a lone surrogate, 1e999) must not cost the operator the file.
        let valid = |text: &String| serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok();
        let valid = text.as_ref().is_ok_and(valid);
        let parsed = text.map_err(Into::into).and_then(|text| match text.trim() {
            "" => Ok(settings.clone()),
            text => Json::parse_exact(text),
        });
        match parsed {
            Ok(parsed) => settings = parsed,
            Err(e) if valid => return Err(format!("{e}, left as it is")),
            Err(e) => log(format_args!(
                "  Warning: failed reading JSON from {} ({e}), overwriting.",
                file.display()
            )),
        }
    }
    let Json::Dict(rows) = &mut settings else {
        return Err("not a JSON object, left as it is".into());
    };
    merge_settings(rows)?;
    let parent = file.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(parent)
        .and_then(|()| fs::write(file, settings.pretty(4, false, true) + "\n"))
        .map_err(|e| e.to_string())
}

/// Text with every line ending as `\n`, so a bake and its verify compare the same bytes.
fn read(path: &Path) -> Result<String, Failure> {
    let text = at_path(path, fs::read_to_string(path))?;
    Ok(if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    })
}

/// Replace a file in one rename, keeping its mode unless one is given.
fn write_atomic(path: &Path, data: &[u8], mode: Option<u32>) -> Result<(), Failure> {
    let replace = || {
        let dir = path.parent().unwrap_or(Path::new("/"));
        let mut file = tempfile::Builder::new().prefix(".mios-").tempfile_in(dir)?;
        file.write_all(data)?;
        let mode = match mode {
            Some(mode) => fs::Permissions::from_mode(mode),
            None => fs::metadata(path)?.permissions(),
        };
        fs::set_permissions(file.path(), mode)?;
        file.persist(path).map(drop).map_err(|e| e.error)
    };
    at_path(path, replace())
}

struct Font {
    name: String,
    weight: u16,
    data: Vec<u8>,
}

impl Font {
    /// Whether these bytes are already beside the page, as a file of their own.
    fn is_beside(&self, html: &Path) -> bool {
        let path = html.with_file_name(&self.name);
        fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && fs::read(&path).is_ok_and(|data| data == self.data)
    }
}

/// Each face under a name that changes with its bytes, so a browser may cache it for good.
fn fonts(faces: &[(&str, u16)]) -> Result<Vec<Font>, Failure> {
    let load = |&(source, weight): &(&str, u16)| {
        let path = Path::new(source);
        if !path.is_file() {
            return Err((2, format!("terminal webfont missing: {source}")));
        }
        let data = at_path(path, fs::read(path))?;
        let name = format!(
            "mios-geist-mono-nerd-{weight}-{:x}.otf",
            Sha256::digest(&data)
        );
        Ok(Font { name, weight, data })
    };
    faces.iter().map(load).collect()
}

fn block(css: &str, perimeter: &str, fonts: &[Font]) -> String {
    let (mut preload, mut faces) = (String::new(), String::new());
    for Font { name, weight, .. } in fonts {
        preload += &format!(
            "<link rel=\"preload\" href=\"{FONT_URL}{name}\" as=\"font\" type=\"font/otf\" crossorigin>\n"
        );
        // The last face comes first.
        faces = format!(
            "@font-face{{font-family:'GeistMono Nerd Font Mono';src:url('{FONT_URL}{name}') \
             format('opentype');font-weight:{weight};font-style:normal;font-display:block;}}\n{faces}"
        );
    }
    format!(
        "{BLOCK_START}\n{preload}<style id=\"mios-custom-terminal-css\">\n\
         .monaco-workbench .xterm,.monaco-workbench .xterm-rows,.monaco-workbench .terminal-wrapper\
         {{font-family:'GeistMono Nerd Font Mono',monospace !important;}}\n{faces}{css}\n</style>\n\
         <style id=\"mios-edge-perimeter\">.monaco-workbench.floating-panels.modern-ui-compact\
         {{--modern-ui-floating-card-outer-margin:{perimeter}px}}</style>\n{BLOCK_END}\n"
    )
}

/// Where the bundle holds its scrollbar width and its compact panel margin.
fn constants(js: &str) -> Result<[Vec<Range<usize>>; 2], Failure> {
    let (scrollbar, perimeter) = (regex(SCROLLBAR)?, regex(PERIMETER)?);
    let scrollbar = scrollbar.captures_iter(js).filter_map(|c| c.get(1));
    // Both functions must choose between the constants just declared.
    let perimeter = perimeter
        .captures_iter(js)
        .filter(|c| c[5] == c[2] && c[6] == c[1] && c[7] == c[3] && c[8] == c[1])
        .filter_map(|c| c.get(4));
    Ok([
        scrollbar.map(|m| m.range()).collect(),
        perimeter.map(|m| m.range()).collect(),
    ])
}

/// Every anchor is checked before anything is written.
fn bake(
    html: &Path,
    css: &Path,
    wanted: &[String; 2],
    faces: &[(&str, u16)],
    dry_run: bool,
) -> Result<(), Failure> {
    let missing = |path: &Path, anchor: &str| {
        let why = format!("anchor not found: {}: {anchor}", path.display());
        Err((2, why))
    };
    if !html.is_file() {
        return missing(html, "</head> (no such file)");
    }
    if !css.is_file() {
        return Err((2, format!("stylesheet not found: {}", css.display())));
    }
    let page = read(html)?;
    let page = regex(BLOCK)?.replace_all(&page, "");
    let page = regex(CONTENT_POLICY)?.replace_all(&page, "");
    if page.matches("</head>").count() != 1 {
        return missing(html, "</head>");
    }
    let bundle = html.with_file_name("workbench.js");
    if !bundle.is_file() {
        return missing(&bundle, "get scrollbarWidth (no such file)");
    }
    let pristine = pristine(&bundle);
    let baked_before = pristine.is_file();
    let mut js = read(if baked_before { &pristine } else { &bundle })?;
    let anchors = [
        ("get scrollbarWidth", "10"),
        ("COMPACT_FLOATING_PANEL_OUTER_MARGIN", "4"),
    ];
    let mut edits = Vec::new();
    for ((mut places, (anchor, upstream)), value) in
        constants(&js)?.into_iter().zip(anchors).zip(wanted)
    {
        places.retain(|place| &js[place.clone()] == upstream);
        let [place] = &places[..] else {
            return missing(&bundle, anchor);
        };
        edits.push((place.clone(), value));
    }
    edits.sort_by_key(|(place, _)| std::cmp::Reverse(place.start));
    for (place, value) in edits {
        js.replace_range(place, value);
    }
    let fonts = fonts(faces)?;
    let head = block(&read(css)?, &wanted[1], &fonts) + "</head>";
    let page = page.replace("</head>", &head);
    let (html_name, js_name) = (html.display(), bundle.display());
    if dry_run {
        log(format_args!("Would bake {html_name} and {js_name}"));
        return Ok(());
    }
    for font in fonts.iter().filter(|font| !font.is_beside(html)) {
        write_atomic(&html.with_file_name(&font.name), &font.data, Some(0o644))?;
    }
    if !baked_before {
        at_path(&pristine, copy(&bundle, &pristine))?;
    }
    write_atomic(&bundle, js.as_bytes(), None)?;
    write_atomic(html, page.as_bytes(), None)?;
    let [scrollbar, perimeter] = wanted;
    log(format_args!(
        "Baked {html_name} (scrollbar {scrollbar}px, perimeter {perimeter}px)"
    ));
    Ok(())
}

/// What differs between the baked tree and the stylesheet and pixel values.
fn differences(
    html: &Path,
    css: &Path,
    wanted: &[String; 2],
    faces: &[(&str, u16)],
) -> Result<Vec<String>, Failure> {
    let text = |path: &Path| path.is_file().then(|| read(path)).transpose();
    let mut found = Vec::new();
    let page = text(html)?.unwrap_or_default();
    let pattern = regex(BLOCK)?;
    let blocks: Vec<_> = pattern.find_iter(&page).map(|m| m.as_str()).collect();
    let css_text = text(css)?;
    let fonts = fonts(faces)?;
    let same = match css_text {
        Some(css) => blocks == [block(&css, &wanted[1], &fonts)],
        None => false,
    };
    if !same {
        found.push(format!(
            "code-server workbench.html: injected block differs from {}",
            css.display()
        ));
    }
    for font in fonts.iter().filter(|font| !font.is_beside(html)) {
        let name = &font.name;
        found.push(format!(
            "code-server static font missing or differs: {name}"
        ));
    }
    let js = text(&html.with_file_name("workbench.js"))?.unwrap_or_default();
    let names = [
        "scrollbarWidth ModernUI",
        "COMPACT_FLOATING_PANEL_OUTER_MARGIN",
    ];
    for ((places, name), want) in constants(&js)?.iter().zip(names).zip(wanted) {
        let got = match &places[..] {
            [] => "missing",
            [place] => &js[place.clone()],
            _ => "ambiguous",
        };
        if got != want {
            found.push(format!(
                "code-server workbench.js: {name}={got} want {want}"
            ));
        }
    }
    Ok(found)
}

fn unpatch(html: &Path, dry_run: bool) -> Result<(), Failure> {
    // A missing page is refused before its bundle is touched.
    if !html.is_file() {
        return Err((1, format!("{}: no such file", html.display())));
    }
    for path in [html.to_owned(), html.with_file_name("workbench.js")] {
        let pristine = pristine(&path);
        if pristine.is_file() {
            if !dry_run {
                at_path(&path, fs::rename(&pristine, &path))?;
            }
            let (path, pristine) = (path.display(), pristine.display());
            log(format_args!("Restored {path} from {pristine}"));
        }
    }
    let (page, pattern) = (read(html)?, regex(BLOCK)?);
    if pattern.is_match(&page) {
        if !dry_run {
            write_atomic(html, pattern.replace_all(&page, "").as_bytes(), None)?;
        }
        log(format_args!("Cleaned patch block from: {}", html.display()));
    }
    Ok(())
}

fn status() -> Result<i32, Failure> {
    let homes = homes()?;
    let pick = |yes: bool, a: &'static str, b: &'static str| if yes { a } else { b };
    log("Status:");
    for (label, path) in [
        ("CSS Source", CSS_FILE),
        ("Extension Dir", CSS_EXTENSION),
        ("Theme Dir", THEME_EXTENSION),
        ("VSIX Package", VSIX),
    ] {
        let state = pick(shipped(path).is_some(), "exists", "missing");
        say(format_args!("  {label}: {path} ({state})"));
    }
    say("\n  Extensions directories detected:");
    for dir in extension_dirs(&homes, GLOBAL_EXTENSION_DIRS) {
        let [css, theme] = [CSS_EXTENSION, THEME_EXTENSION]
            .map(|name| pick(installed(&dir, name).is_dir(), "INSTALLED", "missing"));
        let dir = dir.display();
        say(format_args!("    - {dir}: [CSS: {css}, Theme: {theme}]"));
    }
    say("\n  Settings files detected:");
    for file in settings_files(&homes) {
        let settings = fs::read_to_string(&file).ok();
        let settings = settings.and_then(|text| Json::parse(&text).ok());
        let settings = settings.filter(|s| matches!(s, Json::Dict(_)));
        let get = |key| settings.as_ref().and_then(|s| s.get(key));
        let theme = match get(THEME) {
            Some(Json::Str(name)) => name.clone(),
            Some(other) => other.dumps(false, false),
            None => pick(settings.is_some(), "none", "default").into(),
        };
        let state = pick(get(IMPORTS).is_some(), "CONFIGURED", "not configured");
        let file = file.display();
        say(format_args!("    - {file}: {state} (theme: {theme})"));
    }
    say("\n  Workbench HTML candidates:");
    for file in workbenches() {
        let page = at_path(&file, fs::read(&file))?;
        let baked = String::from_utf8_lossy(&page).contains(BLOCK_START);
        let state = pick(baked, "PATCHED", "unpatched");
        say(format_args!("    - {}: {state}", file.display()));
    }
    Ok(0)
}

fn run(args: &Args) -> Result<i32, Failure> {
    let (dry_run, verbose) = (args.has("--dry-run"), args.has("--verbose"));
    if args.command == "status" {
        return status();
    }
    if args.command == "install" {
        let homes = homes()?;
        let dirs = args.paths("--extensions-dir", || {
            extension_dirs(&homes, GLOBAL_EXTENSION_DIRS)
        });
        let files = args.paths("--settings-file", || settings_files(&homes));
        return Ok(install(&dirs, &files, dry_run, verbose));
    }
    let targets = args.paths("--target", workbenches);
    if args.command == "unpatch" {
        if targets.is_empty() {
            log("No workbench.html files found to unpatch.");
        }
        let mut status = 0;
        for html in &targets {
            if let Err((_, why)) = unpatch(html, dry_run) {
                log(format_args!("Failed unpatching workbench {why}"));
                status = 1;
            }
        }
        return Ok(status);
    }
    workbench(args, &targets, &FACES)
}

/// Patch or verify every target.
fn workbench(args: &Args, targets: &[PathBuf], faces: &[(&str, u16)]) -> Result<i32, Failure> {
    if targets.is_empty() {
        let why = "no code-server workbench.html to bake (empty target list)";
        return Err((2, why.into()));
    }
    let css = Path::new(args.value("--css").unwrap_or(CSS_FILE));
    let wanted = [
        edge_pixels(args, "--scrollbar-px", "code_server_scrollbar_px")?,
        edge_pixels(args, "--perimeter-px", "code_server_perimeter_px")?,
    ];
    let mut violations = Vec::new();
    for html in targets {
        if args.command == "patch" {
            bake(html, css, &wanted, faces, args.has("--dry-run"))?;
        } else {
            violations.extend(differences(html, css, &wanted, faces)?);
        }
    }
    for violation in &violations {
        log(format_args!("VIOLATION: {violation}"));
    }
    Ok(i32::from(!violations.is_empty()))
}

fn main(args: &[String]) -> i32 {
    let usage = || format!("usage: {PROGRAM} COMMAND [OPTIONS]\n\n{COMMANDS}");
    match parse(args) {
        Ok(Some(args)) => run(&args).unwrap_or_else(|(status, why)| {
            log(format_args!("ERROR: {why}"));
            status
        }),
        Ok(None) => {
            say(format_args!("{}\n{HELP}", usage()));
            0
        }
        Err(why) => {
            eprintln!("{}\n{PROGRAM}: error: {why}", usage());
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "<head>\n<meta http-equiv=\"Content-Security-Policy\" content=\"x\"/>\n<title>W</title></head>\n";
    const BUNDLE: &str = r#"var L0e=4,fGn=0,vGn=4,Wre=0;function Hre(s){return s.isModernUICompact()?fGn:L0e}function P0e(s){return s.isModernUICompact()?vGn:L0e}class X{get scrollbarWidth(){return this._configurationService.getValue("workbench.experimental.modernUI")===!0?10:14}}"#;

    #[test]
    fn bakes_seeds_and_finds_files_in_a_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let put = |path: &Path, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let get = |path: &Path| fs::read_to_string(path).unwrap();
        let pair = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        let [html, js, css] =
            ["workbench.html", "workbench.js", "t.css"].map(|name| root.join(name));
        put(&css, "a{}\r\n");
        // Names and markup as the Python wrote them for these bytes.
        let files = ["400", "700"].map(|weight| root.join(format!("face-{weight}")));
        let sources = files.each_ref().map(|path| path.to_str().unwrap());
        let faces = [(sources[0], 400), (sources[1], 700)];
        let names = [
            "mios-geist-mono-nerd-400-c5f1237d8b75e057cea3e42d916a8a935f28f4b47f834f7cb68d28e036b46801.otf",
            "mios-geist-mono-nerd-700-4ab5bd0a586c2bcfebcd20d195ab6d7eb601809cae5bd8a16b5e3771131522a8.otf",
        ];
        put(&files[0], "OTTO400");
        // The bake leaves the terminal's own stylesheet alone.
        let xterm = root.join("xterm.css");
        put(&xterm, ".xterm{padding:4px}");

        let (scrollbar, perimeter) = ("get scrollbarWidth", "COMPACT_FLOATING_PANEL_OUTER_MARGIN");
        let (page, bundle) = (PAGE.to_owned(), BUNDLE.to_owned());
        for (page, bundle, file, anchor) in [
            (&page, BUNDLE.replace("10:14", "10:15"), &js, scrollbar),
            (&page, BUNDLE.repeat(2), &js, scrollbar),
            (&page, BUNDLE.replace("vGn=4", "vGn=6"), &js, perimeter),
            (&page, BUNDLE.replace("?vGn", "?other"), &js, perimeter),
            (
                &page.replace("</head>", ""),
                bundle.clone(),
                &html,
                "</head>",
            ),
            (&page.repeat(2), bundle.clone(), &html, "</head>"),
        ] {
            put(&html, page);
            put(&js, &bundle);
            let refused = bake(&html, &css, &pair("0", "0"), &faces, false).unwrap_err();
            let why = format!("anchor not found: {}: {anchor}", file.display());
            assert_eq!(refused, (2, why), "{page}{bundle}");
            assert_eq!((&get(&html), get(&js)), (page, bundle));
            assert_eq!(fs::read_dir(root).unwrap().count(), 5, "{anchor}");
        }

        put(&html, PAGE);
        for (file, text, why) in [
            (
                &js,
                BUNDLE,
                "anchor not found: {}: get scrollbarWidth (no such file)",
            ),
            (&css, "a{}\r\n", "stylesheet not found: {}"),
        ] {
            fs::remove_file(file).unwrap();
            let refused = bake(&html, &css, &pair("0", "0"), &faces, false).unwrap_err();
            assert_eq!(refused, (2, why.replace("{}", &file.display().to_string())));
            assert_eq!((get(&html), file.exists()), (page.clone(), false));
            put(file, text);
        }
        let missing = Err((2, format!("terminal webfont missing: {}", sources[1])));
        assert_eq!(
            bake(&html, &css, &pair("0", "0"), &faces, false),
            missing.clone()
        );
        assert_eq!(
            differences(&html, &css, &pair("0", "0"), &faces).map(drop),
            missing
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 5);
        put(&files[1], "OTTO700");
        let stale = format!(
            "code-server workbench.html: injected block differs from {}",
            css.display()
        );
        let unbaked = differences(&html, &css, &pair("0", "0"), &faces).unwrap();
        assert_eq!(unbaked.len(), 5, "{unbaked:?}");
        assert_eq!(
            [&unbaked[0], &unbaked[3], &unbaked[4]],
            [
                &stale,
                "code-server workbench.js: scrollbarWidth ModernUI=10 want 0",
                "code-server workbench.js: COMPACT_FLOATING_PANEL_OUTER_MARGIN=4 want 0",
            ]
        );
        fs::set_permissions(&js, fs::Permissions::from_mode(0o604)).unwrap();
        for (scroll, edge) in [("9", "9"), ("3", "12")] {
            bake(&html, &css, &pair(scroll, edge), &faces, false).unwrap();
        }
        let baked = BUNDLE.replace("vGn=4", "vGn=12").replace("10:14", "3:14");
        assert_eq!(get(&js), baked);
        let mode = fs::metadata(&js).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o604);
        let url = "{{WORKBENCH_WEB_BASE_URL}}/out/vs/code/browser/workbench/";
        let preload = names.map(|name| {
            format!(
                r#"<link rel="preload" href="{url}{name}" as="font" type="font/otf" crossorigin>"#
            )
        });
        let face = [(names[1], 700), (names[0], 400)].map(|(name, weight)| {
            format!("@font-face{{font-family:'GeistMono Nerd Font Mono';src:url('{url}{name}') format('opentype');font-weight:{weight};font-style:normal;font-display:block;}}")
        });
        let want = [
            "<head>\n\n<title>W</title><!-- !! VSCODE-CUSTOM-CSS-START !! -->",
            &preload.join("\n"),
            r#"<style id="mios-custom-terminal-css">"#,
            ".monaco-workbench .xterm,.monaco-workbench .xterm-rows,.monaco-workbench .terminal-wrapper{font-family:'GeistMono Nerd Font Mono',monospace !important;}",
            &face.join("\n"),
            "a{}\n\n</style>",
            r#"<style id="mios-edge-perimeter">.monaco-workbench.floating-panels.modern-ui-compact{--modern-ui-floating-card-outer-margin:12px}</style>"#,
            "<!-- !! VSCODE-CUSTOM-CSS-END !! -->\n</head>\n",
        ];
        assert_eq!(get(&html), want.join("\n"));
        let staged = names.map(|name| root.join(name));
        let font = format!("code-server static font missing or differs: {}", names[1]);
        let width = "code-server workbench.js: scrollbarWidth ModernUI=3 want 5".to_owned();
        type Damage<'a> = &'a dyn Fn(&Path);
        let rows: [(&str, Damage, Vec<String>); 6] = [
            ("3", &|_| (), vec![]),
            ("5", &|_| (), vec![width]),
            (
                "3",
                &|_| put(&html, &get(&html).replace("a{}", "b{}")),
                vec![stale.clone()],
            ),
            (
                "3",
                &|path| fs::remove_file(path).unwrap(),
                vec![font.clone()],
            ),
            ("3", &|path| put(path, "OTTO"), vec![font.clone()]),
            (
                "3",
                &|path| {
                    fs::remove_file(path).unwrap();
                    std::os::unix::fs::symlink(&files[1], path).unwrap();
                },
                vec![font],
            ),
        ];
        for (index, (scroll, damage, want)) in rows.into_iter().enumerate() {
            damage(&staged[1]);
            let check = |scroll| differences(&html, &css, &pair(scroll, "12"), &faces).unwrap();
            assert_eq!(check(scroll), want, "row {index}");
            bake(&html, &css, &pair("3", "12"), &faces, false).unwrap();
            assert_eq!(check("3"), [""; 0], "row {index}");
            let kept = fs::symlink_metadata(&staged[1]).unwrap();
            assert!(kept.is_file(), "row {index}");
            assert_eq!(kept.permissions().mode() & 0o777, 0o644, "row {index}");
            assert_eq!(get(&files[1]), "OTTO700", "row {index}");
        }
        let status = |command: &str, perimeter: &str| {
            let [html, css] = [&html, &css].map(|path| path.to_str().unwrap());
            let line = [command, "--target", html, "--css", css, "--scrollbar-px=3"];
            let line = line.into_iter().map(String::from);
            let line: Vec<_> = line
                .chain([format!("--perimeter-px={perimeter}")])
                .collect();
            let args = parse(&line).unwrap().unwrap();
            workbench(&args, std::slice::from_ref(&PathBuf::from(html)), &faces).unwrap()
        };
        assert_eq!(status("verify", "12"), 0);
        assert_eq!(status("verify", "7"), 1);
        let margin = "code-server workbench.js: COMPACT_FLOATING_PANEL_OUTER_MARGIN=12 want 7";
        assert_eq!(
            differences(&html, &css, &pair("3", "7"), &faces).unwrap(),
            [&stale, margin]
        );
        // A changed stylesheet replaces the block, and a second bake changes nothing.
        put(&css, "a{}\n/* changed */\n");
        assert_eq!(status("verify", "12"), 1);
        assert_eq!(status("patch", "12"), 0);
        let once = (get(&html), get(&js));
        assert_eq!(status("patch", "12"), 0);
        assert_eq!((get(&html), get(&js)), once);
        assert!(once.0.contains("/* changed */") && once.0.matches(BLOCK_START).count() == 1);
        let undo = |path: &Path, flag: &str| {
            let line = ["unpatch", "--target", path.to_str().unwrap(), flag];
            run(&parse(&line.map(String::from)).unwrap().unwrap())
        };
        assert_eq!(undo(&root.join("gone.html"), "--verbose"), Ok(1));
        assert_eq!(undo(&html, "--dry-run"), Ok(0));
        assert_eq!((get(&html), get(&js)), once);
        assert_eq!(undo(&html, "--verbose"), Ok(0));
        assert_eq!(get(&js), BUNDLE);
        assert_eq!(get(&html), "<head>\n\n<title>W</title></head>\n");
        assert_eq!(get(&xterm), ".xterm{padding:4px}");

        let file = root.join("User/settings.json");
        configure(&file).unwrap();
        let seeded = get(&file);
        assert!(seeded.contains("\n    \"terminal.integrated.lineHeight\": 1.0,\n"));
        let own = format!(
            r##"{{"n":"é","{ENVIRONMENT}":{{"DOCKER_HOST":"{RETIRED_SOCKET}","K":"v"}},"{IMPORTS}":["x"],"{COLORS}":{{"tab.border":"#fff"}}}}"##
        );
        put(&file, &own);
        configure(&file).unwrap();
        let text = get(&file);
        assert!(text.starts_with("{\n    \"n\": \"\\u00e9\",\n") && text.ends_with("}\n"));
        let merged = Json::parse(&text).unwrap();
        let at = |key| merged.get(key).unwrap().dumps(false, true);
        assert_eq!(at(ENVIRONMENT), r#"{"K": "v"}"#);
        assert_eq!(at(IMPORTS), format!(r#"["x", "file://{CSS_FILE}"]"#));
        assert!(at(COLORS).starts_with(r##"{"tab.border": "#fff", "window.border": "#00000000""##));
        // Only the socket an earlier release wrote goes; an endpoint the operator chose stays.
        for (socket, kept) in [
            (RETIRED_SOCKET, false),
            ("ssh://operator@engine/run/podman.sock", true),
            ("unix:///run/user/2000/podman/podman.sock", true),
        ] {
            put(
                &file,
                &format!(r#"{{"{ENVIRONMENT}":{{"DOCKER_HOST":"{socket}"}}}}"#),
            );
            configure(&file).unwrap();
            let merged = Json::parse(&get(&file)).unwrap();
            let environment = merged.get(ENVIRONMENT).map(|e| e.dumps(false, true));
            let want = kept.then(|| format!(r#"{{"DOCKER_HOST": "{socket}"}}"#));
            assert_eq!(environment, want);
        }
        for (text, kept) in [
            ("[1]", true),
            (r#"{"a":"\ud800"}"#, true),
            ("// a\n{}", false),
        ] {
            put(&file, text);
            assert_eq!(configure(&file).is_err(), kept, "{text}");
            assert_eq!(get(&file), if kept { text } else { &seeded }, "{text}");
        }

        let home = root.join("home");
        fs::create_dir_all(home.join(".vscode")).unwrap();
        put(&home.join("app/workbench-dev.html"), "");
        put(&home.join("app/node_modules/x/workbench.html"), "");
        let homes = std::slice::from_ref(&home);
        assert_eq!(
            in_homes(homes, HOME_EXTENSION_DIRS, Path::is_dir),
            [home.join(".vscode/extensions")]
        );
        let mut found = Vec::new();
        search(&home, &mut found);
        assert_eq!(found, [home.join("app/workbench-dev.html")]);
    }

    #[test]
    fn the_command_line_is_checked_before_anything_runs() {
        let read = |line: &str| parse(&line.split(' ').map(String::from).collect::<Vec<_>>());
        let args = read("patch --scroll 4 --perimeter-px=0 -v")
            .unwrap()
            .unwrap();
        assert_eq!(args.value("--scrollbar-px"), Some("4"));
        assert_eq!(args.value("--perimeter-px"), Some("0"));
        assert!(args.has("--verbose") && !args.has("--dry-run"));
        for (line, why) in [
            ("verify -h", None),
            (
                "patch --scrollbar-px -1",
                Some("--scrollbar-px: negative pixel count: -1"),
            ),
            (
                "patch --target --css",
                Some("--target: expected one argument"),
            ),
            (
                "status --all",
                Some("unrecognized or ambiguous argument: --all"),
            ),
            ("bogus", Some("invalid choice: 'bogus'")),
        ] {
            let parsed = read(line);
            assert!(!matches!(parsed, Ok(Some(_))), "{line}");
            assert_eq!(parsed.err().as_deref(), why, "{line}");
        }
    }

    #[test]
    fn nothing_to_bake_is_an_error() {
        for command in ["patch", "verify"] {
            let line = [command, "--scrollbar-px=0", "--perimeter-px=0"].map(String::from);
            let args = parse(&line).unwrap().unwrap();
            assert_eq!(workbench(&args, &[], &FACES).unwrap_err().0, 2);
        }
    }

    #[test]
    fn a_global_extensions_dir_counts_only_when_it_exists() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_owned();
        fs::create_dir_all(home.join(".local/share/code-server")).unwrap();
        let user = home.join(".local/share/code-server/extensions");
        let global = home.join("app/extensions");
        let dirs = || extension_dirs(std::slice::from_ref(&home), global.to_str().unwrap());
        assert_eq!(dirs(), std::slice::from_ref(&user));
        fs::create_dir_all(&global).unwrap();
        assert_eq!(dirs(), [user.clone(), global.clone()]);
    }
}
