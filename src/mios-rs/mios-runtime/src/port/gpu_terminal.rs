// AI-hint: Renders the Alacritty config from the merged mios.toml and writes or checks the copy new homes get.
// AI-related: usr/share/mios/mios.toml, etc/skel/.config/alacritty/alacritty.toml, automation/65-bake-hyprland.sh, automation/98-drift-checks.sh
use crate::support::{at, config, float_repr, quiet_pipe, Json, Outcome};
use mios_resolver::{layers, palette};
use regex::Regex;
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("gpu_terminal.py", main)];

const GOLDEN: &str = "etc/skel/.config/alacritty/alacritty.toml";
const USAGE: &str = "usage: gpu_terminal.py [-h] [--check-fixture ROOT | --write-fixture ROOT]";
const ANSI: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let mut words = args.iter().flat_map(|arg| match arg.split_once('=') {
        Some((flag, root)) if flag.starts_with("--") => vec![flag, root],
        _ => vec![arg.as_str()],
    });
    let done = match (words.next(), words.next(), words.next()) {
        (None, ..) => config().and_then(|data| {
            // Not print!, which panics on a full disk.
            std::io::stdout().write_all(render(&data)?.as_bytes())?;
            Ok(0)
        }),
        (Some("-h" | "--help"), ..) => {
            println!("{USAGE}\n\nPrint the Alacritty config of the merged mios.toml, or check or write ROOT/{GOLDEN} from the vendor tier.");
            return 0;
        }
        (Some(flag @ ("--check-fixture" | "--write-fixture")), Some(root), None)
            if !root.is_empty() && !root.starts_with('-') =>
        {
            vendor().and_then(|data| {
                fixture(
                    &data,
                    &Path::new(root).join(GOLDEN),
                    flag == "--write-fixture",
                )
            })
        }
        _ => {
            eprintln!("{USAGE}\ngpu_terminal.py: error: expected one option with its ROOT");
            return 2;
        }
    };
    done.unwrap_or_else(|error| {
        eprintln!("[gpu_terminal] ERROR: {error}");
        1
    })
}

fn fixture(data: &Value, path: &Path, write: bool) -> Outcome<i32> {
    let text = render(data)?;
    if write {
        write_atomic(path, &text).map_err(|error| format!("{}: {error}", path.display()))?;
    } else if let Some(drift) = diff(path, &text)? {
        eprintln!("[gpu_terminal] DRIFT {drift}");
        return Ok(1);
    }
    Ok(0)
}

/// The vendor tier alone: MIOS_VENDOR_TOML and MIOS_VENDOR_TOML_D, else the installed tree, else the checkout in cwd.
fn vendor() -> Outcome<Value> {
    let installed = Path::new("/usr/share/mios/mios.toml").is_file();
    let tree = Path::new(if installed { "/" } else { "." });
    let place = |name: &str, default: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map_or_else(|| tree.join(default), PathBuf::from)
    };
    let mut paths = vec![place("MIOS_VENDOR_TOML", "usr/share/mios/mios.toml")];
    paths.extend(layers::fragments(&place(
        "MIOS_VENDOR_TOML_D",
        "usr/lib/mios/mios.d",
    )));
    Ok(layers::merge_layer_files(&paths)?)
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn number(data: &Value, key: &str, default: Option<f64>) -> Outcome<f64> {
    match at(data, key) {
        Some(Value::Integer(value)) => Some(*value as f64),
        Some(Value::Float(value)) => Some(*value),
        Some(Value::String(value)) => value.trim().parse().ok(),
        Some(_) => None,
        None => default,
    }
    .filter(|value| value.is_finite())
    .ok_or_else(|| format!("{key} is missing or not a number").into())
}

