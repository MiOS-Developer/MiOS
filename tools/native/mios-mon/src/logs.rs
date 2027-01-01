// AI-hint: Log sources of the monitor: the system journal, the current build log and the current flash log.
// AI-related: tools/native/mios-mon/src/feed.rs, tools/native/mios-mon/src/logview.rs, tools/native/mios-mon/src/sys/mod.rs
//! Where the lines of a log box come from. A source collects from `start` until its `Logs` is dropped.
use crate::{
    at,
    feed::{clean, variable, Collector, Guard, Milestones},
    logview::{Entry, LogView},
    sys::{self, stop_signal, Halt},
    theme::Role,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    thread::{self, Builder},
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The journal, the Windows event log, and what a flash job writes meanwhile.
    System,
    Build,
    Flash,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// What follows replaces everything shown.
    Clear,
    Line(Entry),
    /// A last line without its end: the next one takes its place.
    Open(Entry),
    Status(Status),
}
/// What the page says above its log.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: String,
    pub role: Role,
    /// The build step; empty for a flash job.
    pub phase: String,
    /// The name of the log, "-" without one.
    pub log: String,
    /// The USB drive a Windows PC has plugged in, else empty.
    pub drive: String,
}

/// How the settings want logs collected and kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Journal lines to start with, and lines a slow view takes at a time.
    pub batch: usize,
    pub every: Duration,
    /// Lines a box keeps.
    pub rows: usize,
    /// WSL distributions a Windows PC may read, if they run.
    pub distros: Vec<String>,
}
impl Settings {
    pub fn of(config: &toml::Value) -> Self {
        let number = |key, least: usize, vendor| {
            let set = at(config, key).and_then(toml::Value::as_integer);
            set.map_or(vendor, |n| usize::try_from(n).unwrap_or(0))
                .max(least)
        };
        let name = |key| {
            at(config, key)
                .and_then(toml::Value::as_str)
                .filter(|n| !n.is_empty())
        };
        let mut distros = Vec::new();
        for distro in [
            sys::binding()["distro"].as_str().map(str::to_owned),
            name("bootstrap.dev_vm.machine_name").map(|n| format!("podman-{n}")),
            name("bootstrap.dev_vm.wsl_distro").map(str::to_owned),
        ] {
            distros.extend(distro.filter(|d| !distros.contains(d)));
        }
        Settings {
            batch: number("logging.pipeline.batch_size", 1, 50),
            every: Duration::from_secs(number("logging.pipeline.flush_interval_s", 1, 5) as u64),
            rows: number("terminal.scrollback_rows", 100, 9000),
            distros,
        }
    }
    /// An empty box for SOURCE. A build log is kept whole.
    pub fn view(&self, source: Source) -> LogView {
        LogView::new(if source == Source::Build {
            usize::MAX
        } else {
            self.rows
        })
    }
}

/// Events that may wait for a view; the source pauses when it falls behind.
const QUEUE: usize = 8192;
pub struct Logs {
    // Closed before the guard waits for the threads, so none of them stays in a send.
    events: Receiver<Event>,
    _guard: Guard,
}
/// Collects SOURCE. PICKED is the row id of the log to show, one the source itself lists; None follows the current one.
pub fn start(source: Source, picked: Option<String>, settings: &Settings) -> io::Result<Logs> {
    let (stop, halt) = stop_signal()?;
    let (tx, events) = sync_channel(QUEUE);
    let mut guard = Guard::new(stop);
    let mut out = Out { tx, status: None };
    if source == Source::System {
        let (halt, out, settings) = (halt.try_clone()?, out.clone(), settings.clone());
        let run = move || {
            if cfg!(windows) {
                windows(&halt, &settings, &out);
            } else {
                let mut follow = Command::new("journalctl");
                journal(&halt, follow.args(following(settings.batch)), "MiOS", &out);
            }
        };
        guard
            .threads
            .push(Builder::new().name("journal".into()).spawn(run)?);
    }
    guard
        .threads
        .push(Builder::new().name("logs".into()).spawn(move || {
            let Ok(files) = halt.try_clone() else { return };
            // Only here: reading the settings takes a while.
            let files = Collector::new(files, Default::default(), &Value::Null, false);
            match source {
                Source::Build => build(&halt, files, picked, &mut out),
                _ => flash(&halt, files, picked, source == Source::System, &mut out),
            };
        })?);
    Ok(Logs {
        events,
        _guard: guard,
    })
}
impl Logs {
    /// What arrived since the last call.
    pub fn poll(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter().take(QUEUE)
    }
    /// Adds what arrived to VIEW and STATUS; false when nothing did.
    pub fn pour(&self, view: &mut LogView, status: &mut Option<Status>) -> bool {
        let mut any = false;
        for event in self.poll() {
            any = true;
            match event {
                Event::Clear => view.clear(),
                Event::Line(entry) => view.push(entry, false),
                Event::Open(entry) => view.push(entry, true),
                Event::Status(now) => *status = Some(now),
            }
        }
        any
    }
}

