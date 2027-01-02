// AI-hint: Design tokens, glass and margins, as rows of the dock_and_shell_qml table.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml.rs, src/mios-rs/mios-tests/src/support.rs, usr/share/mios/quickshell/Glass.qml, src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/GlassProbe.qml
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value as Json};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::{Mutex, OnceLock},
    thread,
};

mod qml;
use qml::{qml_code, qml_objects, search_errors, token_errors};

type Any<T> = Result<T, Box<dyn Error>>;
const QS: &str = "usr/share/mios/quickshell";
const LUA: &str = "usr/share/mios/hyprland/hyprland.lua";
const SETTINGS: &str = "usr/share/mios/mios.toml";
const PAGE: &str = "usr/share/doc/mios/reference/mios-design.html";
const CONNECTOR: &str = r"\b(?:HDMI|DP|eDP|DVI|VGA|WAYLAND|X11)-[A-Z]?-?\d|HEADLESS-[A-Z0-9]";

/// A pattern, built once: most are used for every line of every surface.
fn re(pattern: &str) -> Regex {
    static BUILT: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let mut built = BUILT.get_or_init(Mutex::default).lock().unwrap();
    let make = || Regex::new(pattern).unwrap();
    built.entry(pattern.into()).or_insert_with(make).clone()
}
fn qs(name: &str) -> &'static str {
    text(&format!("{QS}/{name}.qml"))
}
/// `text` with `from`, which must be in it, replaced once.
fn swap(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "nothing to break: {from}");
    text.replacen(from, to, 1)
}
/// Fails unless each found line starts like the wanted one, in order, with none left over.
fn same(found: &[String], wanted: &[&str]) -> Check {
    let fits = found.len() == wanted.len()
        && found
            .iter()
            .zip(wanted)
            .all(|(got, want)| got.starts_with(want));
    if fits {
        return Ok(());
    }
    Err(format!("wanted {wanted:#?}, got {found:#?}").into())
}

// ---- settings --------------------------------------------------------------------------------------------------

/// A setting by dotted path; a number picks from a list.
fn at<'a>(mut here: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    for key in path.split('.') {
        here = match key.parse::<usize>() {
            Ok(place) => here.get(place)?,
            Err(_) => here.get(key)?,
        };
    }
    Some(here)
}
fn number(data: &toml::Value, path: &str) -> f64 {
    let value = at(data, path).unwrap_or_else(|| panic!("mios.toml has no {path}"));
    value
        .as_float()
        .or(value.as_integer().map(|n| n as f64))
        .unwrap_or_else(|| panic!("{path} is not a number"))
}
fn shipped() -> toml::Value {
    toml::Value::Table(settings().clone())
}
/// The shipped settings with some changed.
fn changed(changes: &str) -> toml::Value {
    let mut data = shipped();
    for line in changes.lines().filter(|line| !line.trim().is_empty()) {
        let (path, value) = line.split_once('=').unwrap();
        let (table, key) = path.trim().rsplit_once('.').unwrap();
        let mut here = &mut data;
        for part in table.split('.') {
            here = match part.parse::<usize>() {
                Ok(place) => here.get_mut(place),
                Err(_) => {
                    let table = here.as_table_mut().unwrap();
                    Some(
                        table
                            .entry(part)
                            .or_insert(toml::Value::Table(Default::default())),
                    )
                }
            }
            .unwrap();
        }
        let value: toml::Table = format!("v = {value}").parse().unwrap();
        here.as_table_mut()
            .unwrap()
            .insert(key.into(), value["v"].clone());
    }
    data
}

/// The design tokens as the settings define them.
struct Tokens {
    bar: f64,
    inset: f64,
    gap: f64,
    radius: f64,
    power: f64,
}
impl Tokens {
    fn of(data: &toml::Value) -> Tokens {
        Tokens {
            bar: number(data, "theme.shell.top_height_px"),
            inset: number(data, "theme.shell.inset_px"),
            gap: number(data, "theme.shell.edge_margin_px"),
            radius: number(data, "desktop.hyprland.config.decoration.rounding"),
            power: number(data, "theme.shell.corner_power"),
        }
    }
    fn control(&self) -> f64 {
        self.bar - 2.0 * self.inset
    }
    fn tab_offset(&self) -> f64 {
        self.radius + self.radius.min(self.bar) / 2.0 + self.inset
    }
    fn panel_pad(&self) -> f64 {
        self.inset.max(self.radius - self.bar / 2.0)
    }
}

/// The miosd that tools/lib/miosd.sh picks. That script cannot start the tools miosd knows only by the name it is called.
fn program() -> &'static str {
    static FOUND: OnceLock<String> = OnceLock::new();
    FOUND.get_or_init(|| {
        let find = r#"t=src/mios-rs/target
            for b in "${MIOS_MIOSD_BIN:-}" "${MIOS_NATIVE_BIN_DIR:-}/miosd" \
                $t/{release,x86_64-unknown-linux-musl/release,aarch64-unknown-linux-musl/release,debug}/miosd /usr/bin/miosd; do
                [[ -x $b ]] && grep -qx mios-dotfiles-render <("$b" run 2>/dev/null) && exec realpath "$b"
            done
            echo "miosd is not built: cd src/mios-rs && cargo build --release -p miosd" >&2
            exit 127"#;
        run("bash").args(["-c", find]).ok().unwrap().trim().into()
    })
}

/// A folder with these settings and what the tools read and write around them.
struct Desk {
    dir: tempfile::TempDir,
}
impl Desk {
    fn new(data: &toml::Value) -> Desk {
        let dir = tempfile::tempdir().unwrap();
        // As shipped, order and all, so that what is rendered from it can be compared byte for byte.
        let same = *data == shipped();
        let settings = if same {
            text(SETTINGS).into()
        } else {
            toml::to_string(data).unwrap()
        };
        write(&dir.path().join(SETTINGS), &settings);
        for tool in ["mios-toml-get", "mios-browser"] {
            let script = format!("#!/bin/bash\nexec -a {tool} '{}' \"$@\"\n", program());
            stand_in(&dir.path().join("bin"), tool, &script);
        }
        let engine = repo().join("tools/lib/miosd.sh");
        let script = format!(
            "#!/bin/sh\nexec bash '{}' mios-dotfiles-render \"$@\"\n",
            engine.display()
        );
        stand_in(&dir.path().join("bin"), "render", &script);
        Desk { dir }
    }
    fn at(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }
    /// The command reads this folder's settings and no other layer.
    fn only(&self, run: Run) -> Run {
        run.env("MIOS_VENDOR_TOML", self.at(SETTINGS))
            .env("MIOS_HOST_TOML", "/nonexistent")
            .env("MIOS_USER_TOML", "/nonexistent")
            .path_first(&self.at("bin"))
    }
    /// The theme file the shell reads, as mios-sync-theme writes it.
    fn bridge(&self) -> Any<Json> {
        self.only(run("bash").args(["usr/libexec/mios/mios-sync-theme", "--bridge-only"]))
            .env("MIOS_DOTFILES_RENDER", self.at("bin/render"))
            .env("MIOS_THEME_OUT_DIR", self.dir.path())
            .ok()?;
        Ok(serde_json::from_str(&fs::read_to_string(
            self.at("theme.json"),
        )?)?)
    }
    /// The Hyprland file mios-gen renders from the settings.
    fn hyprland(&self) -> Any<String> {
        let render = native("mios-gen").args(["render-hyprland", "--root"]);
        self.only(render.args([self.dir.path()])).ok()?;
        Ok(fs::read_to_string(self.at(LUA))?)
    }
}

/// Texts one file must have (all of them) and must not have, and one edit that has to be noticed.
type Rule<'a> = (&'a str, &'a [&'a str], &'a [&'a str], (&'a str, &'a str));
fn rules(rules: &[Rule]) -> Check {
    let wrong = |source: &str, must: &[&str], never: &[&str]| {
        let code = source.to_string();
        let gone = must
            .iter()
            .filter(|p| !re(p).is_match(&code))
            .map(|p| format!("missing {p}"));
        let there = never
            .iter()
            .filter(|p| re(p).is_match(&code))
            .map(|p| format!("has {p}"));
        gone.chain(there).collect::<Vec<_>>()
    };
    for (path, must, never, (from, to)) in rules {
        let path = if path.contains('/') {
            path.to_string()
        } else {
            format!("{QS}/{path}.qml")
        };
        let found = wrong(text(&path), must, never);
        if !found.is_empty() {
            return Err(format!("{path}: {}", found.join(", ")).into());
        }
        let broken = text(&path).replace(from, to);
        if broken == text(&path) || wrong(&broken, must, never).is_empty() {
            return Err(format!("{path}: changing {from:?} to {to:?} goes unnoticed").into());
        }
    }
    Ok(())
}

// ---- running the shell's own code ------------------------------------------------------------------------------