/// Alacritty adds padding.x and .y at both opposing sides, so an asymmetric [theme].padding cannot be rendered.
fn padding(data: &Value) -> Outcome<(u64, u64)> {
    let raw = at(data, "theme.padding").map(text).unwrap_or_default();
    let grammar = Regex::new(r"\A([0-9]+)(?: *, *([0-9]+)(?: *, *([0-9]+) *, *([0-9]+))?)?\z")?;
    let sides: Option<Vec<u64>> = grammar.captures(&raw).and_then(|found| {
        found
            .iter()
            .skip(1)
            .flatten()
            .map(|side| side.as_str().parse().ok())
            .collect()
    });
    let (left, top, right, bottom) = match sides.as_deref() {
        Some([all]) => (*all, *all, *all, *all),
        Some([x, y]) => (*x, *y, *x, *y),
        Some([left, top, right, bottom]) => (*left, *top, *right, *bottom),
        _ => {
            return Err(format!(
                "[theme].padding: '{raw}' is not a non-negative integer WT padding"
            )
            .into())
        }
    };
    let state = at(data, "theme.scrollbar_state")
        .map(text)
        .unwrap_or_default();
    if !["visible", "hidden", "always"].contains(&state.as_str()) {
        return Err(format!(
            "[theme].scrollbar_state: '{state}' is not one of visible, hidden, always"
        )
        .into());
    }
    if left != right || top != bottom {
        return Err(format!("alacritty: asymmetric [theme].padding '{raw}'; Alacritty adds padding.x/.y at both opposing sides").into());
    }
    Ok((left, top))
}

/// The caret's table. On lets a program choose a steady caret; Never also keeps a program from
/// starting to blink, which is what a desktop without motion needs.
fn caret(data: &Value) -> Outcome<String> {
    let blinking = match at(data, "terminal.caret.blinking") {
        None => None,
        Some(Value::String(own)) if ["On", "Off", "Always", "Never"].contains(&own.as_str()) => {
            Some(own.as_str())
        }
        Some(_) => return Err("terminal.caret.blinking must be On, Off, Always or Never".into()),
    };
    let motion = at(data, "desktop.hyprland.config.animations.enabled").and_then(Value::as_bool);
    let blinking = if motion == Some(false) {
        Some("Never")
    } else {
        blinking
    };
    Ok(blinking.map_or_else(String::new, |own| {
        format!("\n[cursor.style]\nblinking = \"{own}\"\n")
    }))
}

fn render(data: &Value) -> Outcome<String> {
    let (x, y) = padding(data)?;
    let caret = caret(data)?;
    let acrylic = at(data, "theme.acrylic")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let opacity = if acrylic {
        number(data, "theme.opacity", Some(50.0))? / 100.0
    } else {
        1.0
    };
    let family = at(data, "theme.font.family")
        .map(text)
        .ok_or("theme.font.family is missing")?;
    let size = float_repr(number(data, "theme.font.size", None)?);
    let colors = palette::resolve(data);
    let color = |key: &str| {
        colors
            .iter()
            .find(|row| row.0.starts_with(key))
            .map(|row| Json::Str(row.1.clone()).dumps(false, true))
            .ok_or_else(|| format!("no colour {key}"))
    };
    let (bg, fg, cursor) = (color("bg")?, color("fg")?, color("cursor")?);
    let mut out = format!(
        "# AI-hint: Alacritty config rendered by gpu_terminal.py; window padding from mios.toml [theme].padding
# Alacritty Configuration - Generated by MiOS
[window]
opacity = {opacity:.2}
padding = {{ x = {x}, y = {y} }}
dynamic_padding = false

[font.normal]
family = '{family}'

[font]
size = {size}
{caret}
[colors]
transparent_background_colors = {acrylic}

[colors.primary]
background = {bg}
foreground = {fg}

[colors.cursor]
text = {bg}
cursor = {cursor}
"
    );
    for (table, start) in [("normal", 0), ("bright", 8)] {
        out.push_str(&format!("\n[colors.{table}]\n"));
        for (index, name) in ANSI.iter().enumerate() {
            let value = color(&format!("ansi_{}_", start + index))?;
            out.push_str(&format!("{name} = {value}\n"));
        }
    }
    Ok(out)
}

/// One line naming the file and its first differing line, or None when it holds exactly `rendered`.
fn diff(path: &Path, rendered: &str) -> Outcome<Option<String>> {
    let shown = path.display();
    let committed = match fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes)?,
        Err(error) => {
            return Ok(Some(format!(
                "{shown}: cannot read the committed golden ({error}); run --write-fixture"
            )))
        }
    };
    if committed == rendered {
        return Ok(None);
    }
    let end = ["<end of file>"];
    let first = committed
        .lines()
        .chain(end)
        .zip(rendered.lines().chain(end))
        .enumerate()
        .find(|(_, (old, new))| old != new);
    Ok(Some(match first {
        None => format!("{shown}: differs from the generator only in line endings"),
        Some((index, (old, new))) => format!(
            "{shown}:{}: committed '{old}', generator renders '{new}'",
            index + 1
        ),
    }))
}