/// The way to the view. None from its methods means the view is gone.
#[derive(Clone)]
struct Out {
    tx: SyncSender<Event>,
    status: Option<Status>,
}
impl Out {
    fn send(&self, event: Event) -> Option<()> {
        self.tx.send(event).ok()
    }
    fn line(&self, lead: &str, text: &str, role: Role) -> Option<()> {
        self.send(Event::Line(Entry::new(lead, text, role)))
    }
    fn status(&mut self, status: Status) -> Option<()> {
        if self.status.as_ref() == Some(&status) {
            return Some(());
        }
        self.status = Some(status.clone());
        self.send(Event::Status(status))
    }
}

/// The colour of a system or flash line.
pub fn severity(line: &str) -> Role {
    let words = || line.split(|c: char| !c.is_alphanumeric() && c != '_');
    let any = |names: &[&str]| words().any(|w| names.iter().any(|n| w.eq_ignore_ascii_case(n)));
    if any(&["error", "failed", "critical", "fatal"]) {
        Role::Error
    } else if any(&["warn", "warning"]) {
        Role::Warning
    } else {
        Role::Fg
    }
}
/// The colour of a build line.
fn build_role(line: &str) -> Role {
    let has = |parts: &[&str]| parts.iter().any(|p| line.contains(p));
    if has(&["error:", "FAILED"]) {
        Role::Error
    } else if has(&[" STEP ", "[native-build]"]) {
        Role::Accent
    } else if has(&["warning:"]) {
        Role::Warning
    } else if has(&["Finished "]) {
        Role::Success
    } else {
        Role::Fg
    }
}
/// The build step a line names, at most 90 characters.
fn phase(line: &str) -> Option<String> {
    let step = line.char_indices().find_map(|(at, _)| {
        let rest = &line[at..];
        let stage = || {
            let rest = rest.strip_prefix('[')?;
            let rest = ["RUN] ", "FAIL] ", "PASS] "]
                .iter()
                .find_map(|s| rest.strip_prefix(s));
            rest.map(str::trim_start)
        };
        let step = rest
            .strip_prefix("step: ")
            .or_else(|| rest.strip_prefix("STEP "));
        step.or_else(stage).filter(|step| !step.is_empty())
    })?;
    Some(step.trim().chars().take(90).collect())
}

fn following(lines: usize) -> [String; 6] {
    let lines = lines.to_string();
    ["-f", "-n", &lines, "--no-pager", "-o", "short-iso"].map(str::to_owned)
}
const LONGEST: usize = 16 << 20;
/// Follows the journal COMMAND prints until it or the view ends.
fn journal(halt: &Halt, command: &mut Command, name: &str, out: &Out) {
    let lead = format!("[Linux:{name}] ");
    let mut empty = true;
    let ended = halt.follow(command, true, LONGEST, |line| {
        let line = String::from_utf8_lossy(line);
        let line = line.trim();
        line.is_empty() || {
            empty = false;
            out.line(&lead, line, severity(line)).is_some()
        }
    });
    let problem = match ended {
        Err(error) => error.to_string(),
        Ok(()) if empty => "Journal unavailable".into(),
        Ok(()) => return,
    };
    out.line(&lead, &format!("collector: {problem}"), Role::Warning);
}

