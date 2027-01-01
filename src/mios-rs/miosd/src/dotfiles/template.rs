// AI-hint: Pure @MIOS token substitution shared by native dotfiles projectors.
// AI-related: usr/libexec/mios/mios-dotfiles-render, src/mios-rs/miosd/src/lib.rs, mios-config
//! The reusable, side-effect-free template engine beneath `miosd::dotfiles`.
//!
//! Callers build a resolved token map from the typed configuration and pass the
//! merged TOML tree for arbitrary dotted/underscored lookups. This module only
//! substitutes text; it never reads or writes system or home files.

use mios_config::MiosConfig;
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::ops::Range;

const PALETTE_DEFAULTS: &[(&str, &str)] = &[
    ("bg", "#282262"),
    ("fg", "#E7DFD3"),
    ("accent", "#1A407F"),
    ("cursor", "#F35C15"),
    ("success", "#3E7765"),
    ("warning", "#F35C15"),
    ("error", "#DC271B"),
    ("info", "#1A407F"),
    ("muted", "#948E8E"),
    ("subtle", "#B7C9D7"),
    ("earth", "#734F39"),
    ("silver", "#E0E0E0"),
    ("ansi_0_black", "#282262"),
    ("ansi_1_red", "#DC271B"),
    ("ansi_2_green", "#3E7765"),
    ("ansi_3_yellow", "#F35C15"),
    ("ansi_4_blue", "#1A407F"),
    ("ansi_5_magenta", "#734F39"),
    ("ansi_6_cyan", "#B7C9D7"),
    ("ansi_7_white", "#E7DFD3"),
    ("ansi_8_bright_black", "#948E8E"),
    ("ansi_9_bright_red", "#FF6B5C"),
    ("ansi_10_bright_green", "#5FAA8E"),
    ("ansi_11_bright_yellow", "#FF8540"),
    ("ansi_12_bright_blue", "#3D6BA8"),
    ("ansi_13_bright_magenta", "#9D7660"),
    ("ansi_14_bright_cyan", "#E0E0E0"),
    ("ansi_15_bright_white", "#FFFFFF"),
];

const EXCLUDED_TOKEN_VALUES: &[&str] = &["#FFFFFF", "#000000"];
const SENTINEL_PREFIX: &str = "@MIOS:";

/// Boolean spelling used by the target template language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiteralStyle {
    /// btop/conf and QML string comparisons use Python's `True` / `False`.
    #[default]
    Conf,
    /// JSON and JavaScript values use lowercase booleans.
    Js,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateErrorKind {
    UnknownToken,
    NonScalarToken,
    UnresolvedReference,
}

/// A substitution failure with the byte span of the original `@MIOS:...@` token.
/// The caller can turn this span into its preferred diagnostic type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError {
    pub token: String,
    pub span: Range<usize>,
    pub kind: TemplateErrorKind,
    message: String,
}

