// AI-hint: Glyph mode, colour roles and colour depth of every monitor view, light and dark, from the merged settings and the environment.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-resolver/src/palette.rs, tools/native/mios-mon/src/feed.rs
//! What a view may draw with: which glyphs the font has, which colours the settings name and how many the terminal shows.
use mios_resolver::palette;
use ratatui::{buffer::Buffer, layout::Rect, style::Color, text::Span, widgets::Clear, Frame};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphMode {
    /// Powerline separators of a patched font.
    Nerd,
    Unicode,
    Ascii,
}
/// Marks and separators; ASCII-only in `GlyphMode::Ascii`.
#[derive(Debug, PartialEq, Eq)]
pub struct Glyphs {
    pub sep_right: &'static str,
    pub sep_left: &'static str,
    pub dot_on: &'static str,
    pub dot_off: &'static str,
    pub dot_warn: &'static str,
    pub focus: &'static str,
    pub ellipsis: &'static str,
}
impl GlyphMode {
    pub fn detect() -> Self {
        Self::of(|name| std::env::var(name).ok())
    }
    pub fn of(env: impl Fn(&str) -> Option<String>) -> Self {
        let get = |name: &str| env(name).unwrap_or_default();
        let on = |name: &str| get(name) == "1";
        match get("MIOS_TUI_GLYPHS").to_lowercase().as_str() {
            "nerd" => return Self::Nerd,
            "unicode" => return Self::Unicode,
            "ascii" => return Self::Ascii,
            _ => (),
        }
        let console = matches!(&*get("TERM"), "linux" | "dumb" | "vt100" | "vt220");
        let all = get("LC_ALL");
        // Without LC_ALL a C locale says nothing about the terminal, as if no locale were set.
        let locale = Some(all).filter(|v| !v.is_empty()).or_else(|| {
            let set = ["LC_CTYPE", "LANG"].map(get).into_iter();
            { set }
                .find(|v| !v.is_empty())
                .filter(|v| v != "C" && v != "POSIX")
        });
        let narrow = locale.is_some_and(|v| !v.to_uppercase().contains("UTF"));
        if on("MIOS_ASCII") || !get("NO_UNICODE").is_empty() || console || narrow {
            Self::Ascii
        } else if on("MIOS_NERD_FONT") || on("MIOS_NERD_FONT_OK") {
            Self::Nerd
        } else {
            Self::Unicode
        }
    }
    pub fn glyphs(self) -> &'static Glyphs {
        const UNICODE: Glyphs = Glyphs {
            sep_right: "›",
            sep_left: "‹",
            dot_on: "●",
            dot_off: "○",
            dot_warn: "◐",
            focus: "▌",
            ellipsis: "…",
        };
        match self {
            Self::Nerd => {
                &const {
                    Glyphs {
                        sep_right: "\u{e0b0}",
                        sep_left: "\u{e0b2}",
                        ..UNICODE
                    }
                }
            }
            Self::Unicode => &UNICODE,
            Self::Ascii => &Glyphs {
                sep_right: ">",
                sep_left: "<",
                dot_on: "*",
                dot_off: "o",
                dot_warn: "~",
                focus: "|",
                ellipsis: "~",
            },
        }
    }
}

/// Signs of the views and what stands for each on a terminal that has ASCII only.
const PLAIN: [(&str, &str); 6] = [
    ("╭╮╰╯│┃▏─━┄–—", "++++||'-=---"),
    ("●○◐◌◇◆◈◉◎×✓", "*o~.o+#@@x+"),
    ("▶Ⅱ▸★⌕⚠⊘↻↯", ">=>*?!!r!"),
    ("↑↓←→↳▣▤·›…", "^v<>`##.>~"),
    ("▁▂▃▄▅▆▇█", "_.:-=+*#"),
    ("⇅", "%"),
];
impl GlyphMode {
    /// Takes the signs back out of a drawn screen where the terminal cannot show them.
    pub fn plain(self, drawn: &mut Buffer) {
        if self != Self::Ascii {
            return;
        }
        let pairs = PLAIN.iter();
        let pairs = pairs.flat_map(|(from, to)| from.chars().zip(to.chars()));
        let pairs: HashMap<char, char> = pairs.collect();
        for cell in &mut drawn.content {
            let sign = cell.symbol().chars().next();
            if let Some(ascii) = sign.and_then(|sign| pairs.get(&sign)) {
                cell.set_char(*ascii);
            }
        }
    }
}

