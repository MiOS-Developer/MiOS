// AI-hint: Native workspace monitor. Accept only public inventory frames on stdin.
// The existing MiOS observer owns relay access. No messages are consumed here.
use crate::{
    chooser::Screen,
    events::Events,
    feed::{items, Wish},
    inventory::{Act, Inventory},
    logs::{self, Logs, Settings, Source, Status},
    logview::LogView,
    theme::{width, GlyphMode, Inks, Role},
};
use crossterm::event::{
    self, Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind as M,
};
use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Clear, Paragraph, Sparkline, Wrap},
};
use serde_json::Value;
use std::{
    io::{self, BufRead},
    process::Command,
    sync::{atomic::Ordering::Relaxed, mpsc},
    time::{Duration, Instant},
};
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn n(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or(0)
}
fn ink(v: &Value, k: &str) -> Color {
    s(&v["colors"], k).parse().unwrap_or(Color::Reset)
}
fn panel<'a>(title: &str, c: Color, bg: Color) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(c))
        .style(Style::new().bg(bg))
        .title(format!(" {title} ").bold())
}
fn inside(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}
/// A pane is focusable only when the inventory binds it to a complete launch
/// identity. The caller still rechecks that identity in tmux's command queue.
fn verified_pane(row: &Value, stale: bool) -> Option<&str> {
    let pane = s(row, "pane");
    let launch = s(row, "launch");
    (!stale
        && pane.starts_with('%')
        && pane.len() > 1
        && pane[1..].bytes().all(|x| x.is_ascii_digit())
        && launch.len() == 64
        && launch.bytes().all(|x| x.is_ascii_hexdigit()))
    .then_some(pane)
}
/// The colour of a log line's role.
fn role_ink(v: &Value, role: Role) -> Color {
    let key = match role {
        Role::Accent => "accent",
        Role::Subtle | Role::Muted => "subtle",
        Role::Success => "primary_surface",
        Role::Warning => "warning",
        Role::Error => "error",
        Role::Bg | Role::Panel => "bg",
        Role::Fg => "fg",
    };
    ink(v, key)
}

/// How a view starts and what it may lead to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opening {
    /// clients, agents, system, build or flash.
    pub page: &'static str,
    /// The agents page searches every session and source instead of listing this workspace's workers.
    pub inventory: bool,
    /// The first page is the client chooser, which this view does not draw itself.
    pub chooser: bool,
    /// In a tmux pane: workers can be focused, and Esc leads back to the agents.
    pub pane: bool,
}
/// The pages by their function keys.
const PAGES: [&str; 5] = ["clients", "agents", "system", "build", "flash"];
impl Opening {
    /// The number of its first page.
    pub fn number(&self) -> u8 {
        PAGES.iter().position(|p| *p == self.page).unwrap_or(1) as u8 + 1
    }
}
/// Milliseconds between two frames: the least, the most and one step.
const PACE: (u64, u64, u64) = (500, 10_000, 100);

/// The most events between two pictures.
pub const EVENTS: usize = 256;

