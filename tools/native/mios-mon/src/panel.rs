// AI-hint: The panel the terminal desktop keeps open: agents, system, journal, ready tasks and input devices in few rows.
// AI-related: tools/native/mios-mon/src/inventory.rs, tools/native/mios-mon/src/feed.rs, tools/native/mios-mon/src/sys/unix.rs, usr/share/mios/mios.toml
//! The panel the terminal desktop keeps open. No key closes it, and it collects nothing while nobody looks.
use crate::{
    at,
    chooser::Screen,
    config,
    feed::{self, clean, epoch, first, load, percent, text, Collector, Feed, Guard},
    inventory::{heir, scrollbar, wheel, Act, Details, Inventory},
    logs::{self, Event as Log, Logs, Settings, Source},
    logview::LogView,
    sys::{self, stop_signal, Halt},
    theme::{clip, width, GlyphMode, Inks, Role},
    topbar::ink,
    workspace::EVENTS,
};
use crossterm::event::{
    self, Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind as M,
};
use ratatui::{prelude::*, widgets::Block};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::{
        atomic::Ordering::Relaxed,
        mpsc::{sync_channel, Receiver, TryRecvError},
        Arc, Mutex, PoisonError,
    },
    thread::Builder,
    time::{Duration, Instant},
};

const VIEWS: [&str; 5] = ["Agents", "System", "Logs", "Tasks", "Input"];
const AGENTS: usize = 0;
const SYSTEM: usize = 1;
const LOGS: usize = 2;
const TASKS: usize = 3;
const INPUT: usize = 4;
/// How long a desktop nobody looks at is left alone at least.
const HIDDEN: Duration = Duration::from_secs(15);
const LOST: &str = "Unavailable · last snapshot; status unknown";

/// `[terminal.monitor.desktop_panel]`.
#[derive(Debug, PartialEq)]
struct Policy {
    view: usize,
    /// The least screen that shows agents and system side by side.
    split: (u16, u16),
    every: Duration,
}
impl Policy {
    fn of(config: &toml::Value) -> Result<Self, String> {
        let refuse = |why: &str| Err(format!("terminal.monitor.desktop_panel{why}"));
        let set = |key: &str| at(config, "terminal.monitor.desktop_panel").and_then(|p| p.get(key));
        let view = set("default_view").map_or(Some("agents"), toml::Value::as_str);
        let named = |name: &&str| view.is_some_and(|view| *view == name.to_lowercase());
        let Some(view) = VIEWS.iter().position(named) else {
            return refuse(".default_view is invalid");
        };
        let size = |key, vendor| {
            let number = set(key).map_or(Some(vendor), toml::Value::as_integer);
            let number = number.filter(|n| *n > 0)?;
            Some(u16::try_from(number).unwrap_or(u16::MAX))
        };
        let compact = size("compact_columns", 78).zip(size("compact_rows", 12));
        let own = set("poll_s").map(|_| "desktop_panel.poll_s");
        let every = feed::interval(config, own.unwrap_or("agent_poll_s"), 5.0);
        let (Some((columns, rows)), Some(every)) = (compact, every) else {
            return refuse(" sizes and cadence must be positive");
        };
        let split = size("overview_columns", columns.into());
        let Some(split) = split.zip(size("overview_rows", rows.into())) else {
            return refuse(" overview sizes must be positive");
        };
        Ok(Policy { view, split, every })
    }
}