/// The event log and the journals of the distributions that run.
fn windows(halt: &Halt, settings: &Settings, out: &Out) {
    thread::scope(|scope| {
        scope.spawn(|| events(halt, settings, out));
        let mut readers: HashMap<String, thread::ScopedJoinHandle<()>> = HashMap::new();
        let mut shown = None;
        loop {
            // A stopped distribution is never started.
            let running = sys::running_distros(halt);
            let named = |d: &String| {
                let same = |r: &&String| r.to_lowercase() == d.to_lowercase();
                running.iter().find(same).cloned()
            };
            let running: Vec<String> = settings.distros.iter().filter_map(named).collect();
            for name in &running {
                if readers
                    .get(name)
                    .is_some_and(|reader| !reader.is_finished())
                {
                    continue;
                }
                let name = name.clone();
                readers.insert(
                    name.clone(),
                    scope.spawn(move || {
                        let mut follow = Command::new("wsl.exe");
                        follow.args(["-d", &name, "-u", "root", "--", "journalctl"]);
                        journal(halt, follow.args(following(settings.batch)), &name, out);
                    }),
                );
            }
            if shown.as_ref() != Some(&running) {
                let names = if running.is_empty() {
                    "waiting for a running MiOS distro".into()
                } else {
                    running.join(", ")
                };
                if out
                    .line("", &format!("[Linux] {names}"), Role::Subtle)
                    .is_none()
                {
                    return;
                }
                shown = Some(running);
            }
            if halt.wait(settings.every) {
                return;
            }
        }
    });
}
/// Follows the System and Application logs of Windows.
fn events(halt: &Halt, settings: &Settings, out: &Out) -> Option<()> {
    let mut channels = [("System", None), ("Application", None)];
    while !halt.wait(Duration::ZERO) {
        for (channel, last) in &mut channels {
            let query = match last {
                None => ["/rd:true".into(), String::new()],
                Some(last) => [
                    "/rd:false".into(),
                    format!("/q:*[System[EventRecordID>{last}]]"),
                ],
            };
            let mut command = Command::new("wevtutil");
            command.args(["qe", channel, "/f:xml", &format!("/c:{}", settings.batch)]);
            command.args(query.iter().filter(|q| !q.is_empty()));
            let lead = format!("[Windows:{channel}] ");
            match halt.output(&mut command, "", settings.every) {
                Some((0, xml)) => {
                    let mut found = windows_events(&xml);
                    // The first question is answered newest first.
                    found.sort_by_key(|event| event.record);
                    for event in found.iter().filter(|e| last.is_none_or(|l| e.record > l)) {
                        let role = match event.level {
                            1 | 2 => Role::Error,
                            3 => Role::Warning,
                            _ => Role::Fg,
                        };
                        out.line(&lead, &event.text, role)?;
                    }
                    *last = found.last().map(|e| e.record).max(*last);
                }
                _ if halt.wait(Duration::ZERO) => return None,
                failed => {
                    let problem = failed.map_or("wevtutil did not answer".into(), |f| {
                        format!("wevtutil exit {}", f.0)
                    });
                    out.line(&lead, &format!("collector: {problem}"), Role::Warning)?;
                }
            }
        }
        halt.wait(settings.every);
    }
    None
}
#[derive(Debug, PartialEq)]
pub struct WindowsEvent {
    pub record: u64,
    pub level: u8,
    pub text: String,
}
/// The records `wevtutil qe /f:xml` prints side by side; a broken one is left out.
pub fn windows_events(xml: &str) -> Vec<WindowsEvent> {
    let one = |event: &str| {
        let system = elements(event, "System").next()?.1;
        let value = |name| {
            elements(system, name)
                .next()
                .map(|e| plain(e.1).trim().to_owned())
        };
        let number = |name, missing: &str| match value(name) {
            Some(n) if !n.is_empty() => n,
            _ => missing.to_owned(),
        };
        let attribute = |name, key: &str| {
            let (attributes, _) = elements(system, name).next()?;
            let (_, rest) = attributes.split_once(&format!(" {key}="))?;
            let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            Some(plain(rest[1..].split_once(quote)?.0))
        };
        let words = |data: &str| plain(data).split_whitespace().collect::<Vec<_>>().join(" ");
        let data = elements(event, "Data")
            .map(|d| words(d.1))
            .filter(|d| !d.is_empty());
        let detail: String = data
            .collect::<Vec<_>>()
            .join("; ")
            .chars()
            .take(240)
            .collect();
        let head = format!(
            "{} {} #{}",
            attribute("TimeCreated", "SystemTime").unwrap_or_default(),
            attribute("Provider", "Name").unwrap_or("Windows".into()),
            number("EventID", "?")
        );
        Some(WindowsEvent {
            record: number("EventRecordID", "0").parse().ok()?,
            level: number("Level", "4").parse().ok()?,
            text: format!("{head} {detail}").trim_end().to_owned(),
        })
    };
    elements(xml, "Event").filter_map(|e| one(e.1)).collect()
}
/// Attributes and content of every element NAME that is not inside another NAME; one without its end is left out.
fn elements<'a>(xml: &'a str, name: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut rest = xml;
    std::iter::from_fn(move || loop {
        let found = &rest[rest.find(&open)? + open.len()..];
        rest = found;
        if !found.starts_with(|c: char| c == '>' || c == '/' || c.is_whitespace()) {
            continue;
        }
        let (attributes, content) = found.split_once('>')?;
        if let Some(attributes) = attributes.strip_suffix('/') {
            rest = content;
            return Some((attributes, ""));
        }
        let (content, after) = content.split_once(&close)?;
        rest = after;
        return Some((attributes, content));
    })
}
/// Character data without its entities.
fn plain(text: &str) -> String {
    let mut parts = text.split('&');
    let mut out = parts.next().unwrap_or("").to_owned();
    for part in parts {
        let known = part.split_once(';').and_then(|(name, rest)| {
            let c = match name {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let hex = number.strip_prefix('x').map(|h| u32::from_str_radix(h, 16));
                    char::from_u32(hex.unwrap_or_else(|| number.parse()).ok()?)?
                }
            };
            Some((c, rest))
        });
        match known {
            Some((c, rest)) => {
                out.push(c);
                out += rest;
            }
            None => {
                out.push('&');
                out += part;
            }
        }
    }
    out
}
/// The text for what Get-Disk says about the first USB drive, as JSON.
pub fn usb_drive(json: &str) -> String {
    match serde_json::from_str::<Value>(json) {
        Ok(Value::Object(disk)) => {
            let size = disk.get("Size").and_then(Value::as_f64).unwrap_or(0.0);
            let name = disk
                .get("FriendlyName")
                .and_then(Value::as_str)
                .unwrap_or("USB Drive");
            format!(
                "D: {} ({}GB)",
                clean(name, 100),
                (size / f64::from(1 << 30)) as u64
            )
        }
        Ok(_) => "D: USB Drive Detected".into(),
        Err(_) => "No USB Drive Detected".into(),
    }
}

