// AI-hint: The agent inventory: rows, scopes, sources, coverage and receipts of the agents view and the desktop panel.
// AI-related: tools/native/mios-mon/src/feed.rs, tools/native/mios-mon/src/topbar.rs, tools/native/mios-mon/src/panel.rs, usr/share/mios/mios.toml
//! Agents, sessions and subagents of every observed source. The host calls `update` with each frame, `draw` for its
//! area and `draw_details` last, and passes on keys and mouse events; `Act` says what is left for it to do.
use crate::{
    feed::{clean, epoch, first, is_stale, rows, text, truthy},
    theme::{clear, clip, width, GlyphMode},
    topbar::{self, ink},
};
use crossterm::event::{
    KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind as M,
};
use ratatui::{
    prelude::*,
    widgets::{Block, Paragraph, Wrap},
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// What is left to do after an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Not for this view.
    Ignored,
    Done,
    /// F7: collect again now, see `Wish::now`.
    Refresh,
    /// A tap on a line of text; in a compact layout it leads to the next view.
    Tap,
}

const SCOPES: [&str; 4] = ["All", "Agents", "Sessions", "Subagents"];
const HINT: &str = "Search name, ID, source or parent";

#[derive(Debug)]
struct Row {
    key: String,
    name: String,
    state: String,
    kind: &'static str,
    turn: String,
    /// An interactive program was seen using the relay.
    observed: bool,
    /// What became of the parent's last mail: queued, received or unknown.
    mail: &'static str,
    detail: String,
    /// The indexes in SCOPES that show it, besides All.
    scopes: Vec<usize>,
}
/// The state of the last message ROW's parent sent it; empty for what is no agent.
fn parent_mail(inventory: &Value, row: &Value) -> &'static str {
    let Some(agent) = row["agent_id"].as_str() else {
        return "";
    };
    let parent = row["parent_agent_id"].as_str().filter(|p| !p.is_empty());
    if parent.is_none() || row["online"] != true || is_stale(row) || is_stale(inventory) {
        return "unknown";
    }
    let state = |m: &Value| match m["status"].as_str()? {
        "queued" => Some("queued"),
        "received" => Some("received"),
        _ => None,
    };
    let sent = rows(&inventory["messages"]).filter_map(|m| {
        let named = m["message_id"].as_str().is_some_and(|id| !id.is_empty());
        let ours = named && m["to"] == agent && m["from"].as_str() == parent;
        ours.then_some((m["created"].as_i64()?, state(m)?))
    });
    let mut sent: Vec<_> = sent.collect();
    sent.sort();
    match sent[..] {
        [.., (before, _), (last, _)] if before == last => "unknown",
        [.., (_, state)] => state,
        [] => "unknown",
    }
}
/// Every row of a frame's inventory: online first, offline last, then by name.
fn collect(frame: &Value) -> Vec<Row> {
    let inventory = &frame["inventory"];
    let all_stale = truthy(&frame["stale"]) || is_stale(inventory);
    let mut found: HashMap<String, Row> = HashMap::new();
    for (list, scope) in [
        ("agents", 1),
        ("sessions", 2),
        ("panes", 2),
        ("subagents", 3),
        ("sources", 0),
    ] {
        for row in rows(&inventory[list]) {
            let get = |keys: &[&str]| first(row, keys);
            let source = get(&["source"]).unwrap_or("local".into());
            let is_source = list == "sources";
            let (agent, pane) = (get(&["agent_id"]), get(&["pane"]));
            let place = || {
                let socket = get(&["socket"]).unwrap_or_default();
                socket + pane.as_deref().unwrap_or("")
            };
            let identity = get(&["agent_id", "session_id"]);
            let identity = identity
                .or_else(|| is_source.then(|| source.clone()))
                .unwrap_or_else(place);
            let group = match (&agent, &pane) {
                (Some(_), _) => "agents",
                (_, Some(_)) => "pane",
                _ => "session",
            };
            let key = format!("{source}:{group}:{identity}");
            let mut name = if is_source {
                format!("Source {source}")
            } else {
                get(&["label", "session_name", "agent_kind", "command"]).unwrap_or(identity.clone())
            };
            if let Some(pane) = &pane {
                let role = get(&["role"]).unwrap_or("Pane".into());
                name = format!("{role} {pane} {name}");
            }
            let state = if is_source {
                let state = get(&["state"]).unwrap_or("unknown".into()).to_lowercase();
                let mut letters = state.chars();
                let initial = letters.next().into_iter().flat_map(char::to_uppercase);
                initial.chain(letters).collect()
            } else if all_stale || is_stale(row) {
                "Unknown".into()
            } else {
                match agent {
                    Some(_) if truthy(&row["online"]) => "Online",
                    Some(_) => "Offline",
                    None if truthy(&row["dead"]) => "Exited",
                    None if row["command"] == "sleep" => "Empty",
                    None => "Detected",
                }
                .to_owned()
            };
            let child = scope == 3 || truthy(&row["parent_agent_id"]);
            let kind = match group {
                _ if is_source => "Source",
                "agents" if row["kind"] == "agy" => "AGY",
                _ if child => "Subagent",
                "agents" => "Agent",
                "pane" => "Pane",
                _ => "Session",
            };
            let parent = get(&["parent_agent_id", "parent_pane", "parent_pid"]);
            let evidence = get(&["evidence"]).unwrap_or_else(|| {
                let kind = agent.as_ref().map_or("detected", |_| "registration");
                kind.into()
            });
            let mut detail = format!(
                "{identity} · source: {source} · parent: {} · Q:{} · {evidence}",
                parent.unwrap_or("unknown".into()),
                get(&["pending"]).unwrap_or("0".into())
            );
            let mail = match parent_mail(inventory, row) {
                "" => "",
                _ if all_stale => "unknown",
                mail => mail,
            };
            if !mail.is_empty() {
                detail += &format!(" · Parent mail: {mail}");
            }
            let (mut turn, mut observed) = (String::new(), false);
            let label = agent.as_ref().map(|id| &inventory["labels"][id]);
            if let Some(label) = label.filter(|l| l.is_object() && state == "Online") {
                turn = text(&label["state"]);
                if turn == "running"
                    && topbar::tally(&json!({ "agents": [row] }), false).running == 0
                {
                    turn.clear();
                }
                let status = first(label, &["mcp_status"]);
                observed = status.is_some();
                let registration = std::mem::replace(&mut name, text(&label["name"]));
                detail += &format!(" · registration: {registration}");
                if !turn.is_empty() {
                    detail += &format!(" · turn: {turn}");
                } else if let Some(status) = status {
                    detail += &format!(" · {status}");
                }
                if let Some(mail) = first(label, &["peer_mail"]) {
                    detail = format!("{mail} · {detail}");
                }
            }
            let mut scopes = vec![scope];
            if child {
                scopes.push(3);
            }
            scopes.extend(found.get(&key).into_iter().flat_map(|old| &old.scopes));
            let row = Row {
                key: key.clone(),
                name,
                state: clean(&state, 100),
                kind,
                turn,
                observed,
                mail,
                detail,
                scopes,
            };
            found.insert(key, row);
        }
    }
    let mut found: Vec<Row> = found.into_values().collect();
    found.sort_by_cached_key(|r| {
        (
            r.state != "Online",
            r.state == "Offline",
            r.name.to_lowercase(),
            r.key.clone(),
        )
    });
    found
}

