// AI-hint: The mios-mon entry: picks the workspace view its arguments ask for and runs the agent client chooser.
// AI-related: usr/libexec/mios/mios-mon.py, usr/lib/mios/mios_agent_tui.py, tools/native/mios-controls/src/feed.rs
use crate::{feed, workspace};
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode as K, KeyEvent, KeyEventKind,
        KeyModifiers, MouseButton, MouseEvent, MouseEventKind as M,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{prelude::*, widgets::Paragraph};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{self, IsTerminal, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::Duration,
};

const SERVER: &str = "/usr/libexec/mios/mios-mcp-server";
const AGENTS: &str = "/usr/bin/mios";
const ENV: &str = "/usr/bin/env";

/// Runs when called as mios-mon or mios-mon.py, or as `mios-controls run mios-mon ARGS`; None for every other call.
pub fn dispatch(argv: &[String]) -> Option<u8> {
    let base = argv.first()?.rsplit('/').next()?;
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
    Help,
}
/// The view ARGS and the environment's display mode ask for, and whether the request is on stdin.
fn parse(args: &[String], env: impl Fn(&str) -> bool) -> Result<(View, bool), (u8, String)> {
    let usage = |text: String| (2, format!("{USAGE}\nmios-mon.py: error: {text}"));
    let mut set: HashMap<&str, &str> = HashMap::new();
    let mut words = Vec::new();
    let mut it = args.iter().map(String::as_str).peekable();
    while let Some(arg) = it.next() {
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
                .next_if(|v| !v.starts_with('-') || *v == "-")
                .ok_or_else(|| usage(format!("argument {option}: expected one argument")))?,
        };
        if let Some(allowed) = values.filter(|v| !v.is_empty() && !v.contains(&value)) {
            return Err(usage(format!(
                "argument {option}: invalid choice: '{value}' (choose from '{}')",
                allowed.join("', '")
            )));
        }
        if option == "--help" {
            return Ok((View::Help, false));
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
    // The chooser wins over the display modes, as it always did.
    let refused = [
        ("--once", has("--once")),
        ("--desktop-panel", has("--desktop-panel")),
        ("--mini", !lean && (has("--mini") || word("-mini"))),
        (
            "--metal",
            !lean && (has("--metal") || word("--metal") || word("-metal")),
        ),
        ("MIOS_COMPACT=1", !lean && env("MIOS_COMPACT")),
        ("--dash", !lean && (has("--dash") || word("-dash"))),
        ("MIOS_DASH_SERVICES=1", !lean && env("MIOS_DASH_SERVICES")),
        ("--ai", !lean && (has("--ai") || word("ai"))),
        ("--tab ai", !lean && is("--tab", "ai")),
        ("--tab flash", !lean && is("--tab", "flash")),
    ];
    if let Some((option, _)) = refused.iter().find(|(_, on)| *on) {
        return Err((64, format!("mios-mon: {option} is not supported here")));
    }
    let view = if lean {
        View::Clients(true)
    } else if has("--pipeline") || is("--tab", "build") {
        View::Monitor("build")
    } else {
        match set.get("--ui-mode") {
            Some(&"clients") => View::Clients(false),
            Some(_) => View::Monitor("agents"),
            None => View::Monitor("system"),
        }
    };
    Ok((view, has("--ui-request-stdin")))
}

fn main(args: &[String]) -> u8 {
    let on = |name: &str| std::env::var(name).is_ok_and(|v| v == "1");
    let (view, piped) = match parse(args, on) {
        Ok((View::Help, _)) => {
            println!("{USAGE}");
            return 0;
        }
        Ok(parsed) => parsed,
        Err((code, text)) => {
            eprintln!("{text}");
            return code;
        }
    };
    if matches!(view, View::Clients(_)) {
        hold_interrupt(args);
    }
    let shown = request(piped).and_then(|request| {
        if !io::stdout().is_terminal() {
            return Err(io::Error::other("this view needs a terminal"));
        }
        match view {
            View::Monitor(start) => monitor(&request, start),
            _ => choose(&request, view == View::Clients(true)),
        }
    });
    match shown {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mios-mon: {e}");
            1
        }
    }
}

/// Ctrl-C belongs to the client on the terminal, never to this waiting process. An ignored signal is the only
/// disposition that needs no handler here and it survives exec, so start over with it set; clients get it back.
fn hold_interrupt(args: &[String]) {
    let held = fs::read_to_string("/proc/self/status").is_ok_and(|status| {
        status
            .lines()
            .find_map(|l| u64::from_str_radix(l.strip_prefix("SigIgn:")?.trim(), 16).ok())
            .is_some_and(|mask| mask & 2 != 0)
    });
    if let (false, Ok(exe)) = (held, std::env::current_exe()) {
        // Only returns when it failed; then this process goes on without the protection.
        let _ = Command::new(ENV)
            .arg("--ignore-signal=INT")
            .arg(exe)
            .args(["run", "mios-mon"])
            .args(args)
            .exec();
    }
}

