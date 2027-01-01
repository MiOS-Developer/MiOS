// AI-hint: Pure-Rust SSOT [colors] token validation and deterministic multi-surface theme projection (terminal, gtk, tmux, btop).
// AI-related: usr/share/mios/mios.toml, tools/native/mios-gen/src/btop_theme.rs, tools/native/mios-gen/src/terminal.rs

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Required semantic color tokens that every MiOS `[colors]` table must define.
pub const REQUIRED_COLOR_TOKENS: [&str; 9] = [
    "bg", "fg", "accent", "cursor", "success", "warning", "error", "muted", "subtle",
];

/// Errors returned while parsing, validating, or projecting `[colors]` tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeSurfaceError {
    /// Raw TOML text failed to parse.
    TomlParse(String),
    /// The `[colors]` table is missing or not a TOML table.
    MissingColorsSection,
    /// A `[colors]` entry is not a string value.
    NonStringToken { token: String },
    /// A `[colors]` entry does not match strict `#RRGGBB` hex syntax.
    InvalidHexColor { token: String, value: String },
    /// A required semantic color token is missing from `[colors]`.
    MissingRequiredToken { token: &'static str },
}

impl fmt::Display for ThemeSurfaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TomlParse(msg) => write!(f, "failed to parse theme TOML: {msg}"),
            Self::MissingColorsSection => write!(f, "missing [colors] table in theme document"),
            Self::NonStringToken { token } => {
                write!(f, "[colors].{token}: expected #RRGGBB string")
            }
            Self::InvalidHexColor { token, value } => {
                write!(f, "[colors].{token}: invalid #RRGGBB hex color '{value}'")
            }
            Self::MissingRequiredToken { token } => {
                write!(f, "missing required color token [colors].{token}")
            }
        }
    }
}

impl std::error::Error for ThemeSurfaceError {}

/// Strictly validated canonical `#RRGGBB` RGB hex color (uppercase ASCII).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct HexColor(String);

impl HexColor {
    /// Validate and normalize a strict `#RRGGBB` hex color string.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let bytes = raw.as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
            return Err(format!("invalid #RRGGBB hex color '{raw}'"));
        }
        Ok(Self(format!("#{}", raw[1..].to_ascii_uppercase())))
    }

    /// Validate and normalize a strict `#RRGGBB` hex color for a named `[colors]` token.
    pub fn parse_for_token(token: &str, raw: &str) -> Result<Self, ThemeSurfaceError> {
        Self::parse(raw).map_err(|_| ThemeSurfaceError::InvalidHexColor {
            token: token.to_string(),
            value: raw.to_string(),
        })
    }

    /// Return the canonical `#RRGGBB` string representation.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Return the 8-bit `(r, g, b)` channel triple.
    pub fn rgb(&self) -> (u8, u8, u8) {
        let hex = self.0.as_str();
        let parse_channel = |range: std::ops::Range<usize>| -> u8 {
            hex.get(range)
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .unwrap_or(0)
        };
        (
            parse_channel(1..3),
            parse_channel(3..5),
            parse_channel(5..7),
        )
    }
}

impl TryFrom<String> for HexColor {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl fmt::Display for HexColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Typed, validated semantic tokens extracted from `[colors]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorTokens {
    pub bg: HexColor,
    pub fg: HexColor,
    pub accent: HexColor,
    pub cursor: HexColor,
    pub success: HexColor,
    pub warning: HexColor,
    pub error: HexColor,
    pub muted: HexColor,
    pub subtle: HexColor,
    /// Additional validated `[colors]` tokens (for example `info` or `ansi_*`),
    /// retained in deterministic lexicographic key order.
    pub extra: BTreeMap<String, HexColor>,
}

impl ColorTokens {
    /// Parse a TOML document string and extract validated `[colors]` tokens.
    pub fn from_toml_str(src: &str) -> Result<Self, ThemeSurfaceError> {
        let doc: toml::Value =
            toml::from_str(src).map_err(|e| ThemeSurfaceError::TomlParse(e.to_string()))?;
        Self::from_toml_value(&doc)
    }

    /// Extract and validate `[colors]` tokens from a parsed `toml::Value`.
    pub fn from_toml_value(doc: &toml::Value) -> Result<Self, ThemeSurfaceError> {
        let colors_tbl = doc
            .get("colors")
            .and_then(toml::Value::as_table)
            .ok_or(ThemeSurfaceError::MissingColorsSection)?;

        let mut validated = BTreeMap::new();
        for (key, value) in colors_tbl {
            let raw = value
                .as_str()
                .ok_or_else(|| ThemeSurfaceError::NonStringToken { token: key.clone() })?;
            let hex = HexColor::parse_for_token(key, raw)?;
            validated.insert(key.clone(), hex);
        }

        Self::from_validated_map(validated)
    }

    /// Validate `[colors]` tokens from a raw `key -> #RRGGBB` string map.
    pub fn from_map(raw: &BTreeMap<String, String>) -> Result<Self, ThemeSurfaceError> {
        let mut validated = BTreeMap::new();
        for (key, value) in raw {
            let hex = HexColor::parse_for_token(key, value)?;
            validated.insert(key.clone(), hex);
        }
        Self::from_validated_map(validated)
    }