/// A window over the whole screen with one text; it takes every key and mouse event while it is open.
#[derive(Default)]
pub struct Details {
    text: String,
    top: usize,
    page: usize,
    close: Rect,
}
impl Details {
    /// PARTS joined by " · ", each on a line of its own.
    pub fn new(parts: &str) -> Self {
        Details {
            text: clean(parts, 4000).replace(" · ", "\n"),
            page: 1,
            ..Default::default()
        }
    }
    /// False when the key closes the window.
    pub fn key(&mut self, code: K) -> bool {
        match code {
            K::Esc => return false,
            K::Up => self.top = self.top.saturating_sub(1),
            K::Down => self.top = self.top.saturating_add(1),
            K::PageUp => self.top = self.top.saturating_sub(self.page),
            K::PageDown => self.top = self.top.saturating_add(self.page),
            K::Home => self.top = 0,
            K::End => self.top = usize::MAX,
            _ => (),
        }
        true
    }
    /// False when the click closes the window.
    pub fn mouse(&mut self, mouse: MouseEvent) -> bool {
        self.top = self.top.saturating_add_signed(wheel(mouse.kind));
        let at = Position::new(mouse.column, mouse.row);
        !(mouse.kind == M::Down(MouseButton::Left) && self.close.contains(at))
    }
    /// In the colours of FRAME.
    pub fn draw(&mut self, f: &mut Frame, frame: &Value) {
        let color = |role| ink(frame, role);
        let (accent, colors) = (
            color("accent"),
            Style::new().bg(color("bg")).fg(color("fg")),
        );
        let screen = f.area();
        let window = screen.centered(Constraint::Percentage(90), Constraint::Percentage(80));
        let frame = Block::bordered().border_style(accent).style(colors);
        let inner = frame.inner(window);
        clear(f, window);
        f.render_widget(frame, window);
        let [body, bottom] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
        let body = body.inner(Margin::new(1, 1));
        let mut lines: Vec<String> = Vec::new();
        for text in self.text.lines() {
            let mut line = String::new();
            for c in text.chars() {
                line.push(c);
                if width(&line) > usize::from(body.width) && line.chars().count() > 1 {
                    line.pop();
                    lines.push(std::mem::replace(&mut line, c.into()));
                }
            }
            lines.push(line);
        }
        self.page = usize::from(body.height).max(1);
        self.top = self.top.min(lines.len().saturating_sub(self.page));
        let lines = lines.into_iter().skip(self.top).take(self.page);
        f.render_widget(
            Paragraph::new(lines.map(Line::from).collect::<Vec<_>>()),
            body,
        );
        self.close = Rect {
            width: bottom.width.min(16),
            ..bottom
        };
        let button = Line::from("Close (Esc)").centered();
        f.render_widget(button.style(colors.bg(accent)), self.close);
    }
}
/// The rows a turn of the mouse wheel scrolls.
pub fn wheel(kind: M) -> isize {
    match kind {
        M::ScrollUp => -3,
        M::ScrollDown => 3,
        _ => 0,
    }
}
/// The place among the new rows of the row that was at AT of the OLD ones; one that is gone hands over to the next
/// old one that is left, else to the one before.
pub fn heir(old: &[String], places: &HashMap<&str, usize>, at: usize) -> usize {
    let (before, after) = old.split_at(at.min(old.len()));
    let mut keys = after.iter().chain(before.iter().rev());
    let found = keys.find_map(|key| places.get(&**key));
    found.copied().unwrap_or(0)
}
/// The scrollbar in the last column of TABLE, which shows the rows from TOP on of ROWS.
pub fn scrollbar(f: &mut Frame, table: Rect, rows: usize, top: usize, color: Color) {
    let height = usize::from(table.height);
    if rows > height && !table.is_empty() {
        let thumb = ((height * height / rows) as u16).max(1);
        let y = usize::from(table.height - thumb) * top / (rows - height);
        let bar = Rect::new(table.right() - 1, table.y + y as u16, 1, thumb);
        f.render_widget(Block::new().bg(color), bar);
    }
}
/// The view of the agents. It keeps the selected and the first visible row by their keys while rows come and go.
pub struct Inventory {
    glyphs: GlyphMode,
    /// The desktop panel hides lines that a short pane has no room for.
    panel: bool,
    data: Value,
    all: Vec<Row>,
    /// The indexes in `all` that scope and search let through.
    shown: Vec<usize>,
    scope: usize,
    query: String,
    searching: bool,
    selected: usize,
    top: usize,
    details: Option<Details>,
    /// Where the last `draw` put things.
    area: Rect,
    table: Rect,
    scopes: Rect,
    search: Rect,
    lines: Vec<Rect>,
}
impl Inventory {
    pub fn new(glyphs: GlyphMode, panel: bool) -> Self {
        Inventory {
            glyphs,
            panel,
            data: Value::Null,
            all: Vec::new(),
            shown: Vec::new(),
            scope: 0,
            query: String::new(),
            searching: false,
            selected: 0,
            top: 0,
            details: None,
            area: Rect::ZERO,
            table: Rect::ZERO,
            scopes: Rect::ZERO,
            search: Rect::ZERO,
            lines: Vec::new(),
        }
    }
    /// Take a frame of the feed. A frame without an inventory only says that the relay cannot be reached.
    pub fn update(&mut self, frame: &Value) {
        let keys = self.keys();
        let last = self.data["inventory"].take();
        self.data = frame.clone();
        if self.data["inventory"].is_null() {
            self.data["inventory"] = last;
        }
        self.all = collect(&self.data);
        self.show(&keys);
    }
    /// No frame came yet, at most the colours to wait in.
    fn waiting(&self) -> bool {
        let mut parts = self.data.as_object().into_iter().flatten();
        !parts.any(|(key, value)| key != "colors" && !value.is_null())
    }
    /// The search field takes letters and digits.
    pub fn typing(&self) -> bool {
        self.searching && self.details.is_none()
    }
    /// The details window is open and takes every key.
    pub fn is_open(&self) -> bool {
        self.details.is_some()
    }
    fn keys(&self) -> Vec<String> {
        let key = |i: &usize| self.all[*i].key.clone();
        self.shown.iter().map(key).collect()
    }
    /// Apply scope and search to the rows and keep the place among the OLD ones.
    fn show(&mut self, old: &[String]) {
        let query = self.query.trim().to_lowercase();
        let wanted = |row: &Row| {
            (self.scope == 0 || row.scopes.contains(&self.scope))
                && format!("{} {}", row.name, row.detail)
                    .to_lowercase()
                    .contains(&query)
        };
        self.shown = (0..self.all.len())
            .filter(|i| wanted(&self.all[*i]))
            .collect();
        let places = self.shown.iter().enumerate();
        let places: HashMap<&str, usize> = places.map(|(at, i)| (&*self.all[*i].key, at)).collect();
        self.selected = heir(old, &places, self.selected);
        self.top = heir(old, &places, self.top);
    }
    fn set_scope(&mut self, scope: usize) {
        let keys = self.keys();
        self.scope = scope;
        self.searching = false;
        self.show(&keys);
    }
    fn set_query(&mut self, query: String) {
        let keys = self.keys();
        self.query = query;
        self.show(&keys);
    }
    fn scroll(&mut self, rows: isize) {
        let end = self.shown.len().saturating_sub(self.table.height.into());
        self.top = self.top.saturating_add_signed(rows).min(end);
    }
    /// Select the row at TO and bring it into view.
    fn select(&mut self, to: usize) {
        self.selected = to.min(self.shown.len().saturating_sub(1));
        let page = usize::from(self.table.height).max(1);
        self.top = self
            .top
            .clamp((self.selected + 1).saturating_sub(page), self.selected);
    }
    fn inspect(&mut self) {
        if let Some(i) = self.shown.get(self.selected) {
            let row = &self.all[*i];
            let text = [&*row.name, &row.state, row.kind, &row.detail].join(" · ");
            self.details = Some(Details::new(&text));
        }
    }
    /// Closes the details window and leaves the search field, as another view would.
    pub fn rest(&mut self) {
        self.details = None;
        self.searching = false;
    }