/// The text from `start` to the brace that closes the first one after it.
fn block<'a>(source: &'a str, start: &str) -> &'a str {
    let from = source
        .find(start)
        .unwrap_or_else(|| panic!("missing: {start}"));
    let mut depth = 0;
    for (place, c) in source[from..].char_indices() {
        depth += i32::from(c == '{') - i32::from(c == '}');
        if c == '}' && depth == 0 {
            return &source[from..=from + place];
        }
    }
    panic!("{start} never closes")
}
/// Evaluates a binding or script of the shell with these names defined.
fn eval(cases: &[(&str, Json)]) -> Any<Vec<Json>> {
    if !installed("node") {
        skip("node is not installed")?;
    }
    let script = r#"const cases = JSON.parse(require("fs").readFileSync(0, "utf8"))
        console.log(JSON.stringify(cases.map(([code, names]) => Function(...Object.keys(names), "return (" + code + ")")(...Object.values(names)))))"#;
    let cases = serde_json::to_string(cases)?;
    Ok(serde_json::from_str(
        &run("node").args(["-e", script]).input(&cases).ok()?,
    )?)
}

/// What the shell's glass resolves to in a real Quickshell, with these settings and this output state.
#[derive(Default)]
struct Probe<'a> {
    desk: Option<&'a Desk>,
    state: Option<&'a str>,
    then: Json,
    edits: &'a [(&'a str, &'a str, &'a str)],
}
impl Probe<'_> {
    fn read(self) -> Any<Json> {
        for tool in ["cage", "quickshell"] {
            if !installed(tool) {
                skip(format!("{tool} is not installed"))?;
            }
        }
        let dir = tempfile::tempdir()?;
        let shell = dir.path().join("shell");
        run("cp").args(["-r", QS]).args([&shell]).ok()?;
        let probe = include_str!("../../fixtures/dock_and_shell_qml/GlassProbe.qml");
        write(&shell.join("GlassProbe.qml"), probe);
        for (file, from, to) in self.edits {
            write(
                &shell.join(file),
                &swap(&fs::read_to_string(shell.join(file))?, from, to),
            );
        }
        if let Some(state) = self.state {
            write(&dir.path().join("mios-mobile-outputs.json"), state);
        }
        let mut cage = run("cage")
            .args(["--", "quickshell", "--path"])
            .args([shell.join("GlassProbe.qml")])
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("WLR_BACKENDS", "headless")
            .env("WLR_RENDERER", "pixman")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("QT_QPA_PLATFORM", "wayland")
            .env("QT_QUICK_BACKEND", "software")
            .env("MIOS_TOML_GET", "/bin/false")
            .env("MIOS_THEME_BRIDGE", "/nonexistent")
            .env("PROBE_STATES", self.then.to_string());
        if let Some(desk) = self.desk {
            cage = desk
                .only(cage)
                .env("MIOS_TOML_GET", desk.at("bin/mios-toml-get"))
                .env("MIOS_THEME_BRIDGE", desk.at("theme.json"));
        }
        let done = cage.limit(90).done()?;
        let all = done.out + &done.err;
        let line = all.lines().find_map(|line| line.split_once("PROBE "));
        let line = line.ok_or_else(|| format!("the shell reported nothing\n{all}"))?;
        Ok(serde_json::from_str(line.1)?)
    }
}
/// The names of the values that differ; colours compare without regard to case.
fn differ(got: &Json, want: &Json) -> Vec<String> {
    let plain = |v: &Json| {
        v.as_f64()
            .map_or(v.to_string().to_lowercase(), |n| format!("{n:.6}"))
    };
    let want = want.as_object().unwrap().iter();
    want.filter(|(k, v)| plain(&got[*k]) != plain(v))
        .map(|(k, v)| format!("{k}: {} is not {v}", got[k]))
        .collect()
}
/// What the mobile window tabs must look like with these settings.
fn tab_values(data: &toml::Value) -> Json {
    let t = Tokens::of(data);
    let colour = |key: String| {
        let name = at(data, &key)
            .unwrap_or_else(|| panic!("no {key}"))
            .as_str()
            .unwrap();
        at(data, &format!("colors.{name}"))
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    };
    let bars = "desktop.hyprland.hyprbars";
    let close = format!(
        "{bars}.buttons.{}",
        number(data, &format!("{bars}.mobile.close_button"))
    );
    let alpha = (number(data, "theme.shell.glass_states.focused_pct") * 2.55).round();
    let (corner, fillet) = (t.radius.min(t.bar) / 2.0, (t.radius / 2.0).min(t.bar / 2.0));
    json!({
        "panel": true, "dock": true, "loaded": true, "rounding": t.radius, "corner": corner, "fillet": fillet,
        "fill": format!("#{:02x}{}", alpha as u8, &colour(format!("{bars}.config.pill_palette"))[1..]),
        "tab_w": t.control() + 2.0 * t.inset, "tab_h": t.bar, "touch": number(data, &format!("{bars}.mobile.touch_target")),
        "close": colour(format!("{close}.palette")), "icon": colour(format!("{close}.icon_palette")),
        "menu": colour(format!("{bars}.mobile.menu_palette")), "menu_icon": colour(format!("{bars}.mobile.menu_icon_palette")),
        "close_size": t.control(), "menu_size": t.control(), "dot_x": fillet + t.inset, "inset": t.radius + fillet,
    })
}
/// Settings no shipped default has, so a value written out anywhere shows.
fn odd_settings() -> toml::Value {
    changed(
        "theme.shell.top_height_px = 30
        theme.shell.inset_px = 7
        theme.shell.edge_margin_px = 9
        theme.shell.glass_states.focused_pct = 40
        desktop.hyprland.config.decoration.rounding = 17
        desktop.hyprland.hyprbars.mobile.touch_target = 46
        desktop.hyprland.hyprbars.mobile.menu_palette = 'subtle'
        colors.bg = '#101820'
        colors.fg = '#f0e0d0'
        colors.error = '#123456'
        colors.subtle = '#654321'",
    )
}

// ---- the compositor's and the Portal's side ----------------------------------------------------------------------

const DESIGN: &[(&str, &str)] = &[
    (
        "desktop.hyprland.hyprbars.config.bar_height",
        "theme.shell.top_height_px",
    ),
    (
        "desktop.hyprland.hyprbars.config.pill_padding",
        "theme.shell.inset_px",
    ),
    (
        "desktop.hyprland.hyprbars.config.bar_button_padding",
        "theme.shell.inset_px",
    ),
    (
        "desktop.hyprland.hyprbars.config.bar_padding",
        "design.tab_offset_px",
    ),
    ("desktop.hyprland.hyprbars.config.glass_preset", "mios"),
    (
        "desktop.hyprland.config.decoration.rounding_power",
        "theme.shell.corner_power",
    ),
    ("desktop.hyprland.hyprglass.config.default_preset", "mios"),
    ("desktop.hyprland.hypr3d.config.glass_preset", "mios"),
];
/// Where the compositor settings leave the one design: sizes, corner curve, glass and light.
fn compositor_errors(data: &toml::Value) -> Vec<String> {
    let value = |path: &str| at(data, path);
    let mut out = Vec::new();
    for (path, want) in DESIGN {
        if value(path).and_then(|v| v.as_str()) != Some(want) {
            out.push(format!("{path} is not {want}"));
        }
    }
    let buttons = value("desktop.hyprland.hyprbars.buttons")
        .unwrap()
        .as_array()
        .unwrap();
    if buttons.is_empty()
        || buttons
            .iter()
            .any(|b| b.get("size").and_then(|s| s.as_str()) != Some("design.control_px"))
    {
        out.push("a window button has a size of its own".into());
    }
    let bars = "desktop.hyprland.hyprbars.config";
    let layers = "desktop.hyprland.hyprglass.config.layers";
    let mut never: Vec<String> = ["pill_inset", "pill_feather"]
        .map(|k| format!("{bars}.{k}"))
        .into();
    never.push("desktop.hyprland.hypr3d.config.glass".into());
    let own = [
        "namespaces",
        "namespace_presets",
        "namespace_mask_thresholds",
        "preset",
    ];
    never.extend(own.map(|k| format!("{layers}.{k}")));
    let empty = |v: &toml::Value| match v {
        toml::Value::Array(list) => list.is_empty(),
        toml::Value::Table(table) => table.is_empty(),
        toml::Value::String(text) => text.is_empty(),
        _ => false,
    };
    out.extend(
        never
            .iter()
            .filter(|p| value(p).is_some_and(|v| !empty(v)))
            .map(|p| format!("{p} is set")),
    );
    if value("desktop.mobile.remote_effects.enabled").and_then(|v| v.as_bool()) != Some(false) {
        out.push("remote outputs have a glass of their own".into());
    }
    let light = |k: &str| value(&format!("desktop.hyprland.hyprglass.presets.mios.{k}"));
    if light("specular_angle").is_none() || light("specular_angle") != light("bevel_angle") {
        out.push("the glass has two lights".into());
    }
    if number(data, "theme.shell.corner_power") != 2.0 {
        for (patch, round) in [
            ("hyprbars-mios-overlay-tab", "roundingPower = 2"),
            ("hypr3d-mios-glass", "float roundingPower = 2.0"),
        ] {
            if text(&format!("usr/share/mios/hyprland/patches/{patch}.patch")).contains(round) {
                out.push(format!("{patch} always draws circular corners"));
            }
        }
    }
    out
}
/// Corners the Portal's stylesheets write out, or whose fallback is not the settings' radius.
fn portal_errors(source: &str, radius: f64) -> Vec<String> {
    let written = re(r"border(?:-(?:top|bottom)-(?:left|right))?-radius\s*:\s*([^;}\n]+)");
    let size = re(r"(?:^|[^\w.-])(?:\d*[1-9]\d*(?:\.\d+)?|\d*\.\d*[1-9]\d*)(?:px|rem)\b");
    let corners = written
        .captures_iter(source)
        .filter(|c| size.is_match(&c[1]));
    let mut out: Vec<String> = corners
        .map(|c| format!("corner {} is written out", &c[1]))
        .collect();
    let fallback = re(r"bounded\([^,]+,\s*0,\s*4096,\s*(\d+)\)").captures(source);
    if fallback.is_none_or(|c| c[1].parse::<f64>().unwrap() != radius) {
        out.push("the fallback radius is not the settings'".into());
    }
    if !source.contains("--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));") {
        out.push("no inner radius rule".into());
    }
    out
}
fn portal_radius(data: &toml::Value) -> f64 {
    number(data, "desktop.hyprland.config.decoration.rounding")
        .min(number(data, "theme.portal_style.radius_px"))
}