/// Durable before the rename, so a reset never leaves an empty file; keeps the mode of the file it replaces.
fn write_atomic(path: &Path, text: &str) -> Outcome<()> {
    let parent = path.parent().ok_or("no parent directory")?;
    fs::create_dir_all(parent)?;
    let mode = fs::metadata(path).map_or(0o644, |meta| meta.permissions().mode() & 0o7777);
    let mut file = tempfile::Builder::new()
        .prefix(".mios-write.")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.persist(path)?;
    Ok(fs::File::open(parent)?.sync_all()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(theme: &str) -> Value {
        toml::from_str(&format!(
            "[theme]\nscrollbar_state = \"hidden\"\n{theme}\n[theme.font]\nfamily = \"F\"\nsize = 12\n[colors]\nbg = \"#101112\"\nfg = \"#E1E2E3\"\nansi_6_cyan = \"#C1C2C3\"\nansi_7_white = \"#E1E2E3\"\n"
        ))
        .unwrap()
    }

    /// The Python's output for this table, with its built-in palette under the colours set here.
    const RENDERED: &str = r##"# AI-hint: Alacritty config rendered by gpu_terminal.py; window padding from mios.toml [theme].padding
# Alacritty Configuration - Generated by MiOS
[window]
opacity = 0.85
padding = { x = 4, y = 2 }
dynamic_padding = false

[font.normal]
family = 'F'

[font]
size = 12.0

[colors]
transparent_background_colors = true

[colors.primary]
background = "#101112"
foreground = "#E1E2E3"

[colors.cursor]
text = "#101112"
cursor = "#F35C15"

[colors.normal]
black = "#282262"
red = "#DC271B"
green = "#3E7765"
yellow = "#F35C15"
blue = "#1A407F"
magenta = "#734F39"
cyan = "#C1C2C3"
white = "#E1E2E3"

[colors.bright]
black = "#948E8E"
red = "#FF6B5C"
green = "#5FAA8E"
yellow = "#FF8540"
blue = "#3D6BA8"
magenta = "#9D7660"
cyan = "#E0E0E0"
white = "#FFFFFF"
"##;

    #[test]
    fn renders_and_checks_the_alacritty_config() {
        assert_eq!(
            render(&data("padding = \"4, 2\"\nopacity = 85")).unwrap(),
            RENDERED
        );
        let opaque = render(&data("padding = 0\nacrylic = false\nopacity = 85")).unwrap();
        assert!(opaque.contains("\nopacity = 1.00\npadding = { x = 0, y = 0 }\n"));
        assert!(opaque.contains("\ntransparent_background_colors = false\n"));

        let not_whole = ["-1", "", "1, 2, 3", "3 ", "1.5", "3\\n"];
        let translucent = "padding = 0\nopacity = RAW";
        let quoted = "padding = \"RAW\"";
        let uneven = "alacritty: asymmetric [theme].padding 'RAW'; Alacritty adds padding.x/.y at both opposing sides";
        let malformed = "[theme].padding: 'RAW' is not a non-negative integer WT padding";
        let opacity = "theme.opacity is missing or not a number";
        for (theme, values, want) in [
            (quoted, &["1, 2, 3, 2", "1, 2, 1, 4"][..], uneven),
            (quoted, &not_whole, malformed),
            ("", &[""], malformed),
            (translucent, &["inf", "nan", "\"\""], opacity),
        ] {
            for raw in values {
                let theme = theme.replace("RAW", raw);
                let error = render(&data(&theme)).unwrap_err().to_string();
                let want = want.replace("RAW", &raw.replace("\\n", "\n"));
                assert_eq!(error, want, "{theme}");
            }
        }

        // A written copy checks clean until it is edited.
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(GOLDEN);
        let drift = || diff(&path, RENDERED).unwrap();
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        let missing = "cannot read the committed golden (No such file or directory";
        assert!(drift().unwrap().contains(missing));
        write_atomic(&path, RENDERED).unwrap();
        assert_eq!((mode(), drift()), (0o644, None));
        let edited = RENDERED.replace("dynamic_padding = false", "dynamic_padding = true");
        let sixth = "alacritty.toml:6: committed 'dynamic_padding = true', generator renders 'dynamic_padding = false'";
        for (text, want) in [
            (edited.as_str(), sixth),
            (RENDERED.trim_end(), "only in line endings"),
        ] {
            fs::write(&path, text).unwrap();
            let found = drift().unwrap();
            assert!(found.ends_with(want), "{found}");
        }

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        write_atomic(&path, RENDERED).unwrap();
        assert_eq!(mode(), 0o600);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn from_test_gpu_terminal_py() {
        let root = tempfile::tempdir().unwrap();
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let merged = |user: &str| {
            let own = root.path().join("user.toml");
            fs::write(&own, user).unwrap();
            layers::merge_layer_files(&[Path::new(vendor), &own]).unwrap()
        };
        let shipped = merged("");
        let size = number(&shipped, "theme.font.size", None).unwrap();
        let opacity = number(&shipped, "theme.opacity", Some(50.0)).unwrap() / 100.0;
        let family = at(&shipped, "theme.font.family");
        for (user, padding) in [
            ("", None),
            (
                "[theme]\npadding = '3'\n[theme.edge]\nwm_gaps_outer_px = 7",
                Some((3, 3)),
            ),
            ("[theme]\npadding = '4, 2'", Some((4, 2))),
        ] {
            let text = render(&merged(user)).unwrap();
            let config: Value = toml::from_str(&text).unwrap();
            let is = |key: &str, value: Value| assert_eq!(at(&config, key), Some(&value), "{key}");
            assert!(text.contains(&format!("\nopacity = {opacity:.2}\n")));
            assert_eq!(at(&config, "font.normal.family"), family);
            is("font.size", Value::Float(size));
            is("window.dynamic_padding", Value::Boolean(false));
            if let Some((x, y)) = padding {
                is("window.padding.x", Value::Integer(x));
                is("window.padding.y", Value::Integer(y));
            }
        }

        for (user, want) in [
            ("", "On"),
            ("[terminal.caret]\nblinking = \"Off\"", "Off"),
            ("[terminal.caret]\nblinking = \"Always\"", "Always"),
            ("[terminal.caret]\nblinking = \"Never\"", "Never"),
            (
                "[desktop.hyprland.config.animations]\nenabled = false",
                "Never",
            ),
        ] {
            let text = render(&merged(user)).unwrap();
            let table = format!("\n\n[cursor.style]\nblinking = \"{want}\"\n\n[colors]\n");
            assert!(text.contains(&table), "{user}");
        }
        let pulse = merged("[terminal.caret]\nblinking = \"Pulse\"");
        let error = render(&pulse).unwrap_err().to_string();
        assert!(error.starts_with("terminal.caret.blinking"), "{error}");

        let path = root.path().join(GOLDEN);
        assert_eq!(fixture(&shipped, &path, false).unwrap(), 1, "missing");
        assert_eq!(fixture(&shipped, &path, true).unwrap(), 0);
        assert_eq!(fixture(&shipped, &path, false).unwrap(), 0);
        let text = fs::read_to_string(&path).unwrap();
        let edited = text.replace("dynamic_padding = false", "dynamic_padding = true");
        fs::write(&path, &edited).unwrap();
        assert_eq!(fixture(&shipped, &path, false).unwrap(), 1, "edited");
        let uneven = merged("[theme]\npadding = '1, 2, 3, 4'\nscrollbar_state = 'hidden'");
        for write in [false, true] {
            let error = fixture(&uneven, &path, write).unwrap_err().to_string();
            assert!(error.starts_with("alacritty: asymmetric [theme].padding '1, 2, 3, 4'"));
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);

        // Fails whatever the vendor tier holds.
        let refused = ["--write-fixture".to_owned(), "/dev/null".to_owned()];
        assert_eq!(main(&refused), 1);
    }
}
