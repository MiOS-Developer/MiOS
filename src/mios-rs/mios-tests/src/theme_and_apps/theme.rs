// AI-hint: Tests of the theme: palettes, terminal insets, GTK and Qt files, the theme bridge, the Zen browser profile and the app menu.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-runtime/src/port/mios_theme_render.rs, src/mios-rs/mios-runtime/src/port/mios_dotfiles_render.rs, usr/libexec/mios/mios-sync-theme, usr/share/mios/mios.toml
use super::needs;
use crate::support::*;
use regex::Regex;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::{collections::HashSet, fs, sync::OnceLock};

const SETTINGS: &str = "usr/share/mios/mios.toml";
const EDGES: &str = "code-server-terminal gtk4-edge windows-terminal fastfetch";
const EDGE_CSS: &str = "usr/share/mios/themes/code-server-terminal.css";

const VENDOR: &str = r##"
colors = { bg = "#123456", fg = "#ABCDEF", accent = "#654321" }
desktop.hyprland.config.decoration.rounding = 28
appearance = { gtk_theme = "operator-dark", icon_theme = "Operator-Icons" }
theme.font = { family = "Operator Font", size = 14, weight = "normal" }
theme.cursor_linux = { theme = "Operator-Cursor", size = 32 }
theme.acrylic = false
theme.opacity = 100
"##;
const GLASS: &str = "acrylic = true\ntheme.opacity = 50";
/// One surface `s`, rendered from the file `t`.
const ONE: &str = r##"
colors.accent = "#101010"
theme = { opacity = 100, acrylic = false }
dotfiles.registry.s = { template = "t", target = "out/s" }
"##;

const PADDING: &str = "@MIOS:edge.left_px@ @MIOS:edge.top_px@ @MIOS:edge.right_px@ @MIOS:edge.bottom_px@ @MIOS:edge.scrollbar_display@";

/// Gives a program the settings layers above the vendor's, and the HOME, of `own`.
fn layered(run: Run, own: &Path) -> Run {
    run.env("MIOS_HOST_TOML", own.join("host.toml"))
        .env("MIOS_HOST_TOML_D", own.join("host.d"))
        .env("MIOS_USER_TOML", own.join("user.toml"))
        .env("MIOS_USER_TOML_D", own.join("user.d"))
        .env("HOME", own.join("home"))
        .env("XDG_CONFIG_HOME", own.join("home/.config"))
        .env("MIOS_THEME_ROOT", own)
}
/// A theme tool that writes in `own` and reads all its settings there.
fn themed(tool: &str, own: &Path) -> Run {
    layered(miosd(tool), own).env("MIOS_TOML_ROOT", own)
}
/// The dotfiles renderer in `root`, with its command and surfaces in one line.
fn dotfiles(root: &Path, line: &str) -> Run {
    themed("mios-dotfiles-render", root).args(line.split(' '))
}
/// The dotfiles renderer as an installed program in `dir`.
fn engine(dir: &Path) -> PathBuf {
    let miosd = repo().join("tools/lib/miosd.sh");
    let script = format!("#!/bin/sh\nexec {miosd:?} mios-dotfiles-render \"$@\"\n");
    stand_in(dir, "mios-dotfiles-render", &script)
}
fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap()
}
/// The shipped theme sources and settings, in a tree a case may change.
fn theme_tree() -> tempfile::TempDir {
    static TEXT: OnceLock<String> = OnceLock::new();
    // Only the tables a theme tool reads: the whole file takes over a second to parse each time.
    let settings = TEXT.get_or_init(|| {
        let mut all = settings().clone();
        let read = "ai appearance browser browser_ai colors desktop dotfiles ports theme";
        all.retain(|name, _| read.split(' ').any(|one| one == name));
        all.to_string()
    });
    let dir = tree(&files("^usr/share/mios/theme/"));
    write(&dir.path().join(SETTINGS), settings);
    dir
}
fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
/// Fails unless each line of `wanted` is in `whole`.
fn has_lines(whole: &str, wanted: &str) -> Check {
    has(whole, &wanted.lines().collect::<Vec<_>>())
}
/// `text` with the first `from`, which must be there, changed.
fn swap(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "no {from:?}");
    text.replacen(from, to, 1)
}
/// mios-theme-render on [`VENDOR`] with one change, writing below `own`/out.
fn toolkit(own: &Path, surface: &str, from: &str, to: &str) -> Run {
    write(&own.join(SETTINGS), &swap(VENDOR, from, to));
    let out = own.join("out");
    themed("mios-theme-render", own).args([surface, "--config-root", out.to_str().unwrap()])
}
/// Each Text element that would render markup in an app's own strings.
fn markup_texts(qml: &str) -> Vec<&str> {
    let element = Regex::new(r"\bText\s*\{(?:[^{}]|\{[^{}]*\})*\}").unwrap();
    let mut found: Vec<_> = element.find_iter(qml).map(|one| one.as_str()).collect();
    let starts = Regex::new(r"\bText\s*\{").unwrap().find_iter(qml).count();
    assert_eq!(found.len(), starts, "an element this pattern cannot read");
    found.retain(|one| !one.contains("textFormat: Text.PlainText"));
    found
}