fn config() -> io::Result<toml::Value> {
    mios_resolver::resolve_merged(None, false).map_err(|e| io::Error::other(e.to_string()))
}
fn request(piped: bool) -> io::Result<Value> {
    if piped {
        let request = serde_json::from_reader(io::stdin().lock())
            .map_err(|e| io::Error::other(format!("the request on stdin is not JSON: {e}")))?;
        // The keyboard, and every client started from here, must read the terminal and not the spent pipe.
        rustix::stdio::dup2_stdin(fs::File::open("/dev/tty")?)?;
        return Ok(request);
    }
    Ok(probe(SERVER).unwrap_or_else(|_| {
        let Ok(Ok(mut data)) = config().map(serde_json::to_value) else {
            return json!({});
        };
        let mut agents = data["agent_cli"]["tools"].take();
        for row in agents.as_array_mut().into_iter().flatten() {
            row["installed"] = true.into();
        }
        json!({"workspace": data["mcp"]["tmux"]["workspace"], "colors": data["colors"], "agents": agents})
    }))
}
/// The server's executable checks, read without starting a CLI or an observation stream.
fn probe(server: &str) -> io::Result<Value> {
    let mut magic = [0; 4];
    let native = fs::File::open(server)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok_and(|()| magic == *b"\x7fELF");
    let mut command = if native {
        Command::new(server)
    } else {
        let config = config()?;
        let python = config.get("mcp").and_then(|m| m.get("python"));
        let mut c = Command::new(python.and_then(toml::Value::as_str).unwrap_or("python3"));
        c.arg(server);
        c
    };
    let mut child = command
        .arg("--monitor-request")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (tx, rx) = mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        thread::spawn(move || {
            let mut text = Vec::new();
            let read = out.read_to_end(&mut text).map(|_| text);
            let _ = tx.send(read);
        });
    }
    let text = rx.recv_timeout(Duration::from_secs(15));
    if text.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let text = text.map_err(io::Error::other)??;
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    Ok(serde_json::from_slice(&text)?)
}