impl TemplateError {
    fn new(token: &str, span: Range<usize>, kind: TemplateErrorKind, message: String) -> Self {
        Self {
            token: token.to_string(),
            span,
            kind,
            message,
        }
    }
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for TemplateError {}

/// Palette values in Python `mios_toml.colors()` order, with its defaults.
/// Values from the typed `mios-config` view override the defaults.
pub fn colors(config: &MiosConfig) -> Result<Vec<(String, String)>, TemplateError> {
    let table = config.section("colors").and_then(toml::Value::as_table);
    let merged = toml::Value::Table(config.raw.clone());
    PALETTE_DEFAULTS
        .iter()
        .map(|(name, fallback)| {
            let value = match table.and_then(|colors| colors.get(*name)) {
                Some(value) => format_scalar(
                    &format!("colors.{name}"),
                    value,
                    LiteralStyle::Conf,
                    0..0,
                    &merged,
                )?,
                None => (*fallback).to_string(),
            };
            Ok(((*name).to_string(), value))
        })
        .collect()
}

/// Settings-surface tokens: every FLAT scalar key of `[identity]` (always
/// injected) and of `[<section>]` becomes `<table>_<key>`, rendered with the
/// conf literal style. Nested tables and arrays are skipped. Sections apply in
/// order, identity first, section last.
pub fn settings_tokens(
    merged: &toml::Value,
    section: Option<&str>,
) -> Result<HashMap<String, String>, TemplateError> {
    let mut map = HashMap::new();
    for name in ["identity"].into_iter().chain(section) {
        let Some(table) = walk_path(merged, name).and_then(toml::Value::as_table) else {
            continue;
        };
        for (key, value) in table {
            if matches!(value, toml::Value::Table(_) | toml::Value::Array(_)) {
                continue;
            }
            let token = if name.contains('.') {
                format!("{name}.{key}")
            } else {
                format!("{name}_{key}")
            };
            let text = format_scalar(&token, value, LiteralStyle::Conf, 0..0, merged)?;
            map.insert(token, text);
        }
    }
    Ok(map)
}

/// Build the reverse hex map used by artifact capture. First token wins, so
/// canonical semantic names precede their `ansi_*` aliases in the input slice.
pub fn token_map(resolved: &[(String, String)]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for (token, value) in resolved {
        let upper = value.to_uppercase();
        if EXCLUDED_TOKEN_VALUES.contains(&upper.as_str()) {
            continue;
        }
        map.entry(upper).or_insert_with(|| token.clone());
    }
    map
}

/// Render a template with pre-resolved tokens and a merged TOML tree.
/// Unknown tokens fail with their exact source byte span; malformed sentinel
/// text that does not match `@MIOS:[a-z0-9_.-]+@` is preserved verbatim.
pub fn render_text(
    template: &str,
    resolved: &HashMap<String, String>,
    merged: &toml::Value,
    style: LiteralStyle,
) -> Result<String, TemplateError> {
    let mut rendered = String::with_capacity(template.len());
    let mut cursor = 0;
    while let Some((span, token)) = next_sentinel(template, cursor) {
        rendered.push_str(&template[cursor..span.start]);
        let value = resolve_token(token, &span, resolved, merged, style)?;
        rendered.push_str(&value);
        cursor = span.end;
    }
    rendered.push_str(&template[cursor..]);
    Ok(rendered)
}

/// Derive a whole-file template. Kept as a named facade for the registry and
/// follow-on settings projector; it performs no filesystem I/O.
pub fn derive_template(
    template: &str,
    resolved: &HashMap<String, String>,
    merged: &toml::Value,
    style: LiteralStyle,
) -> Result<String, TemplateError> {
    render_text(template, resolved, merged, style)
}

fn next_sentinel(text: &str, from: usize) -> Option<(Range<usize>, &str)> {
    let bytes = text.as_bytes();
    let mut search = from;
    while let Some(relative) = text.get(search..)?.find(SENTINEL_PREFIX) {
        let start = search + relative;
        let token_start = start + SENTINEL_PREFIX.len();
        let mut end = token_start;
        while end < bytes.len()
            && (bytes[end].is_ascii_lowercase()
                || bytes[end].is_ascii_digit()
                || bytes[end] == b'_'
                || bytes[end] == b'.'
                || bytes[end] == b'-')
        {
            end += 1;
        }
        if end > token_start && bytes.get(end) == Some(&b'@') {
            return Some((start..end + 1, &text[token_start..end]));
        }
        search = start + 1;
    }
    None
}

fn resolve_token(
    token: &str,
    span: &Range<usize>,
    resolved: &HashMap<String, String>,
    merged: &toml::Value,
    style: LiteralStyle,
) -> Result<String, TemplateError> {
    if let Some(base) = token.strip_suffix(".hex") {
        if let Some(value) = resolved.get(base).filter(|value| is_hex_color(value)) {
            return Ok(value[1..].to_string());
        }
    }
    if let Some(value) = resolved.get(token) {
        return Ok(value.clone());
    }
    if let Some(value) = resolve_arbitrary_token(token, span, merged, style)? {
        return Ok(value);
    }
    Err(TemplateError::new(
        token,
        span.clone(),
        TemplateErrorKind::UnknownToken,
        format!(
            "unknown theme/dotfile token @MIOS:{token}@ (not in [colors] or arbitrary key lookup)"
        ),
    ))
}

fn resolve_arbitrary_token(
    token: &str,
    span: &Range<usize>,
    merged: &toml::Value,
    style: LiteralStyle,
) -> Result<Option<String>, TemplateError> {
    if let Some(value) = walk_path(merged, token) {
        return format_scalar(token, value, style, span.clone(), merged).map(Some);
    }
    let parts: Vec<&str> = token.split('_').collect();
    for split in 1..parts.len() {
        let path = format!("{}.{}", parts[..split].join("_"), parts[split..].join("_"));
        if let Some(value) = walk_path(merged, &path) {
            if matches!(value, toml::Value::Table(_) | toml::Value::Array(_)) {
                continue;
            }
            return format_scalar(token, value, style, span.clone(), merged).map(Some);
        }
    }
    Ok(None)
}

fn walk_path<'a>(tree: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    let mut current = tree;
    for part in path.split('.') {
        current = current.as_table()?.get(part)?;
    }
    Some(current)
}

