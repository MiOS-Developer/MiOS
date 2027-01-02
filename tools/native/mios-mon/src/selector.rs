// AI-hint: Draws a titled list with a marked row and a footer as plain text, for the terminal app launcher.
// AI-related: usr/libexec/mios/mios-launch, tools/native/mios-mon/src/theme.rs
//! Plain-text lists for programs that pick by number or name.
use crate::theme::{clip, width, GlyphMode};
use std::io::{self, Write};

/// `--selector [--cols N] TITLE [FOOTER]`, called with what follows the first word: lists the lines on stdin.
pub fn main(args: &[String]) -> u8 {
    let env = |name: &str| std::env::var(name).ok();
    let Some((cols, title, footer)) = arguments(args, env("COLUMNS")) else {
        eprintln!("usage: mios-mon --selector [--cols N] TITLE [FOOTER]");
        return 2;
    };
    let Ok(items) = io::read_to_string(io::stdin()) else {
        return 1;
    };
    let list = list(title, &items, cols, footer, GlyphMode::detect());
    u8::from(io::stdout().write_all(list.as_bytes()).is_err())
}
fn arguments(args: &[String], columns: Option<String>) -> Option<(usize, &str, &str)> {
    let mut words: Vec<_> = args.iter().map(String::as_str).collect();
    let mut cols = 0;
    if let Some(at) = words.iter().position(|w| *w == "--cols") {
        cols = words.get(at + 1)?.parse().ok()?;
        words.drain(at..at + 2);
    }
    if cols == 0 {
        cols = columns.and_then(|c| c.parse().ok()).unwrap_or(0);
    }
    let (title, footer) = match words[..] {
        [title] => (title, ""),
        [title, footer] => (title, footer),
        _ => return None,
    };
    Some((if cols == 0 { 80 } else { cols }, title, footer))
}
/// TITLE with the number of ITEMS, those that are not blank with the first one marked, and FOOTER.
fn list(title: &str, items: &str, cols: usize, footer: &str, mode: GlyphMode) -> String {
    let glyphs = mode.glyphs();
    let cut = |text: &str, cols| clip(text, cols, glyphs.ellipsis);
    let items: Vec<_> = items.lines().filter(|l| !l.trim().is_empty()).collect();
    let count = format!("{} {}", glyphs.sep_left, items.len());
    let bar = if cols < 50 {
        let room = cols.saturating_sub(width(glyphs.focus));
        format!("{}{}", glyphs.focus, cut(title, room))
    } else {
        let left = format!("{}{title} {}", glyphs.focus, glyphs.sep_right);
        // The count ends one column before the edge and keeps one free column to its left.
        match cols.checked_sub(width(&left) + width(&count) + 1) {
            Some(gap @ 1..) if cols >= 80 => format!("{left}{}{count}", " ".repeat(gap)),
            _ => cut(&left, cols),
        }
    };
    let mut lines = vec![bar.trim_end().to_owned()];
    for (row, item) in items.iter().enumerate() {
        let mark = if row == 0 { glyphs.focus } else { " " };
        lines.push(format!("{mark} {}", cut(item, cols.saturating_sub(2))));
    }
    if !footer.is_empty() {
        lines.push(cut(&format!("  {footer}"), cols));
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_width_and_the_glyphs_shape_the_list() {
        use GlyphMode::{Ascii, Nerd, Unicode};
        let wide = format!("▌Apps ›{}‹ 2\n▌ one\n  two\n  pick\n", " ".repeat(69));
        let long = "x".repeat(73);
        for (cols, mode, title, items, footer, shown) in [
            (80, Unicode, "Apps", "one\n\n \ntwo\n", "pick", &*wide),
            (79, Nerd, "Apps", "one", "", "▌Apps \u{e0b0}\n▌ one\n"),
            (49, Ascii, "Apps", "", "pick", "|Apps\n  pick\n"),
            (
                6,
                Ascii,
                "Launcher",
                "abcdef",
                "footer",
                "|Laun~\n| abc~\n  foo~\n",
            ),
            (1, Unicode, "日本", "ab", "", "▌\n▌ \n"),
            // The count needs a free column on both sides.
            (
                80,
                Ascii,
                &long[..72],
                "",
                "",
                &format!("|{} > < 0\n", &long[..72]),
            ),
            (80, Ascii, &long, "", "", &format!("|{long} >\n")),
        ] {
            assert_eq!(list(title, items, cols, footer, mode), shown, "{cols}");
        }
        for (line, columns, taken) in [
            ("--cols 60 T F", None, Some((60, "T", "F"))),
            ("T --cols 0", Some("70"), Some((70, "T", ""))),
            ("T", Some("wide"), Some((80, "T", ""))),
            ("--cols x T", None, None),
            ("T --cols", None, None),
            ("--cols 60", None, None),
        ] {
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            assert_eq!(
                arguments(&args, columns.map(str::to_owned)),
                taken,
                "{line}"
            );
        }
    }
}
