// AI-hint: Native `render` and `capture` verbs of the dotfiles projector; byte-exact, template-only capture.
// AI-related: usr/libexec/mios/mios-dotfiles-render, src/mios-rs/miosd/src/dotfiles/template.rs, src/mios-rs/miosd/src/dotfiles/registry.rs
//! `render` writes each template surface's derived bytes to its committed target
//! (no newline translation, mode preserved, atomic rename). `capture` turns a
//! committed artifact back into a template by replacing palette hex with
//! `@MIOS:token@`, and refuses to write when a re-render would not reproduce the
//! artifact byte-for-byte. Merge kinds are for mios-dotfiles-render alone.

use super::registry::{Registry, Surface, SurfaceKind};
use super::template::{self, LiteralStyle};
use mios_config::MiosConfig;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;

const TAG: &str = "[mios-dotfiles-render]";

/// The merged SSOT tree and its typed view, read from the vendor tier under `root`.
pub struct Ssot {
    pub config: MiosConfig,
    pub merged: toml::Value,
}

impl Ssot {
    pub fn from_root(root: &Path) -> Result<Self, String> {
        let path = root.join("usr/share/mios/mios.toml");
        let source = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let config: MiosConfig =
            toml::from_str(&source).map_err(|e| format!("{}: {e}", path.display()))?;
        let merged = toml::Value::Table(config.raw.clone());
        Ok(Self { config, merged })
    }
}

fn scalar_text(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Boolean(b) => Some(if *b { "True" } else { "False" }.to_string()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::Float(f) => Some(f.to_string()),
        toml::Value::Datetime(d) => Some(d.to_string()),
        _ => None,
    }
}

fn settings(merged: &toml::Value, section: &str) -> Vec<(String, String)> {
    merged
        .get(section)
        .and_then(toml::Value::as_table)
        .map(|table| {
            table
                .iter()
                .filter_map(|(k, v)| scalar_text(v).map(|t| (format!("{section}_{k}"), t)))
                .collect()
        })
        .unwrap_or_default()
}

fn path_int(merged: &toml::Value, path: &str) -> Option<i64> {
    let mut cur = merged;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    cur.as_integer()
}

/// Ordered token list for a surface (Python `_resolved_for` + `_panel_tokens`).
pub fn resolved_for(ssot: &Ssot, section: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let mut out = template::colors(&ssot.config).map_err(|e| e.to_string())?;
    let theme = ssot.merged.get("theme");
    let acrylic = theme
        .and_then(|t| t.get("acrylic"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let opacity = theme
        .and_then(|t| t.get("opacity"))
        .and_then(toml::Value::as_integer)
        .unwrap_or(100);
    let alpha = if acrylic {
        // Python round() is half-to-even; opacity*255/100 only ties at .5.
        let exact = opacity.clamp(0, 100) as f64 * 255.0 / 100.0;
        let floor = exact.floor();
        let diff = exact - floor;
        let r = if (diff - 0.5).abs() < 1e-9 {
            if (floor as i64) % 2 == 0 {
                floor
            } else {
                floor + 1.0
            }
        } else {
            exact.round()
        };
        r as i64
    } else {
        255
    };
    let bg = out
        .iter()
        .find(|(k, _)| k == "bg")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    out.push(("bg_alpha".into(), format!("{bg}{alpha:02X}")));
    out.extend(settings(&ssot.merged, "identity"));
    if let Some(section) = section {
        out.extend(settings(&ssot.merged, section));
    }
    let inset = path_int(&ssot.merged, "theme.shell.inset_px");
    let top = path_int(&ssot.merged, "theme.shell.top_height_px");
    let rounding = path_int(&ssot.merged, "desktop.hyprland.config.decoration.rounding");
    if let (Some(inset), Some(top), Some(rounding)) = (inset, top, rounding) {
        let pad = inset.max(rounding - top.div_euclid(2));
        out.push(("panel.pad_px".into(), pad.to_string()));
        out.push((
            "panel.inner_radius_px".into(),
            (rounding - pad).max(0).to_string(),
        ));
    }
    Ok(out)
}

fn style_of(surface: &Surface) -> LiteralStyle {
    match surface.literals.as_deref() {
        Some("js") => LiteralStyle::Js,
        _ => LiteralStyle::Conf,
    }
}

/// Concatenate `kargs` arrays from every `*.toml` drop-in in `dir` (sorted by filename)
/// into a single-line kernel cmdline with a trailing newline (ROADMAP #2024).
pub fn flatten_kargs_dir(dir: &Path) -> Result<String, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut files: Vec<std::path::PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("toml"))
        .collect();
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let mut args: Vec<String> = Vec::new();
    for path in files {
        let raw = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc: toml::Value = raw
            .parse()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(arr) = doc.get("kargs").and_then(toml::Value::as_array) {
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| format!("{}: non-string entry in kargs", path.display()))?;
                if !s.is_empty() {
                    args.push(s.to_string());
                }
            }
        }
    }
    let mut out = args.join(" ");
    out.push('\n');
    Ok(out)
}

/// The committed bytes of a template or kargs-flatten surface.
pub fn derive(root: &Path, ssot: &Ssot, surface: &Surface) -> Result<String, String> {
    if surface.kind == SurfaceKind::KargsFlatten {
        return flatten_kargs_dir(&root.join(&surface.template));
    }
    let text = fs::read_to_string(root.join(&surface.template))
        .map_err(|e| format!("{}: {e}", surface.template))?;
    let resolved: HashMap<String, String> = resolved_for(ssot, surface.section.as_deref())?
        .into_iter()
        .collect();
    template::derive_template(&text, &resolved, &ssot.merged, style_of(surface))
        .map_err(|e| format!("{}: {e}", surface.name))
}

