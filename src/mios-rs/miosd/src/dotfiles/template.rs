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
            let token = if name.contains('.') { format!("{name}.{key}") } else { format!("{name}_{key}") };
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
    use std::path::{Path, PathBuf};

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn tree(source: &str) -> toml::Value {
        source.parse().expect("synthetic TOML fixture parses")
    }

    fn resolved(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn python_palette_defaults_and_typed_config_overrides_are_preserved() {
        let defaults = colors(&MiosConfig::default()).expect("Python palette defaults resolve");
        assert_eq!(
            defaults.first(),
            Some(&("bg".to_string(), "#282262".to_string()))
        );
        assert_eq!(
            defaults.last(),
            Some(&("ansi_15_bright_white".to_string(), "#FFFFFF".to_string()))
        );

        let mut config = MiosConfig::default();
        config
            .raw
            .insert("colors".to_string(), tree("accent = '#123ABC'\n"));
        let overridden = colors(&config).expect("typed palette override resolves");
        assert_eq!(overridden[2], ("accent".to_string(), "#123ABC".to_string()));
        assert_eq!(overridden[0], ("bg".to_string(), "#282262".to_string()));
    }

    #[test]
    fn current_ssot_colors_render_every_color_surface_without_unresolved_tokens() {
        let root = repo_root();
        let merged: toml::Value = std::fs::read_to_string(root.join("usr/share/mios/mios.toml"))
            .expect("read committed source SSOT")
            .parse()
            .expect("committed source SSOT parses");
        let mut config = MiosConfig::default();
        config.raw.insert(
            "colors".to_string(),
            merged.get("colors").expect("[colors] exists").clone(),
        );
        let color_tokens = colors(&config).expect("typed color section resolves");
        let resolved: HashMap<String, String> = color_tokens.iter().cloned().collect();
        for (template_path, python_sha256) in [
            (
                "usr/share/mios/theme/templates/btop-mios.theme.tmpl",
                "e2c72fd8bf1d9f35b68a10b56abe7e7c116c26d323e25a1cc59378f6e1014ce5",
            ),
            (
                "usr/share/mios/theme/templates/oh-my-posh.omp.json.tmpl",
                "559cc5a4c819b23ff90c863735844bf0710f79b3a06c347813894b06fd0e2d15",
            ),
            (
                "usr/share/mios/theme/templates/quickshell-Theme.qml.tmpl",
                "81e84543ed0649fff0fe7d72316472d554febabab65eb4a1b2764b26b8f92b3c",
            ),
            (
                "usr/share/mios/theme/templates/fastfetch-config.jsonc.tmpl",
                "b03fcd5c8ba7f9fa6f42ab1d8c2b2b68e5b736b4162e442c2def2de935de1c42",
            ),
            (
                "usr/share/mios/theme/templates/mios-app-shell.css.tmpl",
                "5dd2af945195af1eb79736b53bde4e905597781d1bd56813ac66b9c0e9a1bf88",
            ),
            (
                "usr/share/mios/theme/templates/mios-colors.sh.tmpl",
                "bc5491acc5af2003e4eef4998c5ee4fefd50e792560649f5b2730289839a859c",
            ),
        ] {
            let template =
                std::fs::read_to_string(root.join(template_path)).expect("read committed template");
            let rendered = derive_template(&template, &resolved, &merged, LiteralStyle::Conf)
                .unwrap_or_else(|error| panic!("{template_path}: {error}"));
            let rust_sha256 = format!("{:x}", sha2::Sha256::digest(rendered.as_bytes()));
            assert_eq!(rust_sha256, python_sha256, "Python golden: {template_path}");
            assert!(
                next_sentinel(&rendered, 0).is_none(),
                "{template_path} retains an unresolved @MIOS token"
            );
        }
    }

    #[test]
    fn settings_surfaces_btop_and_gitconfig_byte_match_committed_artifacts() {
        let root = repo_root();
        let merged: toml::Value = std::fs::read_to_string(root.join("usr/share/mios/mios.toml"))
            .expect("read committed source SSOT")
            .parse()
            .expect("committed source SSOT parses");
        for (section, template, artifact) in [
            ("terminal.desktop.views.system.btop", "btop.conf.tmpl", "etc/btop/btop.conf"),
            ("gitconfig", "gitconfig.tmpl", "etc/skel/.gitconfig"),
        ] {
            let tokens = settings_tokens(&merged, Some(section)).expect("settings tokens");
            let text = std::fs::read_to_string(
                root.join("usr/share/mios/theme/templates").join(template),
            )
            .expect("read template");
            let rendered = render_text(&text, &tokens, &merged, LiteralStyle::Conf)
                .unwrap_or_else(|error| panic!("{template}: {error}"));
            let committed = std::fs::read_to_string(root.join(artifact)).expect("read artifact");
            assert_eq!(rendered, committed, "{artifact} drifted from {template}");
        }
    }

    #[test]
    fn settings_tokens_skip_nested_and_inject_identity() {
        let merged = tree(
            "[identity]\nusername = 'ada'\n[demo]\nflag = true\nn = 3\nf = 2.0\nlist = [1]\n[demo.sub]\nx = 1\n",
        );
        let tokens = settings_tokens(&merged, Some("demo")).expect("tokens");
        assert_eq!(tokens["identity_username"], "ada");
        assert_eq!(tokens["demo_flag"], "True");
        assert_eq!(tokens["demo_n"], "3");
        assert_eq!(tokens["demo_f"], "2.0");
        assert!(!tokens.contains_key("demo_list"));
        assert!(!tokens.contains_key("demo_sub"));
        let bare = settings_tokens(&merged, None).expect("tokens");
        assert!(!bare.contains_key("demo_flag"));
    }

    #[test]
    fn synthetic_tokens_match_python_scalar_path_style_and_hex_semantics() {
        let merged = tree(
            "[identity]\nfull_name = 'Ada Lovelace'\n\
             [theme.shell]\nenabled = true\ngap = 4\n\
             [theme.shell.palette]\ncolors = ['red', 'blue']\n",
        );
        let resolved = resolved(&[("accent", "#123ABC"), ("ansi_4_blue", "#123ABC")]);
        let template = concat!(
            "@MIOS:accent@|@MIOS:accent.hex@|",
            "@MIOS:theme.shell.enabled@|@MIOS:theme.shell.gap@|",
            "@MIOS:identity_full_name@"
        );
        assert_eq!(
            render_text(template, &resolved, &merged, LiteralStyle::Conf)
                .expect("conf-style render"),
            "#123ABC|123ABC|True|4|Ada Lovelace"
        );
        assert_eq!(
            render_text(
                "@MIOS:theme.shell.enabled@",
                &resolved,
                &merged,
                LiteralStyle::Js
            )
            .expect("JS-style render"),
            "true"
        );
        assert!(matches!(
            render_text(
                "@MIOS:theme.shell.palette@",
                &resolved,
                &merged,
                LiteralStyle::Conf
            )
            .unwrap_err()
            .kind,
            TemplateErrorKind::NonScalarToken
        ));
        assert!(matches!(
            render_text(
                "@MIOS:theme.shell.palette.colors@",
                &resolved,
                &merged,
                LiteralStyle::Conf
            )
            .unwrap_err()
            .kind,
            TemplateErrorKind::NonScalarToken
        ));
    }

    #[test]
    fn unknown_tokens_keep_their_source_span_and_malformed_sentinels_are_literal() {
        let merged = tree("[colors]\naccent = '#123ABC'\n");
        let error = render_text(
            "λ @MIOS:unknown.token@",
            &HashMap::new(),
            &merged,
            LiteralStyle::Conf,
        )
        .unwrap_err();
        assert_eq!(error.kind, TemplateErrorKind::UnknownToken);
        assert_eq!(error.span, "λ ".len().."λ @MIOS:unknown.token@".len());
        assert_eq!(error.token, "unknown.token");
        assert_eq!(
            render_text(
                "@MIOS:UPPER@ @MIOS:bad token@",
                &HashMap::new(),
                &merged,
                LiteralStyle::Conf
            )
            .expect("non-matching sentinels remain unchanged"),
            "@MIOS:UPPER@ @MIOS:bad token@"
        );
    }

    #[test]
    fn token_reverse_map_prefers_semantic_names_and_excludes_black_and_white() {
        let tokens = vec![
            ("accent".to_string(), "#123abc".to_string()),
            ("ansi_4_blue".to_string(), "#123ABC".to_string()),
            ("black".to_string(), "#000000".to_string()),
            ("white".to_string(), "#FFFFFF".to_string()),
        ];
        let map = token_map(&tokens);
        assert_eq!(map.get("#123ABC"), Some(&"accent".to_string()));
        assert!(!map.contains_key("#000000"));
        assert!(!map.contains_key("#FFFFFF"));
    }

    #[test]
    fn unresolved_cross_references_fail_with_the_token_span() {
        let merged = tree("[service]\nurl = '${MIOS_NOT_DECLARED}:8080'\n");
        let error = render_text(
            "@MIOS:service.url@",
            &HashMap::new(),
            &merged,
            LiteralStyle::Conf,
        )
        .unwrap_err();
        assert_eq!(error.kind, TemplateErrorKind::UnresolvedReference);
        assert_eq!(error.span, 0.."@MIOS:service.url@".len());
    }

    #[test]
    fn arbitrary_string_values_expand_resolved_mios_references() {
        let merged = tree(
            "[versions]\nfedora = 'fixture'\n\
             [network]\nbind_all = '0.0.0.0'\n\
             [service]\nendpoint = 'http://${MIOS_NETWORK_BIND_ALL}:8090'\n",
        );
        let rendered = render_text(
            "@MIOS:service.endpoint@",
            &HashMap::new(),
            &merged,
            LiteralStyle::Conf,
        )
        .expect("declared cross-reference expands");
        assert_eq!(rendered, "http://0.0.0.0:8090");
    }
}
