// AI-hint: The mios-mon entry: picks the workspace view its arguments ask for and runs the agent client chooser.
// AI-related: usr/libexec/mios/mios-mon.py, usr/lib/mios/mios_agent_tui.py, tools/native/mios-controls/src/feed.rs
use crate::{feed, workspace};
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind as M,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use mios_resolver::layers;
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
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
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
            View::Monitor(start) => monitor(&request, start, None),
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

/// The merged configuration without the layers that cannot be read or parsed: a typing error in one of them
/// must not empty the client list.
fn merged(mut paths: Vec<PathBuf>) -> toml::Value {
    layers::merge_layer_files(&paths)
        .or_else(|_| {
            paths.retain(|p| layers::merge_layer_files(&[p]).is_ok());
            layers::merge_layer_files(&paths)
        })
        .unwrap_or_else(|_| toml::Value::Table(Default::default()))
}
fn config() -> toml::Value {
    merged(layers::resolve_layer_paths(None))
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
        // The keyboard, and every client started from here, must read the terminal and not the spent pipe.
        rustix::stdio::dup2_stdin(fs::File::open("/dev/tty")?)?;
        return Ok(request);
    }
    Ok(probe(SERVER).unwrap_or_else(|_| {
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
    Some(
        json!({"workspace": data["mcp"]["tmux"]["workspace"], "colors": data["colors"], "agents": agents}),
    )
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
        let config = config();
        let python = config.get("mcp").and_then(|m| m.get("python"));
        let mut c = Command::new(python.and_then(toml::Value::as_str).unwrap_or("python3"));
        c.arg(server);
        c
    };
    command.arg("--monitor-request");
    let text = output(command, Duration::from_secs(15))?;
    Ok(serde_json::from_slice(&text)?)
}
/// What COMMAND prints; an error when it fails or has not ended within LIMIT.
fn output(mut command: Command, limit: Duration) -> io::Result<Vec<u8>> {
    let end = Instant::now() + limit;
    let mut child = command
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
    let text = rx.recv_timeout(limit);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if text.is_err() || Instant::now() >= end {
            let _ = child.kill();
            break child.wait()?;
        }
        thread::sleep(Duration::from_millis(5));
    };
    let text = text.map_err(io::Error::other)??;
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    Ok(text)
}

/// One monitor view, until the operator leaves it. The previous SCREEN stays up until this one can draw.
fn monitor(request: &Value, start: &'static str, screen: Option<Screen>) -> io::Result<()> {
    let mut request = request.clone();
    if !request.is_object() {
        request = json!({});
    }
    if !request["observation_command"].is_array()
        || !request["observation_request"]["config"]["max_state_bytes"].is_u64()
    {
        // Without the relay's configuration the agent rows stay stale; the local system rows do not need it.
        request["observation_command"] = json!(["true"]);
        request["observation_request"] = json!({"config": {"max_state_bytes": 0}});
    }
    let feed = feed::start(&request, start == "system")?;
    drop(screen);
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

struct Screen;
impl Screen {
    fn enter() -> io::Result<Self> {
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
fn choose(request: &Value, lean: bool) -> io::Result<()> {
    let clear = translucent(&config());
    let new = || {
        let mut chooser = Chooser::new(request, lean);
        if clear && chooser.colors.is_object() {
            chooser.colors["bg"] = Value::Null;
        }
        chooser
    };
    let mut chooser = new();
    loop {
        let screen = Screen::enter()?;
        match pick(&mut chooser)? {
            Step::Launch(client) => {
                drop(screen);
                launch(&client, AGENTS);
                chooser = new();
            }
            Step::Monitor(start) => {
                if let Err(e) = monitor(request, start, Some(screen)) {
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
            ("--root -1 -- --mini", View::Monitor("system"), false),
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
            ("-- --metal", 64, "--metal is not supported here"),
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
        // One tap starts a client, and only once the button is up again.
        let mouse = |c: &mut Chooser, kind: fn(MouseButton) -> M, x, y| {
            c.mouse(MouseEvent {
                kind: kind(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert_eq!(mouse(&mut c, M::Down, 8, 5), Step::Stay);
        assert_eq!(mouse(&mut c, M::Up, 20, 5), Step::Launch("opencode".into()));
        assert_eq!(c.cursor, 2);
        assert_eq!(mouse(&mut c, M::Up, 8, 5), Step::Stay);
        mouse(&mut c, M::Down, 3, 10);
        assert!(!c.table);
        assert_eq!(mouse(&mut c, M::Up, 8, 5), Step::Stay);
        c.status = "";
        mouse(&mut c, M::Down, 8, 4);
        assert_eq!(mouse(&mut c, M::Up, 8, 4), Step::Stay);
        assert_eq!((c.cursor, c.status), (1, "Choose an installed client"));
        let mut full = chooser(false);
        frame(&mut full, 60, 14);
        mouse(&mut full, M::Down, 5, 0);
        assert_eq!(mouse(&mut full, M::Up, 5, 0), Step::Monitor("agents"));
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
    fn a_paste_types_its_first_line_and_launches_nothing() {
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
    }

    #[test]
    fn odd_configuration_and_requests_never_panic() {
        let tools = |tools: Value| offline(&json!({"agent_cli": {"tools": tools}}));
        assert_eq!(
            tools(json!([{"name": "codex"}])).unwrap()["agents"],
            json!([{"name": "codex", "installed": true}])
        );
        assert_eq!(tools(json!(["codex"])), None);
        assert_eq!(tools(json!({"name": "codex"})), None);
        assert_eq!(
            offline(&json!({"agent_cli": 1})).unwrap()["agents"],
            json!([])
        );
        for odd in [
            json!([1]),
            json!({"agents": [1, {"name": 2}, null], "colors": 3}),
        ] {
            frame(&mut Chooser::new(&odd, false), 30, 8);
        }
    }

    #[test]
    fn a_broken_layer_leaves_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let layer = |name: &str, text: &str| {
            let path = dir.path().join(name);
            fs::write(&path, text).unwrap();
            path
        };
        let vendor = layer("vendor.toml", "[mcp]\npython = \"py\"\n");
        let user = layer("user.toml", "[mcp\n");
        let found = merged(vec![vendor, user]);
        assert_eq!(found["mcp"]["python"].as_str(), Some("py"));
    }

    #[test]
    fn only_a_translucent_theme_keeps_the_terminal_background() {
        for (theme, clear) in [
            ("acrylic = true\nopacity = 50", true),
            ("acrylic = true\nopacity = 100", false),
            ("acrylic = false\nopacity = 50", false),
            ("acrylic = true", false),
        ] {
            let config = toml::from_str(&format!("[theme]\n{theme}")).unwrap();
            assert_eq!(translucent(&config), clear, "{theme}");
        }
        assert!(!translucent(&toml::Value::Table(Default::default())));
    }

    #[test]
    fn a_probe_that_does_not_end_is_stopped() {
        let sh = |script: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            output(c, Duration::from_millis(400))
        };
        assert_eq!(sh("printf ok").unwrap(), b"ok");
        assert!(sh("printf ok; exit 3").is_err());
        let start = Instant::now();
        assert!(sh("exec sleep 20").is_err());
        assert!(sh("printf ok; exec sleep 20 >&-").is_err());
        assert!(start.elapsed() < Duration::from_secs(10));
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
