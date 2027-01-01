// AI-hint: Writes the MiOS XDG icon theme (index.theme, SVG icons, alias links) in the palette mios-sync-theme projected to theme.json.
// AI-related: usr/libexec/mios/mios-sync-theme, /etc/mios/theme/theme.json
use crate::support::{Json, Outcome};
use std::{
    ffi::OsString,
    fs,
    io::Write as _,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub const TOOLS: &[crate::Tool] = &[("mios-generate-icons", main)];

const COLOR_KEYS: [&str; 9] = [
    "bg", "fg", "accent", "cursor", "success", "warning", "error", "muted", "subtle",
];

const INDEX: &str = "\
[Icon Theme]
Name=MiOS
Comment=MiOS Sovereign System Icon Theme
Inherits=hicolor,Adwaita
Directories=apps/scalable,status/scalable,devices/scalable,places/scalable

[apps/scalable]
Size=48
MinSize=16
MaxSize=512
Type=Scalable

[status/scalable]
Size=22
MinSize=16
MaxSize=64
Type=Scalable

[devices/scalable]
Size=48
MinSize=16
MaxSize=512
Type=Scalable

[places/scalable]
Size=48
MinSize=16
MaxSize=512
Type=Scalable
";

/// Category, name and body; `{key}` in a body is a palette colour.
const ICONS: &[(&str, &str, &str)] = &[
    (
        "apps",
        "mios-monitor",
        r#"<circle cx="24" cy="24" r="22" fill="{bg}" stroke="{success}" stroke-width="2.5"/><polyline points="4,24 10,24 14,10 20,36 26,18 30,24 44,24" fill="none" stroke="{subtle}" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"/>"#,
    ),
    (
        "apps",
        "mios-installer",
        r#"<circle cx="24" cy="24" r="22" fill="{bg}" stroke="{cursor}" stroke-width="2.5"/><polygon points="26,4 14,22 22,22 20,44 36,20 24,20" fill="{warning}" stroke="none"/>"#,
    ),
    (
        "apps",
        "mios-rescue",
        r#"<circle cx="24" cy="24" r="22" fill="{error_dark}" stroke="{error}" stroke-width="2.5"/><rect x="20" y="10" width="8" height="28" rx="2" fill="{white}"/><rect x="10" y="20" width="28" height="8" rx="2" fill="{white}"/>"#,
    ),
    (
        "apps",
        "mios-auditor",
        r#"<circle cx="24" cy="24" r="22" fill="{accent_dark}" stroke="{accent}" stroke-width="2.5"/><rect x="10" y="12" width="8" height="8" rx="2" fill="{error}"/><rect x="10" y="28" width="8" height="8" rx="2" fill="{cursor}"/><rect x="22" y="14" width="16" height="4" rx="2" fill="{white}"/><rect x="22" y="30" width="16" height="4" rx="2" fill="{white}"/>"#,
    ),
    (
        "apps",
        "mios-snappy-driver",
        r#"<circle cx="24" cy="24" r="22" fill="{bg}" stroke="{subtle}" stroke-width="2.5"/><circle cx="24" cy="24" r="10" fill="none" stroke="{white}" stroke-width="3"/><rect x="21" y="4" width="6" height="10" rx="3" fill="{white}"/><rect x="21" y="34" width="6" height="10" rx="3" fill="{white}"/><rect x="4" y="21" width="10" height="6" rx="3" fill="{white}"/><rect x="34" y="21" width="10" height="6" rx="3" fill="{white}"/><polygon points="25,13 19,23 24,23 22,35 31,21 24,21" fill="{warning}"/>"#,
    ),
    (
        "apps",
        "crystaldiskinfo",
        r#"<circle cx="24" cy="24" r="22" fill="{cursor_dark}" stroke="{warning}" stroke-width="2.5"/><rect x="8" y="14" width="32" height="20" rx="4" fill="{fg}"/><circle cx="16" cy="24" r="3" fill="{success}"/>"#,
    ),
    (
        "apps",
        "crystaldiskmark",
        r#"<circle cx="24" cy="24" r="22" fill="{success_dark}" stroke="{success}" stroke-width="2.5"/><path d="M 8,32 A 16,16 0 1,1 40,32" fill="none" stroke="{white}" stroke-width="3" stroke-linecap="round"/><line x1="24" y1="24" x2="34" y2="14" stroke="{error}" stroke-width="3" stroke-linecap="round"/>"#,
    ),
    (
        "apps",
        "hwinfo",
        r#"<circle cx="24" cy="24" r="22" fill="{accent_dark}" stroke="{subtle}" stroke-width="2.5"/><rect x="12" y="12" width="24" height="24" rx="4" fill="{white}"/><rect x="18" y="18" width="12" height="12" rx="2" fill="{accent_dark}"/>"#,
    ),
    (
        "apps",
        "notepadpp",
        r#"<circle cx="24" cy="24" r="22" fill="{success_dark}" stroke="{success}" stroke-width="2.5"/><rect x="14" y="8" width="20" height="30" rx="3" fill="{white}"/><line x1="10" y1="38" x2="32" y2="14" stroke="{cursor}" stroke-width="3" stroke-linecap="round"/>"#,
    ),
    (
        "apps",
        "7zip",
        r#"<circle cx="24" cy="24" r="22" fill="{cursor_dark}" stroke="{warning}" stroke-width="2.5"/><text x="12" y="32" font-family="monospace" font-size="18" font-weight="bold" fill="{white}">7z</text>"#,
    ),
    (
        "status",
        "mios-agent-idle",
        r#"<circle cx="11" cy="11" r="9" fill="{success}" opacity="0.25" stroke="{success}" stroke-width="1.5"/><circle cx="11" cy="11" r="4" fill="{success}"/>"#,
    ),
    (
        "status",
        "mios-agent-busy",
        r#"<circle cx="11" cy="11" r="9" fill="{cursor}" opacity="0.25" stroke="{cursor}" stroke-width="1.5"/><circle cx="11" cy="11" r="4" fill="{cursor}"/>"#,
    ),
    (
        "apps",
        "mios-shield",
        r#"<polygon points="24,2 44,10 44,30 24,46 4,30 4,10" fill="{cursor}" stroke="{warning}" stroke-width="2" stroke-linejoin="round"/><rect x="21" y="14" width="6" height="20" rx="2" fill="white"/><rect x="14" y="21" width="20" height="6" rx="2" fill="white"/>"#,
    ),
];

const ALIASES: [(&str, &str); 2] = [
    ("utilities-terminal", "mios-monitor"),
    ("drive-harddisk", "crystaldiskinfo"),
];

/// `#RRGGBB` at half brightness.
fn darken(color: &str) -> String {
    let rgb = u32::from_str_radix(&color[1..], 16).unwrap_or_default();
    format!("#{:06X}", (rgb >> 1) & 0x7F7F7F)
}

fn load_palette(path: &Path) -> Outcome<Vec<(String, String)>> {
    let theme = fs::read_to_string(path)
        .map_err(Into::into)
        .and_then(|text| Json::parse(&text))
        .map_err(|e| format!("cannot load resolved palette {}: {e}", path.display()))?;
    if !matches!(theme, Json::Dict(_)) {
        return Err(format!("resolved palette {} is not a JSON object", path.display()).into());
    }
    let color = |key: &str| theme.get(key).and_then(Json::as_str);
    let hex = |text: &str| {
        text.strip_prefix('#')
            .is_some_and(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let mut palette = vec![("white".to_owned(), "#FFFFFF".to_owned())];
    let mut bad = Vec::new();
    for key in COLOR_KEYS {
        match color(key).filter(|text| hex(text)) {
            Some(text) => {
                palette.push((key.into(), text.into()));
                palette.push((format!("{key}_dark"), darken(text)));
            }
            None => bad.push(key),
        }
    }
    if !bad.is_empty() {
        return Err(format!(
            "resolved palette lacks valid icon colors: {}",
            bad.join(", ")
        )
        .into());
    }
    Ok(palette)
}

fn generate(theme: &Path, base: &Path, log: &mut Vec<u8>) -> Outcome<()> {
    let palette = load_palette(theme)?;
    // create_dir_all accepts an empty path, which would scatter the theme over the working directory.
    if base.as_os_str().is_empty() {
        return Err("MIOS_ICON_DIR is empty".into());
    }
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let save = |path: &Path, text: &str| fs::write(path, text).map_err(|e| failed(path, e));
    fs::create_dir_all(base).map_err(|e| failed(base, e))?;
    save(&base.join("index.theme"), INDEX)?;
    for (category, name, body) in ICONS {
        let body = palette
            .iter()
            .fold((*body).to_owned(), |body, (key, color)| {
                body.replace(&format!("{{{key}}}"), color)
            });
        let dir = base.join(category).join("scalable");
        fs::create_dir_all(&dir).map_err(|e| failed(&dir, e))?;
        let path = dir.join(format!("{name}.svg"));
        save(
            &path,
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48" width="48" height="48">
  {body}
</svg>
"#
            ),
        )?;
        // Raw bytes, so a directory name that is not UTF-8 is still printed as it is.
        log.extend([b"  [MiOS-icons] ", path.as_os_str().as_bytes(), b"\n"].concat());
    }
    for (alias, target) in ALIASES {
        // An alias already present, whatever it is, stays as it is.
        let _ = std::os::unix::fs::symlink(
            format!("{target}.svg"),
            base.join(format!("apps/scalable/{alias}.svg")),
        );
    }
    write!(log, "[MiOS-icons] Generated {} SVG icons in ", ICONS.len())?;
    log.extend(base.as_os_str().as_bytes());
    log.extend(
        b"\n[MiOS-icons] Run 'gtk-update-icon-cache -f -t /usr/share/icons/MiOS' after install\n",
    );
    Ok(())
}

fn main(_: &[String]) -> i32 {
    let path = |name: &str, default: &str| -> PathBuf {
        std::env::var_os(name)
            .unwrap_or_else(|| OsString::from(default))
            .into()
    };
    let mut log = Vec::new();
    let done = generate(
        &path("MIOS_THEME_JSON", "/etc/mios/theme/theme.json"),
        &path("MIOS_ICON_DIR", "/usr/share/icons/MiOS"),
        &mut log,
    );
    // Printed last, so a reader that leaves early cannot stop the icons being written.
    let shown = std::io::stdout().write_all(&log);
    match done.and(shown.map_err(Into::into)) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "[mios-generate-icons] ERROR: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// The shipped palette, with one colour in lower case.
    fn shipped_theme() -> String {
        let shipped = mios_resolver::palette::palette_defaults();
        let roles = "bg fg accent cursor success warning error muted subtle".split(' ');
        let theme: serde_json::Map<_, _> = roles
            .map(|role| (role.to_owned(), shipped[role].into()))
            .collect();
        let subtle = shipped["subtle"];
        serde_json::to_string(&theme)
            .unwrap()
            .replace(subtle, &subtle.to_lowercase())
    }

    #[test]
    fn generate_writes_the_icon_theme_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let theme = dir.path().join("theme.json");
        let base = dir.path().join(std::ffi::OsStr::from_bytes(b"bad\xff"));
        let attempt = |palette: &str, base: &Path| {
            fs::write(&theme, palette).unwrap();
            let mut log = Vec::new();
            generate(&theme, base, &mut log).map(|()| log)
        };
        let theme_text = shipped_theme();
        let shipped = |role: &str| mios_resolver::palette::palette_defaults()[role];
        for (palette, base, want) in [
            ("[1]", base.as_path(), "is not a JSON object"),
            ("{bad", &base, "cannot load resolved palette"),
            (
                &theme_text.replace(shipped("error"), "#DC27é1"),
                &base,
                "icon colors: error",
            ),
            (
                &theme_text
                    .replace(&format!("\"{}\"", shipped("fg")), "3")
                    .replace(&shipped("subtle").to_lowercase(), "red"),
                &base,
                "icon colors: fg, subtle",
            ),
            (&theme_text, Path::new(""), "MIOS_ICON_DIR is empty"),
        ] {
            let error = attempt(palette, base).unwrap_err().to_string();
            assert!(error.contains(want), "{want}: {error}");
            assert!(!base.exists(), "{want}");
        }

        let log = attempt(&theme_text, &base).unwrap();
        let mut all = Sha256::new();
        all.update(fs::read(base.join("index.theme")).unwrap());
        for (category, name, _) in ICONS {
            all.update(fs::read(base.join(format!("{category}/scalable/{name}.svg"))).unwrap());
        }
        assert_eq!(
            format!("{:x}", all.finalize()),
            "7a831560c2c9089354c0ba3e7e83be4c8e126ecd3d3f7270192d857f59c3f1b4"
        );
        for (alias, target) in [
            ("utilities-terminal.svg", "mios-monitor.svg"),
            ("drive-harddisk.svg", "crystaldiskinfo.svg"),
        ] {
            let link = fs::read_link(base.join("apps/scalable").join(alias)).unwrap();
            assert_eq!(link, Path::new(target), "{alias}");
        }
        // Printed paths keep their bytes.
        let lines: Vec<_> = log.split(|byte| *byte == b'\n').collect();
        assert_eq!(lines.len(), ICONS.len() + 3);
        assert!(lines[0].ends_with(b"/bad\xff/apps/scalable/mios-monitor.svg"));
        let last = [b" 13 SVG icons in ", base.as_os_str().as_bytes()].concat();
        assert!(lines[ICONS.len()].ends_with(&last));
    }
}