/// What the loop has to do after an event.
#[derive(Debug, PartialEq)]
enum Then {
    Stay,
    Quit,
    Chooser,
    /// Collect again now.
    Refresh,
    /// Collect this many milliseconds sooner or later.
    Pace(i64),
}
struct Ui {
    opening: Opening,
    initial: u8,
    agents: Option<Inventory>,
    events: Events,
    inks: Inks,
    glyphs: GlyphMode,
    pace: u64,
    log: LogView,
    status: Option<Status>,
    /// The build and flash pages list their jobs instead of showing a log.
    listing: bool,
    /// Row id of the log the operator opened from that list.
    picked: Option<String>,
    /// Where a page shows a live stream beside its rows; empty when it has no room for it.
    stream: Rect,
    /// The keyboard moves the stream, not the rows.
    reading: bool,
    data: Value,
    selected: String,
    offset: usize,
    filter: String,
    editing: bool,
    detail: bool,
    help: bool,
    scroll: u16,
    system: bool,
    page: u8,
    scope: usize,
    pinned: String,
    notice: String,
    /// Said on the last row until the next key.
    hint: &'static str,
    rect: Rect,
    sidebar: Rect,
    buttons: Vec<(Rect, char)>,
    hits: Vec<(Rect, String)>,
    help_hit: Rect,
}
impl Ui {
    fn new(opening: Opening, colors: Value, glyphs: GlyphMode, settings: &Settings) -> Self {
        let page = opening.number();
        let mut ui = Ui {
            opening,
            initial: page,
            agents: { opening.inventory }.then(|| Inventory::new(glyphs, false)),
            events: Events::new(settings.view(Source::System)),
            inks: Inks::new(colors),
            glyphs,
            pace: 1000,
            log: settings.view(Source::System),
            status: None,
            listing: false,
            picked: None,
            stream: Rect::default(),
            reading: false,
            data: Value::Null,
            selected: String::new(),
            offset: 0,
            filter: String::new(),
            editing: false,
            detail: false,
            help: false,
            scroll: 0,
            system: false,
            page: 0,
            scope: 0,
            pinned: String::new(),
            notice: String::new(),
            hint: "",
            rect: Rect::default(),
            sidebar: Rect::default(),
            buttons: Vec::new(),
            hits: Vec::new(),
            help_hit: Rect::default(),
        };
        ui.page(page);
        ui.data = serde_json::json!({});
        ui.take_again();
        ui
    }
    /// Shows FRAME.
    fn take(&mut self, frame: Value) {
        self.data = frame;
        self.take_again();
        self.events.update(&self.data["inventory"]);
    }
    /// Shows the last frame in the colours of now.
    fn take_again(&mut self) {
        self.data["colors"] = self.inks.now().clone();
        if let Some(agents) = &mut self.agents {
            agents.update(&self.data);
        }
    }
    /// The inventory, while its page shows.
    fn inventory(&mut self) -> Option<&mut Inventory> {
        self.agents.as_mut().filter(|_| self.page == 2)
    }
    /// The log on screen; nothing else is collected.
    fn source(&self) -> Option<Source> {
        match self.page {
            3 if !self.stream.is_empty() => Some(Source::System),
            4 if !self.listing => Some(Source::Build),
            5 if !self.listing => Some(Source::Flash),
            _ => None,
        }
    }
    fn page(&mut self, page: u8) {
        if let Some(agents) = &mut self.agents {
            agents.rest();
        }
        self.listing = false;
        self.picked = None;
        self.reading = false;
        self.stream = Rect::default();
        self.page = page;
        self.scroll = 0;
        self.system = page == 3;
        self.detail = false;
        self.editing = false;
        self.filter.clear();
        self.selected.clear();
        self.notice.clear();
        self.offset = 0;
        self.scope = 0;
    }
    fn navigate(&mut self, key: K, mods: KeyModifiers) -> bool {
        let current = if self.page == 0 { 2 } else { self.page };
        match key {
            K::F(n @ 1..=5) => self.page(n),
            K::F(6) if self.agents.is_none() => {
                if current != 2 {
                    self.page(2)
                }
                self.action('f')
            }
            K::Left if mods.contains(KeyModifiers::CONTROL) => {
                self.page(if current == 1 { 5 } else { current - 1 })
            }
            K::Right if mods.contains(KeyModifiers::CONTROL) => {
                self.page(if current == 5 { 1 } else { current + 1 })
            }
            _ => return false,
        }
        true
    }
    fn rows(&self) -> Vec<&Value> {
        let q = self.filter.to_lowercase();
        let mut rows: Vec<_> = self.data[match self.page {
            1 => "clients",
            4 => "build",
            5 => "flash",
            _ => "rows",
        }]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| {
            (match self.scope {
                1 => s(v, "kind") == "Worker",
                2 => s(v, "state") == "running",
                3 => s(v, "state") == "waiting",
                4 => !s(v, "blocker").is_empty(),
                5 => s(v, "state") == "offline" || s(v, "state") == "exited",
                6 => matches!(s(v, "state"), "session" | "pane" | "subagent"),
                _ => !matches!(
                    s(v, "state"),
                    "offline" | "exited" | "session" | "pane" | "subagent"
                ),
            }) && (q.is_empty()
                || ["name", "id", "task", "state", "kind"]
                    .iter()
                    .any(|k| s(v, k).to_lowercase().contains(&q)))
        })
        .collect();
        rows.sort_by_key(|v| s(v, "id") != self.pinned);
        rows
    }
    fn showing_log(&self) -> bool {
        matches!(self.page, 4 | 5) && !self.listing
    }
    fn step(&mut self, d: isize) {
        if self.showing_log() || (self.system && self.reading) {
            self.log.step(d);
            return;
        }
        if self.page == 2 && self.reading {
            self.events.log.step(d);
            return;
        }
        if self.system {
            let max = self.data["listeners"]
                .as_array()
                .map_or(0, Vec::len)
                .saturating_sub(self.rect.height as usize);
            self.scroll = (self.scroll as usize).saturating_add_signed(d).min(max) as u16;
            return;
        }
        if self.detail {
            self.scroll = (isize::from(self.scroll as i16).saturating_add(d)).clamp(0, 200) as u16;
            return;
        }
        let rows = self.rows();
        let i = rows
            .iter()
            .position(|v| s(v, "id") == self.selected)
            .unwrap_or(0);
        self.selected = rows
            .get(i.saturating_add_signed(d).min(rows.len().saturating_sub(1)))
            .map(|v| s(v, "id").to_owned())
            .unwrap_or_default();
    }
    fn focus(&mut self) {
        let Some(v) = self
            .rows()
            .into_iter()
            .find(|v| s(v, "id") == self.selected)
        else {
            return;
        };
        let Some(pane) = verified_pane(v, self.data["stale"] == true) else {
            self.notice = "No verified local worker pane".into();
            return;
        };
        let launch = s(v, "launch");
        // The format predicate and selection run in the same tmux command queue.
        let pred = format!(
            "#{lb}==:#{lb}@mios-worker-launch-id{rb},{launch}{rb}",
            lb = "{",
            rb = "}"
        );
        let ok = Command::new("tmux")
            .args([
                "if-shell",
                "-F",
                "-t",
                pane,
                &pred,
                &format!("select-pane -t {pane}"),
                "display-message -p unavailable",
            ])
            .output()
            .is_ok_and(|o| o.status.success() && o.stdout.is_empty());
        self.notice = if ok {
            "Pane selected"
        } else {
            "Pane changed or unavailable"
        }
        .into();
    }
    fn action(&mut self, c: char) {
        if matches!(self.page, 4 | 5) && c == 'b' {
            self.listing = !self.listing;
            self.picked = None;
            self.detail = false;
            return;
        }
        if self.showing_log() {
            return;
        }
        match c {
            'p' => {
                self.pinned = if self.pinned == self.selected {
                    String::new()
                } else {
                    self.selected.clone()
                };
                self.detail = false
            }
            'g' if self.opening.pane => self.focus(),
            's' => {
                self.page(if self.system { 2 } else { 3 });
                self.detail = false
            }
            'f' => {
                if !matches!(self.page, 0 | 2) {
                    self.page(2)
                }
                self.scope = (self.scope + 1) % 7;
                self.offset = 0;
                self.detail = false;
                self.step(0)
            }
            '/' => {
                self.editing = true;
                self.detail = false
            }
            'x' => {
                self.detail = false;
                self.notice.clear()
            }
            'i' if self
                .rows()
                .iter()
                .any(|v| s(v, "id") == self.selected && s(v, "kind") == "Log") =>
            {
                self.picked = Some(self.selected.clone());
                self.listing = false
            }
            'i' => {
                self.scroll = 0;
                self.detail = !self.detail;
                self.notice.clear()
            }
            '?' if !self.system => self.help = !self.help,
            _ => (),
        }
    }
    fn draw_log(&mut self, f: &mut Frame) {
        let v = &self.data;
        let area = f.area();
        let (title, wait) = match self.page {
            4 => ("◈ Build Logs", "Waiting for build output…"),
            _ => ("◈ Flash Logs", "Waiting for flash output…"),
        };
        let place = if self.log.following() {
            "Tail"
        } else {
            "Scroll"
        };
        let name = self.status.as_ref().map_or("", |now| &now.log);
        let title = format!("{title}    {place}    {name}");
        let block =
            panel(&title, ink(v, "accent"), ink(v, "bg")).title_bottom(" b List  ·  F1–F5 views ");
        let mut inner = block.inner(area);
        f.render_widget(block, area);
        if let Some(now) = self.status.as_ref().filter(|_| inner.height > 1) {
            let mut line = Line::from(now.state.as_str().fg(role_ink(v, now.role)).bold());
            for (label, value) in [("Phase", &now.phase), ("Target Drive", &now.drive)] {
                if !value.is_empty() {
                    line.push_span(format!("  ·  {label}: ").fg(ink(v, "subtle")));
                    line.push_span(value.as_str().fg(ink(v, "fg")));
                }
            }
            f.render_widget(line, Rect { height: 1, ..inner });
            inner.y += 1;
            inner.height -= 1;
        }
        if self.log.is_empty() {
            f.render_widget(Paragraph::new(wait).fg(ink(v, "subtle")), inner);
        }
        self.log.draw(f, inner, |role| role_ink(v, role));
        self.rect = inner;
    }
    fn draw(&mut self, f: &mut Frame) {
        self.stream = Rect::default();
        self.buttons.clear();
        self.hits.clear();
        self.help_hit = Rect::default();
        self.sidebar = Rect::default();
        let a = f.area();
        if a.width < 4 || a.height < 2 {
            return;
        }
        let v = &self.data;
        f.render_widget(Block::new().bg(ink(v, "bg")).fg(ink(v, "fg")), a);
        if self.showing_log() {
            self.draw_log(f);
        } else if self.system {
            self.draw_system(f);
        } else if self.inventory().is_some() {
            self.draw_inventory(f);
        } else {
            self.draw_rows(f);
        }
        if !self.hint.is_empty() {
            let last = Rect::new(0, a.height - 1, a.width, 1);
            let hint = Line::from(self.hint).fg(ink(&self.data, "warning"));
            f.render_widget(Clear, last);
            f.render_widget(hint.bg(ink(&self.data, "bg")), last);
        }
        self.glyphs.plain(f.buffer_mut());
    }
    /// The inventory, with what the agents do beside or below it where both fit.
    fn draw_inventory(&mut self, f: &mut Frame) {
        let mut area = f.area();
        let both = area.width >= 95 && area.height >= 28;
        if area.height >= 10 {
            area.height -= 1;
            let leave = if self.opening.pane { "q" } else { "Esc" };
            let help = format!(" F1–F5 views · Ctrl+←/→ · {leave} quit");
            let line = Rect::new(0, area.bottom(), area.width, 1);
            f.render_widget(Line::from(help), line);
        }
        if both {
            let (tall, w) = (area.height > area.width, area.width);
            let list = Constraint::Length(match w {
                _ if tall => area.height / 2,
                120.. => 48,
                _ => w / 2,
            });
            let split = if tall {
                Layout::vertical
            } else {
                Layout::horizontal
            };
            let [left, right] = split([list, Constraint::Fill(1)]).areas(area);
            area = left;
            self.draw_stream(f, right, "Agent Stream (Live)");
        }
        let focused = !self.reading;
        if let Some(agents) = self.inventory() {
            agents.draw(f, area, focused);
            agents.draw_details(f);
        }
    }
    fn draw_stream(&mut self, f: &mut Frame, area: Rect, title: &str) {
        let v = &self.data;
        let log = if self.system {
            &mut self.log
        } else {
            &mut self.events.log
        };
        let place = if log.following() { "" } else { "    Scroll" };
        let edge = if self.reading {
            "primary_surface"
        } else {
            "accent"
        };
        let block = panel(&format!("{title}{place}"), ink(v, edge), ink(v, "bg"));
        self.stream = block.inner(area);
        f.render_widget(block, area);
        log.draw(f, self.stream, |role| role_ink(v, role));
    }
    /// This host's figures below its bars: the load, memory, traffic, second disk, and with room the processor.
    fn figures(&self, columns: usize, tall: bool) -> Vec<Line<'static>> {
        let v = &self.data;
        let (soft, fg) = (ink(v, "subtle"), ink(v, "fg"));
        let line = |label: &str, value: String| {
            Line::from(vec![format!(" {label:<6} ").fg(soft), value.fg(fg)])
        };
        let mut lines = Vec::new();
        if v["load"].is_string() {
            lines.push(line("Load", s(v, "load").into()));
        }
        for (i, label) in ["RAM", "Swap"].into_iter().enumerate() {
            let part = |at: usize| v["memory"][i][at].as_f64().map(|n| n / 2f64.powi(30));
            if let Some((used, all)) = part(0).zip(part(1)) {
                lines.push(line(label, format!("{used:.1}/{all:.1} GiB")));
            }
        }
        let part = |at: usize| v["traffic"][at].as_f64().map(|n| n / 2f64.powi(20));
        if let Some((sent, got)) = part(0).zip(part(1)) {
            lines.push(line("Net", format!("↑{sent:.0} ↓{got:.0} MiB")));
        }
        if let Some(disk) = v["second_disk"].as_u64() {
            lines.push(line("Disk M", format!("{disk}%")));
        }
        if tall {
            if !s(v, "model").is_empty() {
                lines.push(line("Model", s(v, "model").into()));
            }
            let cores: Vec<_> = items(&v["cores"]).filter_map(Value::as_u64).collect();
            let fit = columns.saturating_sub(8) / 9;
            for (row, some) in cores.chunks(fit.max(1)).enumerate() {
                let some = some.iter().enumerate();
                let some = some.map(|(i, spent)| format!("C{:02} {spent:>3}%", row * fit + i));
                let some: Vec<_> = some.collect();
                lines.push(line(if row == 0 { "Cores" } else { "" }, some.join(" ")));
            }
        }
        lines
    }
    /// This host in short. BESIDE: its figures stand to the right of the bars, else they follow what is there.
    fn draw_local(&self, f: &mut Frame, side: Rect, figures: Vec<Line>, beside: bool) {
        let v = &self.data;
        let [bg, fg, soft, good, warn, bad, hi] = [
            "bg",
            "fg",
            "subtle",
            "primary_surface",
            "warning",
            "error",
            "accent",
        ]
        .map(|k| ink(v, k));
        // The system page has the history in a box of its own once it is tall.
        let own_history = self.system && f.area().height >= 28;
        let mut b = panel("◈ Local system", soft, bg);
        if self.system {
            b = b.title_bottom(" F1–F5 views ");
            if !own_history {
                b = b.title_bottom(Line::from(format!(" {}ms ", self.pace)).right_aligned());
            }
        }
        let mut r = b.inner(side);
        f.render_widget(b, side);
        let below = if beside { 0 } else { figures.len() as u16 };
        if beside {
            let [left, right] = Layout::horizontal([Constraint::Fill(1); 2]).areas(r);
            f.render_widget(Paragraph::new(figures.clone()), right);
            r = left;
        }
        let mut y = r.y;
        for (label, key, col) in [
            ("CPU", "cpu", good),
            ("RAM", "ram", soft),
            ("Disk", "disk", warn),
        ] {
            if y >= r.bottom() {
                break;
            }
            let count = n(v, key).min(100);
            let width = r.width.saturating_sub(12) as usize;
            let m = (width * count as usize + 50) / 100;
            let line = Line::from(vec![
                format!(" {label:4} ").fg(fg),
                "━".repeat(m).fg(col),
                "┄".repeat(width - m).fg(hi),
                format!(" {count:3}%").fg(col).bold(),
            ]);
            f.render_widget(line, Rect::new(r.x, y, r.width, 1));
            y += 1;
        }
        if !own_history && y < r.bottom() && r.height >= 5 {
            let h = (r.bottom() - y)
                .saturating_sub(if self.system { 6 + below } else { 3 })
                .clamp(1, 6);
            self.draw_history(f, Rect::new(r.x, y, r.width, h), None);
            y += h;
        }
        if y < r.bottom() {
            let mut msg = format!(" {} heads  ·  {} workers", n(v, "heads"), n(v, "workers"));
            let load = format!("  ·  load {}", s(v, "load"));
            let fits = width(&msg) + width(&load) <= r.width.into();
            if figures.is_empty() && fits && !s(v, "load").is_empty() {
                msg += &load;
            }
            f.render_widget(Line::from(msg).fg(fg), Rect::new(r.x, y, r.width, 1));
            y += 1
        }
        let mut x = r.x;
        for (name, state) in v["services"].as_object().into_iter().flatten() {
            // The image selects one supervisor. Keep inactive alternatives in System.
            if !self.system
                && ((name == "miosd" && state == "disabled" && v["services"]["Daemon"] == "active")
                    || (name == "Daemon"
                        && state == "disabled"
                        && v["services"]["miosd"] == "active"))
            {
                continue;
            }
            let (mark, color) = match state.as_str() {
                Some("active") => ("●", good),
                Some("inactive" | "disabled") => ("○", soft),
                Some("failed") => ("×", bad),
                _ => ("?", warn),
            };
            let txt = if self.system {
                format!(" {mark} {name}  {}", state.as_str().unwrap_or("?"))
            } else {
                format!(" {mark} {name} ")
            };
            let w = txt.chars().count() as u16;
            if x + w > r.right() && x > r.x {
                x = r.x;
                y += 1
            }
            if y >= r.bottom() {
                break;
            }
            f.render_widget(
                Line::from(txt).fg(color),
                Rect::new(x, y, w.min(r.right() - x), 1),
            );
            x += w;
            if self.system {
                x = r.x;
                y += 1
            }
        }
        if !beside && y < r.bottom() {
            let rest = Rect::new(r.x, y, r.width, r.bottom() - y);
            f.render_widget(Paragraph::new(figures), rest);
        }
    }
    fn draw_history(&self, f: &mut Frame, area: Rect, block: Option<Block>) {
        let edge = if block.is_some() { 2 } else { 0 };
        let all: Vec<u64> = items(&self.data["history"])
            .map(|x| x.as_u64().unwrap_or(0))
            .collect();
        let shown = usize::from(area.width.saturating_sub(edge));
        let line = Sparkline::default()
            .data(&all[all.len().saturating_sub(shown)..])
            .max(100)
            .fg(ink(&self.data, "primary_surface"));
        f.render_widget(line.block(block.unwrap_or_default()), area);
    }
    fn draw_system(&mut self, f: &mut Frame) {
        let a = f.area();
        let (wide, tall) = (a.width >= 76, a.height >= 28);
        use Constraint::{Fill, Length, Min};
        // The boxes besides Local system, each with its height.
        let mut boxes = Vec::new();
        let rest;
        if tall {
            // A phone held upright shows the figures below the services.
            let figures = if wide || a.height >= 40 {
                self.figures(usize::from(a.width / if wide { 2 } else { 1 }) - 2, true)
            } else {
                Vec::new()
            };
            let more = if wide { 0 } else { figures.len().min(6) as u16 };
            let side = Rect::new(0, 0, a.width, 12 + more);
            self.draw_local(f, side, figures, wide);
            self.sidebar = side;
            rest = Rect::new(0, side.bottom(), a.width, a.height - side.height);
            boxes.extend([
                (
                    "listeners",
                    Length((rest.height / 3).clamp(3, 16).min(rest.height - 13)),
                ),
                ("identity", Length(3)),
                ("git", Length(4)),
                ("history", Length(3)),
                ("stream", Min(3)),
            ]);
        } else if wide {
            let side = Rect::new(0, 0, (a.width * 38 / 100).clamp(30, 60), a.height);
            self.draw_local(f, side, self.figures(side.width.into(), false), false);
            self.sidebar = side;
            rest = Rect::new(side.right(), 0, a.width - side.width, a.height);
            boxes.extend(
                [("listeners", Fill(1))]
                    .into_iter()
                    .filter(|_| a.height >= 15),
            );
            boxes.extend(
                [("identity", Length(3))]
                    .into_iter()
                    .filter(|_| a.height >= 7),
            );
            boxes.push(("git", if a.height >= 15 { Length(4) } else { Fill(1) }));
            boxes.extend([("stream", Fill(1))].into_iter().filter(|_| a.height >= 17));
        } else {
            let side = Rect::new(0, 0, a.width, if a.height < 16 { a.height } else { 12 });
            self.draw_local(f, side, Vec::new(), false);
            self.sidebar = side;
            rest = Rect::new(0, side.bottom(), a.width, a.height - side.height);
            if !rest.is_empty() {
                boxes.push(("listeners", Fill(1)));
            }
            boxes.extend([("git", Length(4))].into_iter().filter(|_| a.height >= 20));
            boxes.extend([("stream", Fill(1))].into_iter().filter(|_| a.height >= 27));
        }
        let areas = Layout::vertical(boxes.iter().map(|b| b.1)).split(rest);
        self.rect = Rect::default();
        for ((name, _), area) in boxes.into_iter().zip(areas.iter()) {
            self.draw_box(f, name, *area);
        }
    }
    fn draw_box(&mut self, f: &mut Frame, name: &str, area: Rect) {
        let v = &self.data;
        let [bg, fg, soft, good, warn, hi] =
            ["bg", "fg", "subtle", "primary_surface", "warning", "accent"].map(|k| ink(v, k));
        match name {
            "listeners" => {
                let block = panel("TCP listeners / engines", hi, bg);
                self.rect = block.inner(area);
                f.render_widget(block, area);
                let ports: Vec<_> = items(&v["listeners"]).filter_map(Value::as_str).collect();
                let last = ports.len().saturating_sub(self.rect.height.into());
                let shown = ports.iter().skip(last.min(self.scroll.into()));
                for (line, area) in shown.zip(self.rect.rows()) {
                    let ink = if line.starts_with('●') { good } else { soft };
                    f.render_widget(Line::from(*line).fg(ink), area);
                }
            }
            "history" => {
                let title = format!("CPU History ({}ms)", self.pace);
                self.draw_history(f, area, Some(panel(&title, soft, bg)));
            }
            "stream" => self.draw_stream(f, area, "Live System Stream"),
            _ => {
                let (title, col) = if name == "git" {
                    ("Forge / Git", warn)
                } else {
                    ("Identity", soft)
                };
                let mut text = s(v, name).to_owned();
                let kernel = format!("  ·  {}", s(v, "kernel"));
                let fits = width(&text) + width(&kernel) + 2 <= area.width.into();
                if name == "identity" && fits && !s(v, "kernel").is_empty() {
                    text += &kernel;
                }
                let text = Paragraph::new(text).wrap(Wrap { trim: true });
                f.render_widget(text.fg(fg).block(panel(title, col, bg)), area);
            }
        }
    }
    fn draw_rows(&mut self, f: &mut Frame) {
        let a = f.area();
        let v = &self.data;
        let [bg, fg, soft, good, warn, bad, hi] = [
            "bg",
            "fg",
            "subtle",
            "primary_surface",
            "warning",
            "error",
            "accent",
        ]
        .map(|k| ink(v, k));
        let split = if a.width >= 76 && a.height >= 5 {
            (a.width / 3).clamp(28, 60)
        } else {
            0
        };
        self.sidebar = Rect::new(0, 0, split, a.height);
        if split > 0 {
            self.draw_local(f, self.sidebar, Vec::new(), false);
        }
        let area = Rect::new(split, 0, a.width - split, a.height);
        let scope = [
            "Activity", "Workers", "Running", "Waiting", "Blocked", "Offline", "Sessions",
        ][self.scope];
        // Only the agents come from the relay; clients and logs are this host's own.
        let stale = v["stale"] == true && matches!(self.page, 0 | 2);
        let title = if self.editing || !self.filter.is_empty() {
            format!("⌕ {}▏", self.filter)
        } else if self.page == 1 {
            "◈ Clients".into()
        } else if self.page == 4 {
            "◈ Builds".into()
        } else if self.page == 5 {
            "◈ Flash".into()
        } else if stale {
            "⚠ Offline · last sample".into()
        } else {
            format!(
                "◉ {scope}  {} {}    {} running",
                n(v, "workers") + n(v, "heads"),
                if v["partial"] == true {
                    "partial"
                } else {
                    "present"
                },
                n(v, "running")
            )
        };
        let b = panel(
            &title,
            if stale {
                bad
            } else if v["partial"] == true {
                warn
            } else {
                good
            },
            bg,
        );
        let r = if area.height >= 4 {
            let r = b.inner(area);
            f.render_widget(b, area);
            r
        } else {
            area
        };
        self.rect = r;
        let rows: Vec<Value> = self.rows().into_iter().cloned().collect();
        let i = rows
            .iter()
            .position(|v| s(v, "id") == self.selected)
            .unwrap_or(0);
        if !self.detail {
            self.selected = rows
                .get(i)
                .map(|v| s(v, "id").to_owned())
                .unwrap_or_default()
        }
        let footer_h = usize::from(r.height >= 3);
        let h = (r.height as usize).saturating_sub(footer_h);
        self.offset = self
            .offset
            .min(i)
            .max((i + 1).saturating_sub(h))
            .min(rows.len().saturating_sub(h));
        if rows.is_empty() {
            f.render_widget(
                Paragraph::new(match self.page {
                    1 if !v["clients"].is_array() => "Connecting to MiOS…",
                    2 if !v["rows"].is_array() => "Connecting to MiOS…",
                    4 if !v["build"].is_array() => "Reading build activity…",
                    5 if !v["flash"].is_array() => "Reading flash activity…",
                    4 => "No build activity reported",
                    5 => "No flash activity reported",
                    _ => "No matching rows",
                })
                .fg(soft),
                r,
            )
        }
        for (idx, row) in rows.iter().enumerate().skip(self.offset).take(h) {
            let y = r.y + (idx - self.offset) as u16;
            let rect = Rect::new(r.x, y, r.width, 1);
            self.hits.push((rect, s(row, "id").to_string()));
            let (icon, tone) = if stale {
                ("?", warn)
            } else {
                match s(row, "state") {
                    "running" => ("▶", good),
                    "waiting" => ("Ⅱ", warn),
                    "failed" | "blocked" => ("×", bad),
                    "completed" | "done" => ("✓", good),
                    "online" => ("●", good),
                    "offline" => ("○", soft),
                    _ => ("◇", soft),
                }
            };
            let fill = if idx == i {
                hi
            } else if idx % 2 == 0 {
                bg
            } else {
                blend(bg, hi)
            };
            let state = if stale { "unknown" } else { s(row, "state") };
            let tag = if r.width > 54 {
                format!(" {}  {:<9}", s(row, "pane"), state)
            } else {
                String::new()
            };
            let w = (tag.chars().count() as u16).min(r.width);
            let prefix = if s(row, "id") == self.pinned {
                "★"
            } else if idx == i {
                "▸"
            } else {
                " "
            };
            let mut line = Line::from(vec![
                format!("{prefix} {icon} ").fg(tone),
                s(row, "name").to_string().fg(fg).bold(),
            ]);
            if r.width > 80 && !s(row, "task").is_empty() && s(row, "task") != s(row, "name") {
                line.spans.push(format!("   {}", s(row, "task")).fg(soft))
            }
            f.render_widget(Block::new().bg(fill), rect);
            f.render_widget(line, Rect::new(r.x, y, r.width - w, 1));
            f.render_widget(Line::from(tag).fg(tone), Rect::new(r.right() - w, y, w, 1));
        }
        if rows.len() > h && r.width > 5 {
            let pos = (self.offset * (h - 1)) / (rows.len() - h);
            f.render_widget(
                Line::from("┃").fg(good),
                Rect::new(r.right() - 1, r.y + pos as u16, 1, 1),
            )
        }
        if footer_h > 0 {
            self.help_hit = Rect::new(r.x, r.bottom() - 1, r.width, 1);
            let mut help = "? Help · ↑/↓ Select · Enter Inspect · / Filter".to_owned();
            for (more, on) in [(" · g Focus", self.opening.pane), (" · F1–F5 views", true)] {
                if on && width(&help) + width(more) <= r.width.into() {
                    help += more;
                }
            }
            f.render_widget(Line::from(help).fg(soft), self.help_hit);
        }
        if self.detail {
            let w = a.width.min(94);
            let h = a.height.min(15);
            let pane = Rect::new((a.width - w) / 2, (a.height - h) / 2, w, h);
            f.render_widget(Clear, pane);
            let b = panel("Snapshot", good, bg);
            let inner = b.inner(pane);
            f.render_widget(b, pane);
            let Some(row) = rows.iter().find(|x| s(x, "id") == self.selected) else {
                f.render_widget(
                    Paragraph::new("Selection unavailable · Esc").fg(warn),
                    inner,
                );
                return;
            };
            let mut lines = vec![Line::from(s(row, "name").to_string()).fg(good).bold()];
            for (key, label) in [
                ("task", "Task"),
                ("state", "Turn"),
                ("goal", "Goal"),
                ("checkout", "Tree"),
                ("checkpoint", "Snapshot"),
                ("blocker", "Blocker"),
                ("id", "Relay"),
                ("worktree", "Path"),
            ] {
                if !s(row, key).is_empty() {
                    lines.push(Line::from(vec![
                        format!("{label:<10}").fg(soft),
                        s(row, key).to_owned().fg(fg),
                    ]))
                }
            }
            let mut body = inner;
            body.height = body.height.saturating_sub(1);
            let line_count: usize = lines
                .iter()
                .map(|line| line.width().max(1).div_ceil(body.width.max(1) as usize))
                .sum();
            self.scroll = self
                .scroll
                .min((line_count as u16).saturating_sub(body.height));
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: true })
                    .scroll((self.scroll, 0)),
                body,
            );
            if inner.height > 0 {
                let mut x = inner.x;
                for (c, label) in [
                    ('x', "Close"),
                    ('g', "Focus"),
                    ('p', "Pin"),
                    ('f', "Scope"),
                    ('/', "Find"),
                    ('s', "System"),
                ] {
                    if c == 'g' && !self.opening.pane {
                        continue;
                    }
                    let width = label.len() as u16 + 2;
                    if x + width > inner.right() {
                        break;
                    }
                    let rect = Rect::new(x, inner.bottom() - 1, width, 1);
                    self.buttons.push((rect, c));
                    f.render_widget(Line::from(format!(" {label} ")).bg(hi).fg(fg), rect);
                    x += width + 1
                }
                if !self.notice.is_empty() && x < inner.right() {
                    f.render_widget(
                        Line::from(self.notice.clone()).fg(warn),
                        Rect::new(x, inner.bottom() - 1, inner.right() - x, 1),
                    )
                }
            }
        }
        if self.help {
            let w = a.width.min(72);
            let h = a.height.min(16);
            let help = Rect::new((a.width - w) / 2, (a.height - h) / 2, w, h);
            f.render_widget(Clear, help);
            let block = panel("Agent monitor · keyboard and mouse", hi, bg);
            let inner = block.inner(help);
            f.render_widget(block, help);
            let lines = [
                "↑ / ↓      Select previous / next visible row",
                "Enter      Inspect selected agent snapshot",
                "/          Filter rows by name, ID, task, state or kind",
                "g          Focus selected verified local worker pane",
                "f / Tab    Cycle activity scope",
                "p          Pin or unpin selected row     s  Open or close system view",
                "Wheel      Scroll rows or snapshot details",
                "Mouse click Select and inspect the named row",
                "F1-F5, 1-4 Open a view; Ctrl and an arrow go to the next one",
                "d          Light or dark     - / +  Refresh faster or slower     F7  Now",
                "?          Close this shortcut guide     q  Quit",
                "Monitor view does not pause, resume or reassign agents.",
                "Operator holds remain; lifecycle changes require head IPC.",
            ];
            f.render_widget(
                Paragraph::new(lines.join("\n"))
                    .fg(fg)
                    .wrap(Wrap { trim: false }),
                inner,
            );
        }
    }
    fn event(&mut self, event: Event) -> Then {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => {
                self.mouse(mouse);
                Then::Stay
            }
            Event::Paste(text) => {
                if let Some(agents) = self.inventory() {
                    agents.paste(&text);
                } else if self.editing {
                    let text = text.lines().next().unwrap_or("").chars();
                    self.filter.extend(text.filter(|c| !c.is_control()));
                }
                Then::Stay
            }
            _ => Then::Stay,
        }
    }
    fn key(&mut self, key: KeyEvent) -> Then {
        self.hint = "";
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            K::Char('q') if ctrl => return Then::Quit,
            K::Char('c') if ctrl => {
                self.hint = "Press ctrl+q to quit";
                return Then::Stay;
            }
            _ => (),
        }
        if self.help {
            match key.code {
                K::Char('?') | K::Esc => self.help = false,
                K::Char('q') => return Then::Quit,
                _ => (),
            }
            return Then::Stay;
        }
        if self.navigate(key.code, key.modifiers) {
            return if self.page == 1 && self.opening.chooser {
                Then::Chooser
            } else {
                Then::Stay
            };
        }
        if self.editing {
            match key.code {
                K::Esc => {
                    self.filter.clear();
                    self.editing = false
                }
                K::Enter => self.editing = false,
                K::Backspace => {
                    self.filter.pop();
                }
                K::Char(c) if self.filter.len() < 100 && !ctrl => self.filter.push(c),
                _ => (),
            }
            return Then::Stay;
        }
        let stream = !self.stream.is_empty();
        if stream && matches!(key.code, K::Tab | K::BackTab) {
            self.reading = !self.reading;
            return Then::Stay;
        }
        let reading = stream && self.reading;
        let moves = matches!(
            key.code,
            K::Up | K::Down | K::PageUp | K::PageDown | K::Home | K::End
        );
        if let Some(agents) = self.inventory() {
            let taken = agents.is_open() || agents.typing() || !(reading && moves);
            match if taken { agents.key(key) } else { Act::Ignored } {
                Act::Refresh => return Then::Refresh,
                Act::Done | Act::Tap => return Then::Stay,
                Act::Ignored if agents.typing() && key.code != K::Esc => return Then::Stay,
                Act::Ignored => (),
            }
        }
        let page = if reading {
            self.stream.height
        } else {
            self.rect.height
        };
        let page = isize::try_from(page).unwrap_or(1);
        match key.code {
            K::Char('q') => return Then::Quit,
            K::Char('1') => self.page(3),
            K::Char('2') => self.page(4),
            K::Char('3') => self.page(5),
            K::Char('4') => self.page(2),
            K::Char('d') if !ctrl => {
                self.inks.toggle();
                self.take_again();
            }
            K::Char('-' | '_') => return Then::Pace(-(PACE.2 as i64)),
            K::Char('+' | '=') => return Then::Pace(PACE.2 as i64),
            K::F(7) => return Then::Refresh,
            K::Esc => {
                if self.detail {
                    self.detail = false;
                } else if !self.opening.pane || self.initial != 2 && self.page == self.initial {
                    return Then::Quit;
                } else {
                    self.page(2);
                }
            }
            K::Char('f') if ctrl => self.action('/'),
            K::Char(c) => self.action(c),
            K::Up => self.step(-1),
            K::Down => self.step(1),
            K::PageDown => self.step(page),
            K::PageUp => self.step(-page),
            K::Home => self.step(isize::MIN),
            K::End => self.step(isize::MAX),
            K::Tab | K::F(6) => self.action('f'),
            K::Enter => self.action('i'),
            _ => (),
        }
        Then::Stay
    }
    fn mouse(&mut self, mouse: MouseEvent) {
        let (x, y) = (mouse.column, mouse.row);
        let press = mouse.kind == M::Down(MouseButton::Left);
        let turn = match mouse.kind {
            M::ScrollUp => -2,
            M::ScrollDown => 2,
            _ if press => 0,
            _ => return,
        };
        let streaming = inside(self.stream, x, y);
        if let Some(agents) = self.inventory() {
            if agents.is_open() || !streaming {
                let tapped = agents.mouse(mouse) == Act::Tap;
                self.reading &= !press;
                // A phone has no function keys; there a tap on a line of text turns the page.
                if tapped && self.stream.is_empty() {
                    self.navigate(K::Right, KeyModifiers::CONTROL);
                }
                return;
            }
        }
        if !press {
            // On the system page only the listeners scroll under the pointer; everywhere else the stream does.
            let reading = !self.stream.is_empty() && !inside(self.rect, x, y);
            let old = std::mem::replace(&mut self.reading, reading || streaming);
            self.step(turn);
            self.reading = old;
        } else if self.help {
            self.help = false
        } else if self.detail {
            if let Some((_, c)) = self.buttons.iter().find(|(r, _)| inside(*r, x, y)) {
                self.action(*c)
            } else {
                self.detail = false
            }
        } else if streaming {
            self.reading = true
        } else if inside(self.sidebar, x, y) {
            self.action('s')
        } else if let Some((_, id)) = self.hits.iter().find(|(r, _)| inside(*r, x, y)) {
            self.selected = id.clone();
            self.action('i')
        } else if inside(self.help_hit, x, y) {
            self.action('?')
        } else {
            self.action('f')
        }
    }
}
fn blend(a: Color, b: Color) -> Color {
    match (a, b) {
        (Color::Rgb(r, g, b), Color::Rgb(x, y, z)) => {
            Color::Rgb(r - r / 4 + x / 4, g - g / 4 + y / 4, b - b / 4 + z / 4)
        }
        _ => a,
    }
}
/// Frames as JSON lines on stdin, from a monitor process that still feeds this view.
pub fn run() -> io::Result<u8> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let start = std::env::var("MIOS_MONITOR_START").unwrap_or_default();
    let opening = Opening {
        page: PAGES.iter().find(|p| **p == start).unwrap_or(&"agents"),
        inventory: false,
        chooser: false,
        pane: true,
    };
    let settings = Settings::of(&crate::config());
    show(rx, &Value::Null, opening, &settings, &Wish::default()).map(|_| 0)
}
/// Draws frames until the operator leaves or the sender goes away; true when the client chooser is next. COLORS are
/// those of the frames, and WISH tells their sender what this view needs.
pub fn show(
    rx: mpsc::Receiver<Value>,
    colors: &Value,
    opening: Opening,
    settings: &Settings,
    wish: &Wish,
) -> io::Result<bool> {
    let _screen = Screen::enter()?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut ui = Ui::new(opening, colors.clone(), GlyphMode::detect(), settings);
    let mut open: Option<(Source, Option<String>, Logs)> = None;
    let (mut dirty, mut drawn) = (true, Instant::now());
    loop {
        match rx.try_recv() {
            Ok(v) => {
                if !ui.inks.now().is_object() {
                    ui.inks = Inks::new(v["colors"].clone());
                }
                ui.take(v);
                dirty = true
            }
            Err(mpsc::TryRecvError::Disconnected) => return Ok(false),
            _ => (),
        }
        // The age of the last answer grows without a new one.
        if dirty || drawn.elapsed() >= Duration::from_secs(1) {
            term.draw(|f| ui.draw(f))?;
            (dirty, drawn) = (false, Instant::now());
        }
        wish.page.store(ui.page, Relaxed);
        let shown = open.as_ref().map(|(source, picked, _)| (*source, picked));
        if shown != ui.source().map(|source| (source, &ui.picked)) {
            // The old source stops before the new one starts.
            open = None;
            if let Some(source) = ui.source() {
                ui.log = settings.view(source);
                ui.status = None;
                let picked = ui.picked.clone();
                let logs = logs::start(source, picked.clone(), settings)?;
                open = Some((source, picked, logs));
            }
            dirty = true;
        }
        if let Some((_, _, logs)) = &open {
            dirty |= logs.pour(&mut ui.log, &mut ui.status);
        }
        let mut wait = Duration::from_millis(if dirty { 0 } else { 120 });
        // One picture for all the events that came together.
        for _ in 0..EVENTS {
            if !event::poll(wait)? {
                break;
            }
            wait = Duration::ZERO;
            let event = event::read()?;
            if matches!(event, Event::Mouse(m) if m.kind == M::Moved) {
                continue;
            }
            dirty = true;
            match ui.event(event) {
                Then::Stay => (),
                Then::Quit => return Ok(false),
                Then::Chooser => return Ok(true),
                Then::Refresh => wish.now.store(true, Relaxed),
                Then::Pace(step) => {
                    let (least, most, _) = PACE;
                    ui.pace = ui.pace.saturating_add_signed(step).clamp(least, most);
                    wish.every.store(ui.pace, Relaxed);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::logview::Entry;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    fn screen(w: u16, h: u16) -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(w, h)).unwrap()
    }
    fn draw(term: &mut Terminal<TestBackend>, ui: &mut Ui) -> Vec<String> {
        term.draw(|f| ui.draw(f)).unwrap();
        let buffer = term.backend().buffer();
        let rows = buffer.content().chunks(buffer.area.width.into());
        rows.map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }
    const PANE: Opening = Opening {
        page: "agents",
        inventory: false,
        chooser: false,
        pane: true,
    };
    fn view(opening: Opening, mode: GlyphMode) -> Ui {
        let settings = Settings::of(&toml::Value::Table(Default::default()));
        Ui::new(opening, Value::Null, mode, &settings)
    }
    fn showing(data: Value) -> Ui {
        let mut ui = view(PANE, GlyphMode::Unicode);
        ui.data = data;
        ui
    }
    fn press(ui: &mut Ui, code: K, modifiers: KeyModifiers) -> Then {
        ui.key(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn focus_filter_and_navigation() {
        // Focus requires a fresh inventory and a complete launch identity.
        let launch = "0123456789abcdef".repeat(4);
        for (pane, launch, stale, found) in [
            ("%52", &*launch, false, Some("%52")),
            ("%52", &launch, true, None),
            ("%52", "short", false, None),
            ("52", &launch, false, None),
            ("%x", &launch, false, None),
        ] {
            let row = json!({"pane": pane, "launch": launch});
            assert_eq!(verified_pane(&row, stale), found, "{row} stale: {stale}");
        }

        // Filter and inspect keep the selected agent's identity.
        let mut ui = showing(json!({"rows":[
            {"id":"worker-a","name":"Build worker","state":"running","kind":"Worker"},
            {"id":"worker-b","name":"Review worker","state":"waiting","kind":"Worker"}
        ]}));
        ui.page(2);
        ui.selected = "worker-a".into();
        ui.action('/');
        ui.filter.push_str("review");
        ui.editing = false;
        assert_eq!(
            ui.rows().iter().map(|r| s(r, "id")).collect::<Vec<_>>(),
            ["worker-b"]
        );
        ui.selected = "worker-b".into();
        ui.action('i');
        assert!(ui.detail);
        assert_eq!(ui.selected, "worker-b");

        let mut ui = showing(Value::Null);
        for (code, ctrl, page) in [
            (K::F(1), false, 1),
            (K::F(2), false, 2),
            (K::F(3), false, 3),
            (K::F(4), false, 4),
            (K::F(5), false, 5),
            (K::Right, true, 1),
            (K::Left, true, 5),
            (K::F(6), false, 2),
        ] {
            let held = [KeyModifiers::NONE, KeyModifiers::CONTROL][usize::from(ctrl)];
            assert!(ui.navigate(code, held), "{code}");
            assert_eq!(ui.page, page, "{code}");
        }
        assert_eq!(ui.scope, 1);
    }

    #[test]
    fn keys_lead_where_the_place_allows() {
        const NONE: KeyModifiers = KeyModifiers::NONE;
        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        let alone = Opening {
            inventory: true,
            chooser: true,
            pane: false,
            ..PANE
        };
        let system = Opening {
            page: "system",
            ..PANE
        };
        // The keys pressed, what the last one asks for and the page then on screen.
        for (opening, keys, then, page) in [
            (alone, &[(K::Esc, NONE)][..], Then::Quit, 2),
            (PANE, &[(K::Esc, NONE)], Then::Stay, 2),
            (PANE, &[(K::F(5), NONE), (K::Esc, NONE)], Then::Stay, 2),
            (system, &[(K::Esc, NONE)], Then::Quit, 3),
            (alone, &[(K::F(1), NONE)], Then::Chooser, 1),
            (PANE, &[(K::F(1), NONE)], Then::Stay, 1),
            (
                alone,
                &[(K::F(5), NONE), (K::Right, CTRL)],
                Then::Chooser,
                1,
            ),
            (alone, &[(K::Char('1'), NONE)], Then::Stay, 3),
            (alone, &[(K::Char('2'), NONE)], Then::Stay, 4),
            (PANE, &[(K::Char('3'), NONE)], Then::Stay, 5),
            (system, &[(K::Char('4'), NONE)], Then::Stay, 2),
            (alone, &[(K::F(7), NONE)], Then::Refresh, 2),
            (PANE, &[(K::F(7), NONE)], Then::Refresh, 2),
            (alone, &[(K::Char('-'), NONE)], Then::Pace(-100), 2),
            (system, &[(K::Char('='), NONE)], Then::Pace(100), 3),
            (alone, &[(K::Char('c'), CTRL)], Then::Stay, 2),
            (alone, &[(K::Char('q'), CTRL)], Then::Quit, 2),
            (PANE, &[(K::Char('q'), NONE)], Then::Quit, 2),
            // A search field takes the letters and digits, not the other keys.
            (
                alone,
                &[
                    (K::Char('f'), CTRL),
                    (K::Char('1'), NONE),
                    (K::Char('q'), NONE),
                ],
                Then::Stay,
                2,
            ),
            (
                PANE,
                &[(K::Char('/'), NONE), (K::Char('3'), NONE)],
                Then::Stay,
                2,
            ),
            (
                alone,
                &[(K::Char('f'), CTRL), (K::F(3), NONE)],
                Then::Stay,
                3,
            ),
            (
                alone,
                &[(K::Char('f'), CTRL), (K::Esc, NONE)],
                Then::Quit,
                2,
            ),
        ] {
            let mut ui = view(opening, GlyphMode::Unicode);
            let mut last = Then::Stay;
            for (code, modifiers) in keys {
                last = press(&mut ui, *code, *modifiers);
            }
            assert_eq!((last, ui.page), (then, page), "{opening:?} {keys:?}");
        }

        // d turns every colour over and back.
        let mut ui = view(alone, GlyphMode::Unicode);
        ui.inks = Inks::new(json!({"bg": "#010203"}));
        ui.take(json!({"rows": []}));
        for bg in ["#D8D5D0", "#010203"] {
            press(&mut ui, K::Char('d'), NONE);
            let shown = ui.data["colors"]["bg"].as_str().unwrap();
            assert_eq!(shown == "#010203", bg == "#010203", "{shown}");
        }
    }

    #[test]
    fn the_system_page_fills_its_room() {
        let data = json!({"cpu": 12, "load": "0.42", "memory": [[3u64 << 30, 15u64 << 30], [0, 2u64 << 30]],
            "traffic": [12u64 << 20, 340u64 << 20], "second_disk": 7, "model": "Some CPU", "cores": [5, 100],
            "heads": 1, "workers": 2, "services": {"AI": "active"}, "identity": "me@here  ·  up 3h", "kernel": "6.1",
            "git": "Branch: main", "history": [3], "listeners": ["● web  80  TCP listen"], "rows": []});
        let boxes = [
            "TCP listeners",
            "me@here",
            "Branch: main",
            "CPU History (1000ms)",
            "Live System",
        ];
        let figures = [
            "Load   0.42",
            "3.0/15.0 GiB",
            "0.0/2.0 GiB",
            "↑12 ↓340 MiB",
            "Disk M 7%",
            "C01 100%",
            "Some CPU",
        ];
        for (w, h, shown, told) in [
            (140, 40, "11111", "1111111"),
            (80, 24, "11101", "1111100"),
            (80, 16, "11100", "1111100"),
            (133, 11, "01100", "1110000"),
            (100, 6, "00100", "0000000"),
            (60, 50, "11111", "1111111"),
            (60, 28, "11111", "0000000"),
            (60, 27, "10101", "0000000"),
            (60, 16, "10000", "0000000"),
            (60, 15, "00000", "0000000"),
        ] {
            let mut ui = showing(data.clone());
            ui.page(3);
            let text = draw(&mut screen(w, h), &mut ui).join("\n");
            for (part, on) in boxes
                .iter()
                .zip(shown.chars())
                .chain(figures.iter().zip(told.chars()))
            {
                assert_eq!(text.contains(part), on == '1', "{w}x{h}: {part}\n{text}");
            }
            assert_eq!(text.contains(" 1000ms "), h < 28, "{w}x{h}: {text}");
            assert_eq!(text.contains("load 0.42"), w == 60 && h < 40, "{w}x{h}");
            assert_eq!(
                text.contains("up 3h  ·  6.1"),
                &shown[1..2] == "1",
                "{w}x{h}"
            );
            assert_eq!(ui.source().is_some(), shown.ends_with('1'));
        }

        // Without a pane the agents page is the inventory, on a large screen with the stream, and ASCII stays ASCII.
        let alone = Opening {
            inventory: true,
            pane: false,
            ..PANE
        };
        let frame = json!({"inventory": {"agents": [{"agent_id": "a", "label": "One", "online": true}],
            "panes": [{"socket": "/s", "pane": "%1", "pid": 7, "command": "vi"}]}});
        for (w, h, mode, stream) in [
            (120, 40, GlyphMode::Unicode, true),
            (95, 28, GlyphMode::Ascii, true),
            (100, 120, GlyphMode::Ascii, true),
            (94, 40, GlyphMode::Unicode, false),
            (120, 27, GlyphMode::Ascii, false),
        ] {
            let mut ui = view(alone, mode);
            ui.take(frame.clone());
            let text = draw(&mut screen(w, h), &mut ui).join("\n");
            assert!(text.contains("Esc quit") && text.contains("One"), "{text}");
            assert_eq!(text.contains("[SLOT ACTIVE] Slot /s:%1"), stream, "{text}");
            assert_eq!(text.is_ascii(), mode == GlyphMode::Ascii, "{text}");
            ui.page(3);
            let text = draw(&mut screen(w, h), &mut ui).join("\n");
            assert_eq!(text.is_ascii(), mode == GlyphMode::Ascii, "{text}");
        }
    }

    #[test]
    fn views_draw_their_content_at_every_size() {
        let mut help =
            showing(json!({"colors":{"bg":"Black","fg":"White","accent":"Cyan"},"rows":[]}));
        help.help = true;
        let mut list = showing(
            json!({"rows":[{"id":"w1","name":"Worker","state":"running","kind":"Worker"}]}),
        );
        list.page(2);
        for (ui, h, labels) in [
            (
                &mut help,
                16,
                &[
                    "Inspect selected agent",
                    "Filter rows",
                    "Focus selected",
                    "pause, resume or reassign",
                    "Operator holds remain",
                    "head IPC",
                ][..],
            ),
            (&mut list, 8, &["? Help", "Enter Inspect"]),
        ] {
            let text = draw(&mut screen(72, h), ui).concat();
            for label in labels {
                assert!(text.contains(label), "missing accessible label: {label}");
            }
        }
        assert_eq!(list.help_hit.height, 1);

        // Only a page with a log on screen has a source, and `b` turns it into a list and back.
        let mut ui = showing(json!({"stale": true, "rows": [],
            "build": [{"id": "/x/build-1.log", "name": "build-1.log", "kind": "Log"}],
            "flash": [{"id": "mios-flash.service", "name": "mios-flash.service", "kind": "Unit"}]}));
        ui.status = Some(Status {
            state: "BUILDING (active)".into(),
            role: Role::Success,
            phase: "7/9".into(),
            log: "build-2.log".into(),
            drive: String::new(),
        });
        for (key, size, source, label, scrolled) in [
            (
                K::F(4),
                (60, 12),
                Some(Source::Build),
                "Build Logs    Tail    build-2.log",
                false,
            ),
            (
                K::F(4),
                (60, 12),
                Some(Source::Build),
                "BUILDING (active)  ·  Phase: 7/9",
                false,
            ),
            (
                K::Up,
                (60, 12),
                Some(Source::Build),
                "Scroll    build-2.log",
                true,
            ),
            (K::Char('b'), (60, 12), None, "▸ ◇ build-1.log", true),
            (K::Enter, (60, 3), Some(Source::Build), "output 49", false),
            (
                K::F(5),
                (60, 12),
                Some(Source::Flash),
                "◈ Flash Logs",
                false,
            ),
            (K::Char('b'), (60, 12), None, "◈ Flash ", false),
            (K::Enter, (60, 20), None, "Snapshot", false),
            (K::F(3), (60, 26), None, "TCP listeners", false),
            (K::F(3), (60, 28), Some(Source::System), "output 49", false),
            (K::F(2), (60, 28), None, "No matching rows", false),
        ] {
            if key == K::Enter || !scrolled {
                ui.log = LogView::new(100);
                for i in 0..50 {
                    ui.log
                        .push(Entry::new("", &format!("output {i}"), Role::Fg), false);
                }
            }
            match key {
                K::Up => ui.step(-1),
                K::Enter => ui.action('i'),
                K::Char(c) => ui.action(c),
                _ => drop(ui.navigate(key, KeyModifiers::NONE)),
            }
            let text = draw(&mut screen(size.0, size.1), &mut ui).join("\n");
            assert!(text.contains(label), "{key}: {label} in\n{text}");
            assert_eq!(ui.source(), source, "{key}");
            let picked = (key, source) == (K::Enter, Some(Source::Build));
            assert_eq!(
                ui.picked.as_deref(),
                picked.then_some("/x/build-1.log"),
                "{key}"
            );
        }

        // Phone panels have content and distinct rows.
        for (w, h) in [(59, 56), (38, 36), (40, 28)] {
            let mut ui = showing(
                json!({"listeners":["listener-a","listener-b","listener-c","listener-d","listener-e","listener-f"],"identity":"user@node","git":"Branch: live","history":[70]}),
            );
            ui.log.push(Entry::new("", "sample-log", Role::Fg), false);
            ui.page(3);
            let rows = draw(&mut screen(w, h), &mut ui);
            let mut after = 0;
            for marker in [
                "TCP listeners / engines",
                "listener-a",
                "Identity",
                "user@node",
                "Forge / Git",
                "Branch: live",
                "CPU History",
                "Live System Stream",
                "sample-log",
            ] {
                let idx = rows
                    .iter()
                    .position(|row| row.contains(marker))
                    .unwrap_or_else(|| panic!("{w}x{h}: {marker} missing"));
                assert!(idx > after, "{w}x{h}: {marker}");
                after = idx;
            }
            ui.step(isize::MAX);
            assert_eq!(
                ui.scroll as usize,
                6usize.saturating_sub(ui.rect.height as usize)
            );
        }

        let mut ui = showing(
            json!({"rows":[{"id":"one","name":"Build","state":"running","kind":"Worker"},{"id":"two","name":"Check","state":"waiting"}]}),
        );
        for (w, h) in [(169, 13), (118, 11), (38, 5), (2, 1), (200, 40)] {
            let mut term = screen(w, h);
            for mode in 0..3 {
                ui.detail = mode == 1;
                ui.system = mode == 2;
                draw(&mut term, &mut ui);
            }
        }
        ui.page(2);
        ui.step(1);
        assert_eq!(ui.selected, "two");
        ui.scope = 2;
        ui.step(0);
        assert_eq!(ui.selected, "one");
    }
}
