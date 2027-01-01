// AI-hint: Renders the Hyprland and Sway configs from mios.toml, checks or rewrites the installed copies, and reloads the compositor.
// AI-related: usr/share/mios/hyprland/hyprland.conf, usr/share/mios/sway/config, automation/65-bake-hyprland.sh, automation/98-drift-checks.sh
use crate::support::{at, config, quiet_pipe, run, Finished, Json, Outcome};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[(NAME, main)];

const NAME: &str = "wm_config_gen.py";
const USAGE: &str = "usage: wm_config_gen.py [-h] [--wm {hyprland,sway,all}] [--out-dir OUT_DIR] [--gaps-in GAPS_IN]
                        [--gaps-out GAPS_OUT] [--border-size BORDER_SIZE]
                        [--check-fixture ROOT | --write-fixture ROOT] [--reload] [--dry-run] [--mock] [--json]";
const HELP: &str = "
MiOS Hyprland & Sway Window Manager Configuration Generator

options:
  -h, --help            show this help message and exit
  --wm {hyprland,sway,all}
                        Target window manager (default all)
  --out-dir OUT_DIR     Output root directory for WM configs
  --gaps-in GAPS_IN     Inner gaps in pixels (default [theme.edge].wm_gaps_inner_px)
  --gaps-out GAPS_OUT   Outer gaps in pixels (default [theme.edge].wm_gaps_outer_px)
  --border-size BORDER_SIZE
                        Border width in pixels (default [theme.edge].wm_border_px)
  --check-fixture ROOT  Diff ROOT/usr/share/mios/{hyprland/hyprland.conf,sway/config} against the vendor-tier render
  --write-fixture ROOT  Regenerate those files under ROOT from the vendor tier
  --reload              Trigger hot-reload of active compositor
  --dry-run             Simulate execution without writing files
  --mock                Deterministic mock execution for CI
  --json                Format output as JSON dictionary";

/// Inner gaps, outer gaps and border width.
type Geometry = [i64; 3];

fn shown(value: Option<&Value>) -> String {
    value.map_or("a missing value".into(), Value::to_string)
}

fn whole(data: &Value, table: &str, key: &str) -> Outcome<i64> {
    let found = at(data, &format!("{table}.{key}"));
    let value = found.and_then(Value::as_integer).filter(|n| *n >= 0);
    value.ok_or_else(|| {
        format!(
            "[{table}].{key}: {} is not a non-negative integer",
            shown(found)
        )
        .into()
    })
}

/// The given pixels; when any is left out, all of [theme.edge].wm_* must be valid.
fn geometry(data: &Value, given: [Option<i64>; 3]) -> Outcome<Geometry> {
    if let [Some(inner), Some(outer), Some(border)] = given {
        return Ok([inner, outer, border]);
    }
    let edge = |key| whole(data, "theme.edge", key);
    let ssot = [
        edge("wm_gaps_inner_px")?,
        edge("wm_gaps_outer_px")?,
        edge("wm_border_px")?,
    ];
    Ok([0, 1, 2].map(|i| given[i].unwrap_or(ssot[i])))
}

fn hex<'a>(data: &'a Value, key: &str, digits: usize, what: &str) -> Outcome<&'a str> {
    let found = at(data, &format!("desktop.hyprland.shadow_tint.{key}"));
    let text = found.and_then(Value::as_str);
    text.map(|t| {
        if digits == 6 {
            t.strip_prefix('#').unwrap_or(t)
        } else {
            t
        }
    })
    .filter(|t| t.len() == digits && t.bytes().all(|b| b.is_ascii_hexdigit()))
    .ok_or_else(|| {
        format!(
            "[desktop.hyprland.shadow_tint].{key}: {} is not a hex {what}",
            shown(found)
        )
        .into()
    })
}

fn environment(data: &Value) -> Outcome<String> {
    let gtk = at(data, "appearance.gtk_theme").ok_or("[appearance].gtk_theme is missing")?;
    let mut rows = BTreeMap::from([("GTK_THEME", gtk)]);
    if let Some(table) = at(data, "desktop.hyprland.environment").and_then(Value::as_table) {
        rows.extend(table.iter().map(|(key, value)| (key.as_str(), value)));
    }
    let line = |(key, value): (&str, &Value)| {
        let named = !key.is_empty()
            && !key.starts_with(|c: char| c.is_ascii_digit())
            && key
                .bytes()
                .all(|b| b == b'_' || b.is_ascii_uppercase() || b.is_ascii_digit());
        let value = value
            .as_str()
            .filter(|v| named && !v.contains(['\r', '\n', '\0']))?;
        Some(format!("env = {key},{value}"))
    };
    let lines: Option<Vec<_>> = rows.into_iter().map(line).collect();
    Ok(lines
        .ok_or("[desktop.hyprland.environment] requires safe environment names and single-line strings")?
        .join("\n"))
}