/// Compact tabs on the left, the AI chat over the right edge, glass kept.
const LAYOUT: &str = r#"user_pref("zen.view.compact.enable-at-startup", true);
user_pref("zen.tabs.vertical.right-side", false);
user_pref("sidebar.position_start", false);
user_pref("browser.ml.chat.sidebar", true);
user_pref("sidebar.visibility", "hide-on-close");
user_pref("mios.zen.ai-sidebar.autohide", true);
user_pref("toolkit.legacyUserProfileCustomizations.stylesheets", true);
user_pref("browser.tabs.allow_transparent_browser", true);
user_pref("zen.widget.linux.transparency", true);"#;
const USER_CSS: &str = "/* operator rule */\n#urlbar { font-size: 15px !important; }\n";
const USER_JS: &str = "user_pref(\"browser.startup.page\", 3);\n";
const BEGIN: &str = "/* BEGIN MiOS managed theme (mios-theme-render --web): edits inside this block are replaced */\n";
const END: &str = "\n/* END MiOS managed theme */\n";
const NO_AI: &str = "browser_ai.enable = false\n";
const SMART: &str = r#"
browser_ai = { enable = true, smart_window = true }
ai.endpoint = "http://localhost:${MIOS_PORTS_AGENT_PIPE}/v1"
ai.agent_model = "MiOS AI"
ai.api_key = "offline-fixture-private"
ports.categories.zz-fixture.pinned = { agent_pipe = 18640, open_webui = 18200 }
"#;

const WINDOW: &str = r#"user_pref("browser.smartwindow.customEndpoint", "http://localhost:18640/v1");
user_pref("browser.smartwindow.model", "MiOS AI");
user_pref("browser.smartwindow.apiKey", "offline-fixture-private");
user_pref("browser.smartwindow.firstrun.modelChoice", "0");
user_pref("browser.smartwindow.endpoint", "");
user_pref("browser.ml.chat.provider", "http://localhost:18200");"#;
const OWN_WINDOW: &str = r#"user_pref("browser.smartwindow.customEndpoint", "http://[::1]:19001/v1");
user_pref("browser.smartwindow.model", "custom-local-agent");
user_pref("browser.smartwindow.apiKey", "fixture-\"quoted\"|key");"#;

/// A throwaway Zen profile with a person's own files, and the web style sheets rendered for it.
struct Zen(tempfile::TempDir);
impl Zen {
    fn new() -> Result<Zen, Box<dyn std::error::Error>> {
        let zen = Zen(theme_tree());
        let profiles = "[Profile0]\nName=t\nIsRelative=1\nPath=a.Default (release)\n";
        write(&zen.at("zen/profiles.ini"), profiles);
        write(&zen.profile("chrome/userChrome.css"), USER_CSS);
        write(&zen.profile("user.js"), USER_JS);
        stand_in(&zen.at("bin"), "flatpak", "#!/bin/sh\n");
        zen.sheets("")?;
        Ok(zen)
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn profile(&self, path: &str) -> PathBuf {
        self.at("zen/a.Default (release)").join(path)
    }
    /// A tool that writes in this tree with the shipped settings and this host layer.
    fn tool(&self, name: &str, host: &str) -> Run {
        write(&self.at("host.toml"), host);
        themed(name, self.0.path()).path_first(&self.at("bin"))
    }
    fn sheet(&self, surface: &str) -> PathBuf {
        let target = setting(&["dotfiles", "registry", surface, "target"]);
        self.at(target.as_str().unwrap())
    }
    fn sheets(&self, host: &str) -> Check {
        let run = self.tool("mios-dotfiles-render", host);
        run.args(["render", "web", "gecko-chrome"]).ok()?;
        Ok(())
    }
    fn web(&self, host: &str) -> Run {
        let host = format!("browser.zen.profile_roots = [{:?}]\n{host}", self.at("zen"));
        self.tool("mios-theme-render", &host).args(["--web"])
    }
    /// The rows of [`LAYOUT`] that the profile does not have.
    fn misplaced(&self) -> Vec<&'static str> {
        let user_js = read(self.profile("user.js"));
        let rows = LAYOUT.lines();
        rows.filter(|row| !user_js.contains(row)).collect()
    }
    fn untouched(&self) {
        assert_eq!(read(self.profile("user.js")), USER_JS);
        assert_eq!(read(self.profile("chrome/userChrome.css")), USER_CSS);
    }
}