/// Temp file beside the target, then rename; an existing target's mode is kept.
pub fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{}: no parent", path.display()))?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("out"),
        std::process::id()
    ));
    let result = (|| -> std::io::Result<()> {
        fs::write(&tmp, text.as_bytes())?;
        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(path) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| format!("{}: {e}", path.display()))
}

fn select<'a>(registry: &'a Registry, names: &[String]) -> Result<Vec<&'a Surface>, String> {
    if names.is_empty() {
        return Ok(registry.surfaces().iter().collect());
    }
    names
        .iter()
        .map(|n| {
            registry
                .get(n)
                .ok_or_else(|| format!("unknown surface {n:?}"))
        })
        .collect()
}

/// `render [names...]`: returns the process exit code.
pub fn render(root: &Path, names: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let result = (|| -> Result<i32, String> {
        let ssot = Ssot::from_root(root)?;
        let registry = Registry::from_root(root)?;
        for surface in select(&registry, names)? {
            let src = root.join(&surface.template);
            let exists = match surface.kind {
                SurfaceKind::KargsFlatten => src.is_dir(),
                _ => src.is_file(),
            };
            if !exists {
                let _ = writeln!(
                    err,
                    "{TAG} skip {}: no template ({}) -- run `capture {}`",
                    surface.name, surface.template, surface.name
                );
                continue;
            }
            if !matches!(
                surface.kind,
                SurfaceKind::Template | SurfaceKind::KargsFlatten
            ) {
                let _ = writeln!(
                    err,
                    "{TAG} skip {}: kind={} is rendered by mios-dotfiles-render only",
                    surface.name,
                    surface.kind.as_str()
                );
                continue;
            }
            let bytes = derive(root, &ssot, surface)?;
            let art = surface.committed_path()?;
            write_atomic(&root.join(art), &bytes)?;
            let _ = writeln!(out, "{TAG} rendered {} -> {art}", surface.name);
        }
        Ok(0)
    })();
    result.unwrap_or_else(|e| {
        let _ = writeln!(err, "{TAG} render: {e}");
        1
    })
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Replace every `#RRGGBB` (word-boundary terminated) that the map knows with its token.
pub fn hex_to_tokens(text: &str, tmap: &HashMap<String, String>) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut count = 0;
    let mut rest = text;
    while let Some(pos) = rest.find('#') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let cand = tail
            .get(..7)
            .filter(|c| c[1..].bytes().all(|b| b.is_ascii_hexdigit()));
        let boundary = cand.is_some_and(|c| !tail[c.len()..].chars().next().is_some_and(is_word));
        match (cand, boundary) {
            (Some(c), true) => {
                if let Some(tok) = tmap.get(&c.to_uppercase()) {
                    out.push_str(&format!("@MIOS:{tok}@"));
                    count += 1;
                } else {
                    out.push_str(c);
                }
                rest = &tail[7..];
            }
            _ => {
                out.push('#');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    (out, count)
}

/// `capture <names...|all>`: returns the process exit code.
pub fn capture(root: &Path, names: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    if names.is_empty() {
        let _ = writeln!(err, "{TAG} capture needs a surface name (or 'all')");
        return 2;
    }
    let (ssot, registry) = match (Ssot::from_root(root), Registry::from_root(root)) {
        (Ok(s), Ok(r)) => (s, r),
        (Err(e), _) | (_, Err(e)) => {
            let _ = writeln!(err, "{TAG} capture: {e}");
            return 1;
        }
    };
    let resolved = match resolved_for(&ssot, None) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "{TAG} capture: {e}");
            return 1;
        }
    };
    let tmap = template::token_map(&resolved);
    let map: HashMap<String, String> = resolved.into_iter().collect();
    let all: Vec<String> = registry.surfaces().iter().map(|s| s.name.clone()).collect();
    let names = if names == ["all"] { &all[..] } else { names };
    let mut rc = 0;
    for name in names {
        let Some(surface) = registry.get(name) else {
            let _ = writeln!(err, "{TAG} capture: unknown surface {name:?}");
            rc = 2;
            continue;
        };
        if surface.kind != SurfaceKind::Template {
            let _ = writeln!(err, "{TAG} capture {name}: kind={} surface is not hex-captured (template-only) -- skipping", surface.kind.as_str());
            continue;
        }
        if let Some(section) = &surface.section {
            let _ = writeln!(err, "{TAG} capture {name}: settings surface ([{section}] projection) is hand-authored, not hex-captured -- skipping");
            continue;
        }
        let Ok(original) = fs::read_to_string(root.join(&surface.target)) else {
            let _ = writeln!(
                err,
                "{TAG} capture {name}: artifact absent ({})",
                surface.target
            );
            rc = 1;
            continue;
        };
        let (tmpl_text, n) = hex_to_tokens(&original, &tmap);
        let rendered = template::render_text(&tmpl_text, &map, &ssot.merged, style_of(surface));
        if rendered.as_deref().ok() != Some(original.as_str()) {
            let _ = writeln!(err, "{TAG} capture {name}: LOSSY round-trip (likely lowercase hex or a non-canonical palette form) -- NOT writing template. Normalize the artifact's palette hex to the SSOT canonical form and retry.");
            rc = 1;
            continue;
        }
        if let Err(e) = write_atomic(&root.join(&surface.template), &tmpl_text) {
            let _ = writeln!(err, "{TAG} capture {name}: {e}");
            rc = 1;
            continue;
        }
        let _ = writeln!(
            out,
            "{TAG} captured {name}: {n} token(s) -> {} (round-trip verified)",
            surface.template
        );
    }
    rc
}