fn hyprland(data: &Value, [inner, outer, border]: Geometry) -> Outcome<String> {
    let rounding = if at(data, "desktop.hyprland.config.decoration.rounding").is_some() {
        whole(data, "desktop.hyprland.config.decoration", "rounding")?
    } else if at(data, "theme.shell.radius_px").is_some() {
        whole(data, "theme.shell", "radius_px")?
    } else {
        28
    };
    let shadow = hex(data, "rgb", 6, "RGB colour")?;
    let active = hex(data, "alpha_active", 2, "alpha byte")?;
    let inactive = hex(data, "alpha_inactive", 2, "alpha byte")?;
    let alpha = at(data, "desktop.hyprland.shell_layer_alpha")
        .and_then(|v| v.as_float().or(v.as_integer().map(|n| n as f64)))
        .filter(|a| (0.0..=1.0).contains(a))
        .ok_or("[desktop.hyprland].shell_layer_alpha must be a number between 0 and 1")?;
    // Six significant digits, as the committed golden is written.
    let layer: f64 = format!("{alpha:.5e}").parse()?;
    let env = environment(data)?;
    // The patched compositor's own keys: written only when they are set.
    let mut dwell = String::new();
    for key in ["follow_mouse_dwell_ms", "follow_mouse_dwell_deadband_px"] {
        if let Some(value) = at(data, &format!("desktop.hyprland.config.input.{key}")) {
            let number = value.as_float().or(value.as_integer().map(|n| n as f64));
            let number = number
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or_else(|| {
                    format!(
                        "[desktop.hyprland.config.input].{key}: {value} is not a number from 0 up"
                    )
                })?;
            dwell += &format!("    {key} = {number}\n");
        }
    }
    let palette = mios_resolver::palette::resolve(data);
    let [bg, accent, cursor, success] =
        ["bg", "accent", "cursor", "success"].map(|key| palette[key].trim_start_matches('#'));
    Ok(format!(
        r#"# AI-hint: Hyprland config the image ships, rendered by wm_config_gen.py; gaps and border from mios.toml [theme.edge].wm_*
monitor=,preferred,auto,1

input {{
    kb_layout = us
    follow_mouse = 1
{dwell}    sensitivity = 0 # -1.0 - 1.0, 0 means no modification
    touchpad {{
        natural_scroll = true
    }}
}}

general {{
    gaps_in = {inner}
    gaps_out = {outer}
    border_size = {border}
    col.active_border = rgba({cursor}ee) rgba({accent}ee) rgba({success}ee) 60deg
    col.inactive_border = rgba({bg}aa)
    layout = dwindle
    allow_tearing = false
}}

render {{
    direct_scanout = 1
}}

{env}

decoration {{
    rounding = {rounding}
    active_opacity = 1.0
    inactive_opacity = 0.93
    fullscreen_opacity = 1.0
    blur {{
        enabled = true
        size = 10
        passes = 4
        new_optimizations = true
        xray = true
        ignore_opacity = true
        noise = 0.010
        contrast = 1.08
        brightness = 0.88
        vibrancy = 0.25
        vibrancy_darkness = 0.08
        popups = true           # frost drop-down menus / context popups too
        popups_ignorealpha = 0.2
    }}
    drop_shadow = true
    shadow_range = 22
    shadow_render_power = 4
    shadow_offset = 0 4
    col.shadow = rgba({shadow}{active})
    col.shadow_inactive = rgba({shadow}{inactive})
    dim_inactive = true
    dim_strength = 0.05
}}

animations {{
    enabled = true
    bezier = liquid,    0.25, 1.30, 0.35, 1.00
    bezier = smoothOut, 0.36, 0.00, 0.66, -0.56
    bezier = smoothIn,  0.25, 1.00, 0.50, 1.00
    bezier = myBezier,  0.05, 0.90, 0.10, 1.05
    animation = windows,     1, 5, myBezier, popin 60%
    animation = windowsIn,   1, 5, myBezier, popin 60%
    animation = windowsOut,  1, 4, smoothOut, popin 80%
    animation = windowsMove,  1, 4, liquid
    animation = border,      1, 10, default
    animation = borderangle, 1, 8, default
    animation = fade,        1, 5, smoothIn
    animation = fadeIn,      1, 5, smoothIn
    animation = fadeOut,     1, 5, smoothOut
    animation = workspaces,  1, 5, liquid, slide
    animation = layers,      1, 4, myBezier, slide
    animation = layersIn,    1, 4, myBezier, slide
    animation = layersOut,   1, 4, smoothOut, slide
}}

layerrule = blur, quickshell
layerrule = ignorealpha {layer}, quickshell
layerrule = xray 0, quickshell
layerrule = blur, ^(mios-.*)$
layerrule = ignorealpha {layer}, ^(mios-.*)$
layerrule = xray 0, ^(mios-.*)$
layerrule = blur, rofi
layerrule = ignorealpha 0.5, rofi
layerrule = blur, notifications
layerrule = ignorealpha 0.3, notifications
layerrule = blur, mios-notifications
layerrule = ignorealpha 0.5, mios-notifications
layerrule = xray 0, mios-notifications

windowrulev2 = suppressevent maximize, class:.*
windowrulev2 = float, class:^(mios-webshell)$
windowrulev2 = size 1200 800, class:^(mios-webshell)$

windowrulev2 = float, class:^(cockpit)$
windowrulev2 = size 1400 900, class:^(cockpit)$

# Suppress raw Steam notification toasts (bridged to native MiOS Glass notifications by mios-steam-notify-bridge)
windowrulev2 = float, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$
windowrulev2 = nofocus, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$
windowrulev2 = noinitialfocus, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$
windowrulev2 = nodim, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$
windowrulev2 = noshadow, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$
windowrulev2 = noborder, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$
windowrulev2 = opacity 0.0 override 0.0 override, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$
windowrulev2 = move -99999 -99999, class:^(steam|Steam)$, title:^(notificationtoasts_.*)$

exec-once = quickshell --config /usr/share/mios/quickshell/Config.qml

exec-once = systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
exec-once = dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
exec-once = systemctl --user start graphical-session.target

$mainMod = SUPER

bind = $mainMod, Q, killactive,
bind = $mainMod SHIFT, M, exit,
bind = $mainMod, E, exec, mios-webshell
bind = $mainMod, V, togglefloating,
bind = $mainMod, R, exec, rofi -show drun
bind = $mainMod, P, pseudo, # dwindle
bind = $mainMod, J, togglesplit, # dwindle
bind = $mainMod, C, exec, xdg-open http://localhost:9090 # Cockpit -- real, see mios-cockpit-link.container

bind = $mainMod, left, movefocus, l
bind = $mainMod, right, movefocus, r
bind = $mainMod, up, movefocus, u
bind = $mainMod, down, movefocus, d

bind = $mainMod, 1, workspace, 1
bind = $mainMod, 2, workspace, 2
bind = $mainMod, 3, workspace, 3
bind = $mainMod, 4, workspace, 4
bind = $mainMod, 5, workspace, 5

bind = $mainMod SHIFT, 1, movetoworkspace, 1
bind = $mainMod SHIFT, 2, movetoworkspace, 2
bind = $mainMod SHIFT, 3, movetoworkspace, 3
bind = $mainMod SHIFT, 4, movetoworkspace, 4
bind = $mainMod SHIFT, 5, movetoworkspace, 5

# Global MiOS terminal, system and AI shortcuts share the SSH action letters.
source = /usr/share/mios/hyprland/mios-keys.conf
"#
    ))
}