    fn from_validated_map(
        mut validated: BTreeMap<String, HexColor>,
    ) -> Result<Self, ThemeSurfaceError> {
        for required in REQUIRED_COLOR_TOKENS {
            if !validated.contains_key(required) {
                return Err(ThemeSurfaceError::MissingRequiredToken { token: required });
            }
        }

        let take = |map: &mut BTreeMap<String, HexColor>,
                    key: &'static str|
         -> Result<HexColor, ThemeSurfaceError> {
            map.remove(key)
                .ok_or(ThemeSurfaceError::MissingRequiredToken { token: key })
        };

        let bg = take(&mut validated, "bg")?;
        let fg = take(&mut validated, "fg")?;
        let accent = take(&mut validated, "accent")?;
        let cursor = take(&mut validated, "cursor")?;
        let success = take(&mut validated, "success")?;
        let warning = take(&mut validated, "warning")?;
        let error = take(&mut validated, "error")?;
        let muted = take(&mut validated, "muted")?;
        let subtle = take(&mut validated, "subtle")?;

        Ok(Self {
            bg,
            fg,
            accent,
            cursor,
            success,
            warning,
            error,
            muted,
            subtle,
            extra: validated,
        })
    }

    /// Return `info` if explicitly defined in `[colors]`, otherwise fall back to `accent`.
    pub fn info(&self) -> &HexColor {
        self.extra.get("info").unwrap_or(&self.accent)
    }

    /// Look up any core or extra color token by name.
    pub fn token(&self, name: &str) -> Option<&HexColor> {
        match name {
            "bg" => Some(&self.bg),
            "fg" => Some(&self.fg),
            "accent" => Some(&self.accent),
            "cursor" => Some(&self.cursor),
            "success" => Some(&self.success),
            "warning" => Some(&self.warning),
            "error" => Some(&self.error),
            "muted" => Some(&self.muted),
            "subtle" => Some(&self.subtle),
            other => self.extra.get(other),
        }
    }

    /// Return all core and extra tokens as a deterministic `BTreeMap`.
    pub fn all_tokens(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (k, v) in [
            ("bg", &self.bg),
            ("fg", &self.fg),
            ("accent", &self.accent),
            ("cursor", &self.cursor),
            ("success", &self.success),
            ("warning", &self.warning),
            ("error", &self.error),
            ("muted", &self.muted),
            ("subtle", &self.subtle),
        ] {
            out.insert(k.to_string(), v.as_str().to_string());
        }
        for (k, v) in &self.extra {
            out.insert(k.clone(), v.as_str().to_string());
        }
        out
    }
}

/// Supported MiOS theme projection target surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeSurface {
    Btop,
    Gtk,
    Terminal,
    Tmux,
}

impl ThemeSurface {
    /// All supported surfaces in deterministic alphabetical order.
    pub const ALL: [ThemeSurface; 4] = [
        ThemeSurface::Btop,
        ThemeSurface::Gtk,
        ThemeSurface::Terminal,
        ThemeSurface::Tmux,
    ];

    /// Canonical lowercase identifier for this surface.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Btop => "btop",
            Self::Gtk => "gtk",
            Self::Terminal => "terminal",
            Self::Tmux => "tmux",
        }
    }
}

