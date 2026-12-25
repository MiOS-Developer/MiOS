// AI-hint: The mios-mon entry: picks the workspace view its arguments ask for and runs the agent client chooser.
// AI-related: usr/libexec/mios/mios-mon.py, usr/lib/mios/mios_agent_tui.py, tools/native/mios-mon/src/feed.rs, tools/native/mios-mon/src/sys/mod.rs
use crate::{config, feed, panel, selector, snapshot, sys, theme::GlyphMode, workspace};
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind as M,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{prelude::*, widgets::Paragraph};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, IsTerminal, Write},
    path::Path,
    process::ExitStatus,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::Duration,
};

/// Runs when called as mios-mon or mios-mon.py, or as `HOST run mios-mon ARGS`; None for every other call.
pub fn dispatch(argv: &[String]) -> Option<u8> {
    let base = Path::new(argv.first()?).file_name()?.to_str()?;
    let base = base.strip_suffix(".exe").unwrap_or(base);
    let args = match base {
        "mios-mon" | "mios-mon.py" => &argv[1..],
        _ if argv.get(1).map(String::as_str) == Some("run")
            && matches!(
                argv.get(2).map(String::as_str),
                Some("mios-mon" | "mios-mon.py")
            ) =>
        {
            &argv[3..]
        }
        _ => return None,
    };
    Some(main(args))
}

const USAGE: &str = "usage: mios-mon.py [-h] [--mini] [--dash] [--monitor] [--pipeline] [--ai]
                   [--tab {global,build,flash,ai}] [--ui-mode {clients,agents}]
                   [--desktop-panel] [--client-chooser] [--root ROOT] [--once]";
/// Every option with the values it takes: None for a flag, an empty list for any value.
const OPTIONS: [(&str, Option<&[&str]>); 14] = [
    ("--help", None),
    ("--mini", None),
    ("--metal", None),
    ("--dash", None),
    ("--monitor", None),
    ("--pipeline", None),
    ("--ai", None),
    ("--tab", Some(&["global", "build", "flash", "ai"])),
    ("--ui-mode", Some(&["clients", "agents"])),
    ("--desktop-panel", None),
    ("--client-chooser", None),
    ("--root", Some(&[])),
    ("--ui-request-stdin", None),
    ("--once", None),
];

#[derive(Debug, PartialEq)]
enum View {
    /// The chooser; true when it offers no way to the monitor views.
    Clients(bool),
    Monitor(&'static str),
    /// The panel of the terminal desktop.
    Panel,
    /// Printed once; true for the whole dashboard, false for the compact one.
    Static(bool),
    Help,
}
/// What a command line asks for.
#[derive(Debug, PartialEq)]
struct Call {
    view: View,
    /// The request is on stdin.
    piped: bool,
    /// The system root whose tasks the panel lists.
    root: Option<String>,
}
impl From<View> for Call {
    fn from(view: View) -> Self {
        Call {
            view,
            piped: false,
            root: None,
        }
    }
}
/// What ARGS and the environment's display mode ask for.
fn parse(args: &[String], env: impl Fn(&str) -> bool) -> Result<Call, (u8, String)> {
    let usage = |text: String| (2, format!("{USAGE}\nmios-mon.py: error: {text}"));
    let mut set: HashMap<&str, &str> = HashMap::new();
    let mut words = Vec::new();
    let mut it = args.iter().map(String::as_str).peekable();
    // A leading dash still makes a value when it is a number or holds a space, as the previous parser read it.
    let value_like = |v: &str| {
        !v.starts_with('-')
            || v.contains(' ')
            || v[1..].bytes().all(|b| b.is_ascii_digit() || b == b'.')
    };
    while let Some(arg) = it.next() {
        if arg == "--" {
            words.extend(it.by_ref().map(str::to_lowercase));
            break;
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(n, v)| (n, Some(v)));
        let name = if name == "-h" { "--help" } else { name };
        let mut found: Vec<_> = OPTIONS
            .iter()
            .filter(|(o, _)| name.len() > 2 && o.starts_with(name))
            .collect();
        if let Some(exact) = found.iter().position(|(o, _)| *o == name) {
            found = vec![found[exact]];
        }
        let (option, values) = match found[..] {
            [] => {
                words.push(arg.to_lowercase());
                continue;
            }
            [one] => *one,
            _ => {
                let names: Vec<_> = found.iter().map(|(o, _)| *o).collect();
                return Err(usage(format!(
                    "ambiguous option: {arg} could match {}",
                    names.join(", ")
                )));
            }
        };
        let value = match (values, inline) {
            (None, None) => "",
            (None, Some(v)) => {
                return Err(usage(format!(
                    "argument {option}: ignored explicit argument '{v}'"
                )))
            }
            (Some(_), Some(v)) => v,
            (Some(_), None) => it
                .next_if(|v| value_like(v))
                .ok_or_else(|| usage(format!("argument {option}: expected one argument")))?,
        };
        if let Some(allowed) = values.filter(|v| !v.is_empty() && !v.contains(&value)) {
            return Err(usage(format!(
                "argument {option}: invalid choice: '{value}' (choose from '{}')",
                allowed.join("', '")
            )));
        }
        if option == "--help" {
            return Ok(View::Help.into());
        }
        set.insert(option, value);
    }
    let has = |o: &str| set.contains_key(o);
    let is = |o: &str, v: &str| set.get(o) == Some(&v);
    let lean = has("--client-chooser");
    if lean && (has("--desktop-panel") || is("--ui-mode", "agents")) {
        return Err(usage(
            "--client-chooser requires the clients view and excludes --desktop-panel".into(),
        ));
    }
    let word = |w: &str| words.iter().any(|x| x == w);
    // The chooser and the panel win over the display modes, as they always did; --once prints in any case.
    let modes = !lean && !has("--desktop-panel");
    let mini = ["--mini", "--metal"].into_iter().any(has)
        || ["-mini", "--metal", "-metal"].into_iter().any(word)
        || env("MIOS_COMPACT");
    let dash = modes && !mini && (has("--dash") || word("-dash") || env("MIOS_DASH_SERVICES"));
    if dash || modes && mini || has("--once") {
        return Ok(View::Static(dash).into());
    }
    let ai = has("--ai") || word("ai") || is("--tab", "ai");
    let view = if lean {
        View::Clients(true)
    } else if has("--desktop-panel") {
        View::Panel
    } else if ai && !has("--ui-mode") {
        View::Monitor("ai")
    } else if has("--pipeline") || is("--tab", "build") {
        View::Monitor("build")
    } else {
        match set.get("--ui-mode") {
            Some(&"clients") => View::Clients(false),
            Some(_) => View::Monitor("agents"),
            None if is("--tab", "flash") => View::Monitor("flash"),
            None => View::Monitor("system"),
        }
    };
    Ok(Call {
        view,
        piped: has("--ui-request-stdin"),
        root: set.get("--root").map(|root| (*root).to_owned()),
    })
}

pub fn main(args: &[String]) -> u8 {
    if let Some(("--selector", args)) = args.split_first().map(|(a, rest)| (a.as_str(), rest)) {
        return selector::main(args);
    }
    let on = |name: &str| std::env::var(name).is_ok_and(|v| v == "1");
    let call = match parse(args, on) {
        Ok(call) => call,
        Err((code, text)) => {
            eprintln!("{text}");
            return code;
        }
    };
    let pane = std::env::var_os("TMUX_PANE").is_some();
    let shown = match call.view {
        View::Help => {
            println!("{USAGE}");
            Ok(())
        }
        View::Static(dash) => snapshot::show(dash),
        view => {
            // Outside tmux the monitor leads to the chooser, which starts clients.
            if matches!(view, View::Clients(_)) || !pane && matches!(view, View::Monitor(_)) {
                sys::hold_interrupt(args);
            }
            request(call.piped).and_then(|request| {
                if !io::stdout().is_terminal() {
                    return Err(io::Error::other("this view needs a terminal"));
                }
                match view {
                    View::Panel => panel::show(&request, call.root),
                    View::Monitor(page) => choose(&request, false, Some(page)),
                    view => choose(&request, view == View::Clients(true), None),
                }
            })
        }
    };
    match shown {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mios-mon: {e}");
            1
        }
    }
}