    pub fn key(&mut self, key: KeyEvent) -> Act {
        if key.kind == KeyEventKind::Release {
            return Act::Ignored;
        }
        if let Some(details) = &mut self.details {
            if !details.key(key.code) {
                self.details = None;
            }
            return Act::Done;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = isize::try_from(self.table.height).unwrap_or(1).max(1);
        match key.code {
            K::F(6) => self.set_scope((self.scope + 1) % SCOPES.len()),
            K::F(7) => return Act::Refresh,
            K::Char('f') if ctrl => self.searching = true,
            K::Char('u') if ctrl && self.searching => self.set_query(String::new()),
            K::Char(c) if !ctrl && self.searching => self.paste(&c.to_string()),
            K::Backspace if self.searching => {
                let mut query = self.query.clone();
                query.pop();
                self.set_query(query);
            }
            K::Enter if self.searching => self.searching = false,
            _ if self.searching => return Act::Ignored,
            K::Char('?') => self.searching = true,
            K::Up => self.select(self.selected.saturating_sub(1)),
            K::Down => self.select(self.selected + 1),
            K::PageUp | K::PageDown => {
                let page = if key.code == K::PageUp { -page } else { page };
                self.scroll(page);
                self.select(self.selected.saturating_add_signed(page));
            }
            K::Home => self.select(0),
            K::End => self.select(usize::MAX),
            K::Enter => self.inspect(),
            _ => return Act::Ignored,
        }
        Act::Done
    }
    /// Text for the search field.
    pub fn paste(&mut self, text: &str) {
        if self.typing() {
            let line = text.lines().next().unwrap_or("");
            self.set_query(clean(&format!("{}{line}", self.query), 200));
        }
    }
    pub fn mouse(&mut self, mouse: MouseEvent) -> Act {
        let at = Position::new(mouse.column, mouse.row);
        let press = mouse.kind == M::Down(MouseButton::Left);
        if let Some(details) = &mut self.details {
            if !details.mouse(mouse) {
                self.details = None;
            }
            return Act::Done;
        }
        if !self.area.contains(at) {
            return Act::Ignored;
        }
        self.scroll(wheel(mouse.kind));
        self.searching &= !press;
        let bar = self.table.width > 0 && at.x + 1 == self.table.right();
        let (row, height) = (at.y.saturating_sub(self.table.y), self.table.height);
        if self.table.contains(at) && (press || mouse.kind == M::Drag(MouseButton::Left)) {
            let to = self.top + usize::from(row);
            if bar {
                let to = self.shown.len() * usize::from(row) / usize::from(height);
                self.scroll(to as isize - self.top as isize);
            } else if press && to < self.shown.len() {
                self.selected = to;
                self.inspect();
            }
        } else if press && self.scopes.contains(at) {
            // The last scope that starts at or before this column.
            let end = usize::from(at.x + 1 - self.scopes.x) * SCOPES.len();
            self.set_scope((end - 1) / usize::from(self.scopes.width));
        } else if press && self.search.contains(at) {
            self.searching = true;
        } else if press && self.lines.iter().any(|line| line.contains(at)) {
            return Act::Tap;
        }
        Act::Done
    }

    /// FOCUSED: the keyboard is with this view.
    pub fn draw(&mut self, f: &mut Frame, area: Rect, focused: bool) {
        self.area = area;
        (self.table, self.scopes, self.search) = (Rect::ZERO, Rect::ZERO, Rect::ZERO);
        self.lines.clear();
        let color = |role| ink(&self.data, role);
        let marked = Style::new().bg(color("accent")).fg(color("fg"));
        f.render_widget(Block::new().bg(color("bg")).fg(color("fg")), area);
        let inner = area.inner(Margin::new(1, 0));
        let columns = usize::from(inner.width);
        let (h, narrow) = (area.height, columns < 40);
        // The rows each line needs before it shows, in the panel and elsewhere.
        let room = |panel: u16, else_: u16| u16::from(h >= if self.panel { panel } else { else_ });
        let search = room(4, 0).max(self.searching.into());
        let heights = [
            room(8, 0),
            room(10, 0),
            room(3, 0),
            search,
            if narrow { 0 } else { room(5, 0) },
            0,
            2 * room(14, 8),
            room(16, 12),
            room(6, 0),
        ];
        let table = h.saturating_sub(heights.iter().sum()).max(1);
        let mut y = inner.y;
        let [relay, counts, scopes, search, header, table, detail, receipt, coverage] =
            std::array::from_fn(|i| {
                let wanted = if i == 5 { table } else { heights[i] };
                let height = wanted.min(inner.bottom() - y);
                y += height;
                Rect::new(inner.x, y - height, inner.width, height)
            });

        let inventory = &self.data["inventory"];
        let count = |key: &str| rows(&inventory[key]).count();
        let queued = rows(&inventory["messages"]).filter(|m| m["status"] == "queued");
        let queued = queued.count();
        let ellipsis = self.glyphs.glyphs().ellipsis;
        let (mut top_bar, mut sums, mut receipts, mut covered) = (
            Line::from("Relay: loading"),
            "Sessions and subagents: loading".to_owned(),
            "Receipts: read does not mean done".to_owned(),
            String::new(),
        );
        let waiting = self.waiting();
        if !waiting {
            top_bar = topbar::line(&self.data, columns, epoch(), self.glyphs);
            let [a, b, c] = ["sessions", "subagents", "panes"].map(count);
            sums = format!("Sessions: {a} · Subagents: {b} · Panes: {c}");
            let mail = format!(" · {queued} mail queued");
            // Waiting mail matters more than the long words.
            if width(&sums) + usize::from(queued > 0) * width(&mail) > columns {
                sums = format!("S {a} · Sub {b} · P {c}");
            }
            for extra in [mail, " · F7 refresh".into()] {
                if width(&sums) + width(&extra) <= columns {
                    sums += &extra;
                }
            }
            sums = clip(&sums, columns, ellipsis);
            receipts = "Per-agent mail: Q queued / R received / ? unknown".to_owned();
            let missing = rows(&inventory["sources"])
                .filter(|s| {
                    let state = s["state"].as_str().unwrap_or("");
                    !matches!(state, "ready" | "missing" | "unsupported")
                })
                .count();
            let errors = inventory["errors"].as_u64().unwrap_or(0);
            covered = if truthy(&self.data["stale"]) && !is_stale(inventory) {
                "Relay unavailable · last snapshot; presence unknown".into()
            } else if missing > 0 || errors > 0 {
                format!(
                    "Coverage partial · {missing} pending/unavailable sources · {errors} errors"
                )
            } else {
                format!("Sources: {} · F6 scope · Ctrl+F search", count("sources"))
            };
        }
        for (line, area) in [
            (top_bar, relay),
            (sums.into(), counts),
            (Line::from(receipts).fg(color("muted")), receipt),
            (Line::from(covered).fg(color("warning")), coverage),
        ] {
            f.render_widget(line, area);
        }

        let cell = |i: usize| scopes.x + (usize::from(scopes.width) * i / SCOPES.len()) as u16;
        for (i, name) in SCOPES.into_iter().enumerate() {
            let area = Rect::new(cell(i), scopes.y, cell(i + 1) - cell(i), scopes.height);
            let style = if i == self.scope {
                marked
            } else {
                Style::new()
            };
            let name = clip(name, area.width.into(), "");
            f.render_widget(Line::from(name).centered().style(style), area);
        }
        let mut field = if self.query.is_empty() {
            Line::from(HINT).fg(color("muted"))
        } else {
            // The end of a long text, where the typing goes on.
            let mut tail = self.query.chars();
            while width(tail.as_str()) >= columns.max(1) {
                tail.next();
            }
            tail.as_str().to_owned().into()
        };
        if self.searching {
            field = field.underlined();
        }
        f.render_widget(field, search);
        if focused && self.typing() && search.height > 0 {
            let used = width(&self.query).min(columns.saturating_sub(1)) as u16;
            let at = Position::new(search.x + used, search.y);
            if let Some(cell) = f.buffer_mut().cell_mut(at) {
                cell.modifier |= Modifier::REVERSED;
            }
        }

        // One column stays free for the scrollbar.
        let room = columns.saturating_sub(1).max(1);
        let first = if narrow {
            room.saturating_sub(6).max(1)
        } else {
            room.saturating_sub(22).max(8)
        };
        let columns_of = |name: &str, state: &str, kind: &str| {
            let fit = |text: &str, n: usize| {
                let text = clip(text, n, "");
                let gap = " ".repeat(n - width(&text));
                text + &gap
            };
            format!(
                " {}  {}  {} ",
                fit(name, first),
                fit(state, 8),
                fit(kind, 8)
            )
        };
        let wide = Rect {
            width: inner.width.saturating_sub(1),
            ..header
        };
        let titles = columns_of("Agent / session", "State", "Type");
        f.render_widget(Line::from(titles).bold().style(marked), wide);

        let height = usize::from(table.height);
        self.table = table;
        self.top = self.top.min(self.shown.len().saturating_sub(height));
        let cursor = if focused && !self.searching {
            marked.bold().reversed()
        } else {
            marked
        };
        for (y, at) in (self.top..self.shown.len()).take(height).enumerate() {
            let row = &self.all[self.shown[at]];
            let name = clean(&row.name, 100);
            let line = if narrow {
                let (mark, role) = match &*row.state {
                    "Online" | "Ready" => ("●", "success"),
                    "Offline" => ("○", "muted"),
                    "Detected" => ("◆", "subtle"),
                    "Exited" => ("×", "error"),
                    "Empty" => ("◇", "muted"),
                    _ => ("?", "warning"),
                };
                let turn = match &*row.turn {
                    "" if row.observed => "M",
                    "" => " ",
                    "running" => "▶",
                    "waiting" => "Ⅱ",
                    "failed" => "×",
                    "completed" => "✓",
                    "blocked" => "!",
                    "paused" => "⊘",
                    "resuming" => "↻",
                    "interrupted" => "↯",
                    _ => "?",
                };
                let mail = match row.mail {
                    _ if row.state != "Online" => " ",
                    "queued" => "Q",
                    "received" => "R",
                    "unknown" => "?",
                    _ => " ",
                };
                let kind = match row.kind {
                    "AGY" => "AGY",
                    "Agent" => "◉",
                    "Subagent" => "↳",
                    "Pane" => "▣",
                    "Session" => "▤",
                    _ => "◎",
                };
                let name = clip(&name, first, ellipsis);
                let gap = " ".repeat(first.saturating_sub(width(&name)));
                Line::from(vec![
                    name.fg(color(role)),
                    format!("{gap}{mark}{turn}{mail}{kind}").into(),
                ])
            } else {
                columns_of(&name, &row.state, row.kind).into()
            };
            let area = Rect::new(wide.x, table.y + y as u16, wide.width, 1);
            f.render_widget(line, area);
            if at == self.selected {
                f.buffer_mut().set_style(area, cursor);
            }
        }
        scrollbar(f, table, self.shown.len(), self.top, color("accent"));

        let selected = self.shown.get(self.selected).map(|i| &self.all[*i].detail);
        let text = match selected {
            _ if waiting => {
                "Click row / Enter details · Arrows / PgUp / PgDn / Home / End · F6 scope".into()
            }
            Some(text) => clean(text, 1000),
            None => "No matching rows · F6 scope · Ctrl+F search".into(),
        };
        let text = Paragraph::new(text).wrap(Wrap { trim: true });
        f.render_widget(text.fg(color("muted")), detail);
        (self.scopes, self.search) = (scopes, search);
        self.lines = vec![relay, counts, receipt, coverage];
    }
    /// The window with everything about one row, as it was when it opened.
    pub fn draw_details(&mut self, f: &mut Frame) {
        if let Some(details) = &mut self.details {
            details.draw(f, &self.data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn draw(view: &mut Inventory, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            view.draw(f, f.area(), true);
            view.draw_details(f)
        })
        .unwrap();
        let buffer = term.backend().buffer();
        let lines = buffer.content().chunks(w.into());
        lines
            .map(|l| {
                l.iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }
    fn agent(id: &str, label: &str) -> Value {
        json!({"agent_id": id, "label": label, "online": true})
    }
    fn many(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| agent(&format!("id-{i:03}"), &format!("Row {i:03}")))
            .collect()
    }
    fn view(panel: bool, inventory: Value) -> Inventory {
        let mut view = Inventory::new(GlyphMode::Unicode, panel);
        view.update(&json!({ "inventory": inventory }));
        view
    }
    fn press(view: &mut Inventory, code: K, times: usize) {
        for _ in 0..times {
            assert_eq!(view.key(code.into()), Act::Done, "{code}");
        }
    }
    fn typed(view: &mut Inventory, text: &str) {
        view.key(KeyEvent::new(K::Char('f'), KeyModifiers::CONTROL));
        view.key(KeyEvent::new(K::Char('u'), KeyModifiers::CONTROL));
        text.chars().for_each(|c| press(view, K::Char(c), 1));
    }
    fn mouse(view: &mut Inventory, kind: M, column: u16, row: u16) -> Act {
        let modifiers = KeyModifiers::NONE;
        view.mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        })
    }
    const CLICK: M = M::Down(MouseButton::Left);
    /// The first row in view and the selected key.
    fn place(view: &mut Inventory) -> (String, String) {
        draw(view, 80, 24);
        let key = |at: usize| view.all[view.shown[at]].key.replace("local:agents:", "");
        (key(view.top), key(view.selected))
    }

    #[test]
    fn rows_states_and_texts_at_every_size() {
        let inventory = json!({
            "agents": [{"agent_id": "one", "label": "Agent with a very long label", "online": true, "pending": 3, "source": "relay-a"},
                {"agent_id": "off", "label": "Zeta off", "parent_agent_id": "one"},
                {"agent_id": "old", "session_name": "Stale", "online": true, "stale": true},
                {"agent_id": "off", "label": "Again off", "online": false, "source": "far"}],
            "sessions": [{"session_id": "/s:$1", "session_name": "main", "socket": "/s", "evidence": "tmux"}],
            "panes": [{"socket": "/s", "pane": "%1", "role": "W1", "command": "sleep"},
                {"socket": "/s", "pane": "%2", "command": "sh", "dead": true},
                {"socket": "/s", "pane": "%3", "agent_kind": "cli", "parent_pid": 44}],
            "subagents": [{"socket": "/s", "pane": "%1", "role": "W1", "command": "sleep", "evidence": "tmux slot"},
                {"agent_id": "child", "label": "[red]Kid\u{1b}\u{202e} x", "online": true, "parent_agent_id": "one"}],
            "messages": [{"status": "queued"}, {"status": "received"}, {"status": "received"}],
            "sources": [{"source": "relay-a", "state": "ready"}, {"source": "far", "state": "unavailable"}], "errors": 1});
        let mut wide = view(false, inventory.clone());
        let lines = draw(&mut wide, 80, 25);
        // As the Python view drew them, but for the two columns it left empty.
        let rows = [
            "Agent / session|State|Type",
            "[red]Kid x|Online|Subagent",
            "Agent with a very long label|Online|Agent",
            "main|Detected|Session",
            "Pane %2 sh|Exited|Pane",
            "Pane %3 cli|Detected|Pane",
            "Source far|Unavaila|Source",
            "Source relay-a|Ready|Source",
            "Stale|Unknown|Agent",
            "W1 %1 sleep|Empty|Subagent",
            "Again off|Offline|Agent",
            "Zeta off|Offline|Subagent",
        ];
        for (line, row) in lines[4..].iter().zip(rows) {
            let cells: Vec<&str> = line
                .split("  ")
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect();
            assert_eq!(cells.join("|"), row);
        }
        for (line, text) in [
            (
                1,
                "Sessions: 1 · Subagents: 2 · Panes: 3 · 1 mail queued · F7 refresh",
            ),
            (3, HINT),
            (
                21,
                "child · source: local · parent: one · Q:0 · registration · Parent mail:",
            ),
            (23, "Per-agent mail: Q queued / R received / ? unknown"),
            (
                24,
                "Coverage partial · 1 pending/unavailable sources · 1 errors",
            ),
        ] {
            assert_eq!(lines[line].trim(), text);
        }
        let narrow = draw(&mut wide, 30, 18).join("\n");
        for part in ["Kid x", "lo…● ?◉", "main", "◆  ▤", "×  ▣", "?  ◎", "● ?↳"]
        {
            assert!(narrow.contains(part), "{part}: {narrow}");
        }
        assert!(!narrow.contains("Online"), "{narrow}");
        for (columns, sums) in [
            (40, "S 1 · Sub 2 · P 3 · 1 mail queued"),
            (24, "S 1 · Sub 2 · P 3"),
        ] {
            assert_eq!(draw(&mut wide, columns, 18)[1].trim(), sums);
        }

        // Which lines a short view shows: counts, scopes, search, header, rows, detail, receipts, coverage.
        for (panel, h, shown) in [
            (true, 2, "    r   "),
            (true, 3, " s  r   "),
            (true, 4, " s? r   "),
            (true, 6, " s?hr  c"),
            (true, 10, "ns?hr  c"),
            (true, 16, "ns?hrd#c"),
            (false, 8, "ns?hrd c"),
            (false, 12, "ns?hrd#c"),
        ] {
            let mut view = view(panel, inventory.clone());
            let text = draw(&mut view, 80, h).join("\n");
            for (mark, part) in "ns?hrd#c".chars().zip([
                "Sessions: 1",
                "Agents  ",
                "Search name",
                "Agent / session",
                "Kid x",
                "child · source",
                "Per-agent mail",
                "Coverage",
            ]) {
                // Seven other lines leave no room for the last one in 8 rows.
                let cut = !panel && h == 8 && mark == 'c';
                assert_eq!(
                    text.contains(part),
                    shown.contains(mark) && !cut,
                    "{panel} {h} {part}:\n{text}"
                );
            }
            draw(&mut view, 1, h);
            draw(&mut view, 3, 1);
        }

        // Before the first frame, without a relay, and after it was lost.
        let mut view = Inventory::new(GlyphMode::Unicode, false);
        let text = draw(&mut view, 80, 24).join("\n");
        for part in [
            "Relay: loading",
            "subagents: loading",
            "Click row / Enter details · Arrows / PgUp / PgDn / Home / End",
            "read does not mean done",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let offline = "Relay unavailable · last snapshot; presence unknown";
        for (frame, shown, gone) in [
            (
                json!({"stale": true}),
                [offline, "No matching rows · F6 scope", "relay ?/0"],
                "Online",
            ),
            (
                json!({"inventory": {"agents": many(2)}}),
                ["Sources: 0 · F6 scope", "Row 001", "Online"],
                offline,
            ),
            (
                json!({"stale": true}),
                [offline, "Row 001", "Unknown"],
                "Online",
            ),
            (
                json!({"inventory": {"agents": many(1), "sources": [{"state": "missing"}, {"state": "ready"}, {"state": "unsupported"}]}}),
                ["Sources: 3", "Row 000", "Online"],
                "Row 001",
            ),
            (
                json!({"inventory": {}}),
                ["No matching rows", "Sessions: 0", "Sources: 0"],
                "Row",
            ),
        ] {
            view.update(&frame);
            let text = draw(&mut view, 80, 24).join("\n");
            assert!(
                shown.iter().all(|s| text.contains(s)) && !text.contains(gone),
                "{frame}: {text}"
            );
        }
    }

    #[test]
    fn a_worker_shows_its_task_and_what_became_of_its_mail() {
        let running = json!({"turn": "running"});
        let seen = json!({"state": "", "mcp_status": "MCP observed"});
        let base =
            "w · source: local · parent: unknown · Q:0 · registration · Parent mail: unknown";
        for (row, label, tail, cell) in [
            (
                &running,
                json!({}),
                " · registration: Native · turn: running",
                "●▶?◉",
            ),
            // Only the row itself can say that a turn runs.
            (&json!({}), json!({}), " · registration: Native", "● ?◉"),
            (
                &json!({"turn": "running", "verified": null}),
                json!({}),
                " · registration: Native",
                "● ?◉",
            ),
            (
                &json!({}),
                json!({"state": "failed"}),
                " · registration: Native · turn: failed",
                "●×?◉",
            ),
            (
                &json!({"kind": "agy"}),
                seen.clone(),
                " · registration: Native · MCP observed",
                "●M?AGY",
            ),
            (
                &running,
                json!({"state": "waiting", "mcp_status": "MCP observed"}),
                " · registration: Native · turn: waiting",
                "●Ⅱ?◉",
            ),
            (&json!({"online": false}), seen, "", "○  ◉"),
        ] {
            let mut agent = json!({"agent_id": "w", "label": "Native", "online": true});
            let mut said = json!({"name": "Task title", "state": "running"});
            for (to, from) in [(&mut agent, row), (&mut said, &label)] {
                let more = from.as_object().unwrap().clone();
                to.as_object_mut().unwrap().extend(more);
            }
            for mail in [None, Some("Peer mail: still unacked")] {
                said["peer_mail"] = mail.into();
                let mut view = view(false, json!({"agents": [agent], "labels": {"w": said}}));
                let online = !tail.is_empty();
                let ahead = mail.filter(|_| online).map(|m| format!("{m} · "));
                let shown = format!("{}{base}{tail}", ahead.unwrap_or_default());
                assert_eq!(view.all[0].detail, shown);
                let line = &draw(&mut view, 38, 12)[4];
                assert_eq!(line.contains("Task title"), online, "{line}");
                assert!(line.ends_with(cell), "{cell}: {line}");
            }
        }
    }

    #[test]
    fn the_parents_last_mail_shows_only_when_nothing_is_in_doubt() {
        let mail = |id: &str, from: &str, status: &str, created: Value| json!({"message_id": id, "from": from, "to": "w", "status": status, "created": created});
        let child = json!({"agent_id": "w", "online": true, "parent_agent_id": "p"});
        let queued = || mail("1", "p", "queued", 5.into());
        for (change, messages, shown) in [
            (json!({}), json!([queued()]), "queued"),
            (
                json!({}),
                json!([mail("2", "p", "received", 6.into()), queued()]),
                "received",
            ),
            (
                json!({"stale": false}),
                json!([queued(), mail("2", "other", "received", 6.into())]),
                "queued",
            ),
            (
                json!({}),
                json!([queued(), mail("2", "p", "received", 5.into())]),
                "unknown",
            ),
            (
                json!({}),
                json!([queued(), mail("", "p", "received", 6.into())]),
                "queued",
            ),
            (
                json!({}),
                json!([mail("1", "p", "expired", 5.into())]),
                "unknown",
            ),
            (
                json!({}),
                json!([mail("1", "p", "queued", json!(5.5))]),
                "unknown",
            ),
            (json!({}), json!([]), "unknown"),
            (json!({}), Value::Null, "unknown"),
            (json!({"parent_agent_id": ""}), json!([queued()]), "unknown"),
            (json!({"online": false}), json!([queued()]), "unknown"),
            (json!({"stale": null}), json!([queued()]), "unknown"),
            (json!({"agent_id": null}), json!([queued()]), ""),
        ] {
            let mut row = child.clone();
            for (key, value) in change.as_object().unwrap() {
                row[key] = value.clone();
            }
            let found = parent_mail(&json!({ "messages": messages }), &row);
            assert_eq!(found, shown, "{change} {messages}");
        }
        let old = json!({"stale": true, "messages": [queued()]});
        assert_eq!(parent_mail(&old, &child), "unknown");
        for (state, cell) in [("queued", "● Q↳"), ("received", "● R↳")] {
            let messages = [mail("1", "p", state, 1.into())];
            let mut view = view(false, json!({"agents": [child], "messages": messages}));
            assert!(draw(&mut view, 38, 12)[4].ends_with(cell), "{state}");
            // Without the relay the last frame stays, but what it said about the mail is no longer known.
            view.update(&json!({"stale": true}));
            assert!(
                view.all[0].detail.ends_with("Parent mail: unknown"),
                "{state}"
            );
        }
    }

    #[test]
    fn a_refresh_keeps_the_selected_and_the_first_visible_row() {
        let at = |top: &str, selected: &str| (top.to_owned(), selected.to_owned());
        let mut agents = many(70);
        let mut view = view(false, json!({ "agents": agents }));
        draw(&mut view, 80, 24);
        press(&mut view, K::Down, 45);
        for _ in 0..5 {
            assert_eq!(mouse(&mut view, M::ScrollUp, 10, 12), Act::Done);
        }
        assert_eq!(place(&mut view), at("id-016", "id-045"));
        // A row from below the view moves to the front.
        agents[55]["label"] = json!("A first");
        let update = |view: &mut Inventory, agents: &[Value]| {
            view.update(&json!({"inventory": {"agents": agents}}));
            place(view)
        };
        assert_eq!(update(&mut view, &agents), at("id-016", "id-045"));
        // Without both rows their next neighbours take over, and at the end the previous one.
        agents.remove(45);
        agents.remove(16);
        assert_eq!(update(&mut view, &agents), at("id-017", "id-046"));
        press(&mut view, K::End, 1);
        assert_eq!(place(&mut view).1, "id-069");
        agents.pop();
        assert_eq!(update(&mut view, &agents).1, "id-068");
        assert_eq!(update(&mut view, &agents[..1]), at("id-000", "id-000"));

        // Every row can be reached at every size, and the bar stands in the last column only when needed.
        for (w, h) in [
            (35, 19),
            (44, 19),
            (30, 15),
            (25, 10),
            (60, 22),
            (80, 25),
            (120, 40),
        ] {
            view.update(&json!({"inventory": {"agents": many(80)}}));
            draw(&mut view, w, h);
            press(&mut view, K::End, 1);
            assert!(
                draw(&mut view, w, h).concat().contains("Row 079"),
                "{w}x{h}"
            );
            let (bar, first) = (view.table.right() - 1, view.table.y);
            mouse(&mut view, CLICK, bar, first);
            assert_eq!((view.top, view.selected), (0, 79), "{w}x{h}");
            press(&mut view, K::Home, 1);
            let page = usize::from(view.table.height);
            press(&mut view, K::PageDown, 1);
            assert_eq!((view.top, view.selected), (page, page), "{w}x{h}");
            press(&mut view, K::PageUp, 2);
            assert_eq!((view.top, view.selected), (0, 0), "{w}x{h}");
        }
    }

    #[test]
    fn scopes_search_details_and_clicks() {
        let mut agents: Vec<Value> = (0..96)
            .map(|i| json!({"agent_id": format!("node:{i:03}"), "label": format!("Agent {i:03}"), "online": i == 95, "source": "far"}))
            .collect();
        agents.push(json!({"agent_id": "child", "label": "Child", "parent_agent_id": "node:095", "online": true, "source": "near"}));
        let sessions: Vec<Value> = (0..48)
            .map(|i| json!({"session_id": format!("s{i}")}))
            .collect();
        let mut view = view(
            false,
            json!({"agents": agents, "sessions": sessions, "sources": [{"source": "far"}]}),
        );
        draw(&mut view, 80, 24);
        for count in [97, 48, 1, 146] {
            press(&mut view, K::F(6), 1);
            assert_eq!(view.shown.len(), count, "{}", SCOPES[view.scope]);
        }
        for (i, count) in [(1, 97), (0, 146)] {
            let scopes = view.scopes;
            mouse(
                &mut view,
                CLICK,
                scopes.x + scopes.width / 4 * i + 1,
                scopes.y,
            );
            assert_eq!((view.scope, view.shown.len()), (i.into(), count));
        }
        // The names stand shoulder to shoulder here; each column belongs to the scope drawn on it.
        let row = &draw(&mut view, 25, 12)[2];
        assert_eq!(row, "  All AgentsSessioSubage");
        for (column, scope) in [(5, 0), (6, 1), (11, 1), (12, 2), (17, 2), (18, 3), (1, 0)] {
            mouse(&mut view, CLICK, column, 2);
            assert_eq!(view.scope, scope, "column {column}");
        }
        // Names, ids, sources and parents are found, letters in any case; the keyboard is with the field meanwhile.
        for (words, count) in [
            ("NODE:095 ", 2),
            ("near", 1),
            ("agent 09", 6),
            ("source: far", 97),
            ("nothing", 0),
        ] {
            typed(&mut view, words);
            assert_eq!(view.shown.len(), count, "{words}");
        }
        for code in [K::Char('q'), K::Backspace] {
            press(&mut view, code, 1);
        }
        assert_eq!(view.query, "nothing");
        assert!(view.typing());
        for code in [K::Esc, K::Down, K::F(2), K::Tab] {
            assert_eq!(view.key(code.into()), Act::Ignored, "{code}");
        }
        press(&mut view, K::Enter, 2);
        assert!(!view.typing() && !view.is_open(), "no row to open");
        for code in [K::Esc, K::Char('q'), K::Char('1'), K::Tab] {
            assert_eq!(view.key(code.into()), Act::Ignored, "{code}");
        }
        assert_eq!(view.key(K::F(7).into()), Act::Refresh);

        typed(&mut view, "near");
        press(&mut view, K::Enter, 2);
        let text = draw(&mut view, 40, 12).join("\n");
        for part in ["Child", "Online", "Subagent", "source: near", "Close (Esc)"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // The window takes every key and keeps its text while the rows change.
        press(&mut view, K::Char('q'), 1);
        press(&mut view, K::End, 1);
        view.update(&json!({"inventory": {}}));
        assert!(draw(&mut view, 40, 12)
            .concat()
            .contains("parent: node:095"));
        press(&mut view, K::Esc, 1);
        assert!(!view.is_open());

        // A click selects, a second one opens, the button closes.
        view.query.clear();
        view.update(&json!({"inventory": {"agents": many(9)}}));
        draw(&mut view, 80, 24);
        // Any cell of a row opens it, another button none, and neither do the header and the scrollbar.
        let row = view.table.y + 2;
        for (kind, column, row, open) in [
            (CLICK, 9, view.table.y - 1, false),
            (CLICK, view.table.right() - 1, row, false),
            (M::Down(MouseButton::Right), 9, row, false),
            (CLICK, 70, row, true),
        ] {
            mouse(&mut view, kind, column, row);
            let at = if open { 2 } else { 0 };
            assert_eq!(
                (view.selected, view.is_open()),
                (at, open),
                "{column} {row}"
            );
        }
        draw(&mut view, 80, 24);
        let close = view.details.as_ref().unwrap().close;
        mouse(&mut view, CLICK, close.x - 1, close.y);
        assert!(view.is_open());
        mouse(&mut view, CLICK, close.x, close.y);
        assert!(!view.is_open());
        for (y, act) in [
            (0, Act::Tap),
            (1, Act::Tap),
            (4, Act::Done),
            (22, Act::Tap),
            (23, Act::Tap),
            (24, Act::Ignored),
        ] {
            assert_eq!(mouse(&mut view, CLICK, 5, y), act, "line {y}");
        }
        for (y, typing) in [(3, true), (20, false)] {
            mouse(&mut view, CLICK, 5, y);
            assert_eq!(view.typing(), typing, "line {y}");
        }
        // A cell shows 100 characters of a name; search and details know the rest.
        let long = format!("{}tail", "x".repeat(120));
        view.update(&json!({"inventory": {"agents": [agent("a", &long)]}}));
        typed(&mut view, "xtail");
        press(&mut view, K::Enter, 1);
        assert!(!draw(&mut view, 180, 12)[5].contains("tail"));
        press(&mut view, K::Enter, 1);
        assert!(draw(&mut view, 180, 12).concat().contains("xtail"));
    }
}