fn format_scalar(
    token: &str,
    value: &toml::Value,
    style: LiteralStyle,
    span: Range<usize>,
    merged: &toml::Value,
) -> Result<String, TemplateError> {
    match value {
        toml::Value::String(value) => expand_references(token, value, span, value, merged),
        toml::Value::Boolean(value) => Ok(match (style, value) {
            (LiteralStyle::Js, true) => "true".to_string(),
            (LiteralStyle::Js, false) => "false".to_string(),
            (LiteralStyle::Conf, true) => "True".to_string(),
            (LiteralStyle::Conf, false) => "False".to_string(),
        }),
        toml::Value::Integer(value) => Ok(value.to_string()),
        toml::Value::Float(value) => Ok(format_python_float(*value)),
        toml::Value::Datetime(value) => Ok(value.to_string()),
        toml::Value::Array(_) | toml::Value::Table(_) => Err(TemplateError::new(
            token,
            span,
            TemplateErrorKind::NonScalarToken,
            format!("token @MIOS:{token}@ names a table or array, not a scalar"),
        )),
    }
}

fn format_python_float(value: f64) -> String {
    let mut rendered = value.to_string();
    if !rendered.contains('.') && !rendered.contains('e') && !rendered.contains('E') {
        rendered.push_str(".0");
    }
    rendered
}

fn expand_references(
    token: &str,
    value: &str,
    span: Range<usize>,
    original: &str,
    merged: &toml::Value,
) -> Result<String, TemplateError> {
    if !value.contains("${") {
        return Ok(value.to_string());
    }
    let mut exports =
        mios_resolver::emit::build_exports_map(merged, mios_resolver::stack_offset_of(merged));
    exports.insert("__MIOS_DOTFILES_TEMPLATE_VALUE".into(), value.into());
    mios_resolver::emit::resolve_cross_references(&mut exports);
    let expanded = exports
        .remove("__MIOS_DOTFILES_TEMPLATE_VALUE")
        .unwrap_or_else(|| value.to_string());
    if expanded.contains("${") {
        return Err(TemplateError::new(
            token,
            span,
            TemplateErrorKind::UnresolvedReference,
            format!(
                "token @MIOS:{token}@ = {original:?} keeps an unresolved reference after expansion ({expanded:?})"
            ),
        ));
    }
    Ok(expanded)
}

