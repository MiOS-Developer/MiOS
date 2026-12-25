// AI-hint: The one scrolling log box of the monitor: bounded history, follows the end, keeps the reader's place.
// AI-related: tools/native/mios-mon/src/workspace.rs, tools/native/mios-mon/src/logs.rs
//! The shared log box.
use crate::theme::{width, Role};
use ratatui::prelude::*;
use std::{collections::VecDeque, ops::Range};

/// One line of a log, its source in front, in the colour of its severity.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    text: String,
    lead: usize,
    role: Role,
}
impl Entry {
    /// LEAD names the source and stays quiet.
    pub fn new(lead: &str, text: &str, role: Role) -> Self {
        let shown = |c: char| if c.is_control() { ' ' } else { c };
        Self {
            text: lead.chars().chain(text.chars()).map(shown).collect(),
            lead: lead.chars().map(|c| shown(c).len_utf8()).sum(),
            role,
        }
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn role(&self) -> Role {
        self.role
    }
    /// The rows of the text in a box COLUMNS wide; never none.
    fn rows(&self, columns: u16) -> Vec<Range<usize>> {
        let (mut rows, mut start, mut used) = (Vec::new(), 0, 0);
        for (at, c) in self.text.char_indices() {
            let w = width(c.encode_utf8(&mut [0; 4]));
            if used + w > columns.into() && used > 0 {
                rows.push(start..at);
                (start, used) = (at, 0);
            }
            used += w;
        }
        rows.push(start..self.text.len());
        rows
    }
}

/// A place in the history: a line and one of its rows.
type Place = (usize, usize);
pub struct LogView {
    limit: usize,
    lines: VecDeque<Entry>,
    /// Lines that left the history, so a place survives their going.
    gone: usize,
    /// The last line has no end yet.
    open: bool,
    /// The line, counted from the first ever, and row on top while somebody reads; None follows the end.
    top: Option<Place>,
    held: VecDeque<Entry>,
    size: Size,
}
impl LogView {
    /// Keeps the last LIMIT lines.
    pub fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            lines: VecDeque::new(),
            gone: 0,
            open: false,
            top: None,
            held: VecDeque::new(),
            size: Size::default(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
    pub fn following(&self) -> bool {
        self.top.is_none()
    }
    pub fn clear(&mut self) {
        *self = Self {
            size: self.size,
            ..Self::new(self.limit)
        };
    }
    /// Adds a line. An OPEN one is unfinished: the next line takes its place.
    pub fn push(&mut self, entry: Entry, open: bool) {
        if std::mem::replace(&mut self.open, open) {
            self.lines.pop_back();
        }
        self.lines.push_back(entry);
        if self.lines.len() > self.limit {
            self.lines.pop_front();
            self.gone += 1;
        }
    }
    /// Keeps a line back until `release`; at most the history's own number wait.
    pub fn hold(&mut self, entry: Entry) {
        self.held.push_back(entry);
        if self.held.len() > self.limit {
            self.held.pop_front();
        }
    }
    /// Adds the oldest COUNT lines held back; false when there were none.
    pub fn release(&mut self, count: usize) -> bool {
        let count = count.min(self.held.len());
        let due: Vec<_> = self.held.drain(..count).collect();
        due.into_iter().for_each(|entry| self.push(entry, false));
        count > 0
    }
    fn height(&self, line: usize) -> usize {
        self.lines[line].rows(self.size.width).len()
    }
    /// The place on top while the box shows the end.
    fn end(&self) -> Place {
        let mut left = self.size.height.into();
        for line in (0..self.lines.len()).rev() {
            let rows = self.height(line);
            if rows >= left {
                return (line, rows - left);
            }
            left -= rows;
        }
        (0, 0)
    }
    /// The place on top now, and forgets a reader who is at the end.
    fn place(&mut self) -> Place {
        let end = self.end();
        let place = self
            .top
            .map(|(line, row)| match line.checked_sub(self.gone) {
                // A narrow box needs more rows for a line than a wide one.
                Some(line) if line < self.lines.len() => (line, row.min(self.height(line) - 1)),
                _ => (0, 0),
            });
        let place = place.filter(|place| *place < end);
        self.top = place.map(|(line, row)| (line + self.gone, row));
        place.unwrap_or(end)
    }
    /// Moves the view DELTA rows; the largest and smallest go to the end and the start.
    pub fn step(&mut self, delta: isize) {
        let (mut line, mut row) = self.place();
        let mut left = delta.unsigned_abs();
        match delta {
            isize::MIN => (line, row) = (0, 0),
            isize::MAX => (line, row) = self.end(),
            _ if delta < 0 => {
                while row < left && line > 0 {
                    left -= row;
                    line -= 1;
                    row = self.height(line);
                }
                row = row.saturating_sub(left);
            }
            _ => {
                let end = self.end();
                while left > 0 && (line, row) < end {
                    let rest = self.height(line) - row;
                    if left < rest {
                        row += left;
                        break;
                    }
                    left -= rest;
                    (line, row) = (line + 1, 0);
                }
            }
        }
        self.top = Some((line + self.gone, row));
        self.place();
    }
    /// Draws the history into AREA in the colours COLOR gives.
    pub fn draw(&mut self, f: &mut Frame, area: Rect, color: impl Fn(Role) -> Color) {
        self.size = area.as_size();
        if area.is_empty() {
            return;
        }
        let (first, skip) = self.place();
        let rows = self.lines.iter().skip(first).flat_map(|entry| {
            let rows = entry.rows(area.width).into_iter();
            rows.map(move |r| (entry, r))
        });
        for (place, (entry, row)) in area.rows().zip(rows.skip(skip)) {
            let (lead, text) =
                entry.text[row.clone()].split_at(entry.lead.clamp(row.start, row.end) - row.start);
            let line = Line::from(vec![
                lead.fg(color(Role::Subtle)).dim(),
                text.fg(color(entry.role)),
            ]);
            f.render_widget(line, place);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn shown(view: &mut LogView, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let draw = |f: &mut Frame| view.draw(f, f.area(), |_| Color::Reset);
        term.draw(draw).unwrap();
        let cells = term.backend().buffer().content().chunks(w.into());
        cells
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .map(|row| row.trim_end().to_owned())
            .collect()
    }
    fn fill(view: &mut LogView, numbers: Range<usize>) {
        for i in numbers {
            view.push(Entry::new("", &format!("line {i}"), Role::Fg), false);
        }
    }

    #[test]
    fn history_is_bounded_and_the_reader_stays() {
        let mut view = LogView::new(20);
        assert_eq!(shown(&mut view, 9, 2), ["", ""]);
        view.step(-3);
        assert!(view.is_empty() && view.following());
        fill(&mut view, 0..30);
        // Steps, then lines that arrive, then the rows of a box of this size.
        for (delta, arrive, (w, h), rows, following) in [
            (0, 0..0, (9, 2), &["line 28", "line 29"][..], true),
            (-2, 30..31, (9, 2), &["line 26", "line 27"], false),
            (0, 31..32, (4, 3), &["line", " 26", "line"], false),
            (1, 0..0, (4, 3), &[" 26", "line", " 27"], false),
            (-2, 0..0, (4, 3), &[" 25", "line", " 26"], false),
            (3, 32..33, (4, 2), &["line", " 27"], false),
            (isize::MAX, 33..34, (9, 2), &["line 32", "line 33"], true),
            (isize::MIN, 0..0, (9, 2), &["line 14", "line 15"], false),
            (0, 34..37, (9, 2), &["line 17", "line 18"], false),
            (17, 0..0, (9, 2), &["line 34", "line 35"], false),
            (1, 37..38, (9, 2), &["line 36", "line 37"], true),
            (-5, 0..0, (9, 40), &["line 18"], true),
        ] {
            view.step(delta);
            fill(&mut view, arrive);
            let now = shown(&mut view, w, h);
            assert_eq!(
                (&now[..rows.len()], view.following()),
                (
                    &rows.iter().map(|r| r.to_string()).collect::<Vec<_>>()[..],
                    following
                ),
                "{delta} {w}x{h}"
            );
        }
        view.clear();
        assert!(view.is_empty());
    }

    #[test]
    fn unfinished_and_held_lines() {
        let mut view = LogView::new(3);
        for (text, open, rows) in [
            ("10%", true, ["10%", "", ""]),
            ("20%\tdone", true, ["20% done", "", ""]),
            ("100%", false, ["100%", "", ""]),
            ("wide 界", false, ["100%", "wide 界", ""]),
        ] {
            view.push(Entry::new("", text, Role::Fg), open);
            assert_eq!(shown(&mut view, 9, 3), rows, "{text}");
        }
        for i in 0..5 {
            view.hold(Entry::new("[a] ", &i.to_string(), Role::Error));
        }
        for (count, more, rows) in [
            (2, true, ["wide 界", "[a] 2", "[a] 3"]),
            (2, true, ["[a] 2", "[a] 3", "[a] 4"]),
            (2, false, ["[a] 2", "[a] 3", "[a] 4"]),
        ] {
            assert_eq!(view.release(count), more);
            assert_eq!(shown(&mut view, 9, 3), rows);
        }
        // The source keeps its own colour over a row break.
        let mut term = Terminal::new(TestBackend::new(3, 2)).unwrap();
        term.draw(|f| {
            view.draw(f, f.area(), |role| {
                if role == Role::Subtle {
                    Color::Blue
                } else {
                    Color::Red
                }
            })
        })
        .unwrap();
        let colors: Vec<_> = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.fg)
            .collect();
        let [b, r] = [Color::Blue, Color::Red];
        assert_eq!(colors[..5], [b, b, b, b, r]);
    }
}
