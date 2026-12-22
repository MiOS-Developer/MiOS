// AI-hint: Native workspace monitor. Accept only public inventory frames on stdin.
// The existing MiOS observer owns relay access. No messages are consumed here.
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
// Only read a local log selected by the launcher, never a path from relay frames.
#[derive(Default)]
struct Journal {
    path: Option<std::path::PathBuf>,
    identity: Option<(u64, u64)>,
    bytes: Vec<u8>,
    rows: Vec<String>,
    width: usize,
    top: Option<usize>,
    inventory: bool,
}
impl Journal {
    fn refresh(&mut self, width: usize) -> io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        let mut file = std::fs::File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("Expected regular build log"));
        }
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let id = (0, 0);
        if self.identity != Some(id) || meta.len() < self.bytes.len() as u64 {
            self.identity = Some(id);
            self.bytes.clear();
            self.rows.clear();
            self.top = None;
        }
        let old = self.bytes.len();
        if old as u64 == meta.len() && self.width == width {
            return Ok(());
        }
        file.seek(SeekFrom::Start(old as u64))?;
        file.take(1024 * 1024).read_to_end(&mut self.bytes)?;
        let start = if width != self.width || !self.bytes[..old].ends_with(b"\n") {
            self.rows.clear();
            self.width = width;
            0
        } else {
            old
        };
        for line in String::from_utf8_lossy(&self.bytes[start..]).lines() {
            let mut row = String::new();
            let mut used = 0;
            for ch in line.chars() {
                let c = if ch.is_control() { ' ' } else { ch };
                let mut buf = [0; 4];
                let w = Span::raw(&*c.encode_utf8(&mut buf)).width();
                if used + w > width && used > 0 {
                    self.rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                row.push(c);
                used += w;
            }
            self.rows.push(row);
        }
        Ok(())
    }
    fn step(&mut self, delta: isize, height: usize) {
        let end = self.rows.len().saturating_sub(height);
        let next = self
            .top
            .unwrap_or(end)
            .min(end)
            .saturating_add_signed(delta)
            .min(end);
        self.top = (next < end).then_some(next);
    }
    fn draw(&mut self, f: &mut Frame, v: &Value) -> Rect {
        let area = f.area();
        let error = self
            .refresh(usize::from(area.width.saturating_sub(2)).max(1))
            .err()
            .map(|e| e.to_string());
        let label = if self.top.is_some() { "Scroll" } else { "Tail" };
        let name = self
            .path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let title = format!("◈ Build Logs    {label}    {name}");
        let block = panel(&title, ink(v, "accent"), ink(v, "bg"));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let bottom = self.rows.len().saturating_sub(inner.height as usize);
        let top = self.top.unwrap_or(bottom).min(bottom);
        if let Some(error) = &error {
            f.render_widget(Paragraph::new(error.as_str()).fg(ink(v, "error")), inner);
        } else if self.rows.is_empty() {
            f.render_widget(
                Paragraph::new("Waiting for build output…").fg(ink(v, "subtle")),
                inner,
            );
        } else {
            let lines: Vec<_> = self
                .rows
                .iter()
                .skip(top)
                .take(inner.height as usize)
                .map(|line| {
                    let color = if line.contains("error:") || line.contains("FAILED") {
                        "error"
                    } else if line.contains(" STEP ") || line.contains("[native-build]") {
                        "accent"
                    } else if line.contains("warning:") {
                        "warning"
                    } else if line.contains("Finished ") {
                        "primary_surface"
                    } else {
                        "fg"
                    };
                    Line::from(line.as_str()).fg(ink(v, color))
                })
                .collect();
            f.render_widget(Paragraph::new(lines), inner);
        }
        inner
    }
}