/// One monitor view, until the operator leaves it.
fn monitor(request: &Value, start: &'static str) -> io::Result<()> {
    let mut request = request.clone();
    if request["observation_command"].is_null() {
        // Without the relay's configuration the agent rows stay stale; the local system rows do not need it.
        request["observation_command"] = json!(["true"]);
        request["observation_request"] = json!({"config": {"max_state_bytes": 0}});
    }
    let feed = feed::start(&request, start == "system")?;
    match workspace::show(feed.frames, start, feed.journal)? {
        0 => Ok(()),
        code => Err(io::Error::other(format!("the monitor exited ({code})"))),
    }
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
        self.table = self.table && !self.lean;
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
            K::F(1) => self.refresh(|| probe(SERVER)),
            K::F(2) => return self.view("agents"),
            K::Right if ctrl => return self.view("agents"),
            K::F(3) => return self.view("system"),
            K::F(4) => return self.view("build"),
            K::F(5) => return self.flash(),
            K::Left if ctrl => return self.flash(),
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
    fn flash(&mut self) -> Step {
        self.table = self.table && !self.lean;
        if !self.lean {
            self.status = "Flash view: F2, then F5";
        }
        Step::Stay
    }
    fn table_key(&mut self, code: K, ctrl: bool) -> Step {
        let page = usize::from(self.rows.height).max(1);
        match code {
            K::Char('q') => return Step::Quit,
            K::Char('1') => return self.view("system"),
            K::Char('2') => return self.view("build"),
            K::Char('3') => return self.flash(),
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
    fn mouse(&mut self, mouse: MouseEvent) -> Step {
        let at = Position::new(mouse.column, mouse.row);
        let last = self.agents.len().saturating_sub(self.rows.height.into());
        match mouse.kind {
            M::ScrollDown => self.offset = (self.offset + 1).min(last),
            M::ScrollUp => self.offset = self.offset.saturating_sub(1),
            M::Down(MouseButton::Left) if self.rows.contains(at) => {
                let row = self.offset + usize::from(at.y - self.rows.y);
                self.table = true;
                if row == self.cursor {
                    return self.highlighted();
                }
                if row < self.agents.len() {
                    self.cursor = row;
                }
            }
            M::Down(MouseButton::Left) if self.field.contains(at) => self.table = false,
            // A phone has no function keys and shows no view names.
            M::Down(MouseButton::Left)
                if !self.lean && self.taps.iter().any(|t| t.contains(at)) =>
            {
                return Step::Monitor("agents")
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
        let column = Span::raw(before).width() as u16;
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

struct Screen;
impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let screen = Screen;
        execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        Ok(screen)
    }
}
impl Drop for Screen {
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

fn choose(request: &Value, lean: bool) -> io::Result<()> {
    let mut chooser = Chooser::new(request, lean);
    loop {
        match pick(&mut chooser)? {
            Step::Launch(client) => {
                launch(&client, AGENTS);
                chooser = Chooser::new(request, lean);
            }
            Step::Monitor(start) => {
                if let Err(e) = monitor(request, start) {
                    eprintln!("mios-mon: {e}");
                    chooser.status = "Monitor unavailable";
                }
            }
            _ => return Ok(()),
        }
    }
}
/// Shows the chooser until it asks for something this screen does not do itself.
fn pick(chooser: &mut Chooser) -> io::Result<Step> {
    let _screen = Screen::enter()?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    loop {
        term.draw(|f| chooser.draw(f))?;
        // Only a running recheck needs a timeout: nothing else changes without an event.
        while chooser.probing.is_some() && !event::poll(Duration::from_millis(100))? {
            if chooser.refreshed() {
                term.draw(|f| chooser.draw(f))?;
            }
        }
        let step = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => chooser.key(key),
            Event::Mouse(mouse) => chooser.mouse(mouse),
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
    while let Some(message) = failure(client, run(client, program)) {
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
    match (status.code(), status.signal()) {
        (Some(0 | 130), _) | (_, Some(2)) => None,
        (Some(code), _) => Some(format!("{client} exited with status {code}.")),
        (_, signal) => Some(format!(
            "{client} stopped on signal {}.",
            signal.unwrap_or(0)
        )),
    }
}
fn run(client: &str, program: &str) -> io::Result<ExitStatus> {
    // env would report a missing program as an exit status.
    if fs::metadata(Path::new(program))?.permissions().mode() & 0o111 == 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Command::new(ENV)
        .args(["--default-signal=INT", program, "agent", client])
        .env("MIOS_AGENT_ROLE", "head")
        .status()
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
    fn arguments_pick_the_view_or_name_what_is_refused() {
        let none = |_: &str| false;
        for (line, view, piped) in [
            ("", View::Monitor("system"), false),
            (
                "--tab global --monitor --root /x",
                View::Monitor("system"),
                false,
            ),
            ("--tab=build", View::Monitor("build"), false),
            ("--pipe extra", View::Monitor("build"), false),
            (
                "--ui-mode agents --ui-request-stdin",
                View::Monitor("agents"),
                true,
            ),
            ("--ui-mode clients", View::Clients(false), false),
            (
                "--ui-mode clients --ui-request-stdin --client-chooser",
                View::Clients(true),
                true,
            ),
            ("--client-chooser --mini --ai", View::Clients(true), false),
            ("-h --once", View::Help, false),
        ] {
            assert_eq!(parse(&args(line), none), Ok((view, piped)), "{line}");
        }
        for (line, code, end) in [
            ("--mini", 64, "--mini is not supported here"),
            ("--metal", 64, "--metal is not supported here"),
            ("-DASH", 64, "--dash is not supported here"),
            ("--client-chooser --once", 64, "--once is not supported here"),
            ("--desktop-panel --root /", 64, "--desktop-panel is not supported here"),
            ("--tab ai", 64, "--tab ai is not supported here"),
            ("AI", 64, "--ai is not supported here"),
            ("--tab flash", 64, "--tab flash is not supported here"),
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
                "--client-chooser --ui-mode agents",
                2,
                "error: --client-chooser requires the clients view and excludes --desktop-panel",
            ),
        ] {
            let (got, text) = parse(&args(line), none).unwrap_err();
            assert_eq!(got, code, "{line}");
            assert!(text.ends_with(end), "{line}: {text}");
        }
        let compact = |name: &str| name == "MIOS_COMPACT";
        assert_eq!(parse(&[], compact).unwrap_err().0, 64);
        assert!(parse(&args("--client-chooser"), compact).is_ok());
        assert_eq!(dispatch(&args("mios-controls uses run")), None);
    }

    // The rows are the ones the previous program drew for the same clients, sizes and keys.
    #[test]
    fn frames_match_the_previous_chooser() {
        let mut c = chooser(true);
        let first = frame(&mut c, 35, 12);
        assert_eq!(
            text(&first),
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
        assert_eq!(first[(2, 3)].bg, Color::Rgb(7, 8, 9));
        assert_eq!(first[(2, 4)].bg, Color::Rgb(1, 2, 3));
        let mut c = chooser(true);
        assert_eq!(
            text(&frame(&mut c, 35, 4)),
            [
                "  #   Client      Tools",
                "  1   claude      MCP",
                " Client number / name",
                " Arrows + Enter · F1 refresh",
            ]
        );
        // The first arrow only moves the keyboard to the table.
        let mut c = chooser(true);
        frame(&mut c, 35, 9);
        for _ in 0..8 {
            press(&mut c, K::Down);
        }
        assert_eq!(c.cursor, 7);
        assert_eq!(
            text(&frame(&mut c, 35, 9))[2..7],
            [
                "  #   Client      Tools",
                "  5   tool1       CLI",
                "  6   tool2       CLI",
                "  7   tool3       CLI",
                "  8   tool4       CLI",
            ]
        );
        let full = text(&frame(&mut chooser(false), 60, 14));
        assert_eq!(full[11], " Client number / name");
        assert_eq!(full[13], " F1–F5 views · Ctrl+←/→ · Esc quit");
        for size in 1..4 {
            let small = text(&frame(&mut chooser(true), 20, size));
            assert!(
                small.iter().any(|l| l.contains("Client number")),
                "{small:?}"
            );
        }
    }

    #[test]
    fn only_an_installed_listed_client_launches() {
        let mut c = chooser(true);
        frame(&mut c, 35, 12);
        for typed in ["2", "99", "0", "", "codex", "bad;x", "unknown", "+1"] {
            c.status = "";
            assert_eq!(enter(&mut c, typed), Step::Stay, "{typed}");
            assert_eq!(c.status, "Choose an installed client");
        }
        for (typed, client) in [("1", "claude"), ("CLAUDE ", "claude"), ("9", "tool5")] {
            assert_eq!(enter(&mut c, typed), Step::Launch(client.into()));
        }
        press(&mut c, K::Down);
        press(&mut c, K::Char('x'));
        assert_eq!(c.input, "9");
        assert_eq!(press(&mut c, K::Enter), Step::Launch("claude".into()));
        let click = |x, y| MouseEvent {
            kind: M::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(c.mouse(click(8, 5)), Step::Stay);
        assert_eq!(c.cursor, 2);
        assert_eq!(c.mouse(click(20, 5)), Step::Launch("opencode".into()));
        c.mouse(click(3, 10));
        assert!(!c.table);
    }

    #[test]
    fn input_edits_at_its_cursor() {
        let mut c = chooser(true);
        for code in [
            "cdex".chars().map(K::Char).collect(),
            vec![K::Home, K::Right],
        ]
        .concat()
        {
            press(&mut c, code);
        }
        press(&mut c, K::Char('é'));
        press(&mut c, K::Backspace);
        press(&mut c, K::Char('o'));
        assert_eq!((c.input.as_str(), c.at), ("codex", 2));
        press(&mut c, K::Delete);
        assert_eq!(c.input, "coex");
    }

    #[test]
    fn view_keys_leave_only_the_full_chooser() {
        let mut lean = chooser(true);
        lean.table = true;
        assert_eq!(press(&mut lean, K::F(2)), Step::Stay);
        assert!(!lean.table);
        let mut full = chooser(false);
        assert_eq!(press(&mut full, K::F(3)), Step::Monitor("system"));
        assert_eq!(press(&mut full, K::Char('4')), Step::Stay);
        assert_eq!(full.input, "4");
        full.table = true;
        assert_eq!(press(&mut full, K::Char('2')), Step::Monitor("build"));
        assert_eq!(press(&mut full, K::Char('q')), Step::Quit);
        assert_eq!(press(&mut lean, K::Esc), Step::Quit);
    }

    #[test]
    fn refresh_runs_once_and_keeps_the_list_on_failure() {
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

    #[test]
    fn a_launch_passes_the_role_and_reports_how_it_failed() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("mios");
        let path = program.to_str().unwrap();
        // Written once: a program another thread's fork still holds open for writing cannot start.
        fs::write(&program, "#!/bin/sh\n. \"$0.body\"\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let said = |script: &str| {
            fs::write(dir.path().join("mios.body"), script).unwrap();
            failure("codex", run("codex", path))
        };
        assert_eq!(
            said("[ \"$MIOS_AGENT_ROLE $*\" = 'head agent codex' ]"),
            None
        );
        assert_eq!(said("exit 130"), None);
        assert_eq!(said("kill -INT $$"), None);
        assert_eq!(said("exit 69").unwrap(), "codex exited with status 69.");
        assert_eq!(said("kill -9 $$").unwrap(), "codex stopped on signal 9.");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o644)).unwrap();
        let gone = |p| failure("codex", run("codex", p)).unwrap();
        assert_eq!(gone(path), "Could not start codex (PermissionError).");
        assert_eq!(
            gone("/nonexistent/mios"),
            "Could not start codex (FileNotFoundError)."
        );
    }
}