fn request(piped: bool) -> io::Result<Value> {
    if piped {
        let mut request: Value = serde_json::from_reader(io::stdin().lock())
            .map_err(|e| io::Error::other(format!("the request on stdin is not JSON: {e}")))?;
        if request.is_null() {
            request = json!({});
        }
        if !request.is_object() {
            return Err(io::Error::other(
                "the request on stdin is not a JSON object",
            ));
        }
        sys::terminal_stdin()?;
        return Ok(request);
    }
    Ok(probe().unwrap_or_else(|_| {
        let data = serde_json::to_value(config()).ok();
        data.as_ref().and_then(offline).unwrap_or_else(|| json!({}))
    }))
}
/// The request the configuration alone gives; None when its client list is malformed.
fn offline(data: &Value) -> Option<Value> {
    let mut agents = match &data["agent_cli"]["tools"] {
        Value::Null => Vec::new(),
        tools => tools.as_array()?.clone(),
    };
    for row in &mut agents {
        row.as_object_mut()?.insert("installed".into(), true.into());
    }
    let mut colors = data["colors"].clone();
    if let Some(colors) = colors.as_object_mut() {
        // The views use the success colour where a request names no surface.
        colors.remove("primary_surface");
    }
    Some(json!({"workspace": data["mcp"]["tmux"]["workspace"], "colors": colors, "agents": agents}))
}
/// The server's executable checks, read without starting a CLI or an observation stream.
fn probe() -> io::Result<Value> {
    let (_stop, halt) = sys::stop_signal()?;
    match halt.output(&mut sys::monitor_request()?, "", Duration::from_secs(15)) {
        Some((0, text)) => Ok(serde_json::from_str(&text)?),
        _ => Err(io::Error::other("the monitor request failed")),
    }
}

/// One monitor view, until the operator leaves it; true when the chooser is next, which FROM a chooser and outside
/// tmux is the clients page. The previous SCREEN stays up until this one can draw.
fn monitor(
    request: &Value,
    page: &'static str,
    from: bool,
    screen: Option<Screen>,
) -> io::Result<bool> {
    let pane = std::env::var_os("TMUX_PANE").is_some();
    let ai = page == "ai";
    let workers = request["observation_command"].is_array();
    let opening = workspace::Opening {
        page: if ai { "agents" } else { page },
        inventory: ai || !pane || !workers,
        chooser: from || !pane,
        pane,
    };
    let feed = feed::start(request, opening.number())?;
    drop(screen);
    workspace::show(feed.frames, &feed.colors, opening, &feed.logs, &feed.wish)
}