#[derive(Default)]
struct Ui {
    journal: Journal,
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
    fn page(&mut self, page: u8) {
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
        self.page == 4 && self.journal.path.is_some() && !self.journal.inventory
    }
    fn step(&mut self, d: isize) {
        if self.showing_log() {
            self.journal.step(d, self.rect.height as usize);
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
        if self.page == 4 && c == 'b' {
            self.journal.inventory = !self.journal.inventory;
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
            'i' => {
                self.scroll = 0;
                self.detail = !self.detail;
                self.notice.clear()
            }
            '?' if !self.system => self.help = !self.help,
            _ => (),
        }
    }
    fn draw(&mut self, f: &mut Frame) {
        self.buttons.clear();
        self.hits.clear();
        self.help_hit = Rect::default();
        let a = f.area();
        if a.width < 4 || a.height < 2 {
            return;
        }
        if self.showing_log() {
            self.rect = self.journal.draw(f, &self.data);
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
                let width = r.width.saturating_sub(11) as usize;
                let m = (width * count as usize + 50) / 100;
                let line = Line::from(vec![
                    format!(" {label} ").fg(fg),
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
            let events = list("stream").join("\n");
            f.render_widget(
                Paragraph::new(events)
                    .wrap(Wrap { trim: true })
                    .fg(fg)
                    .block(panel("Live System Stream", hi, bg)),
                stream,
            );
        }
        if self.system {
            return;
        }
        let area = Rect::new(split, 0, a.width - split, a.height);
        let scope = [
            "Activity", "Workers", "Running", "Waiting", "Blocked", "Offline", "Sessions",
        ][self.scope];
        let title = if self.editing || !self.filter.is_empty() {
            format!("⌕ {}▏", self.filter)
        } else if self.page == 1 {
            "◈ Clients".into()
        } else if self.page == 4 {
            "◈ Builds".into()
        } else if self.page == 5 {
            "◈ Flash".into()
        } else if v["stale"] == true {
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
            if v["stale"] == true {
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
            let (icon, tone) = if v["stale"] == true {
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
            let state = if v["stale"] == true {
                "unknown"
            } else {
                s(row, "state")
            };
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
    let journal = std::env::var_os("MIOS_MONITOR_JOURNAL");
    show(
        rx,
        &start,
        journal.filter(|s| !s.is_empty()).map(Into::into),
    )
}
/// Draw frames until the operator leaves or the sender goes away. START is agents, system or build.
pub fn show(
    rx: mpsc::Receiver<Value>,
    start: &str,
    journal: Option<std::path::PathBuf>,
) -> io::Result<u8> {
    terminal::enable_raw_mode()?;
    let _restore = Restore;
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut ui = Ui::default();
    ui.journal.path = journal;
    let initial = match start {
        "system" => 3,
        "build" => 4,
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
                    K::Tab | K::F(6) => ui.action('f'),
                    K::Enter => ui.action('i'),
                    _ => (),
                }
            }
            Event::Mouse(m) => match m.kind {
                M::ScrollDown => ui.step(2),
                M::ScrollUp => ui.step(-2),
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
    #[test]
    fn journal_backfill_wrap_follow_and_rotate() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for i in 0..240 {
            writeln!(file, "line {i}").unwrap();
        }
        let mut log = Journal {
            path: Some(file.path().into()),
            ..Default::default()
        };
        log.refresh(39).unwrap();
        assert_eq!(log.rows.len(), 240);
        log.step(isize::MIN, 10);
        writeln!(file, "new tail").unwrap();
        log.refresh(39).unwrap();
        assert_eq!(log.top, Some(0));
        assert_eq!(log.rows[0], "line 0");
        log.step(isize::MAX, 10);
        assert_eq!(log.top, None);
        assert_eq!(log.rows.last().unwrap(), "new tail");
        log.refresh(4).unwrap();
        assert_eq!(log.rows.last().unwrap(), "tail");
        std::fs::write(file.path(), "reset\n").unwrap();
        log.refresh(39).unwrap();
        assert_eq!(log.rows, ["reset"]);
    }
    #[test]
    fn focus_requires_fresh_inventory_and_complete_launch_identity() {
        let valid = serde_json::json!({"pane":"%52","launch":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"});
        assert_eq!(verified_pane(&valid, false), Some("%52"));
        assert_eq!(verified_pane(&valid, true), None);
        for invalid in [
            serde_json::json!({"pane":"%52","launch":"short"}),
            serde_json::json!({"pane":"52","launch":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}),
            serde_json::json!({"pane":"%x","launch":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}),
        ] {
            assert_eq!(verified_pane(&invalid, false), None);
        }
    }
    #[test]
    fn shortcut_guide_exposes_named_actions_and_read_only_limit() {
        let mut ui = Ui {
            data: serde_json::json!({"colors":{"bg":"Black","fg":"White","accent":"Cyan"},"rows":[]}),
            help: true,
            ..Default::default()
        };
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(72, 16)).unwrap();
        term.draw(|f| ui.draw(f)).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        for label in [
            "Inspect selected agent",
            "Filter rows",
            "Focus selected",
            "pause, resume or reassign",
            "Operator holds remain",
            "head IPC",
        ] {
            assert!(
                text.contains(label),
                "missing accessible help label: {label}"
            );
        }
    }
    #[test]
    fn list_footer_names_mouse_discoverable_shortcuts() {
        let mut ui = Ui {
            data: serde_json::json!({"rows":[{"id":"w1","name":"Worker","state":"running","kind":"Worker"}]}),
            ..Default::default()
        };
        ui.page(2);
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(72, 8)).unwrap();
        term.draw(|f| ui.draw(f)).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("? Help"));
        assert!(text.contains("Enter Inspect"));
        assert!(ui.help_hit.height == 1);
    }
    #[test]
    fn filter_and_inspect_actions_keep_the_selected_agent_identity() {
        let mut ui = Ui {
            data: serde_json::json!({"rows":[
                {"id":"worker-a","name":"Build worker","state":"running","kind":"Worker"},
                {"id":"worker-b","name":"Review worker","state":"waiting","kind":"Worker"}
            ]}),
            ..Default::default()
        };
        ui.page(2);
        ui.selected = "worker-a".into();
        ui.action('/');
        for c in "review".chars() {
            ui.filter.push(c);
        }
        ui.editing = false;
        assert_eq!(
            ui.rows().iter().map(|r| s(r, "id")).collect::<Vec<_>>(),
            ["worker-b"]
        );
        ui.selected = "worker-b".into();
        ui.action('i');
        assert!(ui.detail);
        assert_eq!(ui.selected, "worker-b");
    }
    #[test]
    fn build_view_renders_the_journal_and_returns_from_system() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "real compiler output").unwrap();
        let mut ui = Ui::default();
        ui.journal.path = Some(file.path().into());
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(39, 12)).unwrap();
        for key in [4, 3, 4] {
            ui.navigate(K::F(key), KeyModifiers::NONE);
            term.draw(|f| ui.draw(f)).unwrap();
            let text: String = term
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert_eq!(text.contains("real compiler output"), key == 4);
            assert_eq!(text.contains("Build Logs"), key == 4);
        }
        ui.action('b');
        assert!(!ui.showing_log());
        ui.action('b');
        assert!(ui.showing_log());
    }
    #[test]
    fn navigation_stays_native() {
        let mut ui = Ui::default();
        for i in 1..=5 {
            assert!(ui.navigate(K::F(i), KeyModifiers::NONE));
            assert_eq!(ui.page, i);
        }
        assert!(ui.navigate(K::Right, KeyModifiers::CONTROL));
        assert_eq!(ui.page, 1);
        assert!(ui.navigate(K::Left, KeyModifiers::CONTROL));
        assert_eq!(ui.page, 5);
        assert!(ui.navigate(K::F(6), KeyModifiers::NONE));
        assert_eq!((ui.page, ui.scope), (2, 1));
    }
    #[test]
    fn phone_panels_have_content_and_distinct_rows() {
        for (w, h) in [(59, 56), (38, 36), (40, 28)] {
            let mut ui = Ui {
                data: serde_json::json!({"listeners":["listener-a","listener-b","listener-c","listener-d","listener-e","listener-f"],"identity":"user@node","git":"Branch: live","stream":["sample-log"],"history":[70]}),
                ..Default::default()
            };
            ui.page(3);
            let mut t = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            t.draw(|f| ui.draw(f)).unwrap();
            let rows: Vec<String> = t
                .backend()
                .buffer()
                .content()
                .chunks(w as usize)
                .map(|row| row.iter().map(|c| c.symbol()).collect())
                .collect();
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
                assert!(idx > after);
                after = idx;
            }
            ui.step(isize::MAX);
            assert_eq!(
                ui.scroll as usize,
                6usize.saturating_sub(ui.rect.height as usize)
            );
        }
    }

    #[test]
    fn responsive() {
        let mut ui = Ui {
            data: serde_json::json!({"rows":[{"id":"one","name":"Build","state":"running","kind":"Worker"},{"id":"two","name":"Check","state":"waiting"}]}),
            ..Default::default()
        };
        for (w, h) in [(169, 13), (118, 11), (38, 5), (2, 1), (200, 40)] {
            let mut t = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            for mode in 0..3 {
                ui.detail = mode == 1;
                ui.system = mode == 2;
                t.draw(|f| ui.draw(f)).unwrap();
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