fn sway(data: &Value, [inner, outer, border]: Geometry) -> Outcome<String> {
    let palette = mios_resolver::palette::resolve(data);
    let [bg, fg, accent, cursor, muted, error] =
        ["bg", "fg", "accent", "cursor", "muted", "error"].map(|key| palette[key].as_str());
    let font = |key| -> Outcome<String> {
        let value = at(data, &format!("theme.font.{key}"))
            .ok_or_else(|| format!("[theme.font].{key} is missing"))?;
        Ok(value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned))
    };
    let (family, size) = (font("family")?, font("size")?);
    Ok(format!(
        r#"# AI-hint: Sway config rendered by wm_config_gen.py; gaps and border from mios.toml [theme.edge].wm_*
# =====================================================================
# MiOS Sway Configuration
# Generated from mios.toml SSOT
# =====================================================================

# Mod Key
set $mod Mod4

# Font Configuration
font pango:{family} {size}

# Gaps & Borders
default_border pixel {border}
default_floating_border pixel {border}
gaps inner {inner}
gaps outer {outer}

# Color Classes: <class> <border> <background> <text> <indicator> <child_border>
client.focused          {cursor} {accent} {fg} {cursor} {cursor}
client.focused_inactive {muted} {bg} {fg} {muted} {muted}
client.unfocused        {muted} {bg} {muted} {bg} {bg}
client.urgent           {error} {error} {fg} {error} {error}

# Keybindings
include /usr/share/mios/sway/mios-keys.conf
bindsym $mod+Return exec alacritty
bindsym $mod+q kill
bindsym $mod+space exec rofi -show drun
bindsym $mod+v floating toggle
bindsym $mod+f fullscreen toggle
bindsym $mod+l exec mios-lock
bindsym $mod+Shift+e exec swaynag -t warning -m 'Exit Sway?' -b 'Yes' 'swaymsg exit'

# Workspace Switching
bindsym $mod+1 workspace number 1
bindsym $mod+2 workspace number 2
bindsym $mod+3 workspace number 3
bindsym $mod+4 workspace number 4
bindsym $mod+5 workspace number 5

# Window Movement to Workspaces
bindsym $mod+Shift+1 move container to workspace number 1
bindsym $mod+Shift+2 move container to workspace number 2
bindsym $mod+Shift+3 move container to workspace number 3
bindsym $mod+Shift+4 move container to workspace number 4
bindsym $mod+Shift+5 move container to workspace number 5
"#
    ))
}