impl fmt::Display for ThemeSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deterministic projected color maps across all four theme surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSurfaceProjection {
    pub terminal: BTreeMap<String, String>,
    pub gtk: BTreeMap<String, String>,
    pub tmux: BTreeMap<String, String>,
    pub btop: BTreeMap<String, String>,
}

impl ThemeSurfaceProjection {
    /// Project validated `[colors]` tokens into all four deterministic surface maps.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            terminal: project_terminal(tokens),
            gtk: project_gtk(tokens),
            tmux: project_tmux(tokens),
            btop: project_btop(tokens),
        }
    }

    /// Parse a TOML string and project its `[colors]` section into all four surfaces.
    pub fn from_toml_str(src: &str) -> Result<Self, ThemeSurfaceError> {
        let tokens = ColorTokens::from_toml_str(src)?;
        Ok(Self::from_tokens(&tokens))
    }

    /// Project `[colors]` from a parsed `toml::Value` into all four surfaces.
    pub fn from_toml_value(doc: &toml::Value) -> Result<Self, ThemeSurfaceError> {
        let tokens = ColorTokens::from_toml_value(doc)?;
        Ok(Self::from_tokens(&tokens))
    }

    /// Borrow the deterministic key-value map for a specific surface.
    pub fn surface_map(&self, surface: ThemeSurface) -> &BTreeMap<String, String> {
        match surface {
            ThemeSurface::Terminal => &self.terminal,
            ThemeSurface::Gtk => &self.gtk,
            ThemeSurface::Tmux => &self.tmux,
            ThemeSurface::Btop => &self.btop,
        }
    }

    /// Return all projected surface maps keyed by canonical surface name in deterministic order.
    pub fn as_named_maps(&self) -> BTreeMap<&'static str, &BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for surface in ThemeSurface::ALL {
            out.insert(surface.as_str(), self.surface_map(surface));
        }
        out
    }
}

/// Project validated `[colors]` tokens for a single target surface.
pub fn project_surface(tokens: &ColorTokens, surface: ThemeSurface) -> BTreeMap<String, String> {
    match surface {
        ThemeSurface::Terminal => project_terminal(tokens),
        ThemeSurface::Gtk => project_gtk(tokens),
        ThemeSurface::Tmux => project_tmux(tokens),
        ThemeSurface::Btop => project_btop(tokens),
    }
}

/// Project validated `[colors]` tokens into the `terminal` surface map.
pub fn project_terminal(tokens: &ColorTokens) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (key, color) in [
        ("accent", &tokens.accent),
        ("background", &tokens.bg),
        ("cursor", &tokens.cursor),
        ("cursor_text", &tokens.bg),
        ("error", &tokens.error),
        ("foreground", &tokens.fg),
        ("info", tokens.info()),
        ("muted", &tokens.muted),
        ("selection_background", &tokens.accent),
        ("selection_foreground", &tokens.fg),
        ("subtle", &tokens.subtle),
        ("success", &tokens.success),
        ("warning", &tokens.warning),
    ] {
        map.insert(key.to_string(), color.as_str().to_string());
    }

    // Carry forward validated ANSI slots in deterministic BTreeMap order.
    for (key, color) in &tokens.extra {
        if key.starts_with("ansi_") {
            map.insert(key.clone(), color.as_str().to_string());
        }
    }
    map
}

/// Project validated `[colors]` tokens into the `gtk` surface map.
pub fn project_gtk(tokens: &ColorTokens) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (key, color) in [
        ("accent_bg_color", &tokens.accent),
        ("accent_fg_color", &tokens.fg),
        ("borders", &tokens.subtle),
        ("cursor_color", &tokens.cursor),
        ("error_color", &tokens.error),
        ("insensitive_fg_color", &tokens.muted),
        ("success_color", &tokens.success),
        ("theme_base_color", &tokens.bg),
        ("theme_bg_color", &tokens.bg),
        ("theme_fg_color", &tokens.fg),
        ("theme_selected_bg_color", &tokens.accent),
        ("theme_selected_fg_color", &tokens.fg),
        ("theme_text_color", &tokens.fg),
        ("view_bg_color", &tokens.bg),
        ("view_fg_color", &tokens.fg),
        ("warning_color", &tokens.warning),
        ("window_bg_color", &tokens.bg),
        ("window_fg_color", &tokens.fg),
    ] {
        map.insert(key.to_string(), color.as_str().to_string());
    }
    map
}