/// Bytes read from a log at a time.
const CHUNK: u64 = 1 << 20;
/// A log file and how far it was read.
struct Tail {
    path: PathBuf,
    id: (u64, u64),
    offset: u64,
    /// The line without an end that was last shown.
    open: Vec<u8>,
}
#[derive(Default)]
struct Piece {
    /// The file was replaced or cut short, so this is its start.
    reset: bool,
    lines: Vec<String>,
    /// A new last line without its end.
    open: Option<String>,
    more: bool,
    changed: Option<SystemTime>,
}
impl Tail {
    /// PATH from its last BACK bytes on.
    fn new(path: &Path, back: u64) -> io::Result<Self> {
        let meta = regular(path)?;
        Ok(Tail {
            path: path.into(),
            id: sys::file_id(&meta),
            offset: meta.len().saturating_sub(back),
            open: Vec::new(),
        })
    }
    fn read(&mut self) -> io::Result<Piece> {
        let meta = regular(&self.path)?;
        let id = sys::file_id(&meta);
        let reset = id != self.id || meta.len() < self.offset;
        if reset {
            (self.id, self.offset) = (id, 0);
            self.open.clear();
        }
        let mut bytes = Vec::new();
        if meta.len() > self.offset {
            let mut file = File::open(&self.path)?;
            file.seek(SeekFrom::Start(self.offset))?;
            file.take(CHUNK).read_to_end(&mut bytes)?;
        }
        let more = bytes.len() as u64 == CHUNK;
        let whole = match bytes.iter().rposition(|b| *b == b'\n') {
            Some(last) => last + 1,
            None if more => bytes.len(),
            None => 0,
        };
        self.offset += whole as u64;
        let open = bytes.split_off(whole);
        let fresh = open != self.open;
        self.open = open;
        let mut lines = split(&bytes);
        // What follows the last end, or the only text of an empty piece, is no line.
        if bytes.is_empty() || bytes.ends_with(b"\n") {
            lines.pop();
        }
        Ok(Piece {
            reset,
            lines,
            // A progress line may end in \r until its next state comes.
            open: split(&self.open)
                .into_iter()
                .rfind(|l| fresh && !l.is_empty()),
            more,
            changed: meta.modified().ok(),
        })
    }
}
/// Refuses a pipe or device before it is opened: that would wait for its other end.
fn regular(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::metadata(path)?;
    if meta.is_file() {
        return Ok(meta);
    }
    Err(io::Error::other("not a regular file"))
}
/// Lines that end in \n, \r\n or \r, as text.
fn split(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes)
        .replace('\0', "")
        .replace("\r\n", "\n");
    text.split(['\n', '\r']).map(str::to_owned).collect()
}

/// What the build page follows now.
enum Log {
    File(PathBuf),
    /// A build that keeps no log here.
    Steps(Milestones),
}
/// The operator's own choice, then the running build, then the newest configured build log.
fn current_build(files: &Collector, picked: Option<&str>) -> Option<Log> {
    if picked.is_some() {
        return listed(files.build_logs(), picked).map(Log::File);
    }
    let own = ["MIOS_BUILD_LOG", "MIOS_UNIFIED_LOG"]
        .into_iter()
        .find_map(variable);
    if let Some(own) = own {
        return Some(Log::File(own.into()));
    }
    match files.active_build() {
        Some(Ok(mirror)) => Some(Log::File(mirror)),
        Some(Err(steps)) => Some(Log::Steps(steps)),
        None => files.build_logs().pop().map(Log::File),
    }
}
/// The path whose row id is PICKED; only a path the monitor found itself is ever opened.
fn listed(paths: Vec<PathBuf>, picked: Option<&str>) -> Option<PathBuf> {
    paths.into_iter().find(|p| Some(&*row_id(p)) == picked)
}
/// The id of the row for the log PATH.
pub fn row_id(path: &Path) -> String {
    clean(&path.to_string_lossy(), 240)
}
fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn build(halt: &Halt, mut files: Collector, picked: Option<String>, out: &mut Out) -> Option<()> {
    let mut tail: Option<Tail> = None;
    let mut steps = Vec::new();
    let mut status = Status {
        state: String::new(),
        role: Role::Subtle,
        phase: "-".into(),
        log: "-".into(),
        drive: String::new(),
    };
    let banner = |name: &str| format!("Streaming build log: {name}");
    let mut changed: Option<SystemTime> = None;
    let mut problem = None;
    loop {
        files.reload();
        match current_build(&files, picked.as_deref()) {
            Some(Log::File(path)) => {
                let new = tail.as_ref().is_none_or(|t| t.path != path);
                let read = |tail: &mut Option<Tail>| {
                    if new {
                        *tail = Some(Tail::new(&path, u64::MAX)?);
                    }
                    tail.as_mut().map_or(Ok(Piece::default()), Tail::read)
                };
                let mut piece = read(&mut tail);
                problem = piece.as_ref().err().map(io::Error::to_string);
                if let Some(first) = piece.as_ref().ok().filter(|p| new || p.reset) {
                    status.log = name(&path);
                    status.phase = "-".into();
                    steps.clear();
                    changed = first.changed;
                    out.send(Event::Clear)?;
                    out.line("", &banner(&status.log), Role::Success)?;
                }
                while let (Ok(now), Some(tail)) = (piece, &mut tail) {
                    if let Some(step) = now
                        .open
                        .iter()
                        .chain(now.lines.iter().rev())
                        .find_map(|l| phase(l))
                    {
                        status.phase = step;
                    }
                    for line in &now.lines {
                        out.line("", line, build_role(line))?;
                    }
                    if let Some(line) = &now.open {
                        out.send(Event::Open(Entry::new("", line, build_role(line))))?;
                    }
                    changed = now.changed;
                    if !now.more || halt.wait(Duration::ZERO) {
                        break;
                    }
                    piece = tail.read();
                }
            }
            Some(Log::Steps(now)) => {
                problem = None;
                if status.log != now.name || steps != now.lines {
                    (tail, status.log) = (None, now.name);
                    out.send(Event::Clear)?;
                    out.line("", &banner(&status.log), Role::Success)?;
                    for line in &now.lines {
                        out.line("", line, build_role(line))?;
                    }
                    status.phase = now
                        .lines
                        .iter()
                        .rev()
                        .find_map(|l| phase(l))
                        .unwrap_or("-".into());
                    changed = now.at;
                    steps = now.lines;
                }
            }
            None => (),
        }
        let quiet = changed.map(|at| at.elapsed().map_or(0, |e| e.as_secs()));
        (status.state, status.role) = match (&problem, quiet) {
            (Some(problem), _) => (problem.clone(), Role::Error),
            (_, None) => ("Waiting for build/install...".into(), Role::Subtle),
            (_, Some(..20)) => ("BUILDING (active)".into(), Role::Success),
            (_, Some(s @ ..120)) => (format!("IDLE ({s}s since log)"), Role::Warning),
            (_, Some(s)) => (format!("NO RECENT OUTPUT ({s}s since log)"), Role::Subtle),
        };
        out.status(status.clone())?;
        if halt.wait(Duration::from_secs(1)) {
            return None;
        }
    }
}