#[derive(Debug, PartialEq)]
enum Step {
    Stay,
    Quit,
    Launch(String),
    Monitor(&'static str),
}
struct Chooser {
    agents: Vec<Value>,
    colors: Value,
    lean: bool,
    input: String,
    /// Characters of the input before its cursor.
    at: usize,
    /// The keyboard drives the table, not the input.
    table: bool,
    cursor: usize,
    offset: usize,
    status: &'static str,
    probing: Option<Receiver<io::Result<Value>>>,
    /// Where the left button went down.
    pressed: Option<Position>,
    /// Where the last frame put the client rows, the input, and the lines a touch screen taps to change views.
    rows: Rect,
    field: Rect,
    taps: [Rect; 2],
}
fn name(row: &Value) -> &str {
    row["name"].as_str().unwrap_or("")
}
fn launchable(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 32
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}
impl Chooser {
    fn new(request: &Value, lean: bool) -> Self {
        let agents = request["agents"].as_array().into_iter().flatten();
        Chooser {
            agents: agents.filter(|a| launchable(name(a))).cloned().collect(),
            colors: request["colors"].clone(),
            lean,
            input: String::new(),
            at: 0,
            table: false,
            cursor: 0,
            offset: 0,
            status: "Arrows + Enter · F1 refresh",
            probing: None,
            pressed: None,
            rows: Rect::default(),
            field: Rect::default(),
            taps: [Rect::default(); 2],
        }
    }
    fn view(&mut self, start: &'static str) -> Step {
        if self.lean {
            self.table = false;
            return Step::Stay;
        }
        Step::Monitor(start)
    }
    fn select(&mut self, client: &str) -> Step {
        let ready = |a: &Value| name(a) == client && a["installed"] == true;
        if self.agents.iter().any(ready) {
            return Step::Launch(client.into());
        }
        self.status = "Choose an installed client";
        Step::Stay
    }
    fn move_to(&mut self, row: usize) {
        let page = usize::from(self.rows.height).max(1);
        self.cursor = row.min(self.agents.len().saturating_sub(1));
        self.offset = self
            .offset
            .clamp((self.cursor + 1).saturating_sub(page), self.cursor);
    }
    /// Recheck only when asked. The chooser's names and their numbers stay as they are.
    fn refresh(&mut self, probe: impl FnOnce() -> io::Result<Value> + Send + 'static) {
        if self.probing.is_none() {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || tx.send(probe()));
            self.probing = Some(rx);
            self.status = "Checking clients…";
        }
    }
    /// Takes in a finished recheck; true when the screen changed.
    fn refreshed(&mut self) -> bool {
        let found = match self.probing.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => return false,
            Some(found) => found.ok().and_then(Result::ok),
        };
        self.probing = None;
        let installed: Option<HashMap<String, bool>> = found.and_then(|v| {
            v["agents"]
                .as_array()?
                .iter()
                .map(|a| Some((a["name"].as_str()?.to_owned(), a["installed"].as_bool()?)))
                .collect()
        });
        let Some(installed) = installed else {
            self.status = "Refresh failed · F1 retry";
            return true;
        };
        for row in &mut self.agents {
            row["installed"] = installed.get(name(row)).copied().unwrap_or(false).into();
        }
        self.status = "Clients updated · F1 refresh";
        true
    }
    fn key(&mut self, key: KeyEvent) -> Step {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            K::Esc => return Step::Quit,
            K::Char('q') if ctrl => return Step::Quit,
            K::Char('c') if ctrl => self.status = "Press ctrl+q to quit",
            K::F(1) => self.refresh(probe),
            K::F(2) => return self.view("agents"),
            K::Right if ctrl => return self.view("agents"),
            K::F(3) => return self.view("system"),
            K::F(4) => return self.view("build"),
            K::F(5) => return self.view("flash"),
            K::Left if ctrl => return self.view("flash"),
            K::Tab | K::BackTab => self.table = !self.table,
            code if self.table => return self.table_key(code, ctrl),
            K::Up | K::Down => self.table = true,
            K::Enter => {
                let mut value = self.input.trim().to_lowercase();
                if value.bytes().all(|b| b.is_ascii_digit()) {
                    let row = value.parse().ok().and_then(|n: usize| n.checked_sub(1));
                    if let Some(row) = row.and_then(|n| self.agents.get(n)) {
                        value = name(row).into();
                    }
                }
                return self.select(&value);
            }
            code => self.edit(code, ctrl),
        }
        Step::Stay
    }
    fn table_key(&mut self, code: K, ctrl: bool) -> Step {
        let page = usize::from(self.rows.height).max(1);
        match code {
            K::Char('q') => return Step::Quit,
            K::Char('1') => return self.view("system"),
            K::Char('2') => return self.view("build"),
            K::Char('3') => return self.view("flash"),
            K::Char('4') => return self.view("agents"),
            K::Up => self.move_to(self.cursor.saturating_sub(1)),
            K::Down => self.move_to(self.cursor + 1),
            K::PageUp => self.move_to(self.cursor.saturating_sub(page)),
            K::PageDown => self.move_to(self.cursor + page),
            K::Home if ctrl => self.move_to(0),
            K::End if ctrl => self.move_to(usize::MAX),
            K::Enter => return self.highlighted(),
            _ => (),
        }
        Step::Stay
    }
    fn highlighted(&mut self) -> Step {
        let client = self.agents.get(self.cursor).map(|a| name(a).to_owned());
        client.map_or(Step::Stay, |client| self.select(&client))
    }
    fn edit(&mut self, code: K, ctrl: bool) {
        let byte = |text: &str, at: usize| text.char_indices().nth(at).map_or(text.len(), |c| c.0);
        let at = byte(&self.input, self.at);
        match code {
            K::Char('u') if ctrl => {
                self.input.drain(..at);
                self.at = 0;
            }
            K::Char('k') if ctrl => self.input.truncate(at),
            K::Char('w') if ctrl => {
                let word = self.input[..at].trim_end();
                let start = word.rfind(char::is_whitespace).map_or(0, |i| {
                    i + word[i..].chars().next().map_or(0, char::len_utf8)
                });
                self.at = self.input[..start].chars().count();
                self.input.drain(start..at);
            }
            K::Char('a') if ctrl => self.at = 0,
            K::Char('e') if ctrl => self.at = self.input.chars().count(),
            K::Char('d') if ctrl => self.edit(K::Delete, false),
            K::Char(c) if !ctrl => {
                self.input.insert(at, c);
                self.at += 1;
            }
            K::Backspace if self.at > 0 => {
                self.at -= 1;
                self.input.remove(byte(&self.input, self.at));
            }
            K::Delete if at < self.input.len() => {
                self.input.remove(at);
            }
            K::Left => self.at = self.at.saturating_sub(1),
            K::Right if at < self.input.len() => self.at += 1,
            K::Home => self.at = 0,
            K::End => self.at = self.input.chars().count(),
            _ => (),
        }
    }
    /// Only the first pasted line, as text: a line end in it must not launch, nor a control key act.
    fn paste(&mut self, text: &str) {
        if !self.table {
            let line = text.split(['\r', '\n']).next().unwrap_or("");
            let line: String = line.chars().filter(|c| !c.is_control()).collect();
            let rest: String = self.input.chars().skip(self.at).collect();
            self.input.truncate(self.input.len() - rest.len());
            self.input += &line;
            self.at = self.input.chars().count();
            self.input += &rest;
        }
    }
    fn mouse(&mut self, mouse: MouseEvent) -> Step {
        let at = Position::new(mouse.column, mouse.row);
        let last = self.agents.len().saturating_sub(self.rows.height.into());
        match mouse.kind {
            M::ScrollDown => self.offset = (self.offset + 1).min(last),
            M::ScrollUp => self.offset = self.offset.saturating_sub(1),
            M::Down(MouseButton::Left) => {
                self.pressed = Some(at);
                self.table = self.rows.contains(at) || self.table && !self.field.contains(at);
            }
            // A tap acts when it ends, so that no mouse report is left over for the client to read as typing.
            M::Up(MouseButton::Left) => {
                let Some(from) = self.pressed.take() else {
                    return Step::Stay;
                };
                let within = |area: &Rect| area.contains(from) && area.contains(at);
                let row = self.offset + usize::from(at.y.saturating_sub(self.rows.y));
                if within(&self.rows) && row < self.agents.len() {
                    self.cursor = row;
                    return self.highlighted();
                }
                // A phone has no function keys and shows no view names.
                if !self.lean && self.taps.iter().any(within) {
                    return Step::Monitor("agents");
                }
            }
            _ => (),
        }
        Step::Stay
    }
    fn draw(&mut self, f: &mut Frame) {
        let ink = |k: &str| {
            let color = self.colors[k].as_str().and_then(|c| c.parse().ok());
            color.unwrap_or(Color::Reset)
        };
        let (fg, bar) = (ink("fg"), Style::new().bg(ink("accent")).fg(ink("fg")));
        let all = f.area();
        f.render_widget(Paragraph::new("").style(Style::new().bg(ink("bg"))), all);
        let compact = all.width < 95 || all.height < 28;
        let [title, body, help] = Layout::vertical([
            Constraint::Length((!self.lean && !compact).into()),
            Constraint::Fill(1),
            Constraint::Length((!self.lean && all.height > 5).into()),
        ])
        .areas(all);
        f.render_widget(
            Paragraph::new(" MiOS Monitor · Clients").style(bar.bold()),
            title,
        );
        f.render_widget(
            Line::from(" F1–F5 views · Ctrl+←/→ · Esc quit").fg(fg),
            help,
        );
        let body = body.inner(Margin::new(1, 0));
        let [intro, head, rows, field, status] = Layout::vertical([
            Constraint::Length(if body.height >= 5 { 2 } else { 0 }),
            Constraint::Length((body.height >= 4).into()),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length((body.height >= 2).into()),
        ])
        .areas(body);
        f.render_widget(
            Paragraph::new("Choose a head CLI.\nMCP connects visible workers.").fg(fg),
            intro,
        );
        let line = |n: &str, client: &str, tools: &str| {
            Line::from(format!(" {n:<2}  {client:<10.10}  {tools:<8} "))
        };
        f.render_widget(line("#", "Client", "Tools").style(bar.bold()), head);
        // Resizing keeps the highlighted row in sight; the wheel may leave it.
        if self.rows.height != rows.height {
            self.rows = rows;
            let page = usize::from(rows.height).max(1);
            self.offset = self
                .offset
                .clamp((self.cursor + 1).saturating_sub(page), self.cursor);
        }
        let shown = self.agents.iter().enumerate().skip(self.offset);
        for ((i, agent), area) in shown.zip(rows.rows()) {
            let tools = if agent["installed"] != true {
                "Missing"
            } else if agent["mcp"] == true {
                "MCP"
            } else {
                "CLI"
            };
            let row = line(&(i + 1).to_string(), name(agent), tools);
            let style = if i == self.cursor { bar } else { fg.into() };
            f.render_widget(row.style(style), area);
        }
        let hint = self.input.is_empty();
        let text = if hint {
            "Client number / name"
        } else {
            &self.input
        };
        let color = ink(if hint { "subtle" } else { "fg" });
        let before: String = self.input.chars().take(self.at).collect();
        let column = Span::raw(before).width().min(usize::from(u16::MAX) - 1) as u16;
        let scroll = (column + 1).saturating_sub(field.width);
        f.render_widget(Paragraph::new(text).fg(color).scroll((0, scroll)), field);
        if !self.table && field.width > 0 {
            f.set_cursor_position((field.x + column - scroll, field.y));
        }
        f.render_widget(Line::from(self.status).fg(ink("warning")), status);
        (self.rows, self.field) = (rows, field);
        self.taps = if compact {
            [intro, status]
        } else {
            [Rect::default(); 2]
        };
    }
}

