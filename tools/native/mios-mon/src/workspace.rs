// AI-hint: Native workspace monitor. Accept only public inventory frames on stdin.
// The existing MiOS observer owns relay access. No messages are consumed here.
use crate::{
    logs::{self, Logs, Settings, Source, Status},
    logview::LogView,
    theme::Role,
};
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode as K, KeyEventKind,
        KeyModifiers, MouseButton, MouseEventKind as M,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Clear, Paragraph, Sparkline, Wrap},
};
use serde_json::Value;
use std::{
    io::{self, BufRead},
    process::Command,
    sync::mpsc,
    time::Duration,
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

struct Ui {
    log: LogView,
    status: Option<Status>,
    /// The build and flash pages list their jobs instead of showing a log.
    listing: bool,
    /// Row id of the log the operator opened from that list.
    picked: Option<String>,
    /// Where the system page shows the live stream; empty when it has no room for it.
    stream: Rect,
    /// The keyboard moves the stream, not the listeners.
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
    rect: Rect,
    sidebar: Rect,
    buttons: Vec<(Rect, char)>,
    hits: Vec<(Rect, String)>,
    help_hit: Rect,
}
impl Ui {
    fn new(log: LogView) -> Self {
        Ui {
            log,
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
            rect: Rect::default(),
            sidebar: Rect::default(),
            buttons: Vec::new(),
            hits: Vec::new(),
            help_hit: Rect::default(),
        }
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
            K::F(6) => {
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
            'g' => self.focus(),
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
        let block = panel(&title, ink(v, "accent"), ink(v, "bg")).title_bottom(" b List ");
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
        let a = f.area();
        if a.width < 4 || a.height < 2 {
            return;
        }
        if self.showing_log() {
            self.draw_log(f);
            return;
        }
        let v = &self.data;
        let bg = ink(v, "bg");
        let fg = ink(v, "fg");
        let soft = ink(v, "subtle");
        let good = ink(v, "primary_surface");
        let warn = ink(v, "warning");
        let bad = ink(v, "error");
        let hi = ink(v, "accent");
        f.render_widget(Block::new().bg(bg), a);
        let split = if self.system {
            a.width
        } else if a.width >= 76 && a.height >= 5 {
            (a.width / 3).clamp(28, 60)
        } else {
            0
        };
        let expanded = self.system && a.height >= 28;
        let side = Rect::new(0, 0, split, if expanded { 12 } else { a.height });
        self.sidebar = side;
        if split > 0 {
            let b = panel("◈ Local system", soft, bg);
            let r = b.inner(side);
            f.render_widget(b, side);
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
            if !expanded && y < r.bottom() && r.height >= 5 {
                let h = (r.bottom() - y)
                    .saturating_sub(if self.system { 6 } else { 3 })
                    .clamp(1, 6);
                let data: Vec<u64> = v["history"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                    .take(r.width as usize)
                    .map(|x| x.as_u64().unwrap_or(0))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                f.render_widget(
                    Sparkline::default()
                        .data(&data)
                        .max(100)
                        .style(Style::new().fg(good)),
                    Rect::new(r.x, y, r.width, h),
                );
                y += h;
            }
            if y < r.bottom() {
                let msg = format!(" {} heads  ·  {} workers", n(v, "heads"), n(v, "workers"));
                f.render_widget(Line::from(msg).fg(fg), Rect::new(r.x, y, r.width, 1));
                y += 1
            }
            if let Some(svc) = v["services"].as_object() {
                let mut x = r.x;
                for (name, state) in svc {
                    // The image selects one supervisor. Keep inactive alternatives in System.
                    if !self.system
                        && ((name == "miosd"
                            && state == "disabled"
                            && v["services"]["Daemon"] == "active")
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
            }
        }
        if expanded {
            let lower = Rect::new(0, side.bottom(), a.width, a.height - side.height);
            let [tcp, identity, git, history, stream] = Layout::vertical([
                Constraint::Length((lower.height / 3).clamp(3, 16).min(lower.height - 13)),
                Constraint::Length(3),
                Constraint::Length(4),
                Constraint::Length(3),
                Constraint::Min(3),
            ])
            .areas(lower);
            let list = |key: &str| {
                v[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
            };
            let ports = list("listeners");
            let block = panel("TCP listeners / engines", hi, bg);
            self.rect = block.inner(tcp);
            let start =
                (self.scroll as usize).min(ports.len().saturating_sub(self.rect.height as usize));
            f.render_widget(block, tcp);
            for (i, line) in ports
                .iter()
                .skip(start)
                .take(self.rect.height as usize)
                .enumerate()
            {
                f.render_widget(
                    Line::from(*line).fg(if line.starts_with('●') { good } else { soft }),
                    Rect::new(self.rect.x, self.rect.y + i as u16, self.rect.width, 1),
                );
            }
            for (area, title, key, col) in [
                (identity, "Identity", "identity", soft),
                (git, "Forge / Git", "git", warn),
            ] {
                f.render_widget(
                    Paragraph::new(s(v, key))
                        .wrap(Wrap { trim: true })
                        .fg(fg)
                        .block(panel(title, col, bg)),
                    area,
                );
            }
            let data: Vec<u64> = v["history"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .take(history.width.saturating_sub(2) as usize)
                .filter_map(Value::as_u64)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            f.render_widget(
                Sparkline::default()
                    .data(&data)
                    .max(100)
                    .fg(good)
                    .block(panel("CPU History", soft, bg)),
                history,
            );
            let title = if self.log.following() {
                "Live System Stream"
            } else {
                "Live System Stream    Scroll"
            };
            let block = panel(title, if self.reading { good } else { hi }, bg);
            self.stream = block.inner(stream);
            f.render_widget(block, stream);
            self.log.draw(f, self.stream, |role| role_ink(v, role));
        }
        if self.system {
            return;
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
                Paragraph::new(if v.is_null() {
                    "Connecting to MiOS…"
                } else {
                    match self.page {
                        4 => "No build activity reported",
                        5 => "No flash activity reported",
                        _ => "No matching rows",
                    }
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
            f.render_widget(
                Line::from("? Help · ↑/↓ Select · Enter Inspect · / Filter · g Focus").fg(soft),
                self.help_hit,
            );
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
            let h = a.height.min(14);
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
                "p          Pin or unpin selected row",
                "s          Open or close system view",
                "Wheel      Scroll rows or snapshot details",
                "Mouse click Select and inspect the named row",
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
}
fn blend(a: Color, b: Color) -> Color {
    match (a, b) {
        (Color::Rgb(r, g, b), Color::Rgb(x, y, z)) => {
            Color::Rgb(r - r / 4 + x / 4, g - g / 4 + y / 4, b - b / 4 + z / 4)
        }
        _ => a,
    }
}
struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        let _ = terminal::disable_raw_mode();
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
    show(rx, &start, &Settings::of(&crate::config()))
}
/// Draw frames until the operator leaves or the sender goes away. START is agents, system, build or flash.
pub fn show(rx: mpsc::Receiver<Value>, start: &str, settings: &Settings) -> io::Result<u8> {
    terminal::enable_raw_mode()?;
    let _restore = Restore;
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut ui = Ui::new(settings.view(Source::System));
    let mut open: Option<(Source, Option<String>, Logs)> = None;
    let initial = match start {
        "system" => 3,
        "build" => 4,
        "flash" => 5,
        _ => 2,
    };
    ui.page(initial);
    let mut dirty = true;
    loop {
        match rx.try_recv() {
            Ok(v) => {
                ui.data = v;
                dirty = true
            }
            Err(mpsc::TryRecvError::Disconnected) => return Ok(0),
            _ => (),
        }
        if dirty {
            term.draw(|f| ui.draw(f))?;
            dirty = false
        }
        let shown = open.as_ref().map(|(source, picked, _)| (*source, picked));
        if shown != ui.source().map(|source| (source, &ui.picked)) {
            // The old source stops before the new one starts.
            open = None;
            if let Some(source) = ui.source() {
                ui.log = settings.view(source);
                ui.status = None;
                let picked = ui.picked.clone();
                open = Some((
                    source,
                    picked.clone(),
                    logs::start(source, picked, settings)?,
                ));
            }
            dirty = true;
        }
        if let Some((_, _, logs)) = &open {
            dirty |= logs.pour(&mut ui.log, &mut ui.status);
        }
        if !event::poll(Duration::from_millis(120))? {
            continue;
        }
        dirty = true;
        match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if ui.help {
                    match k.code {
                        K::Char('?') | K::Esc => ui.help = false,
                        K::Char('q') => return Ok(0),
                        _ => (),
                    }
                    continue;
                }
                if ui.navigate(k.code, k.modifiers) {
                    continue;
                }
                if ui.editing {
                    match k.code {
                        K::Esc => {
                            ui.filter.clear();
                            ui.editing = false
                        }
                        K::Enter => ui.editing = false,
                        K::Backspace => {
                            ui.filter.pop();
                        }
                        K::Char(c) if ui.filter.len() < 100 => ui.filter.push(c),
                        _ => (),
                    }
                    continue;
                }
                match k.code {
                    K::Char('q') => return Ok(0),
                    K::Esc => {
                        if initial != 2 && ui.page == initial && !ui.detail {
                            return Ok(0);
                        }
                        if ui.detail {
                            ui.detail = false;
                            continue;
                        }
                        ui.page(2);
                        ui.filter.clear();
                        ui.scope = 0;
                        ui.notice.clear()
                    }
                    K::Char('f') if k.modifiers.contains(KeyModifiers::CONTROL) => ui.action('/'),
                    K::Char(c) => ui.action(c),

                    K::Up => ui.step(-1),
                    K::Down => ui.step(1),
                    K::PageDown => ui.step(ui.rect.height as isize),
                    K::PageUp => ui.step(-(ui.rect.height as isize)),
                    K::Home => ui.step(isize::MIN),
                    K::End => ui.step(isize::MAX),
                    K::Tab | K::BackTab if !ui.stream.is_empty() => ui.reading = !ui.reading,
                    K::Tab | K::F(6) => ui.action('f'),
                    K::Enter => ui.action('i'),
                    _ => (),
                }
            }
            Event::Mouse(m) => match m.kind {
                M::ScrollDown | M::ScrollUp => {
                    let rows = if m.kind == M::ScrollUp { -2 } else { 2 };
                    // Only the listeners scroll under the pointer; everywhere else the stream does.
                    if ui.stream.is_empty() || inside(ui.rect, m.column, m.row) {
                        let reading = std::mem::take(&mut ui.reading);
                        ui.step(rows);
                        ui.reading = reading;
                    } else {
                        ui.log.step(rows)
                    }
                }
                M::Down(MouseButton::Left) => {
                    let (x, y) = (m.column, m.row);
                    if ui.help {
                        ui.help = false
                    } else if ui.detail {
                        if let Some((_, c)) = ui.buttons.iter().find(|(r, _)| inside(*r, x, y)) {
                            ui.action(*c)
                        } else {
                            ui.detail = false
                        }
                    } else if inside(ui.stream, x, y) {
                        ui.reading = true
                    } else if inside(ui.sidebar, x, y) {
                        ui.action('s')
                    } else if let Some((_, id)) = ui.hits.iter().find(|(r, _)| inside(*r, x, y)) {
                        ui.selected = id.clone();
                        ui.action('i')
                    } else if inside(ui.help_hit, x, y) {
                        ui.action('?')
                    } else {
                        ui.action('f')
                    }
                }
                _ => dirty = false,
            },
            _ => (),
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
    fn showing(data: Value) -> Ui {
        let mut ui = Ui::new(LogView::new(100));
        ui.data = data;
        ui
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
        let mut ui = showing(json!({"stale": true,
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
            (K::F(3), (60, 27), None, "Local system", false),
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