/// Lines of a flash log to start with.
const RECENT: usize = 40;
/// Follows the newest flash log. With ECHO only its new lines are sent, marked, for a box they share with the system.
fn flash(
    halt: &Halt,
    mut files: Collector,
    picked: Option<String>,
    echo: bool,
    out: &mut Out,
) -> Option<()> {
    // In a shared box an unfinished line would give way to a line of another source.
    let lines = |piece: &Piece| {
        let whole = piece.lines.iter().map(|l| (l, Event::Line as fn(_) -> _));
        let open = piece
            .open
            .iter()
            .filter(|_| !echo)
            .map(|l| (l, Event::Open as fn(_) -> _));
        let lines = whole.chain(open).map(|(line, event)| (line.trim(), event));
        let lines = lines.filter(|(line, _)| !line.is_empty());
        let lead = if echo { "flash " } else { "" };
        lines
            .map(|(line, event)| event(Entry::new(lead, line, severity(line))))
            .collect::<Vec<Event>>()
    };
    let mut tail: Option<Tail> = None;
    let mut last: Option<Instant> = None;
    let mut drive = (String::new(), None::<Instant>);
    let mut look = Instant::now();
    loop {
        if Instant::now() >= look {
            files.reload();
            let logs = files.flash_logs();
            let log = if picked.is_some() {
                listed(logs, picked.as_deref())
            } else {
                logs.into_iter().next()
            };
            if let Some(log) = log.filter(|log| tail.as_ref().is_none_or(|t| t.path != *log)) {
                // Unreadable now: the next look tries again.
                if let Ok((new, recent)) =
                    Tail::new(&log, CHUNK / 4).and_then(|mut t| t.read().map(|p| (t, p)))
                {
                    if !echo {
                        out.line(
                            "",
                            &format!("Streaming flash log: {}", name(&log)),
                            Role::Success,
                        )?;
                        let lines = lines(&recent);
                        let old = lines.len().saturating_sub(RECENT);
                        lines
                            .into_iter()
                            .skip(old)
                            .try_for_each(|line| out.send(line))?;
                    }
                    tail = Some(new);
                }
            }
            look = Instant::now() + Duration::from_secs(if tail.is_some() { 2 } else { 1 });
        }
        if let Some(piece) = tail.as_mut().and_then(|t| t.read().ok()) {
            // Only a log at rest gives way to a newer one, or two busy ones would alternate.
            if piece.open.is_some() || !piece.lines.is_empty() {
                look = Instant::now() + Duration::from_secs(2);
            }
            for line in lines(&piece) {
                last = Some(Instant::now());
                out.send(line)?;
            }
        }
        if !echo {
            if cfg!(windows)
                && drive
                    .1
                    .is_none_or(|at| at.elapsed() > Duration::from_secs(10))
            {
                let seen = files.stdout(&["powershell.exe", "-NoProfile", "-Command",
                    "Get-Disk | Where-Object BusType -eq 'USB' | Select-Object -First 1 -Property Number, FriendlyName, Size | ConvertTo-Json"], 3);
                drive = (usb_drive(&seen.unwrap_or_default()), Some(Instant::now()));
            }
            let (state, role) = match last.map(|at| at.elapsed().as_secs()) {
                None => ("Waiting for log stream...".into(), Role::Subtle),
                Some(..15) => ("FLASHING IN PROGRESS (Active)".into(), Role::Success),
                Some(s @ ..60) => (format!("FLASHING ACTIVE ({s}s since line)"), Role::Warning),
                Some(s) => (format!("INACTIVE ({s}s ago)"), Role::Subtle),
            };
            out.status(Status {
                state,
                role,
                phase: String::new(),
                log: tail.as_ref().map_or("-".into(), |t| name(&t.path)),
                drive: drive.0.clone(),
            })?;
        }
        if halt.wait(Duration::from_millis(200)) {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, io::Write, time::UNIX_EPOCH};

    #[test]
    fn lines_have_a_colour_and_a_phase() {
        for (line, system, build, step) in [
            ("a warning: x", Role::Warning, Role::Warning, None),
            ("Failed: error: b", Role::Error, Role::Error, None),
            ("no errors, no_error, prewarn", Role::Fg, Role::Fg, None),
            (
                "[1/2] STEP 3/9: RUN x",
                Role::Fg,
                Role::Accent,
                Some("3/9: RUN x"),
            ),
            (
                "[RUN]   44/84  52% ",
                Role::Fg,
                Role::Fg,
                Some("44/84  52%"),
            ),
            (
                "[SKIP] 1 10:11:12  step: build STEP 2",
                Role::Fg,
                Role::Accent,
                Some("build STEP 2"),
            ),
            ("Finished in 3s", Role::Fg, Role::Success, None),
            ("FATAL STEP ", Role::Error, Role::Accent, None),
        ] {
            let got = (severity(line), build_role(line), phase(line));
            assert_eq!(got, (system, build, step.map(str::to_owned)), "{line}");
        }
        assert_eq!(
            phase(&format!("step: {}", "é".repeat(99))),
            Some("é".repeat(90))
        );
    }

    #[test]
    fn windows_answers_are_read_and_broken_ones_left_out() {
        let event = |system: &str, data: &str| {
            format!("<Event xmlns='http://x'><System>{system}</System><EventData>{data}</EventData></Event>")
        };
        for (xml, found) in [
            (event("<Provider Name='A &amp; B' Guid='{0}'/><EventID Qualifiers='1'>7</EventID><Level>2</Level><TimeCreated SystemTime=\"2026\"/><EventRecordID>41</EventRecordID>",
                "<Data Name='p'> one\n two </Data><Data/><Data>&lt;&#x33;&gt; &no;</Data>"),
                Some((41, 2, "2026 A & B #7 one two; <3> &no;"))),
            (event("<EventRecordID>1</EventRecordID>", ""), Some((1, 4, " Windows #?"))),
            (event("<EventRecordID>x</EventRecordID>", ""), None),
            ("<Event ><System/></Event>".into(), Some((0, 4, " Windows #?"))),
            ("<Event ><Other/></Event>".into(), None),
            ("<Event ><System>".into(), None),
            ("<Events><EventX/></Events>".into(), None),
        ] {
            let found = found.map(|(record, level, text)| WindowsEvent { record, level, text: text.into() });
            assert_eq!(windows_events(&xml), Vec::from_iter(found), "{xml}");
        }
        let two = event(
            "<EventRecordID>1</EventRecordID>",
            &format!("<Data>{}</Data>", "x".repeat(300)),
        );
        let two = windows_events(&two.repeat(2));
        assert_eq!(
            (two.len(), two[1].text.len()),
            (2, " Windows #? ".len() + 240)
        );

        for (json, text) in [
            (
                r#"{"Number": 1, "FriendlyName": "Stick", "Size": 32010928128}"#,
                "D: Stick (29GB)",
            ),
            ("{}", "D: USB Drive (0GB)"),
            ("[]", "D: USB Drive Detected"),
            ("", "No USB Drive Detected"),
        ] {
            assert_eq!(usb_drive(json), text);
        }
    }

    #[test]
    fn files_are_followed_past_their_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("build.log");
        let append = |bytes: &[u8]| {
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(bytes).unwrap();
        };
        append(b"one\r\ntwo\n\nthr");
        let mut tail = Tail::new(&path, u64::MAX).unwrap();
        let mut check = |lines: &[&str], open: Option<&str>, reset| {
            let got = tail.read().unwrap();
            assert_eq!(
                (got.lines, got.open.as_deref(), got.reset, got.more),
                (
                    lines.iter().map(|l| l.to_string()).collect(),
                    open,
                    reset,
                    false
                )
            );
        };
        check(&["one", "two", ""], Some("thr"), false);
        check(&[], None, false);
        append(b"ee\n\xff\0 10%\r20%");
        check(&["three"], Some("20%"), false);
        append(b"\r");
        check(&[], Some("20%"), false);
        append(b"\n");
        check(&["\u{fffd} 10%", "20%"], None, false);
        fs::write(&path, "new\n").unwrap();
        check(&["new"], None, true);
        // The same length, another file.
        fs::write(dir.path().join("b"), "nex\n").unwrap();
        fs::rename(dir.path().join("b"), &path).unwrap();
        check(&["nex"], None, true);
        // More than one read, and a line that never ends.
        append(&vec![b'x'; CHUNK as usize + 5]);
        let first = tail.read().unwrap();
        assert!(first.more && first.lines[0].len() == CHUNK as usize);
        assert_eq!(tail.read().unwrap().open.as_deref(), Some("xxxxx"));

        assert!(Tail::new(dir.path(), 0).is_err());
        fs::remove_file(&path).unwrap();
        assert!(tail.read().is_err());
        assert_eq!(listed(vec![path.clone()], Some("/etc/passwd")), None);
        assert_eq!(listed(vec![path.clone()], Some(&row_id(&path))), Some(path));
    }

    #[test]
    fn settings_have_limits() {
        for (text, batch, every, rows, distros) in [
            ("", 50, 5, 9000, &[][..]),
            ("terminal.scrollback_rows = 7\n[logging.pipeline]\nbatch_size = -1\nflush_interval_s = 0", 1, 1, 100, &[]),
            ("bootstrap.dev_vm = {machine_name = 'Dev', wsl_distro = 'MiOS'}", 50, 5, 9000, &["podman-Dev", "MiOS"]),
        ] {
            let got = Settings::of(&toml::from_str(text).unwrap());
            let want = (batch, Duration::from_secs(every), rows, distros.iter().map(|d| d.to_string()).collect());
            assert_eq!((got.batch, got.every, got.rows, got.distros), want, "{text}");
        }
    }

    /// Does nothing by itself: `sources_choose_follow_and_stop` runs it with stand-ins for the programs.
    #[test]
    #[ignore = "child process of sources_choose_follow_and_stop"]
    fn probe() {
        let Some(dir) = std::env::var_os("MIOS_LOGS_PROBE").map(PathBuf::from) else {
            return;
        };
        let put = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        let append = |name: &str, text: &str| {
            let mut file = OpenOptions::new()
                .append(true)
                .open(dir.join(name))
                .unwrap();
            file.write_all(text.as_bytes()).unwrap();
        };
        let settings = Settings {
            batch: 7,
            every: Duration::from_millis(100),
            rows: 100,
            distros: vec!["podman-mios".into(), "Stopped".into()],
        };
        // What the box and the line above it show once LAST is in one of them.
        let until = |events: &Receiver<Event>, last: &str| {
            let (mut shown, mut state) = (Vec::new(), String::new());
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let event = events.recv_timeout(end.saturating_duration_since(Instant::now()));
                match event.unwrap_or_else(|e| panic!("{e}: {last} not in {shown:?} {state}")) {
                    Event::Clear => shown.clear(),
                    Event::Line(e) | Event::Open(e) => shown.push(e.text().to_owned()),
                    Event::Status(s) => state = format!("{}|{}|{}", s.state, s.phase, s.log),
                }
                if shown.last().is_some_and(|l| l == last) || state == last {
                    return shown;
                }
            }
        };

        // A build with a mirror, one without, none at all, and the operator's choice.
        let logs = start(Source::Build, None, &settings).unwrap();
        let unit = "mios-ps5-abcdef1-1797456833.service.log";
        let text = until(
            &logs.events,
            &format!("BUILDING (active)|3/9: RUN x|{unit}"),
        );
        assert_eq!(
            text,
            [
                &format!("Streaming build log: {unit}"),
                "STEP 3/9: RUN x",
                "half"
            ]
        );
        fs::remove_file(dir.join("state/mios/build-journals").join(unit)).unwrap();
        let text = until(
            &logs.events,
            "00:05:00  step: RUN  44/84 stages / ERROR  missing executable tool",
        );
        let host = sys::hostname();
        assert_eq!(
            text,
            [
                format!("Streaming build log: PS5-{host}-abcdef1.journal"),
                "00:01:40  step: RUN  44/84 stages".into(),
                "00:05:00  step: RUN  44/84 stages / ERROR  missing executable tool".into(),
            ]
        );
        put("status", "failed");
        assert_eq!(
            until(&logs.events, "new"),
            ["Streaming build log: build-2.log", "new"]
        );
        drop(logs);
        let old = row_id(&dir.join("logs/build-1.log"));
        let logs = start(Source::Build, Some(old), &settings).unwrap();
        assert_eq!(
            until(&logs.events, "old"),
            ["Streaming build log: build-1.log", "old"]
        );
        drop(logs);

        // The end of the newest flash log, then its new lines, then a newer log.
        let logs = start(Source::Flash, None, &settings).unwrap();
        let text = until(
            &logs.events,
            "Waiting for log stream...||mios-cat-install.log",
        );
        assert_eq!(
            (text.len(), &*text[1], &*text[40]),
            (41, "line 10", "line 49")
        );
        append("tmp/mios-cat-install.log", "\0\n  more\0 \n");
        assert_eq!(
            until(
                &logs.events,
                "FLASHING IN PROGRESS (Active)||mios-cat-install.log"
            ),
            ["more"]
        );
        put("tmp/mios-field-install.log", "next\n");
        assert_eq!(
            until(&logs.events, "next"),
            ["Streaming flash log: mios-field-install.log", "next"]
        );
        // A busy log stays although another one is newer, and gives way at rest.
        let dated = |time| {
            let other = File::options()
                .write(true)
                .open(dir.join("tmp/mios-cat-install.log"));
            other.unwrap().set_modified(time).unwrap()
        };
        dated(SystemTime::now() + Duration::from_secs(99));
        for _ in 0..25 {
            append("tmp/mios-field-install.log", "busy\n");
            thread::sleep(Duration::from_millis(100));
        }
        append("tmp/mios-field-install.log", "end\n");
        let text = until(&logs.events, "end");
        assert_eq!(text.iter().find(|l| *l != "busy").unwrap(), "end");
        until(&logs.events, "Streaming flash log: mios-cat-install.log");
        dated(UNIX_EPOCH);
        drop(logs);

        // The system stream carries the new flash lines too.
        let logs = start(Source::System, None, &settings).unwrap();
        assert_eq!(
            until(&logs.events, "[Linux:MiOS] a b"),
            ["[Linux:MiOS] a b"]
        );
        thread::sleep(Duration::from_millis(500));
        let writer = |stop: Receiver<()>| {
            while stop.recv_timeout(Duration::from_millis(100)).is_err() {
                append("tmp/mios-field-install.log", "now\n");
            }
        };
        let (done, stop) = sync_channel(1);
        thread::scope(|scope| {
            scope.spawn(|| writer(stop));
            until(&logs.events, "flash now");
            done.send(()).unwrap();
        });
        // Here only a whole line is shown.
        append("tmp/mios-field-install.log", "par");
        thread::sleep(Duration::from_millis(500));
        append("tmp/mios-field-install.log", "t\n");
        let text = until(&logs.events, "flash part");
        assert!(!text.contains(&"flash par".into()), "{text:?}");
        drop(logs);

        let (stop, halt) = stop_signal().unwrap();
        let (tx, events) = sync_channel(QUEUE);
        let text = thread::scope(|scope| {
            scope.spawn(|| windows(&halt, &settings, &Out { tx, status: None }));
            let mut text = until(&events, "[Windows:System]  P #3");
            text.extend(until(
                &events,
                "[Windows:Application] collector: wevtutil exit 5",
            ));
            drop(stop);
            text.extend(events.iter().filter_map(|e| match e {
                Event::Line(e) => Some(e.text().to_owned()),
                _ => None,
            }));
            text
        });
        for (line, times) in [
            ("[Windows:System]  P #1", 1),
            ("[Windows:System]  P #2", 1),
            ("[Windows:System]  P #3", 1),
            ("[Linux] podman-MiOS", 1),
            ("[Linux:podman-MiOS] a b", 1),
        ] {
            assert_eq!(
                text.iter().filter(|l| *l == line).count(),
                times,
                "{line} in {text:?}"
            );
        }
        let at = |line: &str| text.iter().position(|l| l == line);
        assert!(at("[Windows:System]  P #1") < at("[Windows:System]  P #2"));
        println!("probed");
    }

    #[cfg(unix)]
    #[test]
    fn sources_choose_follow_and_stop() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_str().unwrap();
        let put = |name: &str, text: &str| {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        };
        put(
            "state/mios/build-journals/mios-ps5-abcdef1-1797456833.service.log",
            "STEP 3/9: RUN x\nhalf",
        );
        put("logs/build-1.log", "old\n");
        let old = File::options()
            .write(true)
            .open(dir.path().join("logs/build-1.log"));
        old.unwrap().set_modified(UNIX_EPOCH).unwrap();
        put("logs/build-2.log", "new\n");
        let lines: String = (0..50).map(|i| format!("line {i}\n")).collect();
        put("tmp/mios-cat-install.log", &lines);
        put("status", "active");
        put(
            "mios.toml",
            &format!("[monitor.build]\nlog_dirs = ['{d}/logs']\npatterns = ['build*.log']\n"),
        );
        let event = |id: u8| {
            format!("<Event a=\"\"><System><Provider Name=\"P\"/><EventID>{id}</EventID><EventRecordID>{id}</EventRecordID></System></Event>")
        };
        let follow = format!("echo $$ >> {d}/pids; echo ' a b ' >&2; exec sleep 60");
        for (name, body) in [
            ("systemctl", format!("case \"$*\" in *list*) echo mios-ps5-abcdef1-1797456833.service x;; *) cat {d}/status;; esac")),
            ("journalctl", format!("case \"$*\" in '-f -n 7 --no-pager -o short-iso') {follow};;
                *'-n 1 '*) echo '100.5 h b[1]: [RUN]   44/84  52%';;
                *'-n 6 '*) echo '300.1 h b[1]: RuntimeError: Agent installer did not produce executable /a/tool';; *) exit 1;; esac")),
            ("wsl.exe", format!("case \"$*\" in '--list --running --quiet') printf 'podman-MiOS\\r\\nother\\r\\n';;
                '-d podman-MiOS -u root -- journalctl -f -n 7 --no-pager -o short-iso') {follow};; *) exit 1;; esac")),
            ("wevtutil", format!("case \"$*\" in 'qe System /f:xml /c:7 /rd:true') echo '{}{}';;
                'qe System /f:xml /c:7 /rd:false /q:*[System[EventRecordID>2]]') echo '{}';; *Application*) exit 5;; esac", event(2), event(1), event(3))),
        ] {
            let path = put(&format!("bin/{name}"), &format!("#!/bin/sh\n{body}\n"));
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "logs::tests::probe", "--ignored", "--nocapture"])
            .env_clear()
            .envs([
                ("PATH", format!("{d}/bin:/usr/bin:/bin")),
                ("TZ", "UTC".into()),
                ("HOME", format!("{d}/none")),
                ("XDG_STATE_HOME", format!("{d}/state")),
                ("TMPDIR", format!("{d}/tmp")),
                ("MIOS_HOST_TOML", format!("{d}/none")),
                ("MIOS_VENDOR_TOML_D", format!("{d}/none")),
                ("MIOS_VENDOR_TOML", format!("{d}/mios.toml")),
                ("MIOS_LOGS_PROBE", d.into()),
            ])
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        assert!(
            String::from_utf8_lossy(&text).contains("probed"),
            "{}",
            String::from_utf8_lossy(&text)
        );
        // The programs ended with the views that had started them.
        let pids = fs::read_to_string(dir.path().join("pids")).unwrap();
        assert_eq!(pids.lines().count(), 2);
        assert!(pids
            .lines()
            .all(|pid| !Path::new("/proc").join(pid).exists()));
    }
}