/// Empties AREA for a window, and the wide sign that reaches into it from the left.
pub fn clear(f: &mut Frame, area: Rect) {
    f.render_widget(Clear, area);
    let left = area.x.checked_sub(1);
    for at in left
        .into_iter()
        .flat_map(|x| area.rows().map(move |row| (x, row.y)))
    {
        if let Some(cell) = f
            .buffer_mut()
            .cell_mut(at)
            .filter(|c| width(c.symbol()) > 1)
        {
            cell.set_symbol(" ");
        }
    }
}
/// Terminal columns TEXT takes.
pub fn width(text: &str) -> usize {
    Span::raw(text).width()
}
/// TEXT without control characters in at most COLUMNS, ending in ELLIPSIS when it was cut and that has room.
pub fn clip(text: &str, columns: usize, ellipsis: &str) -> String {
    let text = text.replace(char::is_control, "");
    if width(&text) <= columns {
        return text;
    }
    let ellipsis = if width(ellipsis) > columns {
        ""
    } else {
        ellipsis
    };
    let room = columns.saturating_sub(width(ellipsis));
    let fits = |end: &usize| width(&text[..*end]) <= room;
    let ends = text.char_indices().map(|(at, c)| at + c.len_utf8());
    let end = ends.take_while(fits).last().unwrap_or(0);
    format!("{}{ellipsis}", &text[..end])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Bg,
    Fg,
    Accent,
    Subtle,
    Muted,
    Success,
    Warning,
    Error,
    Panel,
}
const ROLES: [(Role, &str); 9] = [
    (Role::Bg, "bg"),
    (Role::Fg, "fg"),
    (Role::Accent, "accent"),
    (Role::Subtle, "subtle"),
    (Role::Muted, "muted"),
    (Role::Success, "success"),
    (Role::Warning, "warning"),
    (Role::Error, "error"),
    (Role::Panel, "panel"),
];

/// How many colours the terminal takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    /// No escape sequences at all.
    Plain,
    /// Bold and dim only (NO_COLOR).
    Mono,
    Ansi,
    Indexed,
    Full,
}
impl Depth {
    /// TERMINAL: the output goes to one.
    pub fn detect(terminal: bool) -> Self {
        Self::of(terminal, |name| std::env::var(name).ok())
    }
    pub fn of(terminal: bool, env: impl Fn(&str) -> Option<String>) -> Self {
        let lower = |name: &str| env(name).unwrap_or_default().trim().to_lowercase();
        let term = lower("TERM");
        let terminal = match &*lower("TTY_COMPATIBLE") {
            "0" => false,
            "1" => true,
            _ => env("FORCE_COLOR").map_or(terminal, |v| !v.is_empty()),
        };
        if !terminal || matches!(&*term, "dumb" | "unknown") {
            Self::Plain
        } else if env("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            Self::Mono
        } else if matches!(&*lower("COLORTERM"), "truecolor" | "24bit") {
            Self::Full
        } else if term.ends_with("-256color") || term.ends_with("-kitty") {
            Self::Indexed
        } else {
            Self::Ansi
        }
    }
}