/// The terminal as a view needs it; dropping it gives the terminal back.
pub struct Screen;
impl Screen {
    pub fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let screen = Screen;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(screen)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        let _ = terminal::disable_raw_mode();
    }
}

/// A translucent terminal shows through the chooser, so its own background stays.
fn translucent(config: &toml::Value) -> bool {
    let theme = |k| config.get("theme").and_then(|t| t.get(k));
    theme("acrylic").and_then(toml::Value::as_bool) == Some(true)
        && theme("opacity")
            .and_then(toml::Value::as_integer)
            .is_some_and(|o| o < 100)
}
/// The chooser, or the monitor's PAGE first, until the operator leaves.
fn choose(request: &Value, lean: bool, page: Option<&'static str>) -> io::Result<()> {
    if let Some(page) = page {
        if !monitor(request, page, false, None)? {
            return Ok(());
        }
    }
    let clear = translucent(&config());
    let new = || {
        let mut chooser = Chooser::new(request, lean);
        if clear && chooser.colors.is_object() {
            chooser.colors["bg"] = Value::Null;
        }
        chooser
    };
    let mut chooser = new();
    if page.is_some() {
        chooser.refresh(probe);
    }
    loop {
        let screen = Screen::enter()?;
        match pick(&mut chooser)? {
            Step::Launch(client) => {
                drop(screen);
                launch(&client, sys::AGENTS);
                chooser = new();
            }
            Step::Monitor(page) => match monitor(request, page, true, Some(screen)) {
                Ok(true) => chooser.refresh(probe),
                Ok(false) => return Ok(()),
                Err(e) => {
                    eprintln!("mios-mon: {e}");
                    chooser.status = "Monitor unavailable";
                }
            },
            _ => return Ok(()),
        }
    }
}
/// Shows the chooser until it asks for something this screen does not do itself.
fn pick(chooser: &mut Chooser) -> io::Result<Step> {
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let glyphs = GlyphMode::detect();
    let draw = |f: &mut Frame, chooser: &mut Chooser| {
        chooser.draw(f);
        glyphs.plain(f.buffer_mut());
    };
    loop {
        term.draw(|f| draw(f, chooser))?;
        // Only a running recheck needs a timeout: nothing else changes without an event.
        while chooser.probing.is_some() && !event::poll(Duration::from_millis(100))? {
            if chooser.refreshed() {
                term.draw(|f| draw(f, chooser))?;
            }
        }
        let step = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => chooser.key(key),
            Event::Mouse(mouse) => chooser.mouse(mouse),
            Event::Paste(text) => {
                chooser.paste(&text);
                Step::Stay
            }
            _ => Step::Stay,
        };
        if step != Step::Stay {
            return Ok(step);
        }
    }
}