/// Rows of two cells, each by a key that stays its own.
type Rows = Vec<(String, [String; 2])>;
fn row(key: &str, left: &str, right: &str) -> (String, [String; 2]) {
    (key.into(), [left.into(), right.into()])
}
/// A table that keeps its selected and its first visible row while rows come and go.
struct List {
    rows: Rows,
    /// Rows can be selected; else the keys scroll.
    picks: bool,
    selected: usize,
    top: usize,
    area: Rect,
}
impl List {
    fn new(picks: bool, rows: Rows) -> Self {
        List {
            rows,
            picks,
            selected: 0,
            top: 0,
            area: Rect::ZERO,
        }
    }
    fn set(&mut self, new: Rows) {
        let old: Vec<String> = self.rows.drain(..).map(|r| r.0).collect();
        let places = new.iter().enumerate().map(|(at, r)| (&*r.0, at));
        let places: HashMap<&str, usize> = places.collect();
        self.selected = heir(&old, &places, self.selected);
        self.top = heir(&old, &places, self.top);
        self.rows = new;
    }
    fn scroll(&mut self, by: isize) {
        let end = self.rows.len().saturating_sub(self.area.height.into());
        self.top = self.top.saturating_add_signed(by).min(end);
    }
    fn key(&mut self, code: K) {
        let page = isize::try_from(self.area.height).unwrap_or(1).max(1);
        let by = match code {
            K::Up => -1,
            K::Down => 1,
            K::PageUp => -page,
            K::PageDown => page,
            K::Home => isize::MIN,
            K::End => isize::MAX,
            _ => return,
        };
        if !self.picks {
            return self.scroll(by);
        }
        if code == K::PageUp || code == K::PageDown {
            self.scroll(by);
        }
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(by).min(last);
        let first = (self.selected + 1).saturating_sub(page as usize);
        self.top = self.top.clamp(first, self.selected);
    }
    /// True for a click on the row that was selected already.
    fn mouse(&mut self, mouse: MouseEvent) -> bool {
        self.scroll(wheel(mouse.kind));
        let on = self.area.contains(Position::new(mouse.column, mouse.row));
        let to = self.top + usize::from(mouse.row.saturating_sub(self.area.y));
        let press = mouse.kind == M::Down(MouseButton::Left);
        if !(self.picks && press && on && to < self.rows.len()) {
            return false;
        }
        std::mem::replace(&mut self.selected, to) == to
    }
    /// Draws the rows, or HEAD and the rows, the left cells FIRST columns wide.
    fn draw(&mut self, f: &mut Frame, area: Rect, head: Option<[&str; 2]>, look: &Look) {
        let first = look.first.max(1);
        let line = |cells: [&str; 2]| {
            let room = usize::from(area.width).saturating_sub(first + 5);
            let left = clip(cells[0], first, "");
            let gap = " ".repeat(first - width(&left));
            Line::from(format!(" {left}{gap}  {}", clip(cells[1], room, "")))
        };
        let marked = Style::new().bg(look.accent).fg(look.fg);
        let mut table = area;
        if let Some(head) = head {
            f.render_widget(line(head).style(marked.bold()), Rect { height: 1, ..area });
            table.y += 1;
            table.height -= 1;
        }
        self.area = table;
        self.scroll(0);
        for (at, place) in (self.top..self.rows.len()).zip(table.rows()) {
            let (key, [left, right]) = &self.rows[at];
            let style = if key.starts_with(HEAD) {
                marked.bold()
            } else if self.picks && at == self.selected {
                if look.focused {
                    marked.bold().reversed()
                } else {
                    marked
                }
            } else {
                Style::new()
            };
            f.render_widget(line([left, right]).style(style), place);
        }
        scrollbar(f, table, self.rows.len(), self.top, look.accent);
    }
}
/// Marks the key of a row that is the head of those below it.
const HEAD: char = '#';
struct Look {
    first: usize,
    focused: bool,
    accent: Color,
    fg: Color,
}

/// Work beside the view: one run at a time, and never sooner than asked.
struct Job<T> {
    running: Option<Receiver<T>>,
    due: Instant,
    begun: bool,
}
impl<T: Send + 'static> Job<T> {
    fn new(due: Instant) -> Self {
        Job {
            running: None,
            due,
            begun: false,
        }
    }
    /// Starts WORK when it is time for it, and again after EVERY.
    fn start(
        &mut self,
        every: Duration,
        guard: &mut Guard,
        work: impl FnOnce() -> T + Send + 'static,
    ) {
        let now = Instant::now();
        if self.running.is_some() || now < self.due {
            return;
        }
        let (tx, rx) = sync_channel(1);
        guard.threads.retain(|thread| !thread.is_finished());
        let work = move || drop(tx.send(work()));
        if let Ok(thread) = Builder::new().name("panel".into()).spawn(work) {
            guard.threads.push(thread);
            self.running = Some(rx);
        }
        (self.due, self.begun) = (now + every, true);
    }
    /// What a run found, once; None inside when it broke.
    fn take(&mut self) -> Option<Option<T>> {
        let found = match self.running.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => return None,
            found => found.ok(),
        };
        self.running = None;
        Some(found)
    }
}