fn is_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use super::*;
    use sha2::Digest;
    use std::path::Path;

    #[test]
    fn settings_surfaces_btop_and_gitconfig_byte_match_committed_artifacts() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect(path);
        let template = |name: &str| read(&format!("usr/share/mios/theme/templates/{name}"));
        let merged: toml::Value = read("usr/share/mios/mios.toml")
            .parse()
            .expect("committed source SSOT parses");
        for (section, name, artifact) in [
            (
                "terminal.desktop.views.system.btop",
                "btop.conf.tmpl",
                "etc/btop/btop.conf",
            ),
            ("gitconfig", "gitconfig.tmpl", "etc/skel/.gitconfig"),
        ] {
            let tokens = settings_tokens(&merged, Some(section)).expect("settings tokens");
            let rendered = render_text(&template(name), &tokens, &merged, LiteralStyle::Conf)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(rendered, read(artifact), "{artifact} drifted from {name}");
        }

        let mut config = MiosConfig::default();
        let palette = merged.get("colors").expect("[colors] exists").clone();
        config.raw.insert("colors".to_string(), palette);
        let resolved: HashMap<String, String> = colors(&config)
            .expect("typed color section resolves")
            .into_iter()
            .collect();
        // Every color surface is rendered before the hashes are compared, so one stale row hides no other.
        let mut stale = Vec::new();
        for (name, want) in [
            (
                "btop-mios.theme.tmpl",
                "e2c72fd8bf1d9f35b68a10b56abe7e7c116c26d323e25a1cc59378f6e1014ce5",
            ),
            (
                "oh-my-posh.omp.json.tmpl",
                "559cc5a4c819b23ff90c863735844bf0710f79b3a06c347813894b06fd0e2d15",
            ),
            (
                "quickshell-Theme.qml.tmpl",
                "66e90244f897c7bd65640fc95f5d7122d983cc660bc8455d478bca6f625eceb1",
            ),
            (
                "fastfetch-config.jsonc.tmpl",
                "b03fcd5c8ba7f9fa6f42ab1d8c2b2b68e5b736b4162e442c2def2de935de1c42",
            ),
            (
                "mios-app-shell.css.tmpl",
                "5dd2af945195af1eb79736b53bde4e905597781d1bd56813ac66b9c0e9a1bf88",
            ),
            (
                "mios-colors.sh.tmpl",
                "bc5491acc5af2003e4eef4998c5ee4fefd50e792560649f5b2730289839a859c",
            ),
        ] {
            let rendered = derive_template(&template(name), &resolved, &merged, LiteralStyle::Conf)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(
                next_sentinel(&rendered, 0).is_none(),
                "{name} retains an unresolved @MIOS token"
            );
            let got = format!("{:x}", sha2::Sha256::digest(rendered.as_bytes()));
            if got != want {
                stale.push(format!("{name}: got {got}, want {want}"));
            }
        }
        assert!(
            stale.is_empty(),
            "color surfaces differ from the recorded hashes: {stale:#?}"
        );
    }

    #[test]
    fn tokens_resolve_render_and_report_their_source_span() {
        use TemplateErrorKind::{NonScalarToken, UnknownToken, UnresolvedReference};
        let tree = |source: &str| -> toml::Value { source.parse().expect("fixture parses") };
        let pair = |(key, value): (&str, &str)| (key.to_string(), value.to_string());

        let defaults = colors(&MiosConfig::default()).expect("palette defaults resolve");
        let mut config = MiosConfig::default();
        let accent = tree("accent = '#123ABC'\n");
        config.raw.insert("colors".to_string(), accent);
        let overridden = colors(&config).expect("typed palette override resolves");
        for (label, got, want) in [
            ("first default", defaults.first(), ("bg", "#282262")),
            (
                "last default",
                defaults.last(),
                ("ansi_15_bright_white", "#FFFFFF"),
            ),
            ("overridden", overridden.get(2), ("accent", "#123ABC")),
            ("beside the override", overridden.first(), ("bg", "#282262")),
        ] {
            assert_eq!(got, Some(&pair(want)), "palette: {label}");
        }

        let demo = tree("[identity]\nusername = 'ada'\n[demo]\nflag = true\nn = 3\nf = 2.0\nlist = [1]\n[demo.sub]\nx = 1\n");
        for (section, token, want) in [
            (Some("demo"), "identity_username", Some("ada")),
            (Some("demo"), "demo_flag", Some("True")),
            (Some("demo"), "demo_n", Some("3")),
            (Some("demo"), "demo_f", Some("2.0")),
            (Some("demo"), "demo_list", None),
            (Some("demo"), "demo_sub", None),
            (None, "demo_flag", None),
        ] {
            let tokens = settings_tokens(&demo, section).expect("tokens");
            let got = tokens.get(token).map(String::as_str);
            assert_eq!(got, want, "settings token {token} of {section:?}");
        }

        let map = token_map(
            &[
                ("accent", "#123abc"),
                ("ansi_4_blue", "#123ABC"),
                ("black", "#000000"),
                ("white", "#FFFFFF"),
            ]
            .map(pair),
        );
        for (hex, want) in [
            ("#123ABC", Some("accent")),
            ("#000000", None),
            ("#FFFFFF", None),
        ] {
            assert_eq!(map.get(hex).map(String::as_str), want, "reverse map {hex}");
        }

        let shell = "[identity]\nfull_name = 'Ada Lovelace'\n\
                     [theme.shell]\nenabled = true\ngap = 4\n\
                     [theme.shell.palette]\ncolors = ['red', 'blue']\n";
        let accent = "[colors]\naccent = '#123ABC'\n";
        let blue = &[("accent", "#123ABC"), ("ansi_4_blue", "#123ABC")][..];
        let (conf, js) = (LiteralStyle::Conf, LiteralStyle::Js);
        for (source, resolved, style, template, want) in [
            (
                shell,
                blue,
                conf,
                "@MIOS:accent@|@MIOS:accent.hex@|@MIOS:theme.shell.enabled@|@MIOS:theme.shell.gap@|@MIOS:identity_full_name@",
                Ok("#123ABC|123ABC|True|4|Ada Lovelace"),
            ),
            (shell, blue, js, "@MIOS:theme.shell.enabled@", Ok("true")),
            (
                shell,
                blue,
                conf,
                "@MIOS:theme.shell.palette@",
                Err((NonScalarToken, 0..26, "theme.shell.palette")),
            ),
            (
                shell,
                blue,
                conf,
                "@MIOS:theme.shell.palette.colors@",
                Err((NonScalarToken, 0..33, "theme.shell.palette.colors")),
            ),
            // The span counts bytes: λ takes two.
            (
                accent,
                &[],
                conf,
                "λ @MIOS:unknown.token@",
                Err((UnknownToken, 3..23, "unknown.token")),
            ),
            (
                accent,
                &[],
                conf,
                "@MIOS:UPPER@ @MIOS:bad token@",
                Ok("@MIOS:UPPER@ @MIOS:bad token@"),
            ),
            (
                "[service]\nurl = '${MIOS_NOT_DECLARED}:8080'\n",
                &[],
                conf,
                "@MIOS:service.url@",
                Err((UnresolvedReference, 0..18, "service.url")),
            ),
            (
                "[versions]\nfedora = 'fixture'\n\
                 [network]\nbind_all = '0.0.0.0'\n\
                 [service]\nendpoint = 'http://${MIOS_NETWORK_BIND_ALL}:8090'\n",
                &[],
                conf,
                "@MIOS:service.endpoint@",
                Ok("http://0.0.0.0:8090"),
            ),
        ] {
            let resolved = resolved.iter().copied().map(pair).collect();
            let got = render_text(template, &resolved, &tree(source), style);
            let got = got.map_err(|error| (error.kind, error.span, error.token));
            let want = want
                .map(str::to_string)
                .map_err(|(kind, span, token)| (kind, span, token.to_string()));
            assert_eq!(got, want, "render {template} ({style:?})");
        }
    }
}