fn write_atomic(path: &Path, text: &str) -> Outcome<()> {
    let write = || -> std::io::Result<()> {
        let parent = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mode = fs::metadata(path).map_or(0o644, |meta| meta.permissions().mode() & 0o7777);
        let mut file = tempfile::Builder::new()
            .prefix(".mios-write.")
            .suffix(".tmp")
            .tempfile_in(parent)?;
        file.write_all(text.as_bytes())?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
        // Durable before the rename: a reset after it must not leave an empty file.
        file.as_file().sync_all()?;
        file.persist(path)?;
        fs::File::open(parent)?.sync_all()
    };
    write().map_err(|error| format!("{}: {error}", path.display()).into())
}

/// One line naming the file and its first difference from `rendered`.
fn drift(path: &Path, rendered: &str) -> Option<String> {
    let shown = path.display();
    let committed = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            return Some(format!(
                "{shown}: cannot read the committed golden ({error}); run --write-fixture"
            ))
        }
    };
    if committed == rendered {
        return None;
    }
    let lines = |text| str::lines(text).chain(["<end of file>"]);
    let first = lines(&committed)
        .zip(lines(rendered))
        .enumerate()
        .find(|(_, (a, b))| a != b);
    Some(match first {
        Some((i, (a, b))) => format!(
            "{shown}:{}: committed '{a}', generator renders '{b}'",
            i + 1
        ),
        None => format!("{shown}: differs from the generator only in line endings"),
    })
}

/// The vendor tier of the tree this program is installed in; MIOS_VENDOR_TOML[_D] override it.
fn vendor_tier() -> Outcome<Value> {
    let program = std::env::args().next().unwrap_or_default();
    let tree = program.strip_suffix("usr/libexec/mios/ux/wm_config_gen.py");
    let tree = Path::new(tree.unwrap_or("/"));
    let place = |name, default| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map_or_else(|| tree.join(default), PathBuf::from)
    };
    let mut layers = vec![place("MIOS_VENDOR_TOML", "usr/share/mios/mios.toml")];
    layers.extend(mios_resolver::layers::fragments(&place(
        "MIOS_VENDOR_TOML_D",
        "usr/lib/mios/mios.d",
    )));
    Ok(mios_resolver::layers::merge_layer_files(&layers)?)
}

fn fixture(data: &Value, root: &Path, write: bool) -> Outcome<i32> {
    let pixels = geometry(data, [None; 3])?;
    let mut code = 0;
    for (path, text) in [
        (
            "usr/share/mios/hyprland/hyprland.conf",
            hyprland(data, pixels)?,
        ),
        ("usr/share/mios/sway/config", sway(data, pixels)?),
    ] {
        let path = root.join(path);
        if write {
            write_atomic(&path, &text)?;
        } else if let Some(line) = drift(&path, &text) {
            eprintln!("[wm_config_gen] DRIFT {line}");
            code = 1;
        }
    }
    Ok(code)
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

/// None when the command outlives `limit`, even if a process it started still holds its output open.
fn bounded(command: &'static [&'static str], limit: Duration) -> std::io::Result<Option<Finished>> {
    let (send, done) = mpsc::channel();
    std::thread::spawn(move || send.send(run(command, None, Some(limit))));
    match done.recv_timeout(limit + Duration::from_millis(500)) {
        Ok(result) => Ok(result?).map(|done| Some(done).filter(|done| !done.timed_out)),
        Err(_) => Ok(None),
    }
}

fn reload(wm: &str, simulated: bool) -> Json {
    let text = |bytes: &[u8]| Json::Str(String::from_utf8_lossy(bytes).trim().to_owned());
    let command: &[&str] = if wm == "sway" {
        &["swaymsg", "reload"]
    } else {
        &["hyprctl", "reload"]
    };
    let mut rows = vec![
        ("reloaded", Json::Bool(simulated)),
        ("wm", Json::Str(wm.into())),
    ];
    if simulated {
        rows.push(("command", Json::Str(format!("{wm} reload (mock)"))));
        return dict(rows);
    }
    match bounded(command, Duration::from_secs(3)) {
        Ok(None) => {
            rows.push((
                "error",
                Json::Str(format!("{} timed out after 3 seconds", command.join(" "))),
            ));
        }
        Ok(Some(done)) => {
            rows[0].1 = Json::Bool(done.code == 0);
            rows.extend([
                ("stdout", text(&done.stdout)),
                ("stderr", text(&done.stderr)),
            ]);
        }
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::PermissionDenied
            ) =>
        {
            rows.push(("message", Json::Str(format!("{wm} binary not in PATH"))));
        }
        Err(error) => rows.push(("error", Json::Str(error.to_string()))),
    }
    dict(rows)
}