/// Every ready task of the --json list OUT; None when it is not one.
fn task_rows(out: &str) -> Option<Rows> {
    let tasks: Vec<Value> = serde_json::from_str(out).ok()?;
    let rows = tasks.iter().map(|task| {
        let id = first(task, &["id"])?;
        let part = |key, size| clean(&first(task, &[key]).unwrap_or_default(), size);
        let owner = first(task, &["owner"]).unwrap_or("Unassigned".into());
        let number = clean(&first(task, &["number"]).unwrap_or(id.clone()), 80);
        let work = [
            part("priority", 20),
            part("title", 1000),
            clean(&owner, 100),
        ];
        Some(row(&id, &number, &work.join(" · ")))
    });
    rows.collect()
}
/// What the input daemon's manifest DATA tells at NOW, in milliseconds since 1970. STARTED gives the start of a live
/// process. The rest of the manifest is private and never shown.
fn input_rows(data: &Value, now: f64, started: impl Fn(u64) -> Option<u64>) -> Option<Rows> {
    let whole = |key: &str| data[key].as_u64().filter(|n| *n > 0);
    let (pid, start) = (whole("bridge_pid")?, whole("bridge_start")?);
    let (scan, stamp) = (whole("controller_scan_ms")?, data["timestamp_ms"].as_i64()?);
    let (devices, consumers) = (
        data["devices"].as_array()?,
        data["raw_consumers"].as_array()?,
    );
    let known = data["controller_return_protocol_version"] == 1;
    if !known || !devices.iter().all(Value::is_object) {
        return None;
    }
    let age = 0.0..=(scan as f64 * 4.0).max(5000.0);
    let fresh = started(pid) == Some(start) && age.contains(&(now - stamp as f64));
    let ready = devices.iter().filter(|d| d["rearmed"] == true).count();
    let told = |text: String| if fresh { text } else { "Unknown".into() };
    let daemon = if fresh {
        "Online"
    } else {
        "Stale · presence unknown"
    };
    let mut rows = vec![
        row("daemon", "Input daemon", daemon),
        row(
            "controllers",
            "Controllers",
            &told(devices.len().to_string()),
        ),
        row("rearmed", "Rearmed", &told(ready.to_string())),
        row(
            "consumers",
            "Raw consumers",
            &told(consumers.len().to_string()),
        ),
        row(TARGET, "Desktop target", "Unavailable"),
    ];
    rows.extend(devices.iter().enumerate().map(|(i, device)| {
        let path = device.get("path").map_or(i.to_string(), text);
        let name = device.get("name").map_or("Controller".into(), text);
        let state = match device["rearmed"] == true {
            true => "Rearmed",
            false => "Awaiting neutral",
        };
        row(
            &format!("device:{path}"),
            &clean(&name, 100),
            &told(state.into()),
        )
    }));
    Some(rows)
}
const TARGET: &str = "target";
fn input() -> Option<Rows> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR")?;
    let folder = Path::new(&folder);
    let file = folder.join("mios-inputd-active.json");
    let text = { folder.is_absolute() }.then(|| sys::manifest(&file, 65536))??;
    let data = serde_json::from_slice(&text).ok()?;
    input_rows(&data, epoch() * 1000.0, sys::process_start)
}
/// The collector and the processor time of the last sample.
type Host = (Option<Collector>, Option<(f64, f64)>);
fn system(halt: Halt, host: &Mutex<Host>) -> Rows {
    let mut host = host.lock().unwrap_or_else(PoisonError::into_inner);
    let (collector, last) = &mut *host;
    let now = sys::cpu_times();
    let spent = now.zip(std::mem::replace(last, now));
    let spent = spent.map(|(now, old)| (now.0 - old.0, now.1 - old.1));
    let part = |parts: Option<(f64, f64)>| parts.map_or("-".into(), |p| format!("{}%", percent(p)));
    let mut rows = vec![
        row("#resources", "Resource", "Use"),
        row("cpu", "CPU", &part(spent)),
        row("ram", "Memory", &part(sys::memory())),
        row("disk", "Disk", &part(sys::disk("/"))),
        row("load", "Load", &load()),
        row("#services", "Service", "State"),
    ];
    let collector = collector
        .get_or_insert_with(|| Collector::new(halt, Default::default(), &Value::Null, false));
    collector.reload();
    rows.extend(collector.services_up().into_iter().map(|service| {
        let state = match service.up {
            Some(true) => "Up",
            Some(false) => "Down",
            None => "Unknown",
        };
        row(&format!("service:{}", service.name), &service.name, state)
    }));
    rows
}