/// Project validated `[colors]` tokens into the `tmux` surface map.
pub fn project_tmux(tokens: &ColorTokens) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (key, color) in [
        ("clock_mode_colour", &tokens.accent),
        ("message_bg", &tokens.accent),
        ("message_fg", &tokens.fg),
        ("mode_bg", &tokens.cursor),
        ("mode_fg", &tokens.bg),
        ("pane_active_border_fg", &tokens.accent),
        ("pane_border_fg", &tokens.muted),
        ("status_bg", &tokens.bg),
        ("status_err_fg", &tokens.error),
        ("status_fg", &tokens.fg),
        ("status_ok_fg", &tokens.success),
        ("status_subtle_fg", &tokens.subtle),
        ("status_warn_fg", &tokens.warning),
        ("window_status_current_bg", &tokens.accent),
        ("window_status_current_fg", &tokens.fg),
        ("window_status_fg", &tokens.muted),
    ] {
        map.insert(key.to_string(), color.as_str().to_string());
    }
    map
}

/// Project validated `[colors]` tokens into the `btop` surface map.
pub fn project_btop(tokens: &ColorTokens) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (key, color) in [
        ("cpu_box", &tokens.accent),
        ("cpu_end", &tokens.error),
        ("cpu_mid", &tokens.warning),
        ("cpu_start", &tokens.success),
        ("div_line", &tokens.muted),
        ("free_end", &tokens.subtle),
        ("free_start", &tokens.success),
        ("graph_text", &tokens.muted),
        ("hi_fg", &tokens.accent),
        ("inactive_fg", &tokens.muted),
        ("main_bg", &tokens.bg),
        ("main_fg", &tokens.fg),
        ("mem_box", &tokens.success),
        ("meter_bg", &tokens.bg),
        ("net_box", tokens.info()),
        ("proc_box", &tokens.subtle),
        ("proc_misc", &tokens.subtle),
        ("selected_bg", &tokens.accent),
        ("selected_fg", &tokens.fg),
        ("temp_end", &tokens.error),
        ("temp_mid", &tokens.warning),
        ("temp_start", &tokens.success),
        ("title", &tokens.fg),
        ("used_end", &tokens.error),
        ("used_start", &tokens.warning),
    ] {
        map.insert(key.to_string(), color.as_str().to_string());
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TOML: &str = r##"
[colors]
bg = "#282262"
fg = "#e7dfd3"
accent = "#1A407F"
cursor = "#f35c15"
success = "#3E7765"
warning = "#F35C15"
error = "#dc271b"
muted = "#948E8E"
subtle = "#b7c9d7"
info = "#2b6cb0"
ansi_0_black = "#101018"
ansi_7_white = "#e7dfd3"
"##;

    fn sample_raw_map() -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for (k, v) in [
            ("bg", "#282262"),
            ("fg", "#E7DFD3"),
            ("accent", "#1A407F"),
            ("cursor", "#F35C15"),
            ("success", "#3E7765"),
            ("warning", "#F35C15"),
            ("error", "#DC271B"),
            ("muted", "#948E8E"),
            ("subtle", "#B7C9D7"),
        ] {
            map.insert(k.to_string(), v.to_string());
        }
        map
    }

    #[test]
    fn projects_valid_colors_into_all_four_surfaces() {
        let tokens = ColorTokens::from_toml_str(SAMPLE_TOML).expect("valid [colors] should parse");
        assert_eq!(tokens.bg.as_str(), "#282262");
        assert_eq!(tokens.fg.as_str(), "#E7DFD3");
        assert_eq!(tokens.cursor.as_str(), "#F35C15");
        assert_eq!(tokens.error.as_str(), "#DC271B");
        assert_eq!(tokens.subtle.as_str(), "#B7C9D7");
        assert_eq!(tokens.info().as_str(), "#2B6CB0");
        assert_eq!(tokens.bg.rgb(), (0x28, 0x22, 0x62));
        assert_eq!(
            tokens.token("ansi_0_black").map(HexColor::as_str),
            Some("#101018")
        );

        let projected = ThemeSurfaceProjection::from_tokens(&tokens);

        // Terminal surface
        assert_eq!(
            projected.terminal.get("background").map(String::as_str),
            Some("#282262")
        );
        assert_eq!(
            projected.terminal.get("foreground").map(String::as_str),
            Some("#E7DFD3")
        );
        assert_eq!(
            projected.terminal.get("cursor").map(String::as_str),
            Some("#F35C15")
        );
        assert_eq!(
            projected.terminal.get("info").map(String::as_str),
            Some("#2B6CB0")
        );
        assert_eq!(
            projected.terminal.get("ansi_0_black").map(String::as_str),
            Some("#101018")
        );
        assert_eq!(
            projected.terminal.get("ansi_7_white").map(String::as_str),
            Some("#E7DFD3")
        );

        // GTK surface
        assert_eq!(
            projected.gtk.get("theme_bg_color").map(String::as_str),
            Some("#282262")
        );
        assert_eq!(
            projected.gtk.get("theme_fg_color").map(String::as_str),
            Some("#E7DFD3")
        );
        assert_eq!(
            projected.gtk.get("accent_bg_color").map(String::as_str),
            Some("#1A407F")
        );
        assert_eq!(
            projected.gtk.get("borders").map(String::as_str),
            Some("#B7C9D7")
        );
        assert_eq!(
            projected.gtk.get("error_color").map(String::as_str),
            Some("#DC271B")
        );

        // Tmux surface
        assert_eq!(
            projected.tmux.get("status_bg").map(String::as_str),
            Some("#282262")
        );
        assert_eq!(
            projected.tmux.get("status_fg").map(String::as_str),
            Some("#E7DFD3")
        );
        assert_eq!(
            projected
                .tmux
                .get("pane_active_border_fg")
                .map(String::as_str),
            Some("#1A407F")
        );
        assert_eq!(
            projected.tmux.get("mode_bg").map(String::as_str),
            Some("#F35C15")
        );
        assert_eq!(
            projected.tmux.get("mode_fg").map(String::as_str),
            Some("#282262")
        );

        // Btop surface includes every mandatory key checked by btop_theme.rs
        for mandatory in [
            "main_bg",
            "main_fg",
            "cpu_box",
            "mem_box",
            "temp_start",
            "cpu_start",
        ] {
            let value = projected
                .btop
                .get(mandatory)
                .unwrap_or_else(|| panic!("missing btop key '{mandatory}'"));
            assert!(
                HexColor::parse(value).is_ok(),
                "invalid hex for {mandatory}: {value}"
            );
        }
        assert_eq!(
            projected.btop.get("net_box").map(String::as_str),
            Some("#2B6CB0")
        );

        // Single-surface helper matches full projection
        for surface in ThemeSurface::ALL {
            assert_eq!(
                &project_surface(&tokens, surface),
                projected.surface_map(surface)
            );
        }
    }

    #[test]
    fn optional_info_defaults_to_accent_when_absent() {
        let tokens = ColorTokens::from_map(&sample_raw_map()).expect("valid map should parse");
        assert_eq!(tokens.info(), &tokens.accent);
        let projected = ThemeSurfaceProjection::from_tokens(&tokens);
        assert_eq!(
            projected.terminal.get("info").map(String::as_str),
            Some("#1A407F")
        );
        assert_eq!(
            projected.btop.get("net_box").map(String::as_str),
            Some("#1A407F")
        );
    }

    #[test]
    fn deterministic_ordering_independent_of_input_order() {
        let toml_a = r##"
[colors]
bg = "#282262"
fg = "#E7DFD3"
accent = "#1A407F"
cursor = "#F35C15"
success = "#3E7765"
warning = "#F35C15"
error = "#DC271B"
muted = "#948E8E"
subtle = "#B7C9D7"
ansi_1_red = "#DC271B"
ansi_0_black = "#101018"
"##;
        let toml_b = r##"
[colors]
subtle = "#b7c9d7"
ansi_0_black = "#101018"
muted = "#948e8e"
error = "#dc271b"
warning = "#f35c15"
success = "#3e7765"
cursor = "#f35c15"
accent = "#1a407f"
fg = "#e7dfd3"
ansi_1_red = "#dc271b"
bg = "#282262"
"##;

        let proj_a = ThemeSurfaceProjection::from_toml_str(toml_a).expect("toml_a should parse");
        let proj_b = ThemeSurfaceProjection::from_toml_str(toml_b).expect("toml_b should parse");

        assert_eq!(proj_a, proj_b);
        assert_eq!(
            serde_json::to_string(&proj_a).expect("serialize proj_a"),
            serde_json::to_string(&proj_b).expect("serialize proj_b"),
        );

        let named_a: Vec<&str> = proj_a.as_named_maps().keys().copied().collect();
        assert_eq!(named_a, vec!["btop", "gtk", "terminal", "tmux"]);

        for surface in ThemeSurface::ALL {
            let map_a = proj_a.surface_map(surface);
            let map_b = proj_b.surface_map(surface);
            let pairs_a: Vec<(&String, &String)> = map_a.iter().collect();
            let pairs_b: Vec<(&String, &String)> = map_b.iter().collect();
            assert_eq!(pairs_a, pairs_b, "ordering differed for surface {surface}");

            let keys: Vec<&String> = map_a.keys().collect();
            assert!(
                keys.windows(2).all(|w| w[0] < w[1]),
                "keys not strictly sorted for surface {surface}"
            );
        }
    }

    #[test]
    fn rejects_invalid_hex_colors() {
        let bad_values = [
            "#fff",
            "282262",
            "#282262FF",
            "#28226G",
            "",
            "#12345",
            " #282262",
            "#282262 ",
            "rgb(40,34,98)",
        ];

        for bad in bad_values {
            let mut raw = sample_raw_map();
            raw.insert("accent".to_string(), bad.to_string());
            let err = ColorTokens::from_map(&raw).unwrap_err();
            assert_eq!(
                err,
                ThemeSurfaceError::InvalidHexColor {
                    token: "accent".to_string(),
                    value: bad.to_string(),
                }
            );
        }

        // Extra tokens are strictly validated too.
        let mut raw = sample_raw_map();
        raw.insert("info".to_string(), "#12345Z".to_string());
        assert_eq!(
            ColorTokens::from_map(&raw).unwrap_err(),
            ThemeSurfaceError::InvalidHexColor {
                token: "info".to_string(),
                value: "#12345Z".to_string(),
            }
        );

        // Serde deserialization enforces strict #RRGGBB as well.
        assert!(serde_json::from_str::<HexColor>(r##""#abc""##).is_err());
        assert_eq!(
            serde_json::from_str::<HexColor>(r##""#aabbcc""##)
                .expect("valid hex json")
                .as_str(),
            "#AABBCC"
        );
    }

    #[test]
    fn rejects_missing_required_token() {
        for required in REQUIRED_COLOR_TOKENS {
            let mut raw = sample_raw_map();
            raw.remove(required);
            let err = ColorTokens::from_map(&raw).unwrap_err();
            assert_eq!(
                err,
                ThemeSurfaceError::MissingRequiredToken { token: required }
            );
        }
    }

    #[test]
    fn rejects_non_string_and_missing_colors_section_and_malformed_toml() {
        let non_string_toml = r##"
[colors]
bg = 282262
fg = "#E7DFD3"
accent = "#1A407F"
cursor = "#F35C15"
success = "#3E7765"
warning = "#F35C15"
error = "#DC271B"
muted = "#948E8E"
subtle = "#B7C9D7"
"##;
        assert_eq!(
            ThemeSurfaceProjection::from_toml_str(non_string_toml).unwrap_err(),
            ThemeSurfaceError::NonStringToken {
                token: "bg".to_string()
            }
        );

        assert_eq!(
            ThemeSurfaceProjection::from_toml_str("[other]\nkey = 'val'\n").unwrap_err(),
            ThemeSurfaceError::MissingColorsSection
        );
        assert_eq!(
            ThemeSurfaceProjection::from_toml_str("colors = '#282262'\n").unwrap_err(),
            ThemeSurfaceError::MissingColorsSection
        );
        assert!(matches!(
            ThemeSurfaceProjection::from_toml_str("[colors\nbg = '#282262'").unwrap_err(),
            ThemeSurfaceError::TomlParse(_)
        ));
    }
}