/// The launcher scripts beside recorders instead of a real browser.
fn launcher(desk: &Desk, script: &str) -> Run {
    let bin = desk.at("bin");
    for (name, body) in [
        ("flatpak", "[ \"$1\" = list ]"),
        ("curl", "exit 1"),
        ("pgrep", "exit 0"),
        ("sleep", "exit 0"),
    ] {
        stand_in(&bin, name, &format!("#!/bin/sh\n{body}\n"));
    }
    desk.only(run("bash").args([format!("usr/libexec/mios/{script}")]))
        .env("XDG_DATA_HOME", desk.at("user"))
        .env("XDG_DATA_DIRS", desk.at("vendor"))
        .env("MIOS_OSCONTROL_EXECUTOR", "http://offline.invalid")
        .env("MIOS_LAUNCH_CONFIRM_SECS", "0")
        .env("LOG", desk.at("log"))
}

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("shell surfaces take shape, spacing and light from the design tokens", || {
        let surfaces = files(r"^usr/share/mios/quickshell/[^/]+\.qml$");
        // The settings' fallback, the tokens and the one glass itself.
        let own = re(r"/(?:Theme|Glass|GlassSurface)\.qml$");
        let surfaces: Vec<_> = surfaces.iter().filter(|p| !own.is_match(p)).collect();
        assert!(surfaces.len() > 30, "{surfaces:?}");
        let found: Vec<String> = surfaces.iter().flat_map(|p| token_errors(p, text(p))).collect();
        same(&found, &[])?;
        let bad = "Item {
            Rectangle {
                radius: height / 2
                height: 32
                color: theme.withAlpha(theme.bg, 0.85)
            }
            GlassSurface {
                radius: theme.radius
                anchors.margins: 6
                spacing: theme.edgeMargin + 4
            }
            DropShadow { }
            height: 7 // design-exempt: a picture's own size
            // height: 7
            GlassSurface { height: Glass.bar; anchors.margins: Glass.inset }
            anchors { margins: 2 * Glass.inset }
            anchors {
                fill: parent
                margins: 6
            }
            height: { return 13 }
            implicitHeight: {
                const rows = 2
                return rows * 17
            }
            spacing: { return Glass.gap }
        }";
        let wanted = [
            "x:3: a rounded Rectangle",
            "x:3: radius: height / 2 is no",
            "x:4: height: 32",
            "x:5: a literal alpha",
            "x:8: radius: theme.radius is no",
            "x:9: anchors.margins: 6",
            "x:10: spacing",
            "x:12: a shadow",
            "x:19: anchors.margins: 6",
            "x:21: height: { return 13 }",
            "x:22: implicitHeight",
        ];
        same(&token_errors("x", bad), &wanted)
    }),
    ("the compositor takes sizes, corner curve, glass and light from the design tokens", || {
        same(&compositor_errors(&shipped()), &[])?;
        for (path, _) in DESIGN {
            let found = compositor_errors(&changed(&format!("{path} = 28")));
            same(&found, &[path])?;
        }
        let (bars, glass) = ("desktop.hyprland.hyprbars", "desktop.hyprland.hyprglass");
        for (change, wanted) in [
            (format!("{bars}.buttons.0.size = 16"), &["a window button"][..]),
            (format!("{bars}.config.pill_inset = 2"), &["desktop.hyprland.hyprbars.config.pill_inset is set"]),
            ("desktop.hyprland.hypr3d.config.glass = { blur = 1 }".into(), &["desktop.hyprland.hypr3d.config.glass is set"]),
            (format!("{glass}.config.layers.namespaces = ['mios-dock']"), &["desktop.hyprland.hyprglass.config.layers.namespaces is set"]),
            ("desktop.mobile.remote_effects.enabled = true".into(), &["remote outputs"]),
            (format!("{glass}.presets.mios.bevel_angle = 11"), &["the glass has two lights"]),
            ("theme.shell.corner_power = 4.0".into(), &["hyprbars-mios", "hypr3d-mios"]),
        ] {
            same(&compositor_errors(&changed(&change)), wanted)?;
        }
        Ok(())
    }),
    ("the theme file carries the design tokens the settings add up to", || {
        for data in [shipped(), odd_settings()] {
            let (t, theme) = (Tokens::of(&data), Desk::new(&data).bridge()?);
            let want = json!({
                "bar_px": t.bar, "inset_px": t.inset, "gap_px": t.gap, "control_px": t.control(), "radius_px": t.radius,
                "panel_pad_px": t.panel_pad(), "tab_offset_px": t.tab_offset(), "bar_centre_px": t.gap + t.bar / 2.0,
                "hairline_px": 1, "corner_power": t.power,
            });
            same(&differ(&theme["design"], &want), &[])?;
            let want = json!({"bar_height": t.bar, "pill_padding": t.inset});
            same(&differ(&theme["hyprbars"], &want), &[])?;
            let sizes = theme["hyprbars"]["buttons"].as_array().unwrap();
            assert!(!sizes.is_empty() && sizes.iter().all(|s| s.as_f64() == Some(t.control())), "{sizes:?}");
        }
        Ok(())
    }),
    ("the Hyprland file follows the settings with every design token resolved", || {
        let number = |lua: &str, key: &str| -> Any<Vec<f64>> {
            let found: Vec<f64> = re(&format!(r#"\["{key}"\] = ([\d.]+)"#)).captures_iter(lua).map(|c| c[1].parse().unwrap()).collect();
            if found.is_empty() {
                Err(format!("no {key}").into())
            } else {
                Ok(found)
            }
        };
        for (data, committed) in [(shipped(), true), (odd_settings(), false)] {
            let (t, lua) = (Tokens::of(&data), Desk::new(&data).hyprland()?);
            assert_eq!(lua == text(LUA), committed, "hyprland.lua is not what the settings render");
            for (key, want) in [
                ("bar_height", t.bar),
                ("pill_padding", t.inset),
                ("bar_button_padding", t.inset),
                ("bar_padding", t.tab_offset()),
                ("rounding_power", t.power),
            ] {
                assert_eq!(number(&lua, key)?[0], want, "{key}");
            }
            let buttons: Vec<&str> = lua.lines().filter(|l| l.contains("add_button(")).collect();
            assert!(!buttons.is_empty());
            for button in buttons {
                assert_eq!(number(button, "size")?, [t.control()], "{button}");
            }
            lacks(&lua, &["\"theme.shell.", "\"design."])?;
        }
        Ok(())
    }),
    ("Portal corners use the shared radius rules and the settings' fallback", || {
        let radius = portal_radius(&shipped());
        for path in ["usr/lib/mios/ts/portal/styles.ts", "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py", "usr/share/mios/portal/home.js"]
        {
            same(&portal_errors(text(path), radius), &[]).map_err(|e| format!("{path}: {e}"))?;
            let smaller = changed("desktop.hyprland.config.decoration.rounding = 16");
            same(&portal_errors(text(path), portal_radius(&smaller)), &["the fallback radius"])?;
        }
        let bad = ".bad { border-radius: 12px; }\n.b { border-radius:0.5rem }\n.c { border-top-left-radius: 0 .5rem }\n.good { border-radius: 0px 0.0rem }\nconst rad = bounded(g, 0, 4096, 99);\n";
        same(&portal_errors(bad, radius), &["corner 12px", "corner 0.5rem", "corner 0 .5rem", "the fallback radius", "no inner radius"])
    }),
    ("the design page shows the settings as they are and loads nothing from outside", || {
        let page = text(PAGE);
        let shown = re(r"(?s)const T=(\{.*?\});\nconst PHI").captures(page).ok_or("no settings on the page")?;
        let shown: serde_json::Map<String, Json> = serde_json::from_str(&shown[1])?;
        for path in ["colors", "theme.shell", "desktop.hyprland.config.decoration", "terminal.desktop.layout.workspace.layout"] {
            assert!(shown.contains_key(path), "{path} is not on the page");
        }
        for (path, table) in &shown {
            let real = serde_json::to_value(at(&shipped(), path).ok_or(format!("no [{path}]"))?)?;
            assert_eq!(*table, real, "[{path}]: run mios-dotfiles-render render design-reference");
        }
        lacks(page, &["@MIOS:"])?;
        assert!(!re(r"(?:src|href)=.https?:").is_match(page));
        Ok(())
    }),
    ("a machine's own settings never reach a page made for everyone", || {
        let dir = tempfile::tempdir()?;
        let host = dir.path().join("mios.toml");
        write(&host, "[theme.shell]\nedge_margin_px = 4321\n[theme.terminal]\nown_machine = \"private-name\"\n[dotfiles.registry.probe]\ntemplate = \"probe.tmpl\"\ntarget = \"probe.js\"\nliterals = \"js\"\n");
        write(
            &dir.path().join("probe.tmpl"),
            "@MIOS:theme.shell.edge_margin_px@ @MIOS:theme.terminal.own_machine@\n@MIOS:json.theme.shell@\n@MIOS:json.theme.terminal@\n",
        );
        let said = miosd("mios-dotfiles-render")
            .args(["render", "probe"])
            .env("MIOS_THEME_ROOT", dir.path())
            .env("MIOS_TOML_ROOT", repo())
            .env("MIOS_HOST_TOML", &host)
            .ok()?;
        let made = fs::read_to_string(dir.path().join("probe.js"))?;
        let [merged, shell, terminal] = made.lines().collect::<Vec<_>>()[..] else {
            return Err(made.into());
        };
        has(merged, &["4321", "private-name"])?;
        assert!(serde_json::from_str::<Json>(shell)?["edge_margin_px"].is_number());
        assert!(serde_json::from_str::<Json>(terminal)?.as_object().is_some_and(|t| !t.is_empty()));
        for shown in [shell, terminal, &said] {
            lacks(shown, &["4321", "private-name"])?;
        }
        Ok(())
    }),
    ("only an open surface that needs typing takes the keyboard", || {
        let modes = json!({"Exclusive": "all", "None": "none", "OnDemand": "click"});
        let focus = |file: &str| -> String {
            let source = qml_objects(&qml_code(qs(file)));
            source.iter().find_map(|o| o.get("WlrLayershell.keyboardFocus")).unwrap().into()
        };
        let search = |open: bool, window: bool, input: bool| {
            let names =
                json!({"WlrKeyboardFocus": modes, "requestedOpen": open, "searchWindow": {"activeFocus": window}, "input": {"activeFocus": input}});
            (focus("Search"), names)
        };
        // The dock types while its drawer is open, its on-screen keyboard shown or not; a sign-in prompt over it types instead.
        let dock = |open: bool, keys: bool, prompt: Json| {
            let names = json!({"WlrKeyboardFocus": modes, "expanded": open, "root": {"oskWanted": keys}, "expandedPanel": {"loginWindow": prompt}});
            (focus("Sidebar"), names)
        };
        let other = |file: &str, names: Json| {
            let mut names = names;
            names["WlrKeyboardFocus"] = modes.clone();
            (focus(file), names)
        };
        let null = || Json::Null;
        let cases = [
            (search(false, false, false), "none"),
            (search(true, false, false), "click"),
            (search(true, true, false), "all"),
            (search(true, false, true), "all"),
            (dock(false, false, null()), "none"),
            (dock(false, true, null()), "none"),
            (dock(true, false, null()), "all"),
            (dock(true, true, null()), "all"),
            (dock(true, false, json!({})), "none"),
            (dock(true, true, json!({})), "none"),
            (other("Keymap", json!({"open": false})), "none"),
            (other("Keymap", json!({"open": true})), "click"),
            (other("AppMenu", json!({"openMenu": 0})), "click"),
        ];
        let asked: Vec<_> = cases.iter().map(|((code, names), _)| (code.as_str(), names.clone())).collect();
        for (got, ((code, names), want)) in eval(&asked)?.iter().zip(&cases) {
            assert_eq!(got, want, "{code} with {names}");
        }
        rules(&[
            (
                "Search",
                &[r"HyprlandFocusGrab\s*\{[^}]*active:"],
                &[r"HyprlandFocusGrab\s*\{[^}]*visible:"],
                ("active: searchWindow.requestedOpen", "visible: true"),
            ),
            ("Keymap", &[r"HyprlandFocusGrab\s*\{[^}]*active:"], &[r"HyprlandFocusGrab\s*\{[^}]*visible:"], ("HyprlandFocusGrab", "Item")),
        ])
    }),
    ("both drawer shortcuts work while an app or a virtual machine holds the keyboard", || {
        let lua = ["luajit", "lua"].into_iter().find(|p| installed(p));
        let Some(lua) = lua else {
            return skip("lua is not installed");
        };
        let row = setting(&["keybindings", "global", "bindings"]).as_array().unwrap().iter();
        let row = row.clone().find(|r| r["id"].as_str() == Some("app-drawer")).unwrap();
        let key = |name: &str| row[name].as_str().unwrap().to_lowercase();
        let action = setting(&["keybindings", "global", "action_argv", row["action"].as_str().unwrap()]);
        let command: Vec<&str> = action.as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
        let check = |source: &str| -> Check {
            let dir = tempfile::tempdir()?;
            write(&dir.path().join("x.lua"), source);
            let out = run(lua).args([repo().join("src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/binds.lua"), dir.path().join("x.lua")]).args([key("chord")]).ok()?;
            let bound = |key: &str| out.lines().find_map(|l| l.strip_prefix(&format!("{key}\t"))).ok_or(format!("{key} is not bound"));
            for key in [key("chord"), key("bypass")] {
                assert_eq!(bound(&key)?.split('\t').next_back(), Some(command.join(" ").as_str()), "{key}");
                if !bound(&key)?.starts_with("true\ttrue\t") {
                    return Err(format!("{key} is held back").into());
                }
            }
            if !bound("super+q")?.starts_with("false\tfalse\t") || !bound("super+ctrl+super_l")?.starts_with("true\ttrue\ttrue") {
                return Err("another key changed".into());
            }
            // A shortcut's own flags stay, and its table can be used again for another key.
            match bound("again")? {
                "true\trelease=true" => Ok(()),
                other => Err(format!("a shortcut's own flags became {other:?}").into()),
            }
        };
        check(text(LUA))?;
        let main = re(r"local mios_input_always = [^\n]+").replace(text(LUA), "local mios_input_always = {}");
        let bypass = swap(text(LUA), "v.dispatcher,{dont_inhibit=true", "v.dispatcher,{dont_inhibit=false");
        assert_eq!(check(&main).unwrap_err().to_string(), "super+space is held back");
        assert_eq!(check(&bypass).unwrap_err().to_string(), "super+ctrl+space is held back");
        for (from, to, left) in [
            ("for k,v in pairs(flags or {}) do f[k]=v end", "", "false\\trelease=true"),
            ("local f={}", "local f=flags or {}", "true\\t"),
        ] {
            let why = check(&swap(text(LUA), from, to)).unwrap_err().to_string();
            assert!(why.starts_with(&format!("a shortcut's own flags became \"{left}")), "{why}");
        }
        Ok(())
    }),
    ("Search is the one shared glass and nothing changes or covers it", || {
        let source = qs("Search");
        same(&search_errors(source), &[])?;
        let body = "    GlassSurface {\n        id: box\n        anchors.fill: parent\n";
        let fill = "        color: Glass.fill\n";
        let end = "        }\n    }\n    IpcHandler {";
        let window = "    color: \"transparent\"\n";
        let ipc = "    IpcHandler {";
        for anchor in [body, fill, end, window, ipc] {
            assert_eq!(source.matches(anchor).count(), 1, "{anchor:?}");
        }
        let tint = "searchWindow.theme.withAlpha(searchWindow.theme.bg, searchWindow.theme.panelOpacity)";
        let (layer, second) = ("a Rectangle painted on the glass", "a second glass on the glass");
        let fixed = "a fixed colour on the glass";
        // (what to replace, with "@" for the text itself and TINT for a colour from the tokens; what must be found)
        let breaks: &[(&str, &str, &[&str])] = &[
            (body, "@ radius: 14\n", &["the body sets radius: 14"]),
            (body, "@ radius: Glass.radius\n", &["the body sets radius: Glass.radius"]),
            (body, "GlassSurface { id: box; anchors.fill: parent; radius: Glass.radius\n", &["the body sets radius: Glass.radius"]),
            (body, "Rectangle { id: box; anchors.fill: parent\n", &["the body is a Rectangle"]),
            (body, "@ opacity: 0.85\n", &["the body sets opacity: 0.85"]),
            (body, "@ Component.onCompleted: box.radius = Glass.radius\n", &["box is changed by a script"]),
            (body, "GlassSurface { id: box; anchors.centerIn: parent\n", &["no glass fills the window"]),
            (body, "component GlassSurface: Rectangle { radius: 14; color: \"#cc101014\" }\n@", &["a local GlassSurface", layer, fixed]),
            (fill, "color: TINT\n", &["the body sets color: searchWindow"]),
            (fill, "color: \"#cc101014\"\n", &["the body sets color: \"#cc101014\""]),
            (fill, "", &["the body does not state its fill"]),
            (fill, "@ hairline: true\n borderColor: searchWindow.theme.outlineColor\n", &["the body sets hairline", "the body sets borderColor"]),
            (fill, "@ border { width: 1; color: searchWindow.theme.outlineColor }\n", &["the body sets border.width", "the body sets border.color"]),
            (
                fill,
                "@ states: State { name: \"open\"; when: searchWindow.query.length > 0; PropertyChanges { target: box; radius: 14 } }\n",
                &["box is changed by a PropertyChanges: radius"],
            ),
            (
                fill,
                "@ states: [State { when: true; PropertyChanges { box.radius: Glass.radius } }]\n",
                &["box is changed by a PropertyChanges: radius"],
            ),
            (fill, "@ NumberAnimation on radius { to: Glass.radius }\n", &["box is changed by a NumberAnimation: radius"]),
            (
                ipc,
                "StateGroup {\n states: State {\n when: true\n PropertyChanges {\n target: box\n radius: Glass.radius\n color: TINT\n }\n }\n }\n@",
                &["box is changed by a PropertyChanges: radius", "box is changed by a PropertyChanges: color"],
            ),
            (
                ipc,
                "transitions: Transition { PropertyAction { target: box; property: \"color\"; value: Glass.fillHex } }\n@",
                &["box is changed by a PropertyAction: color"],
            ),
            (
                ipc,
                "ColorAnimation { running: true; target: box; properties: \"color\"; to: \"#cc101014\" }\n@",
                &["box is changed by a ColorAnimation: color"],
            ),
            (ipc, "Binding { target: box; property: \"radius\"; value: 3 }\n@", &["box is changed by a Binding: radius"]),
            (end, "}\n Rectangle { anchors.fill: parent; radius: 14; color: \"#33000000\" }\n }\n IpcHandler {", &[layer, fixed]),
            (end, "}\n Rectangle {\n anchors.fill: parent\n z: -1\n color: \"#33000000\"\n }\n }\n IpcHandler {", &[layer, fixed]),
            (end, "}\n Item {\n anchors.fill: parent\n Rectangle {\n anchors { fill: parent }\n color: TINT\n }\n }\n }\n IpcHandler {", &[layer]),
            (fill, "@ Rectangle {\n anchors.fill: parent\n radius: box.radius\n color: TINT\n }\n", &[layer]),
            (fill, "@ GlassSurface { anchors.fill: parent; color: \"#33000000\" }\n", &[second, fixed]),
            (fill, "@ GlassSurface { width: searchWindow.theme.appIcon; height: width; color: \"#33000000\" }\n", &[fixed]),
            (fill, "@ GlassSurface {\n anchors.fill: parent\n color: TINT\n }\n", &[second]),
            (ipc, "GlassSurface { width: parent.width; height: parent.height; color: TINT }\n@", &[second]),
            (ipc, "Rectangle { anchors.fill: parent; color: TINT }\n@", &[layer]),
            (window, "@ property alias glassRadius: box.radius\n", &["handed out: property alias glassRadius"]),
            (window, "color: Qt.rgba(0, 0, 0, 0.3)\n", &["the window is tinted"]),
            (window, "@ Component.onCompleted: searchWindow.color = TINT\n", &["searchWindow is changed by a script"]),
            (
                ipc,
                "states: State { when: true; PropertyChanges { target: searchWindow; color: TINT } }\n@",
                &["searchWindow is changed by a PropertyChanges: color"],
            ),
            // None of these touches the glass.
            (body, "@ // radius: 14\n", &[]),
            (body, "GlassSurface {\n id: box\n anchors { fill: parent }\n", &[]),
            (fill, "@ states: State { when: true; PropertyChanges { target: input; color: searchWindow.theme.accent } }\n", &[]),
            (fill, "@ states: State { when: true; PropertyChanges { target: box; clip: false } }\n", &[]),
            (fill, "@ GlassSurface { width: searchWindow.theme.appIcon; height: width; color: TINT }\n", &[]),
            (window, "@ property alias queryText: input.text\n", &[]),
            (ipc, "states: State { when: true; PropertyChanges { target: searchWindow; implicitWidth: searchWindow.theme.searchWidth } }\n@", &[]),
        ];
        for (anchor, new, wanted) in breaks {
            let broken = swap(source, anchor, &new.replace('@', anchor).replace("TINT", tint));
            same(&search_errors(&broken), wanted).map_err(|e| format!("{new}: {e}"))?;
        }
        has(source, &["radius: Math.min(Glass.inner(box.radius, Glass.panelPad), Glass.capsule(width,height))"])
    }),
    ("glass defaults, rounded highlights and compositor blur are the shared ones", || {
        let effects = "usr/share/mios/hypr/hyprland-effects.conf";
        rules(&[
            (
                "GlassSurface",
                &[r"(?m)^\s*property color color: Glass\.fill$", "id: innerSpecular"],
                &[],
                ("property color color: Glass.fill", "property color color: Glass.theme.bg"),
            ),
            (
                "GlassSurface",
                &[r"(?m)^\s*property real radius: Glass\.corner\(Math\.min\(width, height\)\)$"],
                &[],
                ("property real radius: Glass.corner(Math.min(width, height))", "property real radius: 12"),
            ),
            ("GlassSurface", &["property bool specular:", "specularColor", "rimColor"], &[], ("specularColor", "shine")),
            (effects, &[r"layerrule = blur, quickshell", r"layerrule = xray 0, quickshell"], &[], ("blur, quickshell", "noanim, quickshell")),
            (effects, &[r"layerrule = blur, \^\(mios-\.\*\)\$", r"layerrule = xray 0, \^\(mios-\.\*\)\$"], &[], ("xray 0", "xray 1")),
            (
                "Glass",
                &["readonly property real radius:", "readonly property real innerRadius:", "readonly property real pillRadius:"],
                &[],
                ("real pillRadius", "real pill"),
            ),
            (
                "DockPreview",
                &[r"GlassSurface \{[^{}]*anchors\.bottom: parent\.bottom[^{}]*radius: Glass\.cornerFor\(height\)"],
                &[r"Rectangle\s*\{[^}]*anchors\.bottom:\s*parent\.bottom"],
                ("GlassSurface {", "Rectangle {"),
            ),
            ("Sidebar", &[r"radius: Glass\.cornerFor\(height\)"], &[], ("radius: Glass.cornerFor(height)", "")),
            (
                "NotificationCenter",
                &[r"radius: Glass\.inner\(Glass\.radius, Glass\.panelPad\)", "specular: true"],
                &[r"(?m)^\s*radius\s*:\s*Glass\.radius\s*$"],
                ("Glass.inner(Glass.radius, Glass.panelPad)", "Glass.radius"),
            ),
            (
                "Search",
                &[
                    "/usr/share/icons/hicolor/scalable/actions/mios-app-search-symbolic.svg",
                    r"visible: status === Image\.Ready",
                    r"searchGlyph\.width \+ Glass\.gap : 0",
                    r"Accessible\.name: placeholder\.text",
                    r"Accessible\.ignored: true",
                    r"colorizationColor: searchWindow\.theme\.subtle",
                ],
                &[],
                ("visible: status === Image.Ready", "visible: true"),
            ),
        ])
    }),
    ("the displays app imports only from its own folder", || {
        // Quickshell refuses a script outside the folder it starts from, and the app then does not open.
        let folder = "usr/share/mios/displays";
        let import = Regex::new(r#"(?m)^import "([^"]+)""#)?;
        let names = import.captures_iter(text(&format!("{folder}/Displays.qml")));
        let names: Vec<_> = names.map(|name| name.extract::<1>().1[0]).collect();
        assert!(names.contains(&"Brightness.js"), "{names:?}");
        for name in names {
            assert!(!name.contains("..") && repo().join(folder).join(name).exists(), "{name}");
        }
        Ok(())
    }),
    ("greeter, displays, launcher and window corners share the shell's rounding", || {
        let radius = number(&shipped(), "desktop.hyprland.config.decoration.rounding");
        let pad = Tokens::of(&shipped()).panel_pad();
        let (outer, inner) = (
            format!(r"window \{{[^}}]*border-radius: {radius}px;[^}}]*padding: {pad}px;"),
            format!(r"element \{{[^}}]*border-radius: {}px;", radius - pad),
        );
        let (greeter, displays) = ("usr/share/mios/greeter", "usr/share/mios/displays/Displays.qml");
        let own: &[&str] = &[
            r"(?m)^\s*border\.width\s*:\s*1\s*$",
            r"(?m)^\s*radius\s*:\s*(?:height\s*/\s*2|parent\.radius|theme\.edgeMargin\b|Math\.min\(theme\.radius,\s*28\))",
        ];
        let named = |name: &str| format!("{greeter}/{name}.qml");
        rules(&[
            (
                "usr/share/mios/hyprland/hyprland.conf",
                &[&format!(r"(?m)^\s*rounding = {radius}$")],
                &[],
                (&format!("rounding = {radius}"), "rounding = 12"),
            ),
            ("usr/share/mios/rofi/config.rasi", &[&outer, &inner], &[], ("padding: 14px", "padding: 8px")),
            // The button and the field are the shared glass, so they get its clamped radius by not setting one.
            (
                &named("GlassButton"),
                &[r"(?m)^GlassSurface \{"],
                &[own[0], r"(?m)^\s*radius\s*:"],
                ("    id: button", "    id: button\n    radius: height / 2"),
            ),
            (
                &named("GlassField"),
                &[r"GlassSurface \{\s*id: box"],
                &[own[0], r"(?m)^\s*radius\s*:"],
                ("        id: box", "        id: box\n        border.width: 1"),
            ),
            (
                &named("Glass"),
                &[r"function corner\(h\) \{ return Math\.min\(design\.radius_px, Math\.max\(0, h\) / 2\) \}"],
                &[],
                ("Math.min(design.radius_px,", "Math.max(design.radius_px,"),
            ),
            (&named("shell"), &[r"GlassSurface \{"], own, ("GlassSurface {", "GlassSurface {\n radius: Math.min(theme.radius, 28)\n")),
            (
                displays,
                &[r"function cornerFor\(h\) \{ return Math\.min\(theme\.radius,", r"function innerRadius\("],
                own,
                ("radius: root.cornerFor(height)", "radius: theme.edgeMargin"),
            ),
        ])?;
        let shared = fs::canonicalize(repo().join(named("GlassSurface")))?;
        assert_eq!(shared, fs::canonicalize(repo().join(QS).join("GlassSurface.qml"))?);
        for strength in ["blur_strength", "refraction_strength", "fresnel_strength", "specular_strength", "bevel_strength"] {
            assert!(number(&shipped(), &format!("desktop.hyprland.hyprglass.presets.mios.{strength}")) > 0.0, "{strength}");
        }
        assert_eq!(setting(&["desktop", "hyprland", "hyprglass", "enabled"]).as_bool(), Some(true));
        Ok(())
    }),
    ("windows keep the same gap to the top bar and to the dock", || {
        let gap = Tokens::of(&shipped()).gap;
        // The room between a surface and a maximized window: the reserved zone less the surface's own height.
        let room = |file: &str, height: &str, ui: f64, hidden: bool, break_gap: bool| -> Any<(f64, f64)> {
            let code = qml_code(qs(file));
            let objects = qml_objects(&code);
            let object = objects.iter().find(|o| o.get("exclusiveZone").is_some_and(|z| z.contains("zoneFor("))).ok_or("no zone")?;
            let mut zone = object.get("exclusiveZone").unwrap().to_string();
            if break_gap {
                zone = swap(&zone, "Glass.gap", "0");
            }
            let script = format!("(() => {{ {}; return {zone} }})()", block(&code, "function zoneFor("));
            let names = json!({"overFullscreen": hidden, "reserveNone": hidden, "Glass": {"gap": gap}, "ui": ui, "reserveNudge": 0, height: 40});
            let got = eval(&[(&script, names)])?[0].as_f64().unwrap();
            Ok((got, got - (40.0 * ui).round()))
        };
        for (file, height, margin) in [("PanelWindow", "rowHeight", "islandTop"), ("Sidebar", "compactHeight", "Math.round(Glass.gap * ui)")] {
            for ui in [1.0, 1.5] {
                assert_eq!(room(file, height, ui, false, false)?.1, gap * ui, "{file} at {ui}");
            }
            assert_eq!(room(file, height, 1.0, true, false)?.0, 0.0, "{file} reserves room over a fullscreen window");
            assert_eq!(room(file, height, 1.0, false, true)?.1, 0.0);
            has(qs(file), &[margin])?;
        }
        has(qs("PanelWindow"), &["property real islandTop"])?;
        // The menu pills end one gap before the status island; a maximized window is not a fullscreen one.
        let menu = qml_objects(&qml_code(qs("AppMenu")));
        let width = menu[0].get("maxWidth").unwrap();
        let names = json!({"island": {"x": 500}, "rowLeft": 100, "Glass": {"gap": gap}});
        assert_eq!(eval(&[(width, names)])?[0].as_f64(), Some(400.0 - gap));
        let reveal = block(qs("EdgeReveal"), "readonly property bool fullscreen:");
        let reveal = format!("(() => {})()", swap(reveal, "readonly property bool fullscreen:", ""));
        let shown = |mode: u8| {
            let script = reveal
                .replace("Hyprland.toplevels.values", &format!("[{{lastIpcObject: {{workspace: {{id: 1}}, monitor: 0, fullscreen: {mode}}}}}]"));
            eval(&[(&script, json!({"monitor": {"id": 0, "activeWorkspace": {"id": 1}, "lastIpcObject": {}}}))])
        };
        assert_eq!([shown(1)?, shown(2)?], [[json!(false)], [json!(true)]]);
        Ok(())
    }),
    ("an app grows out of its icon, or out of the dock when the icon is unknown", || {
        let code = qml_code(qs("Sidebar"));
        let script = |id: &str| format!("({})({{id: '{id}'}})", block(&code, "function rectForEntry("));
        let names = |icons: Json| json!({"dock": {"lampGeometry": {"icons": icons}, "theme": {"dockHeight": 56}}, "root": {"screen": {"name": "A", "width": 1920, "height": 1080}, "monX": 100, "monY": 50}});
        let lamp = "(() => { const DockLamp = {outputs: {}, stripDesktop: id => id}; return ";
        let icon = json!([{"app_id": "known", "rect": [7, 8, 9, 10]}]);
        let run = |id: &str, icons: &Json| eval(&[(&format!("{lamp}{} }})()", script(id)), names(icons.clone()))]);
        assert_eq!(run("known", &icon)?[0], json!([7, 8, 9, 10]));
        assert_eq!(run("other", &icon)?[0], json!([804, 1066, 512, 56]), "the bottom middle of the screen");
        // A measured place wins; else the published icon, else that screen's dock, else another screen's.
        let published = qml_code(qs("DockLamp"));
        let record = block(&published, "function recordLaunch(");
        let origin = |record: &str, place: &Json, outputs: &Json| -> Any<Json> {
            let code = format!("(() => {{ let pendingLaunches = [], launchSeq = 0; const launchWriter = {{setText() {{}}}}
                const stripDesktop = id => id.replace(/\\.desktop$/, ''), classesForEntry = () => []
                return ({record})({{id: 'known.desktop'}}, 'B', place).rect }})()");
            let names = json!({"place": place, "lamp": {"outputs": outputs}});
            Ok(eval(&[(&code, names)])?.remove(0))
        };
        let (own, dock, far) = (json!([7, 8, 9, 10]), json!([1, 2, 3, 4]), json!([5, 5, 5, 5]));
        let with_icon = json!({"B": {"icons": [{"app_id": "other", "rect": far}, {"app_id": "known", "rect": own}], "dock_rect": dock}});
        let without = json!({"A": {"icons": [{"app_id": "known", "rect": far}]}, "B": {"icons": [], "dock_rect": dock}});
        let elsewhere = json!({"A": {"icons": [{"desktop_id": "known.desktop", "rect": far}], "dock_rect": dock}});
        let measured = json!([50, 60, 70, 80]);
        let unmeasured = [json!([]), json!(null), json!([0, 0, 0, 0]), json!([0, 0, 48, 48]), json!([5, 6, 0, 8]), json!([5, 6, 7, "8"])];
        let check = |record: &str| -> Check {
            assert_eq!(origin(record, &measured, &with_icon)?, measured, "the measured place was lost");
            for place in &unmeasured {
                for (outputs, want) in [(&with_icon, &own), (&without, &dock), (&elsewhere, &far)] {
                    let got = origin(record, place, outputs)?;
                    if got != *want {
                        return Err(format!("from {place} an app grows out of {got}, not {want}").into());
                    }
                }
            }
            Ok(())
        };
        check(record)?;
        for (from, to) in [
            ("box[2] > 0 && box[3] > 0", "true"),
            ("ic.app_id === appId", "true"),
            ("if (!r && out && Array.isArray(out.dock_rect)", "if (false && Array.isArray(out.dock_rect)"),
            ("for (const k in lamp.outputs)", "for (const k in {})"),
        ] {
            assert!(check(&swap(record, from, to)).is_err(), "unnoticed: {from} -> {to}");
        }
        rules(&[
            (
                "AppLaunch",
                &[r"DockLamp\.recordLaunch\(entry, targetOutput, check\.iconRect\)"],
                &[],
                ("DockLamp.recordLaunch(entry, targetOutput, check.iconRect)", ""),
            ),
            (
                "Sidebar",
                &[r"AppLaunch\.launch\(entry, outName, rect\)\s+shellState\.drawerOpen = false"],
                &[r"return \[0, 0, 48, 48\]"],
                ("shellState.drawerOpen = false", ""),
            ),
        ])
    }),
    ("the drawer types with the shell's own on-screen keyboard", || {
        let keys = ["Esc", "Tab", "Ctrl", "Alt", "Super", "←", "↑", "↓", "→", "|", "/", "-"].map(|k| format!("\"{}\"", regex::escape(k)));
        rules(&[
            ("KeyboardLayout", &keys.each_ref().map(|k| k.as_str()), &[], ("\"Esc\"", "\"\"")),
            (
                "VirtualKeyboard",
                &[r"KeyboardLayout \{", "function dispatchChar", r"targetInput\.text = ", r"hl\.dsp\.send_shortcut\("],
                &[],
                ("hl.dsp.send_shortcut(", "wtype("),
            ),
            ("DockExpanded", &[r"VirtualKeyboard \{[^{}]*visible: ex\.oskShown"], &[], ("visible: ex.oskShown", "visible: true")),
            ("Sidebar", &[], &[r#"command: \[DockConfig\.backend, "dock", "osk""#, r"sm\.puri\.OSK0"], ("import QtQuick\n", "import QtQuick // sm.puri.OSK0\n")),
        ])
    }),
    ("apps start as GNOME apps through the native launcher, by their own command", || {
        let dir = tempfile::tempdir()?;
        stand_in(dir.path(), "mios-gen", "#!/bin/sh\necho \"$XDG_CURRENT_DESKTOP\"\nfor a; do echo \"$a\"; done\n");
        for (desktop, want) in [("", "Hyprland:GNOME:Phosh"), ("X", "X:GNOME:Phosh"), ("ubuntu:GNOME", "ubuntu:GNOME")] {
            let launch = run("sh").args(["usr/libexec/mios/mios-desktop-launch", "launch", "org.gnome.Calls.desktop", "two words"]);
            let out = launch.path_first(dir.path()).env("XDG_CURRENT_DESKTOP", desktop).ok()?;
            assert_eq!(out, format!("{want}\ndesktop-dispatch\n--root\n/\n--\norg.gnome.Calls.desktop\ntwo words\n"));
        }
        // An entry with a command is never handed to D-Bus, which would start some apps without a window.
        let source = text("tools/native/mios-gen/src/app_preflight.rs");
        let by_command = |source: &str| {
            let body = block(source, "fn dispatch_exec(");
            let guard = re(r#"if !fields\.get\("Exec"\)\.is_some_and\(\|s\| !s\.is_empty\(\)\)[^{]*\{\s*return dispatch_activation\("#);
            guard.is_match(body)
                && !body.contains("DBusActivatable")
                && body.matches("dispatch_activation(").count() == 1
                && body.contains("Command::new(&argv[0])")
        };
        assert!(by_command(source));
        let also = "|| fields.get(\"DBusActivatable\").is_some_and(|s| s == \"true\")\n        || multiple_single_resources(fields, args)?";
        assert!(!by_command(&swap(source, "|| multiple_single_resources(fields, args)?", also)));
        Ok(())
    }),
    ("a browser gets its desktop entry's arguments whole and its exit code comes back", || {
        let desk = Desk::new(&shipped());
        let tool = stand_in(&desk.at("bin"), "record", "#!/bin/sh\nfor a; do echo \"$a\"; done > \"$LOG\"\nexit 17\n");
        let entry = format!(
            "[Desktop Entry]\nName=Fixture\nExec=\"{}\" --branch=stable --command=launch-script.sh --file-forwarding org.example.Browser @@u %u @@\n",
            tool.display()
        );
        write(&desk.at("vendor/applications/fixture-browser.desktop"), &entry);
        let url = "https://example.invalid/$(false)?a=one&b=two words";
        let open = || launcher(&desk, "mios-gui").args(["fixture-browser", "--new-tab", url]).done();
        let done = open()?;
        assert_eq!(done.code, 17, "{done:?}");
        let got = fs::read_to_string(desk.at("log"))?;
        assert_eq!(
            got.lines().collect::<Vec<_>>(),
            ["--branch=stable", "--command=launch-script.sh", "--file-forwarding", "org.example.Browser", "--new-tab", "@@u", url, "@@"]
        );
        // A person's own entry that hides the app wins over the shipped one.
        write(&desk.at("user/applications/fixture-browser.desktop"), "[Desktop Entry]\nHidden=true\nExec=true\n");
        fs::remove_file(desk.at("log"))?;
        assert_ne!(open()?.code, 0);
        assert!(!desk.at("log").exists());
        Ok(())
    }),
    ("opening an address is not reported as done until the page was seen", || {
        let desk = Desk::new(&shipped());
        let bin = desk.at("bin");
        stand_in(&bin, "mios-browser", "#!/bin/sh\necho 'Flags: --new-tab'\n");
        stand_in(&bin, "mios-gui", "#!/bin/sh\ntouch \"$LOG\"\nexit \"$CODE\"\n");
        stand_in(&bin, "mios-window-active", "#!/bin/sh\necho '{\"summary\":\"presented\"}'\n");
        let url = "https://example.invalid/a?quoted=\"yes\"&x=two words";
        for code in ["0", "3", "7"] {
            let done = launcher(&desk, "mios-open-url").args([url, "fixture-browser"]).env("CODE", code).done()?;
            assert_ne!(done.code, 0, "{done:?}");
            lacks(&done.out, &["\"success\": true", "already-running"])?;
            if code != "7" {
                let said: Json = serde_json::from_str(&done.out)?;
                let want = json!({"success": false, "navigation_verified": false, "url": url});
                assert!(want.as_object().unwrap().iter().all(|(k, v)| said[k] == *v), "{said}");
                assert_eq!(said["error"]["code"], "navigation_unverified");
            }
        }
        // A browser that is this very script would open itself for ever.
        fs::remove_file(desk.at("log"))?;
        let script = repo().join("usr/libexec/mios/mios-open-url");
        std::os::unix::fs::symlink(script, bin.join("browser-handler"))?;
        let done = launcher(&desk, "mios-open-url").args(["https://example.invalid/", "browser-handler"]).done()?;
        assert_ne!(done.code, 0);
        has(&done.err, &["recursive browser handler"])?;
        assert!(!desk.at("log").exists());
        Ok(())
    }),
    ("a new tab counts as opened only when the browser names its address", || {
        let source = text("usr/libexec/mios/mios-open-url");
        let source = source.split_once("- \"$_cdp_port\" \"$URL\" <<'PYEOF'").ok_or("no tab script")?.1;
        let script = source.split_once('\n').unwrap().1.split_once("\nPYEOF").unwrap().0;
        if !installed("python3") {
            return skip("python3 is not installed");
        }
        let url = "https://example.invalid/observed";
        for (answer, opened) in [
            (json!({"id": "target", "url": url}), true),
            (json!({"id": "target", "url": "about:blank"}), false),
            (json!({"url": url}), false),
            (json!({}), false),
        ] {
            let server = TcpListener::bind("127.0.0.1:0")?;
            let port = server.local_addr()?.port().to_string();
            let body = answer.to_string();
            thread::spawn(move || {
                for client in server.incoming().take(2) {
                    let mut client = client?;
                    let _ = client.read(&mut [0; 4096])?;
                    write!(client, "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())?;
                }
                std::io::Result::Ok(())
            });
            let done = run("python3").args(["-c", script, &port, url]).done()?;
            assert_eq!(done.code == 0, opened, "{answer}: {done:?}");
        }
        Ok(())
    }),
    ("mobile tabs and the dock write out no colour or corner", || {
        let value = re(r##"#[0-9a-fA-F]{6,8}\b|\b(?:color|fill|fillColor|[a-zA-Z]*[rR]adius|ro|ri|rf)\s*:\s*(?:-?\d|"([^"]*)")"##);
        let input = re(r"^\s*property\s+\w+\s+\w+\s*:\s*0\s*$");
        let written = |source: &str| -> Vec<String> {
            let code = source.lines().map(|l| l.split("//").next().unwrap());
            let literal = |l: &&str| value.captures_iter(l).any(|c| c.get(1).is_none_or(|v| v.as_str() != "transparent"));
            code.filter(|l| literal(l) && !input.is_match(l)).map(String::from).collect()
        };
        let between = |source: &'static str, from: &str, to: &str| {
            let rest = &source[source.find(from).unwrap()..];
            &rest[..rest.find(to).unwrap()]
        };
        let tabs = between(qs("PanelWindow"), "component Tab", "id: row\n");
        let dock = between(qs("Sidebar"), "property real fillOpacity", "focus: dock.expanded");
        for source in [qs("Glass"), qs("ControlsTab"), qs("ControlDot"), tabs, dock] {
            same(&written(source), &[])?;
        }
        for (line, bad) in [
            ("fill: \"#282262\"", true),
            ("readonly property real ro: 28", true),
            ("color: \"#DC271B\"", true),
            ("radius: 14", true),
            ("innerRadius: 14", true),
            ("property real windowRadius: 28", true),
            ("color: \"navy\"", true),
            ("readonly property color fill: Glass.fill", false),
            ("property real windowRadius: 0  // input", false),
            ("color: \"transparent\"", false),
        ] {
            assert_eq!(!written(line).is_empty(), bad, "{line}");
        }
        rules(&[
            ("PanelWindow", &[r"Mobile\.isMobile\(screen\.name\)"], &[], ("Mobile.isMobile(screen.name)", "false")),
            ("Sidebar", &[r"Mobile\.isMobile\(screen\.name\)"], &[], ("Mobile.isMobile(screen.name)", "false")),
        ])
    }),
    ("the mobile settings name no single output and only motions that exist", || {
        let check = |data: &toml::Value| -> Vec<String> {
            let mobile = |key: &str| at(data, &format!("desktop.mobile.{key}"));
            let list = |key: &str| -> Vec<String> {
                let found = mobile(key).and_then(|v| v.as_array()).cloned().unwrap_or_default();
                found.iter().map(|v| v.as_str().unwrap_or_default().into()).collect()
            };
            let mut out = Vec::new();
            if mobile("breakpoint_px").and_then(|v| v.as_integer()) != Some(900)
                || ["enabled", "portrait"].iter().any(|k| mobile(k).and_then(|v| v.as_bool()) != Some(true))
            {
                out.push("the phone rule changed".to_string());
            }
            let mut applies_to = list("applies_to");
            applies_to.sort();
            if applies_to != ["local", "remote"] {
                out.push("applies_to is not local and remote".into());
            }
            let name = re(r"^[A-Za-z0-9_-]+$");
            if list("remote_name_prefixes").iter().any(|p| re(CONNECTOR).is_match(p) || !name.is_match(p)) {
                out.push("a prefix is one output's name".into());
            }
            let controls = mobile("window_controls").unwrap().as_array().unwrap();
            if controls.len() != 3 {
                out.push("the tabs have not three controls".into());
            }
            if controls.iter().any(|c| !c["action"].as_str().unwrap().contains("{address}")) {
                out.push("a window control has no target".into());
            }
            let motions = at(data, "desktop.hyprland.animations").unwrap().as_array().unwrap();
            let known = |leaf: &String| motions.iter().any(|m| m["leaf"].as_str() == Some(leaf));
            let mut used = list("island_hold");
            used.push(mobile("island_motion").unwrap().as_str().unwrap().into());
            if used.len() < 2 || !used.iter().all(known) {
                out.push("a motion does not exist".into());
            }
            if number(data, "desktop.hyprland.hyprbars.mobile.touch_target") < 44.0 {
                out.push("the tabs are too small for a finger".into());
            }
            out
        };
        same(&check(&shipped()), &[])?;
        for (change, wanted) in [
            ("desktop.mobile.breakpoint_px = 0", "the phone rule"),
            ("desktop.mobile.applies_to = ['phone']", "applies_to"),
            ("desktop.mobile.applies_to = ['remote']", "applies_to"),
            ("desktop.mobile.applies_to = ['local']", "applies_to"),
            ("desktop.mobile.remote_name_prefixes = ['HEADLESS-MIOS-RDP']", "a prefix"),
            ("desktop.mobile.window_controls = []", "the tabs have not"),
            ("desktop.mobile.window_controls.0.action = 'close'", "a window control"),
            ("desktop.mobile.island_motion = 'nosuch'", "a motion"),
            ("desktop.hyprland.hyprbars.mobile.touch_target = 30", "the tabs"),
        ] {
            same(&check(&changed(change)), &[wanted])?;
        }
        // The rendered profile finds outputs by rule, not by name, and never calls out to the compositor's own client.
        let profile = text(LUA).split_once("-- MiOS mobile layout profile").unwrap().1;
        let profile = profile.split_once("-- end MiOS mobile layout profile").unwrap().0;
        let code: Vec<&str> = profile.lines().filter(|l| !l.contains("local config_json")).collect();
        assert!(code.iter().any(|l| l.contains("mios-mobile-outputs.json")));
        assert!(!code.iter().any(|l| l.contains("hyprctl") || re(CONNECTOR).is_match(l)));
        Ok(())
    }),
    ("every shell, greeter and displays file is valid QML", || {
        let Some(lint) = ["qmllint", "/usr/lib64/qt6/bin/qmllint"].into_iter().find(|p| installed(p)) else {
            return skip("qmllint is not installed");
        };
        let check = |paths: Vec<String>| -> Any<String> {
            let done = run(lint).args(["--bare"]).args(paths).limit(110).done()?;
            let all = done.out + &done.err;
            // Qt 6.8 names the place and the token it expected, but no category.
            let bad = re(r"\[syntax\]|Error:|\.qml:\d+:\d+: Expected token");
            Ok(all.lines().filter(|l| bad.is_match(l)).collect::<Vec<_>>().join("\n"))
        };
        let shell = files(r"^usr/share/mios/(?:quickshell|greeter|displays)/[^/]+\.qml$");
        assert_eq!(check(shell.iter().map(|p| p.to_string()).collect())?, "");
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("Bad.qml"), "import QtQuick\nItem { property bool x: ( }\n");
        let said = check(vec![dir.path().join("Bad.qml").display().to_string()])?;
        assert!(re(r"\[syntax\]|Bad\.qml:\d+:\d+: Expected token").is_match(&said), "{said}");
        Ok(())
    }),
    ("mobile tabs get their size, colour and corners from the settings", || {
        let desk = |data: &toml::Value| -> Any<Desk> {
            let desk = Desk::new(data);
            desk.bridge()?;
            Ok(desk)
        };
        let read = |desk: &Desk, edits: &[_]| Probe { desk: Some(desk), edits, ..Default::default() }.read();
        // The shipped settings also have to give what the compositor's own window controls got.
        let real = desk(&shipped())?;
        let got = read(&real, &[])?;
        same(&differ(&got, &tab_values(&shipped())), &[])?;
        let lua = |pattern: &str| re(pattern).captures(text(LUA)).ok_or(format!("the Hyprland file has no {pattern}"));
        let pill = lua(r#"\["pill_color"\] = "rgba\((\w{6})(\w{2})\)""#)?;
        let close = lua(
            r#"add_button\(\{\["bg_color"\] = "rgb\((\w{6})\)", \["fg_color"\] = "rgb\((\w{6})\)", \["size"\] = (\d+), \["icon"\] = "[^"]*", \["action"\] = "[^"]*window\.close"#,
        )?;
        let drawn = json!({
            "fill": format!("#{}{}", &pill[2], &pill[1]), "close": format!("#{}", &close[1]), "icon": format!("#{}", &close[2]),
            "close_size": close[3].parse::<f64>()?, "rounding": lua(r#"\["rounding"\] = (\d+)"#)?[1].parse::<f64>()?,
        });
        same(&differ(&got, &drawn), &[])?;
        let (odd, want) = (desk(&odd_settings())?, tab_values(&odd_settings()));
        same(&differ(&read(&odd, &[])?, &want), &[])?;
        for (file, from, to, wrong) in [
            ("Glass.qml", "closeButton.size + 2 * pillPadding", "32", &["dot_x", "tab_w"][..]),
            ("ControlsTab.qml", "readonly property color fill: Glass.fill", "readonly property color fill: \"#80282262\"", &["fill"]),
            ("ControlDot.qml", "color: dot.button.color || \"transparent\"", "color: \"#DC271B\"", &["close", "menu"]),
            ("ControlsTab.qml", "Glass.tabCorner(rowHeight, windowRadius)", "14", &["corner"]),
        ] {
            let found = differ(&read(&odd, &[(file, from, to)])?, &want);
            same(&found, wrong).map_err(|e| format!("{file} with {to}: {e}"))?;
        }
        Ok(())
    }),
    ("the shell knows phones and remote outputs from the first read", || {
        let mobile = serde_json::to_value(setting(&["desktop", "mobile"]))?;
        let controls = mobile["window_controls"].as_array().unwrap().len();
        assert_eq!(controls, 3);
        let state = |effects: Json, enabled: bool| {
            let mut config = mobile.clone();
            config["enabled"] = json!(enabled);
            config["remote_effects"] = effects;
            json!({"version": 1, "config": config, "outputs": {"HDMI-A-1": {"mobile": false, "origin": "local"}, "HEADLESS-MIOS-RDP": {"mobile": true, "origin": "remote"}}})
        };
        let effects = |on: bool, place: &str| json!({"enabled": on, "applies_to": [place], "preset": "mios-remote", "base_preset": "mios"});
        let verdict = |phone: bool, remote: bool, desk: bool| {
            let name = |base: &str, on: bool| format!("mios-{base}{}", if on { "-remote" } else { "" });
            let level = |on: bool| if on { "lite" } else { "full" };
            json!({"phone": name("topbar", remote), "dock": name("dock", remote), "desk": name("topbar", desk), "unknown": "mios-topbar",
                "effects": level(remote), "desk_effects": level(desk), "mobile": phone, "desk_mobile": false, "controls": controls})
        };
        let first = state(effects(true, "remote"), true);
        let then =
            json!([state(Json::Null, true), state(effects(false, "remote"), true), state(effects(true, "local"), true), state(Json::Null, false)]);
        let got = Probe { state: Some(&first.to_string()), then, ..Default::default() }.read()?;
        assert_eq!(got["first"], verdict(true, true, false));
        let want = json!([verdict(true, false, false), verdict(true, false, false), verdict(true, false, true), verdict(false, false, false)]);
        assert_eq!(got["states"], want);
        // Read a moment later, the first surfaces would have been made for a desktop.
        let late = [("Mobile.qml", "blockLoading: true", "blockLoading: false"), ("Mobile.qml", "mobile.parse(file.text()); ", "")];
        let got = Probe { state: Some(&first.to_string()), edits: &late, ..Default::default() }.read()?;
        assert_eq!([&got["first"]["phone"], &got["first"]["mobile"]], [&json!("mios-topbar"), &json!(false)]);
        // No verdict, or half a file, means a desktop, and settings that cannot be read are not called loaded.
        for state in [None, Some("{not json")] {
            let got = Probe { state, ..Default::default() }.read()?;
            let mut want = verdict(false, false, false);
            want["controls"] = json!(0);
            assert_eq!([&got["first"], &got["panel"], &got["dock"], &got["loaded"]], [&want, &json!(true), &json!(true), &json!(false)]);
        }
        Ok(())
    }),
];