struct Panel {
    policy: Policy,
    request: Value,
    root: String,
    /// The tmux of the desktop and how long it may take to answer.
    desktop: Option<(String, Duration)>,
    settings: Settings,
    inks: Inks,
    glyphs: GlyphMode,
    view: usize,
    size: Size,
    inventory: Inventory,
    frame: Value,
    /// The tables of the system, the tasks and the input, and what is said about each.
    lists: [List; 3],
    status: [String; 3],
    details: Option<Details>,
    log: LogView,
    // The collectors.
    feed: Option<Feed>,
    logs: Option<Logs>,
    /// When the next journal lines show.
    release: Instant,
    jobs: [Job<Option<Rows>>; 3],
    watch: Job<Option<bool>>,
    paused: bool,
    host: Arc<Mutex<Host>>,
    halt: Halt,
    guard: Guard,
}
impl Panel {
    fn new(request: &Value, root: Option<String>, config: &toml::Value) -> io::Result<Self> {
        let policy = Policy::of(config).map_err(io::Error::other)?;
        let (stop, halt) = stop_signal()?;
        let now = Instant::now();
        let desktop = at(config, "keybindings.tmux.desktop").and_then(|desktop| {
            let binary = desktop.get("binary")?.as_str()?;
            let limit = desktop.get("command_timeout_ms")?.as_integer()?;
            Some((
                binary.to_owned(),
                Duration::from_millis(limit.try_into().ok()?),
            ))
        });
        let settings = Settings::of(config);
        let glyphs = GlyphMode::detect();
        let root = root.or_else(|| std::env::var("MIOS_ROOT").ok());
        let mut panel = Panel {
            view: policy.view,
            request: request.clone(),
            root: root.unwrap_or("/".into()),
            desktop,
            inks: Inks::new(feed::colors(request, config)),
            glyphs,
            size: Size::ZERO,
            inventory: Inventory::new(glyphs, true),
            frame: json!({}),
            lists: [
                List::new(
                    false,
                    vec![
                        row("#resources", "Resource", "Use"),
                        row("#services", "Service", "State"),
                    ],
                ),
                List::new(true, vec![row("panel-loading", "Tasks", "Not loaded")]),
                List::new(
                    true,
                    vec![
                        row("daemon", "Input daemon", "Unknown"),
                        row(TARGET, "Desktop target", "Unavailable"),
                    ],
                ),
            ],
            status: ["", "Ready tasks · read-only", "Input status · read-only"].map(str::to_owned),
            details: None,
            log: settings.view(Source::System),
            settings,
            feed: None,
            logs: None,
            release: now,
            jobs: std::array::from_fn(|_| Job::new(now + policy.every)),
            watch: Job::new(now),
            paused: false,
            host: Arc::new(Mutex::new((None, sys::cpu_times()))),
            halt,
            guard: Guard::new(stop),
            policy,
        };
        panel.paint();
        Ok(panel)
    }
    /// Agents and system stand side by side.
    fn split(&self) -> bool {
        let (columns, rows) = self.policy.split;
        self.view <= SYSTEM && self.size.width >= columns && self.size.height >= rows
    }
    /// Opening a view collects for it at once, but only the first time.
    fn open(&mut self, view: usize) {
        self.view = view;
        self.inventory.rest();
        self.details = None;
        if let Some(job) = self.polled().map(|i| &mut self.jobs[i]) {
            if !job.begun {
                job.due = Instant::now();
            }
        }
    }
    /// The one of the three tables on screen that a job fills.
    fn polled(&self) -> Option<usize> {
        match self.view {
            AGENTS if self.split() => Some(0),
            SYSTEM => Some(0),
            TASKS => Some(1),
            INPUT => Some(2),
            _ => None,
        }
    }
    /// Shows the last frame in the colours of now.
    fn paint(&mut self) {
        self.frame["colors"] = self.inks.now().clone();
        self.inventory.update(&self.frame);
    }
    fn pause(&mut self, paused: bool) {
        if std::mem::replace(&mut self.paused, paused) == paused {
            return;
        }
        // What was shown stays. Dropping a collector ends its programs.
        (self.feed, self.logs) = (None, None);
        for job in self.jobs.iter_mut().filter(|job| job.begun) {
            job.due = Instant::now();
        }
    }
    /// Takes in what the collectors found and starts those that are due; true when the picture changed.
    fn collect(&mut self) -> io::Result<bool> {
        let mut changed = false;
        if let Some(attached) = self.watch.take() {
            self.pause(attached.flatten() == Some(false));
        }
        if let Some((binary, limit)) = self.desktop.clone() {
            let halt = self.halt.try_clone()?;
            let every = self.policy.every;
            let every = if self.paused {
                every.max(HIDDEN)
            } else {
                every
            };
            let ask = move || sys::attached(&halt, &binary, limit);
            self.watch.start(every, &mut self.guard, ask);
        }
        for i in 0..self.jobs.len() {
            if let Some(found) = self.jobs[i].take() {
                self.apply(i, found.flatten());
                changed = true;
            }
        }
        if self.paused {
            return Ok(changed);
        }
        if self.feed.is_none() {
            self.feed = Some(feed::start(&self.request, 2)?);
        }
        if let Some(frame) = self.feed.as_ref().and_then(|f| f.frames.try_iter().last()) {
            self.frame = frame;
            self.paint();
            changed = true;
        }
        if let Some(i) = self.polled() {
            let halt = self.halt.try_clone()?;
            let (host, root) = (self.host.clone(), self.root.clone());
            let work = move || match i {
                0 => Some(system(halt, &host)),
                1 => {
                    let mut ask = sys::in_guest(&halt, "/usr/bin/mios-task").ok()?;
                    ask.args(["ready", "--json", "--root", &root]);
                    let (code, out) = halt.output(&mut ask, "", Duration::from_secs(5))?;
                    { code == 0 }.then(|| task_rows(&out))?
                }
                _ => input(),
            };
            self.jobs[i].start(self.policy.every, &mut self.guard, work);
        }
        if self.view == LOGS && self.logs.is_none() {
            self.logs = Some(logs::start(Source::System, None, &self.settings)?);
            self.release = Instant::now() + self.settings.every;
        }
        for event in self.logs.iter().flat_map(Logs::poll) {
            if let Log::Line(entry) | Log::Open(entry) = event {
                self.log.hold(entry);
            }
        }
        if self.logs.is_some() && Instant::now() >= self.release {
            self.release = Instant::now() + self.settings.every;
            changed |= self.view == LOGS && self.log.release(self.settings.batch);
        }
        Ok(changed)
    }
    fn apply(&mut self, i: usize, found: Option<Rows>) {
        let (list, status) = (&mut self.lists[i], &mut self.status[i]);
        *status = match (&found, i) {
            (Some(_), 0) => String::new(),
            (Some(rows), 1) => format!("Ready tasks: {} · read-only", rows.len()),
            (Some(_), _) => "Input facts · read-only; target unavailable".into(),
            (None, 0) => "System unavailable · last snapshot".into(),
            (None, _) => LOST.into(),
        };
        if let Some(rows) = found {
            list.set(rows);
        } else if i == 2 {
            // The devices stay, but nothing is known about them any more.
            for (key, cells) in &mut list.rows {
                cells[1] = if key == TARGET {
                    "Unavailable"
                } else {
                    "Unknown"
                }
                .into();
            }
        }
    }
    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            K::F(n @ 1..=5) => return self.open(usize::from(n) - 1),
            K::Right if ctrl => return self.open((self.view + 1) % VIEWS.len()),
            K::Left if ctrl => return self.open((self.view + VIEWS.len() - 1) % VIEWS.len()),
            _ => (),
        }
        if let Some(details) = &mut self.details {
            if !details.key(key.code) {
                self.details = None;
            }
            return;
        }
        if self.view == AGENTS {
            match self.inventory.key(key) {
                Act::Refresh => {
                    if let Some(feed) = &self.feed {
                        feed.wish.now.store(true, Relaxed);
                    }
                    return;
                }
                Act::Done | Act::Tap => return,
                Act::Ignored if self.inventory.typing() && key.code != K::Esc => return,
                Act::Ignored => (),
            }
        }
        match key.code {
            _ if ctrl && matches!(key.code, K::Char(_)) => (),
            K::Char('q') | K::Esc => self.open(AGENTS),
            K::Char('1') => self.open(LOGS),
            K::Char('2') => self.open(TASKS),
            K::Char('3') => self.open(INPUT),
            K::Char('4') => self.open(SYSTEM),
            K::Char('d') => {
                self.inks.toggle();
                self.paint();
            }
            K::Enter => self.inspect(),
            code if self.view == LOGS => {
                let page = isize::try_from(self.size.height).unwrap_or(1);
                self.log.step(match code {
                    K::Up => -1,
                    K::Down => 1,
                    K::PageUp => 1 - page,
                    K::PageDown => page - 1,
                    K::Home => isize::MIN,
                    K::End => isize::MAX,
                    _ => return,
                });
            }
            code => {
                if let (true, Some(i)) = (self.view != AGENTS, self.polled()) {
                    self.lists[i].key(code);
                }
            }
        }
    }
    /// Opens the window with the selected task or device.
    fn inspect(&mut self) {
        if let Some(i @ 1..) = self.polled() {
            let list = &self.lists[i];
            let row = list.rows.get(list.selected);
            self.details = row.map(|(_, cells)| Details::new(&cells.join(" · ")));
        }
    }
    fn mouse(&mut self, mouse: MouseEvent) {
        if let Some(details) = &mut self.details {
            if !details.mouse(mouse) {
                self.details = None;
            }
            return;
        }
        if self.inventory.is_open() {
            self.inventory.mouse(mouse);
            return;
        }
        let press = mouse.kind == M::Down(MouseButton::Left);
        if mouse.row == 0 {
            if press {
                // The last tab that starts at or before this column.
                let end = (usize::from(mouse.column) + 1) * VIEWS.len();
                self.open((end - 1) / usize::from(self.size.width).max(1));
            }
            return;
        }
        let mut view = self.view;
        if self.split() {
            view = usize::from(mouse.column >= self.size.width / 2);
            if press && view != self.view {
                self.open(view);
            }
        }
        match view {
            AGENTS => drop(self.inventory.mouse(mouse)),
            LOGS => self.log.step(wheel(mouse.kind)),
            _ => {
                let i = if view == SYSTEM { 0 } else { view - 2 };
                if self.lists[i].mouse(mouse) {
                    self.inspect();
                }
            }
        }
    }
    fn draw(&mut self, f: &mut Frame) {
        let all = f.area();
        self.size = all.as_size();
        let color = |role| ink(&self.frame, role);
        let (accent, fg) = (color("accent"), color("fg"));
        f.render_widget(Block::new().bg(color("bg")).fg(fg), all);
        if all.is_empty() {
            return;
        }
        let edge = |i: usize| (usize::from(all.width) * i / VIEWS.len()) as u16;
        for (i, name) in VIEWS.into_iter().enumerate() {
            let label = match all.width {
                60.. => format!("F{} {name}", i + 1),
                25.. => name.to_owned(),
                _ => name[..1].to_owned(),
            };
            let area = Rect::new(edge(i), 0, edge(i + 1) - edge(i), 1);
            let label = Line::from(clip(&label, area.width.into(), "")).centered();
            let label = if i == self.view {
                label.bg(accent)
            } else {
                label
            };
            f.render_widget(label.bold(), area);
        }
        let mut body = Rect::new(0, 1, all.width, all.height - 1);
        let split = self.split();
        if split {
            body.width /= 2;
        }
        if self.view == AGENTS || split {
            self.inventory.draw(f, body, self.view == AGENTS);
        }
        let mut look = Look {
            first: usize::from(all.width / 3).clamp(1, 18),
            focused: true,
            accent,
            fg,
        };
        if self.view == SYSTEM || split {
            if split {
                body = Rect::new(body.right(), 1, all.width - body.width, body.height);
                let side = Block::new().borders(ratatui::widgets::Borders::LEFT);
                f.render_widget(side.border_style(accent), body);
                body.x += 1;
                body.width -= 1;
            }
            let mut table = body.inner(Margin::new(1, 0));
            if !self.status[0].is_empty() && table.height > 1 {
                table.height -= 1;
                let place = Rect::new(table.x, table.bottom(), table.width, 1);
                f.render_widget(self.status[0].as_str().fg(color("warning")), place);
            }
            let longest = self.lists[0].rows.iter().map(|r| width(&r.1[0])).max();
            look.first = longest
                .unwrap_or(0)
                .min(usize::from(table.width).saturating_sub(12));
            self.lists[0].draw(f, table, None, &look);
        } else if self.view == LOGS {
            let area = body.inner(Margin::new(1, 0));
            self.log.draw(f, area, |role| match role {
                Role::Error => color("error"),
                Role::Warning => color("warning"),
                Role::Subtle => color("subtle"),
                _ => fg,
            });
        } else if self.view > LOGS {
            let i = self.view - 2;
            let mut head = [["Task", "Ready work"], ["Input", "State"]]
                .into_iter()
                .nth(i - 1);
            if all.height >= 5 {
                let status = self.status[i].as_str().fg(color("warning"));
                f.render_widget(status, Rect { height: 1, ..body });
                body.y += 1;
                body.height -= 1;
            } else {
                head = None;
            }
            self.lists[i].draw(f, body, head, &look);
        }
        self.inventory.draw_details(f);
        if let Some(details) = &mut self.details {
            details.draw(f, &self.frame);
        }
        self.glyphs.plain(f.buffer_mut());
    }
}
/// Shows the panel for the system at ROOT until its terminal ends.
pub fn show(request: &Value, root: Option<String>) -> io::Result<()> {
    let mut panel = Panel::new(request, root, &config())?;
    let _screen = Screen::enter()?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    panel.size = term.size()?;
    panel.open(panel.view);
    let (mut dirty, mut drawn) = (true, Instant::now());
    loop {
        dirty |= panel.collect()?;
        // The age of the last answer grows without a new one.
        if dirty || drawn.elapsed() >= Duration::from_secs(1) {
            term.draw(|f| panel.draw(f))?;
            (dirty, drawn) = (false, Instant::now());
        }
        let mut wait = Duration::from_millis(120);
        for _ in 0..EVENTS {
            if !event::poll(wait)? {
                break;
            }
            wait = Duration::ZERO;
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => panel.key(key),
                Event::Mouse(mouse) if mouse.kind != M::Moved => panel.mouse(mouse),
                Event::Paste(text) => panel.inventory.paste(&text),
                Event::Resize(..) => (),
                _ => continue,
            }
            dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_read_or_refused() {
        let every = |seconds| Duration::from_secs(seconds);
        let head = "[terminal.monitor.desktop_panel]\n";
        for (text, policy) in [
            ("", (AGENTS, (78, 12), every(5))),
            (
                "[terminal.monitor]\nagent_poll_s = 7",
                (AGENTS, (78, 12), every(7)),
            ),
            (
                "default_view = 'input'\npoll_s = 2\ncompact_columns = 50",
                (INPUT, (50, 12), every(2)),
            ),
            (
                "overview_columns = 90\noverview_rows = 10",
                (AGENTS, (90, 10), every(5)),
            ),
        ] {
            let head = if text.starts_with('[') { "" } else { head };
            let (view, split, every) = policy;
            let policy = Policy { view, split, every };
            let config = toml::from_str(&format!("{head}{text}")).unwrap();
            assert_eq!(Policy::of(&config), Ok(policy), "{text}");
        }
        for (text, why) in [
            ("default_view = 'Agents'", ".default_view is invalid"),
            ("default_view = 'clients'", ".default_view is invalid"),
            ("poll_s = nan", " sizes and cadence must be positive"),
            ("poll_s = 0", " sizes and cadence must be positive"),
            ("compact_rows = 0", " sizes and cadence must be positive"),
            ("overview_rows = -1", " overview sizes must be positive"),
        ] {
            let config = toml::from_str(&format!("{head}{text}")).unwrap();
            let refused = Policy::of(&config).unwrap_err();
            assert_eq!(
                refused,
                format!("terminal.monitor.desktop_panel{why}"),
                "{text}"
            );
        }
    }

    #[test]
    fn tasks_and_devices_are_told_only_as_proven() {
        let task = json!([{"id": "t-1", "number": 4, "priority": "P1", "title": "Do\u{1b} it", "owner": "me"}, {"id": "t-2"}]);
        for (out, rows) in [
            (
                task.to_string(),
                Some(vec![
                    row("t-1", "4", "P1 · Do it · me"),
                    row("t-2", "t-2", " ·  · Unassigned"),
                ]),
            ),
            ("[]".into(), Some(vec![])),
            (json!([{"title": "no id"}]).to_string(), None),
            ("{}".into(), None),
            (String::new(), None),
        ] {
            assert_eq!(task_rows(&out), rows, "{out}");
        }

        let good = json!({"controller_return_protocol_version": 1, "bridge_pid": 5, "bridge_start": 70, "controller_scan_ms": 2000,
            "timestamp_ms": 10_000, "raw_consumers": [1], "devices": [{"path": "p", "name": "Pad", "rearmed": true}, {"secret": "x"}]});
        let with = |key: &str, value: Value| {
            let mut data = good.clone();
            data[key] = value;
            data
        };
        let states = |data: &Value, now, start| {
            let rows = input_rows(data, now, |pid| (pid == 5).then_some(start))?;
            let states = rows.into_iter().map(|(_, [_, state])| state);
            Some(states.collect::<Vec<_>>().join("|"))
        };
        let live = "Online|2|1|1|Unavailable|Rearmed|Awaiting neutral";
        let old = "Stale · presence unknown|Unknown|Unknown|Unknown|Unavailable|Unknown|Unknown";
        for (now, start, shown) in [
            (18_000.0, 70, live),
            (18_001.0, 70, old),
            (9_999.0, 70, old),
            (10_000.0, 71, old),
        ] {
            assert_eq!(
                states(&good, now, start).as_deref(),
                Some(shown),
                "{now} {start}"
            );
        }
        for (key, value) in [
            ("controller_return_protocol_version", json!(2)),
            ("bridge_pid", json!(0)),
            ("bridge_start", json!("70")),
            ("controller_scan_ms", json!(-1)),
            ("timestamp_ms", Value::Null),
            ("raw_consumers", Value::Null),
            ("devices", json!(["pad"])),
        ] {
            assert_eq!(states(&with(key, value), 10_000.0, 70), None, "{key}");
        }
    }

    #[test]
    fn tables_keep_their_place() {
        let rows = |ids: &[usize]| -> Rows {
            let rows = ids.iter().map(|i| row(&i.to_string(), &i.to_string(), "x"));
            rows.collect()
        };
        for picks in [true, false] {
            let mut list = List::new(picks, rows(&(0..50).collect::<Vec<_>>()));
            list.area = Rect::new(0, 0, 10, 5);
            for _ in 0..20 {
                list.key(K::Down);
            }
            let place = |list: &List| {
                (
                    list.rows[list.top].0.clone(),
                    list.rows[list.selected].0.clone(),
                )
            };
            let was = if picks { ("16", "20") } else { ("20", "0") };
            assert_eq!(place(&list), (was.0.into(), was.1.into()));
            // Its rows move, and the first one in view goes.
            list.set(rows(
                &(0..50)
                    .rev()
                    .filter(|i| i.to_string() != was.0)
                    .collect::<Vec<_>>(),
            ));
            let next = if picks { "17" } else { "21" };
            assert_eq!(place(&list), (next.into(), was.1.into()));
            list.key(K::End);
            assert_eq!(list.top, 44);
            list.key(K::PageUp);
            assert_eq!(
                (list.top, list.selected),
                if picks { (39, 43) } else { (39, 48) }
            );
        }
    }

    #[test]
    fn each_size_shows_what_fits() {
        let config = toml::from_str(
            "[terminal.monitor.desktop_panel]\npoll_s = 1000\noverview_columns = 78\noverview_rows = 8",
        );
        let request = json!({"colors": {"bg": "Black", "fg": "White", "accent": "Cyan"}});
        let mut panel = Panel::new(&request, None, &config.unwrap()).unwrap();
        panel.apply(0, Some(vec![row("cpu", "CPU", "7%")]));
        panel.apply(1, Some(vec![row("t", "4", "P1 · Do it")]));
        // Without the device the last facts are not facts any more.
        panel.apply(
            2,
            Some(vec![
                row("daemon", "Input daemon", "Online"),
                row(TARGET, "Desktop target", "x"),
            ]),
        );
        panel.apply(2, None);
        panel.glyphs = GlyphMode::Unicode;
        panel.log = LogView::new(10);
        panel
            .log
            .push(crate::logview::Entry::new("", "a line", Role::Fg), false);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for (code, (w, h), shown, hidden) in [
            (
                K::F(1),
                (120, 18),
                &["F1 Agents", "CPU", "7%", "│"][..],
                "a line",
            ),
            (K::F(1), (77, 18), &["F5 Input"], "CPU"),
            (K::F(1), (120, 7), &["F5 Input"], "CPU"),
            (K::Char('4'), (60, 12), &["CPU", "7%"], "Do it"),
            (K::Char('1'), (40, 6), &["Agents", "a line"], "F1"),
            (
                K::Char('2'),
                (60, 12),
                &["Ready tasks: 1 · read-only", "Ready work", "P1 · Do it"],
                "CPU",
            ),
            (K::Enter, (60, 12), &["Close (Esc)", "Do it"], "CPU"),
            (K::Esc, (60, 12), &["Ready work"], "Close"),
            (
                K::Char('3'),
                (60, 12),
                &[LOST, "Unknown", "Unavailable"],
                "Online",
            ),
            (K::F(4), (20, 4), &["P1 · Do"], "Ready"),
            (K::F(4), (8, 2), &["A", "S"], "Ag"),
            (K::Esc, (1, 1), &[], "S"),
        ] {
            panel.key(key(code));
            let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            term.draw(|f| panel.draw(f)).unwrap();
            let text = term.backend().to_string();
            for part in shown {
                assert!(text.contains(part), "{code} {w}x{h}: {part}\n{text}");
            }
            assert!(!text.contains(hidden), "{code} {w}x{h}: {hidden}\n{text}");
        }

        // The tabs answer to clicks, and nobody at the desktop ends the collectors.
        let click = |column| MouseEvent {
            kind: M::Down(MouseButton::Left),
            column,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        panel.size = Size::new(60, 12);
        for (column, view) in [
            (0, AGENTS),
            (12, SYSTEM),
            (59, INPUT),
            (23, SYSTEM),
            (24, LOGS),
        ] {
            panel.mouse(click(column));
            assert_eq!(panel.view, view, "{column}");
        }
        panel.pause(true);
        assert!(!panel.collect().unwrap() && panel.feed.is_none() && panel.logs.is_none());
    }
}