/// The colour of every role, in the order of `Role`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme([(u8, u8, u8); ROLES.len()]);
impl Theme {
    /// `[colors]` of the merged settings with `[theme.palette.light]` or `.dark` on top.
    pub fn resolve(config: &toml::Value, light: bool) -> Self {
        let mut colors = palette::resolve(config);
        let named = |path| crate::at(config, path).and_then(toml::Value::as_table);
        let strings = |table: Option<&toml::Table>| -> Vec<(String, String)> {
            let rows = table.into_iter().flatten();
            rows.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        };
        colors.extend(strings(named("colors")));
        let over = strings(named(if light {
            "theme.palette.light"
        } else {
            "theme.palette.dark"
        }));
        // A reference sees the colours this palette itself sets, never another reference.
        let (links, values): (Vec<_>, Vec<_>) =
            over.iter().partition(|(_, v)| v.starts_with("colors."));
        colors.extend(values.into_iter().cloned());
        let linked = links
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), colors.get(&v[7..])?.clone())));
        colors.extend(linked.collect::<Vec<_>>());
        if light {
            // Its text inks are the darker ANSI ones, and boxes lie on the canvas.
            for (role, from) in [
                ("success", "ansi_2_green"),
                ("warning", "ansi_3_yellow"),
                ("error", "ansi_1_red"),
                ("subtle", "ansi_8_bright_black"),
                ("panel", "canvas"),
            ] {
                if let Some(color) = colors.get(from).cloned() {
                    if !over.iter().any(|(k, _)| k == role) {
                        colors.insert(role.into(), color);
                    }
                }
            }
        }
        let defaults = palette::palette_defaults();
        let hex = |v: &String| match v.parse() {
            Ok(Color::Rgb(r, g, b)) => Some((r, g, b)),
            _ => None,
        };
        Theme(ROLES.map(|(_, name)| {
            let fallback: &[&str] = if name == "panel" {
                &["surface", "accent"]
            } else {
                &[]
            };
            let mut names = std::iter::once(&name).chain(fallback);
            names
                .find_map(|n| {
                    let set = colors.get(*n).and_then(hex);
                    set.or_else(|| hex(&defaults.get(n)?.to_string()))
                })
                .unwrap_or_default()
        }))
    }
    pub fn rgb(&self, role: Role) -> (u8, u8, u8) {
        self.0[role as usize]
    }
    /// The colour to draw ROLE with; the terminal's own where DEPTH has none.
    pub fn color(&self, role: Role, depth: Depth) -> Color {
        let rgb = self.rgb(role);
        match depth {
            Depth::Plain | Depth::Mono => Color::Reset,
            Depth::Full => Color::Rgb(rgb.0, rgb.1, rgb.2),
            Depth::Indexed => Color::Indexed(indexed(rgb)),
            // The slot of the role, not the nearest one: that would show success and error alike.
            Depth::Ansi => match role {
                Role::Bg | Role::Panel => Color::Reset,
                Role::Fg => Color::Gray,
                Role::Accent => Color::Blue,
                Role::Subtle => Color::Cyan,
                Role::Muted => Color::DarkGray,
                Role::Success => Color::Green,
                Role::Warning => Color::Yellow,
                Role::Error => Color::Red,
            },
        }
    }
    /// The quietest role that still reads on the background: a contrast of 4.5 or more.
    pub fn quiet(&self) -> Role {
        let light = |role| {
            let (r, g, b) = self.rgb(role);
            let [r, g, b] = [r, g, b].map(|c| {
                let c = f64::from(c) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let bg = light(Role::Bg);
        let reads = |role: &Role| bg.max(light(*role)) / bg.min(light(*role)) >= 4.5;
        [Role::Muted, Role::Subtle]
            .into_iter()
            .find(reads)
            .unwrap_or(Role::Fg)
    }
    /// The `colors` of a monitor frame.
    pub fn colors(&self) -> Value {
        let hex = |(role, name): (Role, &str)| {
            let (r, g, b) = self.rgb(role);
            (name.to_owned(), format!("#{r:02X}{g:02X}{b:02X}").into())
        };
        let mut colors: serde_json::Map<_, _> = ROLES.into_iter().map(hex).collect();
        colors.insert("primary_surface".into(), colors["success"].clone());
        colors.into()
    }
}
/// The colours of a view's frames, and the light ones once key d asked for them.
pub struct Inks {
    given: Value,
    light: Option<Value>,
    on: bool,
}
impl Inks {
    pub fn new(given: Value) -> Self {
        Inks {
            given,
            light: None,
            on: false,
        }
    }
    pub fn toggle(&mut self) {
        self.on = !self.on;
        if self.light.is_none() {
            self.light = Some(Theme::resolve(&crate::config(), true).colors());
        }
    }
    pub fn now(&self) -> &Value {
        let light = self.light.as_ref().filter(|_| self.on);
        light.unwrap_or(&self.given)
    }
}
/// The nearest of the 240 fixed colours: the gray ramp for a colour with little saturation, else the cube.
fn indexed((r, g, b): (u8, u8, u8)) -> u8 {
    let [r, g, b] = [r, g, b].map(f64::from);
    let (high, low) = (r.max(g).max(b) / 255.0, r.min(g).min(b) / 255.0);
    let sum = high + low;
    let saturation = if high == low {
        0.0
    } else {
        (high - low) / if sum <= 1.0 { sum } else { 2.0 - sum }
    };
    if saturation < 0.15 {
        return match (sum * 12.5).round_ties_even() as u8 {
            0 => 16,
            25 => 231,
            gray => 231 + gray,
        };
    }
    let step = |c: f64| {
        let step = if c < 95.0 {
            c / 95.0
        } else {
            1.0 + (c - 95.0) / 40.0
        };
        step.round_ties_even() as u8
    };
    16 + 36 * step(r) + 6 * step(g) + step(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(line: &str) -> impl Fn(&str) -> Option<String> + '_ {
        move |name| {
            let mut set = line.split(' ').filter_map(|v| v.split_once('='));
            set.find(|(k, _)| *k == name).map(|(_, v)| v.to_owned())
        }
    }

    #[test]
    fn a_plain_terminal_gets_ascii() {
        for (signs, ascii) in PLAIN {
            assert_eq!(signs.chars().count(), ascii.len(), "{signs}");
        }
        for (mode, text) in [
            (GlyphMode::Unicode, "╭ ● é ▂ ⇅ …"),
            (GlyphMode::Ascii, "+ * é . % ~"),
        ] {
            let mut drawn = Buffer::with_lines(["╭ ● é ▂ ⇅ …"]);
            mode.plain(&mut drawn);
            assert_eq!(drawn, Buffer::with_lines([text]));
        }
    }

    #[test]
    fn the_environment_picks_glyphs_and_depth() {
        use GlyphMode::{Ascii, Nerd, Unicode};
        for (vars, mode) in [
            ("", Unicode),
            ("MIOS_TUI_GLYPHS=Nerd TERM=linux", Nerd),
            ("MIOS_TUI_GLYPHS=odd TERM=vt220", Ascii),
            ("MIOS_ASCII=1 MIOS_NERD_FONT=1", Ascii),
            ("MIOS_ASCII=0 MIOS_NERD_FONT_OK=1", Nerd),
            ("NO_UNICODE=0", Ascii),
            ("LANG=C", Unicode),
            ("LC_ALL=C", Ascii),
            ("LC_ALL= LC_CTYPE=en_US.ISO-8859-1 LANG=C.UTF-8", Ascii),
            ("LC_ALL=en_US.utf8 LANG=C", Unicode),
        ] {
            assert_eq!(GlyphMode::of(env(vars)), mode, "{vars}");
        }
        for (vars, terminal, depth) in [
            ("TERM=xterm-256color COLORTERM=truecolor", true, Depth::Full),
            ("TERM=xterm-256color", true, Depth::Indexed),
            ("TERM=linux", true, Depth::Ansi),
            ("TERM=xterm-kitty", false, Depth::Plain),
            ("TERM=xterm-kitty FORCE_COLOR=1", false, Depth::Indexed),
            ("TERM=xterm FORCE_COLOR=", true, Depth::Plain),
            ("TTY_COMPATIBLE=0 FORCE_COLOR=1", true, Depth::Plain),
            ("TERM=dumb COLORTERM=24bit", true, Depth::Plain),
            ("NO_COLOR=1 COLORTERM=24bit", true, Depth::Mono),
            ("NO_COLOR= COLORTERM=24BIT", true, Depth::Full),
        ] {
            assert_eq!(Depth::of(terminal, env(vars)), depth, "{vars}");
        }
        for (text, columns, cut) in [
            ("abc", 3, "abc"),
            ("abcd", 3, "ab…"),
            ("日本語", 4, "日…"),
            ("e\u{301}e\u{301}e", 2, "e\u{301}…"),
            ("abc", 0, ""),
            ("a\u{1b}b\tc", 3, "abc"),
        ] {
            assert_eq!(clip(text, columns, Unicode.glyphs().ellipsis), cut);
        }
    }

    #[test]
    fn roles_follow_the_settings() {
        let config: toml::Value = toml::from_str(
            r##"
            [colors]
            canvas = "#415781"
            bg = "#353350"
            fg = "#E6DED2"
            accent = "#415781"
            success = "#6F8E84"
            error = "no colour"
            muted = "#A5A0A4"
            subtle = "#B6C8D6"
            silver = "#D7D4CF"
            [theme.palette.dark]
            warning = "colors.missing"
            [theme.palette.light]
            bg = "colors.silver"
            canvas = "colors.silver"
            accent = "colors.ansi_6_cyan"
            ansi_2_green = "#3E6357"
            ansi_6_cyan = "#39687B"
            ansi_8_bright_black = "#6B656D"
            error = "#8F4650"
            "##,
        )
        .unwrap();
        let hex = |theme: &Theme, role: &str| theme.colors()[role].as_str().unwrap().to_owned();
        let [dark, light] = [false, true].map(|light| Theme::resolve(&config, light));
        let defaults = palette::palette_defaults();
        for (theme, role, color) in [
            (&dark, "bg", "#353350"),
            (&dark, "success", "#6F8E84"),
            (&dark, "primary_surface", "#6F8E84"),
            (&dark, "warning", defaults["warning"]),
            (&dark, "error", defaults["error"]),
            (&dark, "panel", "#415781"),
            (&light, "bg", "#D7D4CF"),
            (&light, "accent", "#39687B"),
            (&light, "success", "#3E6357"),
            (&light, "subtle", "#6B656D"),
            (&light, "warning", defaults["ansi_3_yellow"]),
            (&light, "error", "#8F4650"),
            (&light, "panel", "#D7D4CF"),
        ] {
            assert_eq!(hex(theme, role), color, "{role}");
        }
        for (role, depth, color) in [
            (Role::Subtle, Depth::Full, Color::Rgb(0xb6, 0xc8, 0xd6)),
            (Role::Fg, Depth::Indexed, Color::Indexed(188)),
            (Role::Subtle, Depth::Indexed, Color::Indexed(152)),
            (Role::Accent, Depth::Indexed, Color::Indexed(60)),
            (Role::Muted, Depth::Indexed, Color::Indexed(247)),
            (Role::Success, Depth::Ansi, Color::Green),
            (Role::Bg, Depth::Ansi, Color::Reset),
            (Role::Error, Depth::Mono, Color::Reset),
        ] {
            assert_eq!(dark.color(role, depth), color, "{role:?} {depth:?}");
        }
        assert_eq!(dark.quiet(), Role::Muted);
        let mut low = dark;
        low.0[Role::Muted as usize] = (0x50, 0x50, 0x60);
        assert_eq!(low.quiet(), Role::Subtle);
        low.0[Role::Subtle as usize] = (0x36, 0x34, 0x50);
        assert_eq!(low.quiet(), Role::Fg);
    }

    #[test]
    fn a_window_cuts_the_wide_signs_at_its_edge() {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(8, 1)).unwrap();
        for (x, shown) in [
            (0, "|   日日"),
            (1, " |  日日"),
            (3, "日 |  日"),
            (4, "日日|   "),
        ] {
            let draw = |f: &mut Frame| {
                f.render_widget("日日日日", f.area());
                clear(f, Rect::new(x, 0, 3, 1));
                f.render_widget("|", Rect::new(x, 0, 1, 1));
            };
            term.draw(draw).unwrap();
            let (mut line, mut at) = (String::new(), 0);
            while at < 8 {
                let sign = term.backend().buffer()[(at, 0)].symbol();
                line += sign;
                at += width(sign) as u16;
            }
            assert_eq!(line, shown, "{x}");
        }
    }
}