#[derive(Default)]
struct Options {
    wm: String,
    out_dir: String,
    given: [Option<i64>; 3],
    /// The root, and whether to write it.
    fixture: Option<(String, bool)>,
    reload: bool,
    dry_run: bool,
    mock: bool,
    json: bool,
}

/// None when help was asked for.
fn parse(args: &[String]) -> Result<Option<Options>, String> {
    let mut options = Options {
        wm: "all".into(),
        ..Options::default()
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(n, v)| (n, Some(v)));
        let flag = match name {
            "-h" | "--help" => return Ok(None),
            "--reload" => Some(&mut options.reload),
            "--dry-run" => Some(&mut options.dry_run),
            "--mock" => Some(&mut options.mock),
            "--json" => Some(&mut options.json),
            _ => None,
        };
        if let Some(flag) = flag {
            if let Some(value) = inline {
                return Err(format!(
                    "argument {name}: ignored explicit argument '{value}'"
                ));
            }
            *flag = true;
            continue;
        }
        let mut value = || {
            inline
                .or_else(|| {
                    let next = args.next().map(String::as_str);
                    next.filter(|v| !v.starts_with('-') || *v == "-" || v.parse::<f64>().is_ok())
                })
                .map(str::to_owned)
                .ok_or_else(|| format!("argument {name}: expected one argument"))
        };
        let pixels = |text: String| {
            let number = text.trim().parse().map(Some);
            number.map_err(|_| format!("argument {name}: invalid int value: '{text}'"))
        };
        match name {
            "--wm" => {
                options.wm = value()?;
                if !["hyprland", "sway", "all"].contains(&options.wm.as_str()) {
                    return Err(format!(
                        "argument --wm: invalid choice: '{}' (choose from 'hyprland', 'sway', 'all')",
                        options.wm
                    ));
                }
            }
            "--out-dir" => options.out_dir = value()?,
            "--gaps-in" => options.given[0] = pixels(value()?)?,
            "--gaps-out" => options.given[1] = pixels(value()?)?,
            "--border-size" => options.given[2] = pixels(value()?)?,
            "--check-fixture" | "--write-fixture" => {
                let write = name == "--write-fixture";
                if options.fixture.as_ref().is_some_and(|held| held.1 != write) {
                    let other = if write {
                        "--check-fixture"
                    } else {
                        "--write-fixture"
                    };
                    return Err(format!(
                        "argument {name}: not allowed with argument {other}"
                    ));
                }
                options.fixture = Some((value()?, write));
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    options.fixture = options.fixture.filter(|(root, _)| !root.is_empty());
    if options.fixture.is_some() && options.given != [None; 3] {
        return Err("--check-fixture/--write-fixture render the vendor tier; \
                    drop --gaps-in/--gaps-out/--border-size"
            .into());
    }
    Ok(Some(options))
}

fn generate(options: &Options) -> Outcome<()> {
    let data = config()?;
    let pixels = geometry(&data, options.given)?;
    let simulated = options.mock || options.dry_run;
    let outputs = [
        (
            "hyprland",
            "hyprland/hyprland.conf",
            hyprland(&data, pixels)?,
        ),
        ("sway", "sway/config", sway(&data, pixels)?),
    ];
    let chosen = |wm: &str| options.wm == "all" || options.wm == wm;
    let mut written = Vec::new();
    for (_, path, text) in outputs
        .iter()
        .filter(|o| chosen(o.0) && !options.out_dir.is_empty())
    {
        let path = Path::new(&options.out_dir).join(path);
        if !simulated {
            write_atomic(&path, text)?;
        }
        written.push(path.display().to_string());
    }
    let reloads: Vec<_> = outputs
        .iter()
        .filter(|o| options.reload && chosen(o.0))
        .map(|o| (o.0, reload(o.0, simulated)))
        .collect();
    let [hyprland_lines, sway_lines] = [0, 1].map(|i| outputs[i].2.lines().count());
    if options.json {
        let result = dict(vec![
            ("status", Json::Str("success".into())),
            ("wm", Json::Str(options.wm.clone())),
            ("gaps_inner", Json::Int(pixels[0])),
            ("gaps_outer", Json::Int(pixels[1])),
            ("border_size", Json::Int(pixels[2])),
            ("hyprland_lines", Json::Int(hyprland_lines as i64)),
            ("sway_lines", Json::Int(sway_lines as i64)),
            (
                "written_files",
                Json::List(written.into_iter().map(Json::Str).collect()),
            ),
            (
                "reload",
                if options.reload {
                    dict(reloads)
                } else {
                    Json::Null
                },
            ),
            ("dry_run", Json::Bool(options.dry_run)),
            ("mock", Json::Bool(options.mock)),
        ]);
        println!("{}", result.pretty(2, false, true));
        return Ok(());
    }
    println!(
        "[wm_config_gen] SUCCESS: Generated configs for target '{}'",
        options.wm
    );
    println!("  Hyprland ({hyprland_lines} lines) | Sway ({sway_lines} lines)");
    if !written.is_empty() {
        println!("  Written files: {}", written.join(", "));
    }
    Ok(())
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    // An empty override means "not set"; the shared loader would read it as an empty path.
    for name in [
        "MIOS_VENDOR_TOML",
        "MIOS_VENDOR_TOML_D",
        "MIOS_TOML",
        "MIOS_HOST_TOML_D",
        "MIOS_USER_TOML",
        "MIOS_USER_TOML_D",
    ] {
        if std::env::var_os(name).is_some_and(|value| value.is_empty()) {
            std::env::remove_var(name);
        }
    }
    let options = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(message) => {
            eprintln!("{USAGE}\n{NAME}: error: {message}");
            return 2;
        }
    };
    let done = match &options.fixture {
        Some((root, write)) => {
            vendor_tier().and_then(|data| fixture(&data, Path::new(root), *write))
        }
        None => generate(&options).map(|()| 0),
    };
    done.unwrap_or_else(|error| {
        if options.json && options.fixture.is_none() {
            let status = ("status", Json::Str("error".into()));
            let failed = dict(vec![status, ("error", Json::Str(error.to_string()))]);
            println!("{}", failed.pretty(2, false, true));
        } else {
            eprintln!("[wm_config_gen] ERROR: {error}");
        }
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    const SSOT: &str = r##"
[theme.edge]
wm_gaps_inner_px = 4
wm_gaps_outer_px = 9
wm_border_px = 2
[theme.font]
family = "Some Mono"
size = 11
[appearance]
gtk_theme = "operator-gtk"
[colors]
bg = "#010203"
cursor = "#AABBCC"
[desktop.hyprland]
shell_layer_alpha = 0.37
[desktop.hyprland.config.decoration]
rounding = 12
[desktop.hyprland.environment]
ZED = "1"
QT_QPA_PLATFORMTHEME = "operator-qt"
[desktop.hyprland.shadow_tint]
rgb = "#0A0B0C"
alpha_active = "73"
alpha_inactive = "40"
"##;

    fn ssot(from: &str, to: &str) -> Value {
        toml::from_str(&SSOT.replace(from, to)).unwrap()
    }

    #[test]
    fn wm_config_gen_renders_the_ssot_and_refuses_bad_input() {
        let data = ssot("", "");
        let pixels = geometry(&data, [None, Some(7), None]).unwrap();
        assert_eq!(pixels, [4, 7, 2]);
        // The hashes are of the Python generator's output for the same table.
        let hash = |text: Outcome<String>| format!("{:x}", Sha256::digest(text.unwrap()));
        assert_eq!(
            [hash(hyprland(&data, pixels)), hash(sway(&data, pixels))],
            [
                "f28d11ce877e4d0cac9038c296c6b8649de006fd2b78706aaf837d87ba5308bb",
                "61fb6d352da2735b24ad71c2ba03e81996a5b6c2deda71ec1c8ecb7b3381ea6a"
            ]
        );

        let dwell = |ms: &str| {
            let keys =
                format!("follow_mouse_dwell_ms = {ms}\nfollow_mouse_dwell_deadband_px = 2.0");
            let to =
                format!("[desktop.hyprland.config.input]\n{keys}\n[desktop.hyprland.environment]");
            hyprland(&ssot("[desktop.hyprland.environment]", &to), pixels)
        };
        let text = dwell("250").unwrap();
        assert!(text.contains(
            "    follow_mouse = 1\n    follow_mouse_dwell_ms = 250\n    follow_mouse_dwell_deadband_px = 2\n    sensitivity"
        ));
        let error = dwell("-1").unwrap_err().to_string();
        assert!(
            error.contains("input].follow_mouse_dwell_ms: -1"),
            "{error}"
        );

        for (from, to, named) in [
            (
                "ZED = \"1\"",
                "ZED = \"1\\nexec = x\"",
                "safe environment names",
            ),
            ("ZED", "BAD-NAME", "safe environment names"),
            ("0.37", "nan", "shell_layer_alpha"),
            ("0.37", "true", "shell_layer_alpha"),
            (
                "\"73\"",
                "\"7g\"",
                "shadow_tint].alpha_active: \"7g\" is not a hex alpha byte",
            ),
            ("rounding = 12", "rounding = -1", "decoration].rounding"),
        ] {
            let error = hyprland(&ssot(from, to), [0; 3]).unwrap_err().to_string();
            assert!(error.contains(named), "{to}: {error}");
        }
        // The table is only read when a size is left out.
        let data = ssot("wm_border_px = 2", "");
        let error = geometry(&data, [Some(1), None, Some(3)]).unwrap_err();
        let error = error.to_string();
        assert!(error.starts_with("[theme.edge].wm_border_px"), "{error}");
        let given = geometry(&data, [Some(1), Some(2), Some(3)]);
        assert_eq!(given.unwrap(), [1, 2, 3]);

        for (line, message) in [
            ("--wm=sway --gaps-in -3 --mock", ""),
            (
                "--wm z",
                "argument --wm: invalid choice: 'z' (choose from 'hyprland', 'sway', 'all')",
            ),
            ("--gaps-in x", "argument --gaps-in: invalid int value: 'x'"),
            (
                "--out-dir --json",
                "argument --out-dir: expected one argument",
            ),
            (
                "--check-fixture . --write-fixture .",
                "argument --write-fixture: not allowed with argument --check-fixture",
            ),
            (
                "--check-fixture . --gaps-in 1",
                "--check-fixture/--write-fixture render the vendor tier; drop --gaps-in/--gaps-out/--border-size",
            ),
            ("--bogus", "unrecognized arguments: --bogus"),
        ] {
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            let refused = parse(&args).err().unwrap_or_default();
            assert_eq!(refused, message, "{line}");
        }
    }

    #[test]
    fn wm_config_gen_checks_installed_copies_and_bounds_a_reload() {
        let root = tempfile::tempdir().unwrap();
        let data = ssot("", "");
        let run_fixture = |write| fixture(&data, root.path(), write).unwrap();
        assert_eq!((run_fixture(true), run_fixture(false)), (0, 0));
        let path = root.path().join("usr/share/mios/sway/config");
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(), 0o644);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("gaps outer 9", "gaps outer 10")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(run_fixture(false), 1);
        assert!(drift(&path, &text)
            .unwrap()
            .ends_with("config:17: committed 'gaps outer 10', generator renders 'gaps outer 9'"));
        assert_eq!(run_fixture(true), 0);
        assert_eq!((mode(), drift(&path, &text)), (0o640, None));
        assert!(drift(&path, &text.replace('\n', "\r\n"))
            .unwrap()
            .ends_with("line endings"));
        assert!(drift(root.path(), &text).unwrap().contains("cannot read"));

        let start = std::time::Instant::now();
        let limit = Duration::from_millis(100);
        let late = bounded(&["sh", "-c", "sleep 5; :"], limit).unwrap();
        assert!(late.is_none());
        assert!(start.elapsed() < Duration::from_secs(3));
        let done = bounded(&["sh", "-c", "exit 3"], Duration::from_secs(5)).unwrap();
        assert_eq!(done.map(|d| d.code), Some(3));
        assert!(bounded(&["/nonexistent"], limit).is_err());
    }

    /// Runs itself again for each command, so no other test sees the layers it sets.
    #[test]
    fn from_test_ux() {
        if let Ok(line) = std::env::var("WM_COMMAND") {
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let root = dir.path().display();
        let run = |line: &str, vendor: &str, user: &str| {
            fs::write(path("vendor.toml"), vendor).unwrap();
            fs::write(path("user.toml"), user).unwrap();
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("port::wm_config_gen::tests::from_test_ux")
                .env_clear()
                .env("WM_COMMAND", line)
                .env("MIOS_VENDOR_TOML", path("vendor.toml"))
                .env("MIOS_VENDOR_TOML_D", path("vendor.d"))
                .env("MIOS_HOST_TOML", path("host.toml"))
                .env("MIOS_USER_TOML", path("user.toml"))
                .output()
                .unwrap();
            let text = |bytes| String::from_utf8(bytes).unwrap();
            let out = text(done.stdout);
            let json = out.find('{').map_or("", |i| &out[i..]);
            let json: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
            (done.status.code(), json, text(done.stderr))
        };
        let reloaded = |wm: &str| serde_json::json!({"reloaded": true, "wm": wm, "command": format!("{wm} reload (mock)")});
        let both = serde_json::json!({"hyprland": reloaded("hyprland"), "sway": reloaded("sway")});
        for (label, line, wm, reload) in [
            (
                "cli_hyprland_mock",
                "--wm hyprland --mock --json",
                "hyprland",
                Default::default(),
            ),
            (
                "cli_sway_mock",
                "--wm sway --mock --json",
                "sway",
                Default::default(),
            ),
            (
                "cli_all_reload_mock",
                "--wm all --reload --mock --json",
                "all",
                both,
            ),
        ] {
            let want = serde_json::json!({
                "status": "success", "wm": wm, "gaps_inner": 4, "gaps_outer": 9, "border_size": 2,
                "hyprland_lines": 148, "sway_lines": 47, "written_files": [], "reload": reload,
                "dry_run": false, "mock": true,
            });
            assert_eq!(
                run(line, SSOT, ""),
                (Some(0), want, String::new()),
                "{label}"
            );
        }

        let vendor = SSOT.replace("0.37", "0.5");
        let user = "[theme]\npadding = \"3\"\n[theme.edge]\nwm_gaps_outer_px = 7\n\
                    [desktop.hyprland]\nshell_layer_alpha = 0.37\n";
        let (code, _, said) = run(&format!("--out-dir {root}/user"), &vendor, user);
        assert_eq!(code, Some(0), "user_tier_overrides: {said}");
        for (label, file, line) in [
            (
                "user_tier_overrides_edge_geometry",
                "hyprland/hyprland.conf",
                "    gaps_out = 7\n",
            ),
            (
                "user_tier_overrides_edge_geometry",
                "hyprland/hyprland.conf",
                "    gaps_in = 4\n",
            ),
            (
                "user_tier_overrides_edge_geometry",
                "sway/config",
                "gaps outer 7\n",
            ),
            (
                "shell_layer_alpha_follows_user_overlay",
                "hyprland/hyprland.conf",
                "layerrule = ignorealpha 0.37, quickshell\n",
            ),
            (
                "shell_layer_alpha_follows_user_overlay",
                "hyprland/hyprland.conf",
                "layerrule = ignorealpha 0.37, ^(mios-.*)$\n",
            ),
        ] {
            let text = fs::read_to_string(path("user").join(file)).unwrap();
            assert!(text.contains(line), "{label}: {line}");
        }

        let edge = "[theme.edge]\nwm_gaps_inner_px = 0\nwm_border_px = 0\n";
        let (code, json, _) = run("--mock --json", edge, "");
        let error = json["error"].as_str().unwrap_or_default();
        assert!(
            code == Some(1) && error.contains("[theme.edge].wm_gaps_outer_px"),
            "missing_edge_key_names_it: {json}"
        );

        let explicit = ssot("ZED = \"1\"", "GTK_THEME = \"explicit-gtk\"");
        assert!(
            environment(&explicit)
                .unwrap()
                .contains("env = GTK_THEME,explicit-gtk\n"),
            "toolkit_environment_follows_ssot"
        );
        for value in ["-0.1", "1.1", "\"0.2\""] {
            let error = hyprland(&ssot("0.37", value), [0; 3])
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("shell_layer_alpha"),
                "shell_layer_alpha_rejects_invalid_values {value}: {error}"
            );
        }

        let label = "installed_goldens_both_sides";
        let (write, check) = (
            format!("--write-fixture {root}/img"),
            format!("--check-fixture {root}/img"),
        );
        let (conf, sway) = (
            path("img/usr/share/mios/hyprland/hyprland.conf"),
            path("img/usr/share/mios/sway/config"),
        );
        assert_eq!(run(&write, SSOT, user).0, Some(0), "{label}");
        assert_eq!(run(&check, SSOT, user).0, Some(0), "{label}");
        let text = fs::read_to_string(&conf).unwrap();
        fs::write(
            &conf,
            text.replace("    gaps_out = 9\n", "    gaps_out = 10\n"),
        )
        .unwrap();
        let (code, _, said) = run(&check, SSOT, "");
        assert!(
            code == Some(1)
                && said.contains("hyprland.conf:")
                && said.contains("'    gaps_out = 10'")
                && !said.contains("sway/config"),
            "{label}: {said}"
        );
        fs::remove_file(sway).unwrap();
        let (code, _, said) = run(&check, SSOT, "");
        assert!(
            code == Some(1) && said.contains("sway/config: cannot read"),
            "{label}: {said}"
        );

        let label = "bake_renders_operator_edit";
        assert_eq!(run(&write, SSOT, "").0, Some(0), "{label}");
        let edited = SSOT.replace("wm_gaps_outer_px = 9", "wm_gaps_outer_px = 16");
        let (code, _, said) = run(&check, &edited, "");
        assert!(
            code == Some(1) && said.contains("hyprland/hyprland.conf:"),
            "{label}: {said}"
        );
        assert_eq!(run(&write, &edited, "").0, Some(0), "{label}");
        let text = fs::read_to_string(&conf).unwrap();
        assert!(text.contains("    gaps_out = 16\n"), "{label}");
    }
}
