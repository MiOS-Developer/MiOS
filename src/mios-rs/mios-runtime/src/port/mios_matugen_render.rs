// AI-hint: Renders the colours of GTK, Qt and base16 programs with matugen from the accent colour in the settings, at the start of a desktop session.
// AI-related: usr/lib/systemd/user/mios-matugen-render.service, usr/share/mios/matugen/templates, usr/share/mios/mios.toml [theme.matugen]
use crate::support::{at, config, repr, Outcome};
use std::{
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    process::Command,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-matugen-render", main)];

const USAGE: &str = "usage: mios-matugen-render [-h] [--config-root CONFIG_ROOT]";

fn main(args: &[String]) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = match words[..] {
        [] => None,
        ["-h" | "--help"] => {
            println!("{USAGE}\n\nRender the MiOS Linux palette from layered SSOT via matugen\n\n  --config-root CONFIG_ROOT  write below this folder instead of the home folder");
            return 0;
        }
        ["--config-root", root] => Some(root),
        [one] if one.starts_with("--config-root=") => one.split_once('=').map(|(_, root)| root),
        _ => {
            eprintln!("{USAGE}\nmios-matugen-render: error: unexpected arguments");
            return 2;
        }
    };
    match config().and_then(|settings| render(&settings, root.map(Path::new))) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mios-matugen-render: {e}");
            1
        }
    }
}

fn render(settings: &Value, root: Option<&Path>) -> Outcome<()> {
    let get = |dotted: &str| {
        let value = at(settings, dotted);
        value.ok_or_else(|| format!("SSOT reference does not resolve: {dotted}"))
    };
    let matugen = get("theme.matugen")?;
    if matugen.get("enable").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    let word = |key: &str| {
        let value = matugen.get(key).and_then(Value::as_str);
        value.ok_or_else(|| format!("[theme.matugen].{key} is not set to a text"))
    };
    let accent = get(word("source_color_ref")?)?.as_str().unwrap_or_default();
    let digits = accent.strip_prefix('#').unwrap_or_default();
    if digits.len() != 6 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return Err("theme.matugen source color must resolve to #RRGGBB".into());
    }
    let scheme = get(word("mode_ref")?)?.as_str().unwrap_or_default();
    let light = ["light", "prefer-light"].contains(&scheme.to_lowercase().as_str());

    let home = match root {
        Some(root) => std::path::absolute(root)?,
        None => std::env::home_dir().ok_or("no home folder")?,
    };
    // The path of a template, and where its result goes.
    let mut surfaces = vec![];
    let templates = Path::new(word("template_dir")?);
    for (name, template) in [
        ("gtk3", "gtk.css"),
        ("gtk4", "gtk.css"),
        ("qt", "qt.conf"),
        ("base16", "base16.json"),
    ] {
        let output = matugen.get("outputs").and_then(|outputs| outputs.get(name));
        let output = output.and_then(Value::as_str);
        let output = output.ok_or_else(|| format!("matugen outputs have no path for {name}"))?;
        surfaces.push((name, templates.join(template), below(output, &home)?));
    }
    let file = below(word("config_path")?, &home)?;
    write_config(&file, &surfaces)?;
    let ended = Command::new("matugen")
        .args(["color", "hex", accent, "--type", word("scheme_type")?])
        .args(["--mode", if light { "light" } else { "dark" }])
        .arg("--config")
        .arg(&file)
        .status()
        .map_err(|e| format!("matugen: {e}"))?;
    if !ended.success() {
        return Err(format!("matugen failed: {ended}").into());
    }
    Ok(())
}

/// A set path, `~/` being `home`. Every path must stay below it.
fn below(raw: &str, home: &Path) -> Outcome<PathBuf> {
    let path = match raw.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(raw),
    };
    if !path.is_absolute() {
        let raw = repr(raw)?;
        return Err(format!("matugen output path must be absolute or home-relative: {raw}").into());
    }
    // /home is a link to /var/home on an image-based system, and a path may be set with either name.
    let real = home.canonicalize().unwrap_or_else(|_| home.to_owned());
    let inside = path.starts_with(home) || path.starts_with(real);
    if !inside || path.components().any(|part| part == Component::ParentDir) {
        return Err(format!("matugen path escapes user home: {}", repr(raw)?).into());
    }
    Ok(path)
}

/// Writes matugen's own settings file, in one step.
fn write_config(file: &Path, surfaces: &[(&str, PathBuf, PathBuf)]) -> Outcome<()> {
    let text = |path: &Path| Value::String(path.display().to_string());
    let mut lines = "[config]\nversion = 2\n".to_owned();
    for (name, from, to) in surfaces {
        lines += &format!(
            "\n[templates.{name}]\ninput_path = {}\noutput_path = {}\n",
            text(from),
            text(to)
        );
    }
    let folder = file.parent().ok_or("the matugen settings need a folder")?;
    fs::create_dir_all(folder)?;
    // Only its owner can read it.
    let mut pending = tempfile::NamedTempFile::new_in(folder)?;
    pending.write_all(lines.as_bytes())?;
    pending.persist(file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_path_leaves_the_home_folder() {
        let (dir, place) = (tempfile::tempdir().unwrap(), "x/colors.css");
        let real = dir.path().canonicalize().unwrap().join("real");
        let link = dir.path().join("link");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        for (raw, wanted) in [
            (format!("~/{place}"), link.join(place)),
            (format!("{}/{place}", link.display()), link.join(place)),
            (format!("{}/{place}", real.display()), real.join(place)),
        ] {
            assert_eq!(below(&raw, &link).unwrap(), wanted);
        }
        for (raw, why) in [
            ("/etc/passwd", "escapes user home"),
            ("~/../other/colors.css", "escapes user home"),
            (place, "must be absolute or home-relative"),
            ("~root/colors.css", "must be absolute or home-relative"),
        ] {
            let told = below(raw, &link).unwrap_err().to_string();
            assert!(told.contains(why), "{raw}: {told}");
        }
    }
}