/// Runs the client on the real terminal and lets the operator read a failed launch before the chooser returns.
/// All three streams are inherited: captured output breaks a sign-in, and replaying it can leak one.
fn launch(client: &str, program: &str) {
    while let Some(message) = failure(client, sys::run_client(client, program)) {
        eprintln!("{message}");
        if !(io::stdin().is_terminal() && io::stdout().is_terminal() && retry().unwrap_or(false)) {
            return;
        }
    }
}
/// What to tell the operator; None after a normal end or an interrupt.
fn failure(client: &str, ended: io::Result<ExitStatus>) -> Option<String> {
    let status = match ended {
        Ok(status) => status,
        Err(e) => {
            let kind = match e.kind() {
                io::ErrorKind::NotFound => "FileNotFoundError",
                io::ErrorKind::PermissionDenied => "PermissionError",
                _ => "OSError",
            };
            return Some(format!("Could not start {client} ({kind})."));
        }
    };
    match (status.code(), sys::signal(status)) {
        (Some(0 | 130), _) | (_, Some(2)) => None,
        (Some(code), _) => Some(format!("{client} exited with status {code}.")),
        (_, signal) => Some(format!(
            "{client} stopped on signal {}.",
            signal.unwrap_or(0)
        )),
    }
}
/// Read in raw mode, because the held Ctrl-C must still leave the question.
fn retry() -> io::Result<bool> {
    print!("R then Enter to retry, or Enter to return to the client list. ");
    io::stdout().flush()?;
    terminal::enable_raw_mode()?;
    let mut answer = String::new();
    let end = loop {
        match event::read() {
            Err(e) => break Err(e),
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                K::Enter => break Ok(()),
                K::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    answer.clear();
                    break Ok(());
                }
                K::Backspace if answer.pop().is_some() => print!("\x08 \x08"),
                K::Char(c) if answer.len() < 32 => {
                    answer.push(c);
                    print!("{c}");
                }
                _ => (),
            },
            Ok(_) => (),
        }
        let _ = io::stdout().flush();
    };
    terminal::disable_raw_mode()?;
    println!();
    end.map(|()| matches!(&*answer.trim().to_lowercase(), "r" | "retry"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, buffer::Cell};
    use std::{fs, os::unix::fs::PermissionsExt};

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }
    fn chooser(lean: bool) -> Chooser {
        let mut agents = vec![
            json!({"name": "claude", "installed": true, "mcp": true}),
            json!({"name": "codex", "installed": false}),
            json!({"name": "opencode", "installed": true}),
            json!({"name": "bad;x", "installed": true}),
        ];
        agents.extend((0..6).map(|i| json!({"name": format!("tool{i}"), "installed": true})));
        let colors =
            json!({"bg": "#010203", "fg": "#040506", "accent": "#070809", "warning": "#0a0b0c"});
        Chooser::new(&json!({"agents": agents, "colors": colors}), lean)
    }
    fn frame(chooser: &mut Chooser, w: u16, h: u16) -> Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| chooser.draw(f)).unwrap();
        term.backend().buffer().clone()
    }
    fn text(buffer: &Buffer) -> Vec<String> {
        let rows = buffer.content().chunks(buffer.area.width.into());
        rows.map(|r| r.iter().map(Cell::symbol).collect::<String>())
            .map(|r| r.trim_end().to_owned())
            .collect()
    }
    fn press(chooser: &mut Chooser, code: K) -> Step {
        chooser.key(KeyEvent::new(code, KeyModifiers::NONE))
    }
    fn enter(chooser: &mut Chooser, typed: &str) -> Step {
        chooser.edit(K::End, false);
        chooser.edit(K::Char('u'), true);
        for c in typed.chars() {
            press(chooser, K::Char(c));
        }
        press(chooser, K::Enter)
    }

    #[test]
    fn arguments_configuration_and_child_processes() {
        let none = |_: &str| false;
        let mon = View::Monitor;
        for (line, view, piped) in [
            ("", mon("system"), false),
            ("--tab global --monitor --root /x", mon("system"), false),
            ("--tab=build", mon("build"), false),
            ("--pipe extra", mon("build"), false),
            ("--tab flash", mon("flash"), false),
            ("--tab flash --ui-mode agents", mon("agents"), false),
            ("--ui-mode agents --ui-request-stdin", mon("agents"), true),
            ("--ui-mode clients", View::Clients(false), false),
            (
                "--ui-mode clients --ui-request-stdin --client-chooser",
                View::Clients(true),
                true,
            ),
            ("--client-chooser --mini --ai", View::Clients(true), false),
            ("-h --once", View::Help, false),
            ("--mini --dash --ai", View::Static(false), false),
            ("--metal --ui-request-stdin", View::Static(false), false),
            ("-- --METAL", View::Static(false), false),
            ("-DASH --tab ai", View::Static(true), false),
            ("--dash --once", View::Static(true), false),
            ("--once --tab flash", View::Static(false), false),
            ("--client-chooser --dash --once", View::Static(false), false),
            ("--desktop-panel --once", View::Static(false), false),
            ("--root -1 -- --mini", mon("system"), false),
            ("--desktop-panel --mini --ai", View::Panel, false),
            ("--tab ai", mon("ai"), false),
            ("AI --pipeline", mon("ai"), false),
            ("--ai --ui-mode clients", View::Clients(false), false),
        ] {
            let call = parse(&args(line), none).unwrap();
            assert_eq!((call.view, call.piped), (view, piped), "{line}");
        }
        for (line, code, end) in [
            ("--tab", 2, "error: argument --tab: expected one argument"),
            (
                "--tab logs",
                2,
                "error: argument --tab: invalid choice: 'logs' (choose from 'global', 'build', 'flash', 'ai')",
            ),
            (
                "--ui x",
                2,
                "error: ambiguous option: --ui could match --ui-mode, --ui-request-stdin",
            ),
            ("--once=1", 2, "error: argument --once: ignored explicit argument '1'"),
            (
                "--client-chooser --ui-mode agents --once",
                2,
                "error: --client-chooser requires the clients view and excludes --desktop-panel",
            ),
        ] {
            let (got, text) = parse(&args(line), none).unwrap_err();
            assert_eq!(got, code, "{line}");
            assert!(text.ends_with(end), "{line}: {text}");
        }
        for (line, root) in [
            ("--desktop-panel --root /x", Some("/x")),
            ("--desktop-panel", None),
        ] {
            assert_eq!(parse(&args(line), none).unwrap().root.as_deref(), root);
        }
        for (set, line, view) in [
            ("MIOS_COMPACT", "--dash", View::Static(false)),
            ("MIOS_DASH_SERVICES", "", View::Static(true)),
            ("MIOS_COMPACT", "--client-chooser", View::Clients(true)),
        ] {
            let call = parse(&args(line), |name| name == set);
            assert_eq!(call, Ok(view.into()));
        }
        for (line, code) in [
            ("mios-controls uses run", None),
            ("/usr/bin/miosd run mios-monitor", None),
            ("miosd run mios-mon --tab", Some(2)),
            ("/usr/libexec/mios/mios-mon.py --tab", Some(2)),
            ("mios-mon.exe --tab", Some(2)),
        ] {
            assert_eq!(dispatch(&args(line)), code, "{line}");
        }
        let data = json!({"colors": {"success": "#1", "primary_surface": "#2"}});
        assert_eq!(offline(&data).unwrap()["colors"], json!({"success": "#1"}));

        for (config, agents) in [
            (
                json!({"tools": [{"name": "codex"}]}),
                Some(json!([{"name": "codex", "installed": true}])),
            ),
            (json!({"tools": ["codex"]}), None),
            (json!({"tools": {"name": "codex"}}), None),
            (json!(1), Some(json!([]))),
        ] {
            let found = offline(&json!({"agent_cli": config}));
            assert_eq!(found.map(|f| f["agents"].clone()), agents, "{config}");
        }
        for (theme, clear) in [
            ("[theme]\nacrylic = true\nopacity = 50", true),
            ("[theme]\nacrylic = true\nopacity = 100", false),
            ("[theme]\nacrylic = false\nopacity = 50", false),
            ("[theme]\nacrylic = true", false),
            ("", false),
        ] {
            assert_eq!(
                translucent(&toml::from_str(theme).unwrap()),
                clear,
                "{theme}"
            );
        }
        // A launch passes the role and reports how it failed.
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("mios");
        let path = program.to_str().unwrap();
        // Written once: a program another thread's fork still holds open for writing cannot start.
        fs::write(&program, "#!/bin/sh\n. \"$0.body\"\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        for (script, told) in [
            ("[ \"$MIOS_AGENT_ROLE $*\" = 'head agent codex' ]", None),
            ("exit 130", None),
            ("kill -INT $$", None),
            ("exit 69", Some("codex exited with status 69.")),
            ("kill -9 $$", Some("codex stopped on signal 9.")),
        ] {
            fs::write(dir.path().join("mios.body"), script).unwrap();
            assert_eq!(
                failure("codex", sys::run_client("codex", path)).as_deref(),
                told,
                "{script}"
            );
        }
        fs::set_permissions(&program, fs::Permissions::from_mode(0o644)).unwrap();
        let gone = |p| failure("codex", sys::run_client("codex", p)).unwrap();
        assert_eq!(gone(path), "Could not start codex (PermissionError).");
        assert_eq!(
            gone("/nonexistent/mios"),
            "Could not start codex (FileNotFoundError)."
        );
    }

    #[test]
    fn frames_keys_taps_and_refreshes() {
        // The rows are the ones the previous program drew for the same clients, sizes and keys.
        let drawn = |lean, w, h, downs: usize| {
            let mut c = chooser(lean);
            if downs > 0 {
                frame(&mut c, w, h);
            }
            for _ in 0..downs {
                press(&mut c, K::Down);
            }
            // The first arrow only moves the keyboard to the table.
            assert_eq!(c.cursor, downs.saturating_sub(1));
            text(&frame(&mut c, w, h))
        };
        assert_eq!(
            drawn(true, 35, 12, 0),
            [
                " Choose a head CLI.",
                " MCP connects visible workers.",
                "  #   Client      Tools",
                "  1   claude      MCP",
                "  2   codex       Missing",
                "  3   opencode    CLI",
                "  4   tool0       CLI",
                "  5   tool1       CLI",
                "  6   tool2       CLI",
                "  7   tool3       CLI",
                " Client number / name",
                " Arrows + Enter · F1 refresh",
            ]
        );
        assert_eq!(
            drawn(true, 35, 4, 0),
            [
                "  #   Client      Tools",
                "  1   claude      MCP",
                " Client number / name",
                " Arrows + Enter · F1 refresh",
            ]
        );
        assert_eq!(
            drawn(true, 35, 9, 8)[2..7],
            [
                "  #   Client      Tools",
                "  5   tool1       CLI",
                "  6   tool2       CLI",
                "  7   tool3       CLI",
                "  8   tool4       CLI",
            ]
        );
        let full = drawn(false, 60, 14, 0);
        assert_eq!(full[11], " Client number / name");
        assert_eq!(full[13], " F1–F5 views · Ctrl+←/→ · Esc quit");
        let mut c = chooser(true);
        let first = frame(&mut c, 35, 12);
        assert_eq!(first[(2, 3)].bg, Color::Rgb(7, 8, 9));
        assert_eq!(first[(2, 4)].bg, Color::Rgb(1, 2, 3));
        for size in 1..4 {
            let small = drawn(true, 20, size, 0);
            assert!(
                small.iter().any(|l| l.contains("Client number")),
                "{small:?}"
            );
        }
        for odd in [
            json!([1]),
            json!({"agents": [1, {"name": 2}, null], "colors": 3}),
        ] {
            frame(&mut Chooser::new(&odd, false), 30, 8);
        }

        // Only an installed, listed client launches.
        let launch = |client: &str| Step::Launch(client.into());
        let refused = "Choose an installed client";
        for typed in ["2", "99", "0", "", "codex", "bad;x", "unknown", "+1"] {
            c.status = "";
            assert_eq!(enter(&mut c, typed), Step::Stay, "{typed}");
            assert_eq!(c.status, refused, "{typed}");
        }
        for (typed, client) in [("1", "claude"), ("CLAUDE ", "claude"), ("9", "tool5")] {
            assert_eq!(enter(&mut c, typed), launch(client), "{typed}");
        }
        press(&mut c, K::Down);
        press(&mut c, K::Char('x'));
        assert_eq!(c.input, "9");
        assert_eq!(press(&mut c, K::Enter), launch("claude"));

        // One tap starts a client, and only once the button is up again.
        let mut full = chooser(false);
        frame(&mut full, 60, 14);
        let down = M::Down as fn(MouseButton) -> M;
        for (small, kind, column, row, step, cursor, table) in [
            (true, down, 8, 5, Step::Stay, 0, true),
            (true, M::Up, 20, 5, launch("opencode"), 2, true),
            (true, M::Up, 8, 5, Step::Stay, 2, true),
            (true, M::Down, 3, 10, Step::Stay, 2, false),
            (true, M::Up, 8, 5, Step::Stay, 2, false),
            (true, M::Down, 8, 4, Step::Stay, 2, true),
            (true, M::Up, 8, 4, Step::Stay, 1, true),
            (false, M::Down, 5, 0, Step::Stay, 0, false),
            (false, M::Up, 5, 0, Step::Monitor("agents"), 0, false),
        ] {
            let c = if small { &mut c } else { &mut full };
            c.status = "";
            let got = c.mouse(MouseEvent {
                kind: kind(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            });
            assert_eq!(
                (got, c.cursor, c.table),
                (step, cursor, table),
                "tap at {column},{row}"
            );
        }
        assert_eq!(c.status, refused);

        // View keys leave only the full chooser.
        let [mut lean, mut full] = [true, false].map(chooser);
        lean.table = true;
        assert_eq!(press(&mut lean, K::F(2)), Step::Stay);
        assert!(!lean.table);
        assert_eq!(press(&mut lean, K::Esc), Step::Quit);
        for (table, code, step) in [
            (false, K::F(3), Step::Monitor("system")),
            (false, K::Char('4'), Step::Stay),
            (true, K::Char('2'), Step::Monitor("build")),
            (true, K::Char('3'), Step::Monitor("flash")),
            (true, K::F(5), Step::Monitor("flash")),
            (true, K::Char('q'), Step::Quit),
        ] {
            full.table |= table;
            assert_eq!(press(&mut full, code), step, "{code}");
            assert_eq!(full.input == "4", code != K::F(3), "{code}");
        }

        // Input edits at its cursor.
        let mut c = chooser(true);
        let codes = [K::Home, K::Right, K::Char('é'), K::Backspace, K::Char('o')];
        for code in "cdex".chars().map(K::Char).chain(codes) {
            press(&mut c, code);
        }
        assert_eq!((c.input.as_str(), c.at), ("codex", 2));
        press(&mut c, K::Delete);
        assert_eq!(c.input, "coex");

        // A paste types its first line and launches nothing.
        let mut c = chooser(true);
        c.paste("co\x1bdéx\r\nclaude\n");
        assert_eq!((c.input.as_str(), c.at), ("codéx", 5));
        c.table = true;
        c.paste("1");
        assert_eq!(c.input, "codéx");
        c.table = false;
        c.paste(" next words ");
        c.edit(K::Char('w'), true);
        assert_eq!(c.input, "codéx next ");
        c.edit(K::Char('a'), true);
        c.edit(K::Char('d'), true);
        c.edit(K::Right, false);
        c.edit(K::Char('k'), true);
        assert_eq!((c.input.as_str(), c.at), ("o", 1));
        // Wider than a screen coordinate can count.
        c.paste(&"é".repeat(70_000));
        frame(&mut c, 20, 5);

        // A refresh runs once and keeps the list on failure.
        let mut c = chooser(true);
        let settle = |c: &mut Chooser| {
            while !c.refreshed() {
                thread::sleep(Duration::from_millis(1));
            }
        };
        let (go, wait) = mpsc::channel::<()>();
        c.refresh(move || {
            let _ = wait.recv();
            Err(io::Error::other("unavailable"))
        });
        c.refresh(|| unreachable!());
        assert!(!c.refreshed());
        assert_eq!(c.status, "Checking clients…");
        go.send(()).unwrap();
        settle(&mut c);
        assert_eq!(c.status, "Refresh failed · F1 retry");
        assert_eq!(c.agents[0]["installed"], true);
        c.refresh(|| Ok(json!({"agents": [{"name": "codex", "installed": "yes"}]})));
        settle(&mut c);
        assert_eq!(c.status, "Refresh failed · F1 retry");
        c.refresh(|| {
            Ok(json!({"agents": [{"name": "outside", "installed": true}, {"name": "codex", "installed": true}]}))
        });
        settle(&mut c);
        assert_eq!(c.status, "Clients updated · F1 refresh");
        assert_eq!(c.agents.len(), 9);
        assert_eq!(c.agents[0]["installed"], false);
        assert_eq!(c.agents[1]["installed"], true);
    }
}