pub const CASES: &[Case] = &[
    ("a named palette replaces the colours", || {
        let colors = setting(&["colors"]).as_table().unwrap();
        let palettes = setting(&["theme", "palettes"]).as_table().unwrap();
        let default = setting(&["theme", "palette_name"]).as_str().unwrap();
        assert!(!palettes.is_empty() && !palettes.contains_key(default));
        let own = tempfile::tempdir()?;
        let background = |name: &str, bg: &toml::Value| {
            let chosen = format!("theme.palette_name = {name:?}");
            write(&own.path().join("user.toml"), &chosen);
            let run = layered(native("mios-resolver"), own.path());
            let out = run.args(["--root", ".", "--emit", "shell"]).ok()?;
            let bg = bg.as_str().unwrap();
            has(&out, &[&format!("export MIOS_COLOR_BG='{bg}'")])
        };
        background("no-such-palette", &colors["bg"])?;
        for (name, palette) in palettes {
            let palette = palette.as_table().unwrap();
            let slots = palette.iter().filter(|(k, _)| k.starts_with("ansi_"));
            let slots: HashSet<_> = slots.map(|(_, v)| v.as_str()).collect();
            assert_eq!(slots.len(), 16, "{name}");
            for (key, value) in palette.iter().filter(|(k, _)| *k != "label") {
                let (known, used) = match value.as_table() {
                    Some(variant) => (true, variant.values().collect()),
                    None => (colors.contains_key(key), vec![value]),
                };
                let swatches = used.iter().all(|v| slots.contains(&v.as_str()));
                assert!(known && swatches, "{name}.{key}: {value}");
            }
            background(name, palette.get("bg").unwrap_or(&colors["bg"]))?;
        }
        Ok(())
    }),
    ("a host drop-in outranks a vendor's", || {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        write(&root.join(SETTINGS), ONE);
        write(&root.join("t"), "@MIOS:accent@");
        engine(&root.join("usr/libexec/mios"));
        for (fragment, accent) in [
            ("none", "#101010"),
            ("usr/lib/mios/mios.d/99-accent.toml", "#AB12CD"),
            ("host.d/00-accent.toml", "#34EF56"),
        ] {
            write(&root.join(fragment), &format!("colors.accent = {accent:?}"));
            // On its own the renderer takes the vendor files of MIOS_THEME_ROOT, never this machine's.
            let bare = layered(miosd("mios-dotfiles-render"), root).args(["render", "s"]);
            let handed_on = themed("mios-theme-render", root).args(["render", "s"]);
            for run in [dotfiles(root, "render s"), bare, handed_on] {
                write(&root.join("out/s"), "");
                run.ok()?;
                assert_eq!(read(root.join("out/s")), accent, "{fragment}");
            }
        }
        Ok(())
    }),
    ("mios-gen sync renders the surfaces of its own tree", || {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let step = "[generation.sync]\nunit_projections = []\n[[generation.sync.steps]]\nid = \"s\"\n\
                    calls = [{ tool = \"miosd\", args = [\"run\", \"mios-dotfiles-render\", \"render\"] }]\n";
        write(&root.join(SETTINGS), &(ONE.to_owned() + step));
        write(&root.join("t"), "@MIOS:accent@");
        write(&root.join("out/s"), "#old");
        run("git").dir(root).args(["init", "-q"]).ok()?;
        let miosd = native_path("miosd")?;
        let path = format!("{}:/usr/bin:/bin", miosd.parent().unwrap().display());
        let sync = native("mios-gen").args(["sync", "--root"]).args([root]);
        sync.env("PATH", path).ok()?;
        assert_eq!(read(root.join("out/s")), "#101010");
        Ok(())
    }),
    ("terminal padding has one grammar", || {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        write(&root.join(SETTINGS), ONE);
        write(&root.join("t"), PADDING);
        let render = |padding: &str, scrollbar: &str, want: &str| -> Check {
            let _ = fs::remove_dir_all(root.join("out"));
            let theme = format!("theme = {{ {padding} scrollbar_state = {scrollbar:?} }}");
            write(&root.join("user.toml"), &theme);
            let done = dotfiles(root, "render s").done()?;
            if want.starts_with('[') {
                let wrote = root.join("out/s").exists();
                assert_eq!((done.code, wrote), (2, false), "{theme}");
                return has(&done.err, &[want]);
            }
            assert_eq!(done.code, 0, "{theme}: {}", done.err);
            assert_eq!(read(root.join("out/s")), want, "{theme}");
            Ok(())
        };
        let table = text("usr/share/mios/theme/fixtures/edge/padding-cases.tsv").lines();
        let rows = table.filter_map(|row| row.split_once('\t').filter(|_| !row.starts_with('#')));
        let rows: Vec<_> = rows.collect();
        assert!(rows.len() >= 10, "the table lost its rows");
        for (given, want) in rows {
            let given = given.replace("<empty>", "").replace("<LF>", "\n");
            let refusal =
                format!("[theme].padding: '{given}' is not a non-negative integer WT padding");
            let sides = want.replace('\t', " ") + " none";
            let want = if want == "ERR" { &refusal } else { &sides };
            render(&format!("padding = {given:?},"), "hidden", want)?;
        }
        render("padding = 1.5,", "hidden", "[theme].padding: '1.5'")?;
        render("padding = true,", "hidden", "[theme].padding: '")?;
        render("", "hidden", "[theme].padding: ''")?;
        render("padding = '0',", "off", "[theme].scrollbar_state: 'off'")?;
        render("padding = '0',", "always", "0 0 0 0 block")
    }),
    ("terminals follow the shipped or own padding", || {
        let (dir, other) = (theme_tree(), theme_tree());
        let (root, other) = (dir.path(), other.path());
        let all = format!("render {EDGES} btop oh-my-posh");
        let utc = dotfiles(root, &all).env("TZ", "UTC").env("LC_ALL", "C");
        utc.ok()?;
        dotfiles(other, &all).env("TZ", "Pacific/Honolulu").ok()?;
        dotfiles(root, &format!("check {EDGES}")).ok()?;

        #[rustfmt::skip]
        let rows = [
            (EDGE_CSS, "padding-left: 0px !important;\nright: 0px !important;\ndisplay: none !important;",
                "padding-left: 3px !important;\npadding-top: 1px !important;\nmargin-left: calc(-1 * 3px) !important;\n\
                 right: 3px !important;\ndisplay: block !important;"),
            ("etc/skel/.config/gtk-4.0/mios-edge.css", "vte-terminal.padded { padding: 0px 0px 0px 0px; margin: 0; }",
                "vte-terminal.padded { padding: 1px 3px 1px 3px; margin: 0; }"),
            ("usr/share/mios/fastfetch/config.jsonc", r#""padding": { "top": 1, "right": 0, "left": 0 }"#, r#""padding": { "top": 1, "right": 0, "left": 4 }"#),
            ("etc/btop/themes/mios.theme", "", ""),
            ("usr/share/mios/oh-my-posh/mios.omp.json", "", ""),
            ("usr/share/mios/theme/fixtures/windows-terminal-settings.expected.json", "\"padding\": \"0\"\n\"scrollbarState\": \"hidden\"", "\"padding\": \"3, 1, 3, 1\"\n\"scrollbarState\": \"visible\""),
        ];
        for (file, shipped, _) in rows {
            has_lines(&read(root.join(file)), shipped)?;
            assert_eq!(read(root.join(file)), read(other.join(file)), "{file}");
        }
        let user =
            "padding = '3, 1, 3, 1'\nscrollbar_state = 'visible'\nfastfetch.logo_padding_left = 4";
        write(&other.join("user.toml"), &format!("[theme]\n{user}\n"));
        dotfiles(other, &format!("render {EDGES}")).ok()?;
        for (file, shipped, changed) in rows {
            has_lines(text(file), shipped)?;
            has_lines(&read(other.join(file)), changed)?;
        }
        // Rules this wide once moved the whole workbench, not only its terminal.
        lacks(text(EDGE_CSS), &[".monaco-scrollable-element > .scrollbar"])?;
        assert!(!Regex::new(r"\.part\.panel\s*\{")?.is_match(text(EDGE_CSS)));
        let [ours, theirs] = [0, 20].map(|px| format!("padding-left: {px}px !important;"));
        let edited = swap(&read(root.join(EDGE_CSS)), &ours, &theirs);
        write(&root.join(EDGE_CSS), &edited);
        let check = dotfiles(root, "check code-server-terminal");
        let said = check.refused(&format!("{EDGE_CSS} drifted from SSOT projection"))?;
        has_lines(&said, &format!("committed='{theirs}' projected='{ours}'"))
    }),
    ("a template with its own inset is refused", || {
        let dir = theme_tree();
        let root = dir.path();
        #[rustfmt::skip]
        let plants = [
            ("code-server-terminal.css", "padding-left: @MIOS:edge.left_px@px !important;", "padding-left: 20px !important;",
                "edge-literal code-server-terminal: xterm_padding_left: 20px !important"),
            ("code-server-terminal.css", ".split-view-view {\n    padding: @MIOS:theme.edge.code_server_chrome_px@px",
                ".split-view-view {\n    padding: 20px", "edge-literal code-server-terminal: terminal_chrome: padding: 20px"),
            ("code-server-terminal.css", ".xterm .xterm-scrollable-element > .scrollbar {",
                ".minimap { left: @MIOS:edge.left_px@px; }\n.xterm .xterm-scrollable-element > .scrollbar,\n.monaco-scrollable-element > .scrollbar {",
                "edge-scope code-server-terminal: terminal_chrome: .monaco-scrollable-element > .scrollbar"),
            ("code-server-terminal.css", "", "", "edge-scope code-server-terminal: terminal_chrome: .minimap"),
            ("gtk4-edge.css", "margin: 0;", "margin: 1px;", "edge-literal gtk4-edge: vte_margin: 1px"),
            ("windows-terminal-settings.json", "\"scrollbarState\": \"@MIOS:edge.scrollbar_state@\"", "\"scrollbarState\": \"visible\"",
                "edge-literal windows-terminal: scrollbarState: visible"),
            ("windows-terminal-settings.json", ",\n      \"padding\": \"@MIOS:edge.padding@\"", "",
                "edge-literal windows-terminal: padding: <absent>"),
            ("fastfetch-config.jsonc", "\"left\": @MIOS:theme.fastfetch.logo_padding_left@", "\"left\": 2",
                "edge-literal fastfetch: logo_padding_left: 2"),
        ];
        let check = || dotfiles(root, &format!("check {EDGES}"));
        lacks(&check().done()?.err, &["edge-literal", "edge-scope"])?;
        for (file, from, to, _) in plants {
            let file = root.join(format!("usr/share/mios/theme/templates/{file}.tmpl"));
            write(&file, &swap(&read(&file), from, to));
        }
        let said = check().refused("edge-literal")?;
        has(&said, &plants.map(|plant| plant.3))?;
        write(&root.join("user.toml"), "theme.edge.enforce = false");
        dotfiles(root, "render gtk4-edge").ok()?;
        dotfiles(root, "check gtk4-edge").ok().map(drop)
    }),
    ("the Settings page has every inset", || {
        needs(&["node"])?;
        let edge = setting(&["theme", "edge"]).as_table().unwrap();
        let edge = edge.iter().filter(|(_, v)| !v.is_table() && !v.is_array());
        let logo = setting(&["theme", "fastfetch"]).as_table().unwrap();
        let logo = logo.keys().filter(|k| k.starts_with("logo_padding_"));
        let mut keys: Vec<_> = edge.map(|(k, _)| format!("theme.edge.{k}")).collect();
        keys.extend(logo.map(|k| format!("theme.fastfetch.{k}")));
        assert!(keys.len() >= 11, "{keys:?}");
        keys.push("theme.edge.no_such".into());
        // A small table is shown on the page of the table above it.
        let script = r##"import { readFileSync } from "node:fs";
const at = process.cwd();
const toml = await import(at + "/usr/lib/mios/ts/portal/toml.ts");
const settings = await import(at + "/usr/lib/mios/ts/portal/settings.ts");
const shipped = readFileSync(at + "/usr/share/mios/mios.toml", "utf8");
const model = settings.makeModel(shipped, toml.parseToml(shipped), null);
const pages = ["theme", "theme.edge", "theme.fastfetch"].map((id) => settings.settingsPage(model, "#", id, "", -1)).join();
for (const key of process.argv.slice(1)) if (!pages.includes(`data-field="${key}"`)) console.log(key);"##;
        let node = run("node").args(["--no-warnings", "--input-type=module", "-e", script, "--"]);
        assert_eq!(node.args(keys).ok()?, "theme.edge.no_such\n");
        Ok(())
    }),
    ("GTK follows colours, glass and corners", || {
        let dir = tempfile::tempdir()?;
        let own = dir.path();
        let glass = "--window-fg-color: #ABCDEF;\n--dialog-fg-color: #ABCDEF;\n--window-bg-color: rgba(18, 52, 86, 0.5);
--view-bg-color: rgba(18, 52, 86, 0.5);\n--dialog-bg-color: rgba(18, 52, 86, 0.5);
--popover-bg-color: rgba(18, 52, 86, 0.5);\n--sidebar-bg-color: rgba(18, 52, 86, 0.5);
--secondary-sidebar-bg-color: rgba(18, 52, 86, 0.5);\n--headerbar-backdrop-color: rgba(18, 52, 86, 0.5);";
        let plain = "--window-bg-color: #123456;\n--accent-bg-color: #654321;\nborder-radius: 28px";
        for (from, to, want) in [
            ("", "", plain),
            ("acrylic = false", "acrylic = true", plain),
            ("acrylic = false\ntheme.opacity = 100", GLASS, glass),
            ("rounding = 28", "rounding = 0", "border-radius: 0px;"),
        ] {
            toolkit(own, "--gtk", from, to).ok()?;
            let css = read(own.join("out/gtk-4.0/mios-colors.css"));
            has_lines(&css, want)?;
            assert_eq!(css.lines().nth(1), Some("@import url(\"mios-edge.css\");"));
            let old = read(own.join("out/gtk-3.0/mios-colors.css"));
            lacks(&old, &[":root", "@import"])?;
        }
        for bad in ["-1", "true", "2.5"] {
            let bad = format!("rounding = {bad}");
            toolkit(own, "--gtk", "rounding = 28", &bad).refused("Surface radius")?;
        }
        // The person's own rules come after the palette, and the palette after the terminal insets.
        for (file, first) in [("gtk", "mios-colors"), ("mios-colors", "mios-edge")] {
            let mut css = text(&format!("etc/skel/.config/gtk-4.0/{file}.css")).lines();
            let rule = css.find(|line| !line.trim().is_empty() && !line.starts_with("/*"));
            assert_eq!(rule.unwrap(), format!("@import url(\"{first}.css\");"));
        }
        write(&own.join("host.toml"), "colors.bg = \"#765432\"");
        let dry = toolkit(own, "--gtk", "", "").args(["--dry-run", "--json"]);
        let dry = json(&dry.ok()?).to_string();
        has(&dry, &[r##""bg":"#765432""##, r##""accent":"#654321""##])?;
        Ok(())
    }),
    ("a Flatpak app gets the GTK theme too", || {
        let dir = tempfile::tempdir()?;
        let own = dir.path();
        let gtk = own.join("home/.var/app/org.gnome.Epiphany/config/gtk-4.0");
        write(&gtk.join("gtk.css"), "label { x: y; }\n");
        write(&own.join(SETTINGS), VENDOR);
        let app = |id: &str| themed("mios-theme-render", own).args(["--gtk", "--flatpak", id]);
        app("org.gnome.Epiphany").ok()?;
        let css = "@import url(\"mios-colors.css\");\nlabel { x: y; }\n";
        assert_eq!(read(gtk.join("gtk.css")), css);
        has(&read(gtk.join("settings.ini")), &["Operator Font 14"])?;
        assert!(own.join("home/.config/gtk-3.0/mios-colors.css").is_file());
        app("../outside").refused("Invalid Flatpak").map(drop)
    }),
    ("Qt follows the theme or refuses it", || {
        let dir = tempfile::tempdir()?;
        let own = dir.path();
        let (family, size) = ("family = \"Operator Font\"", "size = 14");
        let weight = "weight = \"normal\"";
        for (from, to, why) in [
            (family, "family = \"bad,name\"", "[theme.font].family"),
            (size, "size = 0", "[theme.font].size"),
            (weight, "weight = \"invented\"", "[theme.font].weight"),
            ("rounding = 28", "rounding = -1", "Surface radius"),
        ] {
            toolkit(own, "--qt", from, to).refused(why)?;
        }
        toolkit(own, "--qt", "", "").args(["--dry-run"]).ok()?;
        assert!(!own.join("out").exists(), "a refusal or a dry run wrote");
        let mine = "[Interface]\ncursor_flash_time=900\n";
        write(&own.join("out/qt5ct/qt5ct.conf"), mine);
        write(&own.join("out/qt6ct/qt6ct.conf"), mine);
        for (from, to, font, radius) in [
            (size, "size = 15.5", "15.5,-1,5,50", 28),
            (weight, "weight = \"bold\"", "14,-1,5,75", 28),
            (weight, "weight = 400", "14,-1,5,50", 28),
            ("rounding = 28", "rounding = 0", "14,-1,5,50", 0),
        ] {
            toolkit(own, "--qt", from, to).ok()?;
            for major in ["qt5ct", "qt6ct"] {
                let folder = own.join("out").join(major);
                let conf = read(folder.join(format!("{major}.conf")));
                let sheet = folder.join("qss/mios.qss");
                let one = |section: &str, key: &str| unit_values(&conf, section, key).concat();
                let font = |fixed: u8| format!("\"Operator Font,{font},0,0,0,{fixed},0\"");
                assert_eq!(one("Fonts", "general"), font(0));
                assert_eq!(one("Fonts", "fixed"), font(1));
                assert_eq!(one("Appearance", "icon_theme"), "Operator-Icons");
                assert_eq!(one("Appearance", "custom_palette"), "true");
                assert_eq!(one("Interface", "stylesheets"), sheet.to_str().unwrap());
                assert_eq!(one("Interface", "cursor_flash_time"), "900");
                has(&read(one("Appearance", "color_scheme_path")), &["#123456"])?;
                has(&read(sheet), &[&format!("border-radius: {radius}px;")])?;
            }
        }
        Ok(())
    }),
    ("a plain render covers GTK and Qt", || {
        // It renders browsers too, so it needs the shipped web style sheets.
        let dir = theme_tree();
        let plain = themed("mios-theme-render", dir.path()).args(["--dry-run", "--json"]);
        let told = json(&plain.ok()?);
        assert_eq!(
            (&told["status"], &told["dry_run"]),
            (&"success".into(), &true.into())
        );
        has_lines(&told["surfaces"].to_string(), "gtk-4.0\ngtk-3.0\nqt6ct")?;
        let link = fs::read_link(repo().join("usr/libexec/mios/mios-theme-render"))?;
        assert_eq!(link.to_str(), Some("../../bin/miosd"));
        Ok(())
    }),
    (
        "matugen gets the accent colour and the paths of the settings",
        || {
            let dir = tempfile::tempdir()?;
            let own = dir.path();
            stand_in(
                own,
                "matugen",
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >\"${0%/*}/words\"\nexit ${CODE:-0}\n",
            );
            let matugen = setting(&["theme", "matugen"]);
            let shipped = |accent: &str, scheme: &str| {
                let mut all = toml::Table::new();
                let colors = [("accent".to_owned(), accent.into())];
                all.insert("colors".into(), toml::Table::from_iter(colors).into());
                let look = [("adw_color_scheme".to_owned(), scheme.into())];
                all.insert("appearance".into(), toml::Table::from_iter(look).into());
                let theme = [("matugen".to_owned(), matugen.clone())];
                all.insert("theme".into(), toml::Table::from_iter(theme).into());
                all.to_string()
            };
            let render = |settings: &str| {
                write(&own.join(SETTINGS), settings);
                themed("mios-matugen-render", own).path_first(own)
            };
            let home = own.join("home");
            let config = home.join(".config/matugen/config.toml");
            for (scheme, mode) in [
                ("prefer-dark", "dark"),
                ("prefer-light", "light"),
                ("default", "dark"),
            ] {
                render(&shipped("#12aBcD", scheme)).ok()?;
                let kind = matugen["scheme_type"].as_str().unwrap();
                let words = [
                    "color", "hex", "#12aBcD", "--type", kind, "--mode", mode, "--config",
                ];
                let wanted = format!("{}\n{}\n", words.join("\n"), config.display());
                assert_eq!(read(own.join("words")), wanted);
            }
            assert_eq!(self::mode(&config), 0o600);
            // Each template it names is shipped, and each result goes below the home folder.
            let templates = |config: &Path| {
                let written: toml::Table = read(config).parse().unwrap();
                assert_eq!(written["config"]["version"].as_integer(), Some(2));
                written["templates"].as_table().unwrap().clone()
            };
            let found = templates(&config);
            assert_eq!(found.len(), 4);
            for (name, one) in &found {
                let path = |key: &str| one[key].as_str().unwrap();
                assert!(
                    repo()
                        .join(path("input_path").trim_start_matches('/'))
                        .is_file(),
                    "{name}"
                );
                let set = matugen["outputs"][name].as_str().unwrap();
                let set = home.join(set.strip_prefix("~/").unwrap());
                assert_eq!(path("output_path"), set.to_str().unwrap());
            }
            // Another folder instead of the home folder.
            let other = own.join("other");
            let ssot = shipped("#123456", "");
            render(&ssot)
                .args(["--config-root".as_ref(), other.as_os_str()])
                .ok()?;
            let found = templates(&other.join(".config/matugen/config.toml"));
            has(
                found["qt"]["output_path"].as_str().unwrap(),
                &[other.to_str().unwrap()],
            )?;

            fs::remove_file(own.join("words"))?;
            for (from, to, why) in [
                ("#123456", "#12345", "must resolve to #RRGGBB"),
                (
                    "source_color_ref = \"colors.accent",
                    "source_color_ref = \"colors.nope",
                    "does not resolve: colors.nope",
                ),
                ("base16 = ", "base17 = ", "no path for base16"),
                ("~/.config/gtk-3.0", "/etc/gtk-3.0", "escapes user home"),
                ("~/.config/gtk-3.0", "~/../gtk-3.0", "escapes user home"),
                (
                    "~/.config/matugen",
                    "matugen",
                    "must be absolute or home-relative",
                ),
            ] {
                render(&swap(&ssot, from, to)).refused(why)?;
                assert!(!own.join("words").exists(), "{why}");
            }
            render(&swap(&ssot, "enable = true", "enable = false")).ok()?;
            assert!(!own.join("words").exists(), "switched off");
            render(&ssot)
                .env("CODE", "3")
                .refused("matugen failed: exit status: 3")?;
            // The session starts it, with the accent colour of this system.
            let unit = text("usr/lib/systemd/user/mios-matugen-render.service");
            let start = unit_values(unit, "Service", "ExecStart");
            assert_eq!(start, ["/usr/libexec/mios/mios-matugen-render"]);
            let link = fs::read_link(repo().join(&start[0][1..]))?;
            assert_eq!(link.to_str(), Some("../../bin/miosd"));
            let accent = setting(&["colors", "accent"]).as_str().unwrap();
            render(&shipped(accent, "prefer-dark")).ok()?;
            has(&read(own.join("words")), &[accent])
        },
    ),
    ("the theme bridge files agree", || {
        let dir = tempfile::tempdir()?;
        let own = dir.path();
        let keymap = stand_in(own, "mios-gen", "#!/bin/sh\necho '[]'\n");
        let sync = |out: &str| {
            let run = run("bash").args(["usr/libexec/mios/mios-sync-theme", "--bridge-only"]);
            layered(run, own)
                .env("MIOS_VENDOR_TOML", repo().join(SETTINGS))
                .env("MIOS_THEME_ROOT", repo())
                .env("MIOS_GEN", &keymap)
                .env("MIOS_DOTFILES_RENDER", engine(own))
                .env("MIOS_THEME_OUT_DIR", own.join(out))
        };
        let shown = sync("checked").args(["--check"]).ok()?;
        has(&shown, &["would write", "--mios-bg:"])?;
        assert!(!own.join("checked").exists(), "--check wrote");
        let usual = sync("checked").env("MIOS_THEME_OUT_DIR", "");
        has(&usual.args(["--check"]).ok()?, &["write /etc/mios/theme/"])?;
        sync("theme").ok()?;
        let file = own.join("theme/theme.json");
        assert_eq!(mode(&file), 0o644);
        let css = read(own.join("theme/mios-theme.css"));
        assert_eq!(css, text("etc/mios/theme/mios-theme.css"));
        lacks(&css, &["@MIOS:"])?;
        let data = json(&read(file));
        assert_eq!(data["keymap"], json("[]"), "it comes from mios-gen");
        let opacity = data["opacity_pct"].as_f64().unwrap() / 100.0;
        for (name, want) in [
            ("bg", data["bg"].as_str().unwrap().to_owned()),
            ("bar", format!("{}px", data["design"]["bar_px"])),
            ("radius", format!("{}px", data["radius_px"])),
            ("opacity", format!("{opacity:?}")),
        ] {
            has(&css, &[&format!("--mios-{name}: {want};")])?;
        }
        Ok(())
    }),
    ("files with own colours are registered", || {
        let check = |root: &Path| {
            let run = themed("mios-theme-render", root).args(["--check-surfaces", "--root"]);
            run.args([root])
        };
        check(repo()).ok()?;
        let dir = tree(&[SETTINGS]);
        let (conf, css) = ("etc/newapp/theme.conf", "usr/share/mios/newapp/a.css");
        write(&dir.path().join(conf), "b = #1a2b3c\n");
        write(&dir.path().join(css), "a { color: rgba(1, 2, 3, .5); }\n");
        has(&check(dir.path()).refused("VIOLATION")?, &[conf, css])
    }),
    ("the app menu shows app strings as plain text", || {
        let two = "Text { text: a.b }\nText { x: { y } textFormat: Text.PlainText }";
        assert_eq!(markup_texts(two), ["Text { text: a.b }"]);
        let menu = text("usr/share/mios/quickshell/AppMenu.qml");
        assert!(menu.matches("Text {").count() >= 3);
        assert_eq!(markup_texts(menu), [""; 0]);
        // Pills that do not fit can still be reached by scrolling.
        has_lines(menu, "contentWidth: pills.implicitWidth\npillViewport.contentX - delta\nMath.ceil(pills.implicitWidth)")?;
        lacks(menu, &["text: \"›\""])?;
        has(menu, &["Flickable {\n        id: pillViewport"])
    }),
    ("Zen gets the layout, user lines stay", || {
        let zen = Zen::new()?;
        let all = zen.tool("mios-theme-render", NO_AI);
        let all = json(&all.args(["--dry-run", "--json"]).ok()?);
        for surface in ["gtk", "qt", "pty"] {
            assert!(all["surfaces"].get(surface).is_some(), "{surface}");
        }
        zen.untouched();
        let folder = zen.profile("chrome");
        let (js, chrome) = (zen.profile("user.js"), folder.join("userChrome.css"));
        let files = [js, chrome, folder.join("userContent.css")];
        let told = json(&zen.web(NO_AI).args(["--json"]).ok()?);
        let written = told["surfaces"]["web"].as_array().unwrap();
        assert_eq!(*written.last().unwrap(), files[0].to_str().unwrap());
        assert_eq!(zen.misplaced(), [""; 0]);
        let first = files.each_ref().map(read);
        assert!(first[0].starts_with(USER_JS));
        let block = |surface: &str| {
            let css = read(zen.sheet(surface));
            format!("{BEGIN}{}{END}", css.trim_end())
        };
        assert_eq!(first[1], format!("{USER_CSS}\n{}", block("gecko-chrome")));
        assert_eq!(first[2], block("web"));
        zen.web(NO_AI).ok()?;
        assert_eq!(files.each_ref().map(read), first, "second run");
        let names = fs::read_dir(&folder)?.map(|f| f.unwrap().path());
        let backups: Vec<_> = names.filter(|f| !files.contains(f)).collect();
        assert_eq!(backups.len(), 1, "{backups:?}");
        let name = Regex::new(r"/userChrome\.css\.mios-backup-\d{8}T\d{6}$")?;
        assert!(name.is_match(backups[0].to_str().unwrap()), "{backups:?}");
        assert_eq!(read(&backups[0]), USER_CSS);
        let shipped = setting(&["browser", "zen", "prefs"]).to_string();
        // The person's own toggle decides this one; a pin would undo it at every start.
        lacks(&shipped, &["zen.view.sidebar-expanded|"])?;
        // A layout somebody turned around must be seen here.
        for (name, from, to) in [
            ("zen.view.compact.enable-at-startup", "true", "false"),
            ("sidebar.position_start", "false", "true"),
        ] {
            let row = |value: &str| format!("{name}|bool|{value}");
            let prefs = swap(&shipped, &row(from), &row(to));
            let host = format!("{NO_AI}browser.zen.prefs = {prefs}");
            zen.web(&host).ok()?;
            assert_eq!(zen.misplaced(), [format!("user_pref(\"{name}\", {from});")]);
        }
        Ok(())
    }),
    ("Zen style sheets follow the sizes", || {
        let zen = Zen::new()?;
        zen.web(NO_AI).ok()?;
        let chrome = || read(zen.profile("chrome/userChrome.css"));
        let size = |key: &str| setting(&["browser", "zen", key]);
        let peek = format!("translateX(calc(100% - {}px))", size("ai_sidebar_peek_px"));
        let height = format!("height: calc(100% * {})", size("compact_height_ratio"));
        let width = format!("width: {}px", size("ai_sidebar_width_px"));
        has(&chrome(), &[&peek, &height, &width, "--mios-chrome-fill"])?;
        for rule in [
            r#"@media -moz-pref\("mios\.zen\.ai-sidebar\.autohide"\)"#,
            r"#sidebar-box[^{]*\{[^}]*inset-inline-end:\s*0",
            r"#sidebar-box[^{]*:is\(:hover, :focus-within\)",
        ] {
            assert!(Regex::new(rule)?.is_match(&chrome()), "{rule}");
        }
        let content = read(zen.profile("chrome/userContent.css"));
        let accent = setting(&["colors", "accent"]).as_str().unwrap();
        has(&content, &[&format!("accent-color: {accent}")])?;
        lacks(&(chrome() + &content), &["@MIOS:"])?;
        zen.sheets("browser.zen.ai_sidebar_peek_px = 9")?;
        zen.web(NO_AI).ok()?;
        has(&chrome(), &["translateX(calc(100% - 9px))"])?;
        lacks(&chrome(), &[&peek])?;
        // Without its own sheet it must not fall back to the installed one.
        let zen = Zen::new()?;
        let sheet = zen.sheet("web");
        fs::remove_file(&sheet)?;
        let why = format!("{} is missing", sheet.display());
        zen.web(NO_AI).refused(&why)?;
        zen.untouched();
        Ok(())
    }),
    ("the Zen smart window uses only the local AI", || {
        let zen = Zen::new()?;
        let user_js = zen.profile("user.js");
        let dry = zen.web(SMART).args(["--dry-run"]).ok()?;
        lacks(&dry, &["offline-fixture-private"])?;
        zen.untouched();
        let endpoint = |to: &str| swap(SMART, "localhost:${MIOS_PORTS_AGENT_PIPE}/v1", to);
        for (bad, why) in [
            ("example.invalid/v1", "loopback OpenAI /v1 endpoint"),
            ("localhost/v1\\n", "MIOS_AI_ENDPOINT contains"),
            ("localhost:${MIOS_NONE}/v1", "MIOS_AI_ENDPOINT contains"),
        ] {
            zen.web(&endpoint(bad)).refused(why)?;
            zen.untouched();
        }
        zen.web(SMART).ok()?;
        let first = read(&user_js);
        assert!(first.starts_with(USER_JS));
        has_lines(&first, WINDOW)?;
        lacks(&first, &[".tos.consentTime", ".firstrun.hasCompleted"])?;
        assert_eq!(mode(&user_js), 0o600, "it holds a key");
        zen.web(SMART).ok()?;
        assert_eq!(read(&user_js), first, "second run");
        fs::remove_file(&user_js)?;
        zen.web(SMART)
            .env("MIOS_AI_ENDPOINT", "http://[::1]:19001/v1/")
            .env("MIOS_AI_GATEWAY_MODEL", "custom-local-agent")
            .env("MIOS_AI_KEY", "fixture-\"quoted\"|key")
            .ok()?;
        has_lines(&read(&user_js), OWN_WINDOW)?;
        assert_eq!(mode(&user_js), 0o600, "it holds a key");
        fs::remove_file(&user_js)?;
        // Without a choice the window becomes MiOS's; the second "0" is that, copied to prefs.js by the browser.
        let choice = "user_pref(\"browser.smartwindow.firstrun.modelChoice\", \"N\");\n";
        let ours = [false, false, true, true, false];
        for (n, ours) in ["1", "0", "", "0", "1"].iter().zip(ours) {
            let prefs_js = choice.replace('N', n).repeat(n.len());
            write(&zen.profile("prefs.js"), &prefs_js);
            zen.web(SMART).ok()?;
            let set = read(&user_js).contains("customEndpoint");
            assert_eq!(set, ours, "{prefs_js}");
            assert_eq!(zen.misplaced(), [""; 0]);
        }
        fs::remove_file(zen.profile("prefs.js"))?;
        // Switched off, the endpoint does not matter and the chat sidebar stays.
        let off = endpoint("example.invalid/v1");
        let off = swap(&off, "smart_window = true", "smart_window = false");
        zen.web(&off).ok()?;
        let user_js = read(user_js);
        has(&user_js, &["browser.ml.chat.provider"])?;
        lacks(&user_js, &["window.customEndpoint", "window.apiKey"])?;
        Ok(())
    }),
];
