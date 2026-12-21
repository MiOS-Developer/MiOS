// AI-hint: Follows the newest agent transcript of a lane worktree, read-only, and renders it in a pane under a pinned status line.
// AI-related: usr/lib/mios/mios_worker_launch.py, usr/share/mios/ai/system.md
use crate::support::{Json, Outcome};
use std::{
    collections::HashMap,
    ffi::CString,
    fs,
    io::{BufRead, BufReader, IsTerminal, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

pub const TOOLS: &[crate::Tool] = &[("mios-lane-view", main)];

const IDLE_AFTER: u64 = 15;
/// Seconds of silence after a closing turn before the lane counts as finished.
const FINISH_AFTER: u64 = 45;
const RESCAN: Duration = Duration::from_secs(2);
const CODEX_SCAN_LIMIT: usize = 300;
/// Most telling argument first.
const ARG_KEYS: &str =
    "command cmd file_path pattern path url query description prompt to message agent_id task";
const NOISE: [&str; 4] = ["Wall time", "Script completed", "Output:", "Chunk ID"];
const RESET: &str = "\x1b[0m";
const RELEASE: &[u8] = b"\x1b[r\x1b[999;1H\n";
const USAGE: &str = "usage: mios-lane-view [-h] [--root ROOT] [--home HOME] [--once] [--no-color]
                      [--tail TAIL] [--width WIDTH]
                      target";
const HELP: &str = "
mios-lane-view -- live view of one agent lane for an Agents-pane tile.

positional arguments:
  target         worktree path or lane id

options:
  -h, --help     show this help message and exit
  --root ROOT    repository root holding .devloop/worktrees
  --home HOME    home directory (default: $HOME)
  --once         render what exists and exit 0
  --no-color
  --tail TAIL    initial backlog lines (0 = all)
  --width WIDTH  override terminal width";

/// Collapse whitespace and control characters, then cut to `width` characters.
fn clip(text: &str, width: usize) -> String {
    let flat: String = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .flat_map(|word| [" ", word])
        .skip(1)
        .flat_map(str::chars)
        .take(width + 1)
        .collect();
    if flat.chars().count() <= width {
        return flat;
    }
    flat.chars().take(width - 1).chain(['…']).collect()
}

/// Nothing but what Python's strip removes.
fn blank(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}

/// The non-blank lines, broken where Python's splitlines breaks them.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'))
        .filter(|line| !blank(line))
}

/// Parse JSON; half of a surrogate pair, left by text cut inside an emoji, reads as U+FFFD.
fn json(text: &str) -> Outcome<Json> {
    Json::parse(text).or_else(|error| {
        let unit = |at: usize| {
            let digits = text.get(at..at + 6)?.strip_prefix("\\u")?;
            u16::from_str_radix(digits, 16).ok()
        };
        let (mut mended, mut from, mut at) = (String::new(), 0, 0);
        while let Some(step) = text[at..].find('\\') {
            at += step;
            at += match (unit(at), unit(at + 6)) {
                (Some(0xd800..=0xdbff), Some(0xdc00..=0xdfff)) => 12,
                (Some(0xd800..=0xdfff), _) => {
                    mended = mended + &text[from..at] + "\\ufffd";
                    from = at + 6;
                    6
                }
                // The backslash and the character it escapes.
                _ => 1 + text[at + 1..].chars().next().map_or(0, char::len_utf8),
            };
        }
        if from == 0 {
            return Err(error);
        }
        Json::parse(&(mended + &text[from..]))
    })
}

fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.into())
}

fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|info| info.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn find_root(home: &Path) -> PathBuf {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            cwd.ancestors()
                .find(|dir| dir.join(".devloop/worktrees").is_dir())
                .map(Path::to_owned)
        })
        .unwrap_or_else(|| home.join("MiOS"))
}

/// A lane whose worktree does not exist yet resolves to where it will appear.
fn resolve_worktree(target: &str, root: &Path) -> PathBuf {
    let base = root.join(".devloop/worktrees");
    let lane = base.join(format!("claude-{target}"));
    [target.into(), lane.clone(), base.join(target)]
        .iter()
        .find(|dir| dir.is_dir())
        .map_or(lane, |dir| real(dir))
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.file_name().as_bytes().starts_with(b"."))
        .map(|entry| entry.path())
}

fn is_transcript(path: &Path, prefix: &str) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.as_bytes();
        name.starts_with(prefix.as_bytes()) && name.ends_with(b".jsonl")
    })
}

/// The directory a Codex rollout says it runs in.
fn codex_cwd(path: &Path) -> Option<String> {
    let mut file = BufReader::new(fs::File::open(path).ok()?);
    let mut line = Vec::new();
    (0..3).find_map(|_| {
        line.clear();
        file.read_until(b'\n', &mut line).ok()?;
        let record = json(&String::from_utf8_lossy(&line)).ok()?;
        Some(record.get("payload")?.get("cwd")?.as_str()?.to_owned())
    })
}

/// A field that is present as non-empty text.
fn text<'a>(node: &'a Json, key: &str) -> Option<&'a str> {
    node.get(key)?.as_str().filter(|text| !text.is_empty())
}

fn show(value: &Json) -> String {
    match value {
        Json::Null => String::new(),
        Json::Str(text) => text.clone(),
        other => other.dumps(false, false),
    }
}

fn rows(value: Option<&Json>) -> &[Json] {
    match value {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

/// The one argument of a tool call worth showing.
fn main_arg(input: &Json) -> String {
    let Json::Dict(fields) = input else {
        return show(input);
    };
    let known = ARG_KEYS.split(' ').filter_map(|key| input.get(key));
    known
        .map(show)
        .find(|shown| !shown.is_empty())
        .or_else(|| {
            let mut texts = fields.iter().filter_map(|field| field.1.as_str());
            texts.find(|text| !text.is_empty()).map(str::to_owned)
        })
        .unwrap_or_else(|| show(input))
}

fn joined(parts: &[Json]) -> String {
    let texts: Vec<_> = parts.iter().filter_map(|part| text(part, "text")).collect();
    texts.join(" ")
}

fn result_text(value: Option<&Json>) -> String {
    match value {
        Some(Json::List(parts)) => joined(parts),
        other => other.map(show).unwrap_or_default(),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Think,
    Text,
    Tool,
    Output,
    Error,
    User,
    Meta,
}
use Kind::*;

#[derive(Default)]
struct Turn {
    model: String,
    tools: usize,
    /// The last turn marker says the agent is done.
    closed: bool,
}

impl Turn {
    fn claude(&mut self, record: &Json) -> Vec<(Kind, String)> {
        let assistant = match text(record, "type") {
            Some("assistant") => true,
            Some("user") => false,
            _ => return vec![],
        };
        if record.get("isMeta") == Some(&Json::Bool(true)) {
            return vec![];
        }
        let message = record.get("message").unwrap_or(&Json::Null);
        if let Some(model) = text(message, "model").filter(|_| assistant) {
            self.model = model.into();
        }
        self.closed = assistant && text(message, "stop_reason") == Some("end_turn");
        let content = message.get("content");
        if let Some(Json::Str(said)) = content {
            let shown = !assistant && !blank(said);
            return shown.then(|| (User, said.clone())).into_iter().collect();
        }
        let mut events = vec![];
        for part in rows(content) {
            events.push(match text(part, "type") {
                Some("thinking") => (Think, text(part, "thinking").unwrap_or("(thinking)").into()),
                Some("text") if assistant => (Text, text(part, "text").unwrap_or_default().into()),
                Some("tool_use") => {
                    self.tools += 1;
                    let name = text(part, "name").unwrap_or("None");
                    let arg = part.get("input").map(main_arg).unwrap_or_default();
                    (Tool, format!("{name} {arg}"))
                }
                Some("tool_result") => {
                    let failed = part.get("is_error") == Some(&Json::Bool(true));
                    let kind = if failed { Error } else { Output };
                    (kind, result_text(part.get("content")))
                }
                _ => continue,
            });
        }
        events
    }

    fn codex(&mut self, record: &Json) -> Option<(Kind, String)> {
        let payload = record.get("payload")?;
        let kind = text(payload, "type");
        match text(record, "type")? {
            "turn_context" | "token_usage_record" => self.model = text(payload, "model")?.into(),
            "event_msg" => match kind? {
                "task_complete" => self.closed = true,
                "task_started" => self.closed = false,
                _ => {}
            },
            "response_item" => match kind? {
                "reasoning" => {
                    let summary = joined(rows(payload.get("summary")));
                    let empty = summary.is_empty();
                    return Some((Think, if empty { "(thinking)".into() } else { summary }));
                }
                "message" if text(payload, "role") == Some("assistant") => {
                    let parts = rows(payload.get("content")).iter();
                    let said: Vec<_> = parts
                        .filter(|part| text(part, "type") == Some("output_text"))
                        .filter_map(|part| text(part, "text"))
                        .collect();
                    return Some((Text, said.join(" ")));
                }
                call @ ("function_call" | "custom_tool_call") => {
                    self.tools += 1;
                    self.closed = false;
                    let space = text(payload, "namespace").map(|space| format!("{space}."));
                    let name = text(payload, "name").unwrap_or("tool");
                    let function = call == "function_call";
                    let raw = payload.get(if function { "arguments" } else { "input" });
                    let arg = match raw {
                        Some(Json::Str(raw)) => {
                            json(raw).map_or_else(|_| raw.clone(), |arg| main_arg(&arg))
                        }
                        other => other.map(main_arg).unwrap_or_default(),
                    };
                    let arg = lines(&arg).next().unwrap_or_default();
                    return Some((Tool, format!("{}{name} {arg}", space.unwrap_or_default())));
                }
                "function_call_output" | "custom_tool_call_output" => {
                    return Some((Output, result_text(payload.get("output"))));
                }
                _ => {}
            },
            _ => {}
        }
        None
    }
}

/// Append the event as terminal lines of at most `width` characters.
fn render((kind, text): &(Kind, String), width: usize, color: bool, out: &mut Vec<String>) {
    let paint = if color { *kind as usize } else { usize::MAX };
    let paint = [
        "\x1b[2m",
        "",
        "\x1b[36m",
        "\x1b[32m",
        "\x1b[31m",
        "\x1b[35m",
        "\x1b[2;33m",
    ]
    .get(paint)
    .copied()
    .unwrap_or_default();
    let mut put = |prefix: &str, line: &str| {
        let room = width - prefix.chars().count();
        let shown = clip(line, room);
        // Only the name of a tool is coloured, not its argument.
        let name = match kind {
            Tool => clip(line.split(' ').next().unwrap_or_default(), room),
            _ => shown.clone(),
        };
        let end = shown.char_indices().nth(name.chars().count());
        let (name, rest) = shown.split_at(end.map_or(shown.len(), |at| at.0));
        out.push(if paint.is_empty() {
            format!("{prefix}{shown}")
        } else {
            format!("{paint}{prefix}{name}{RESET}{rest}")
        });
    };
    match kind {
        Think => put("✻ ", text),
        Tool => put("● ", text),
        User => put("▶ ", text),
        Meta => put("", text),
        Text => lines(text).take(3).for_each(|line| put("", line)),
        Output | Error => {
            let mut kept = lines(text)
                .filter(|line| !NOISE.iter().any(|noise| line.starts_with(noise)))
                .take(2)
                .peekable();
            if kept.peek().is_none() {
                put("  ⎿ ", "(no output)");
            }
            kept.for_each(|line| put("  ⎿ ", line));
        }
    }
}

fn header(lane: &str, turn: &Turn, age: Option<u64>, width: usize) -> String {
    let (long, short) = match age {
        None => ("waiting".into(), "wait".into()),
        Some(age) if turn.closed && age >= FINISH_AFTER => ("finished".into(), "done".into()),
        Some(age) if age < IDLE_AFTER => ("running".into(), "run".into()),
        Some(age) => (format!("idle for {age}s"), format!("idle {age}s")),
    };
    let tools = turn.tools;
    let mut model = turn.model.replace("claude-", "");
    if !model.is_empty() {
        model.insert(0, ' ');
    }
    let tail = format!(" {short} {tools}t");
    let size = |line: &str| line.chars().count();
    let fitting = [
        format!("{lane}{model} {long} {tools} tools"),
        format!("{lane} {long} {tools} tools"),
        format!("{lane}{tail}"),
    ]
    .into_iter()
    .find(|line| size(line) <= width);
    let line = fitting.unwrap_or_else(|| match width.saturating_sub(size(&tail)) {
        room @ 4.. => clip(lane, room) + &tail,
        _ => format!("{lane}{tail}"),
    });
    clip(&line, width)
}

struct Session {
    path: PathBuf,
    claude: bool,
    turn: Turn,
    /// Where the first unread line starts, and the file size already looked at.
    line_start: u64,
    seen: u64,
    changed: SystemTime,
    backlog: bool,
    watch: Option<OwnedFd>,
}

impl Session {
    fn open(path: PathBuf, claude: bool) -> Self {
        // SAFETY: a non-negative result is a new descriptor nothing else owns.
        let watch = unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
        };
        Session {
            path,
            claude,
            turn: Turn::default(),
            line_start: 0,
            seen: 0,
            changed: SystemTime::UNIX_EPOCH,
            backlog: true,
            watch,
        }
    }

    /// Hand every new complete record to `each`; an unfinished last line waits unless `last` is set.
    fn read(&mut self, last: bool, mut each: impl FnMut(Vec<(Kind, String)>)) -> Outcome<()> {
        if let Some(watch) = &self.watch {
            // Repeated on every read because a replaced file is a new inode; the same inode is a no-op.
            let path = CString::new(self.path.as_os_str().as_bytes())?;
            // SAFETY: the descriptor is open and the path is NUL-terminated.
            unsafe { libc::inotify_add_watch(watch.as_raw_fd(), path.as_ptr(), libc::IN_MODIFY) };
        }
        let mut file = fs::File::open(&self.path)?;
        let size = file.metadata()?.len();
        if size < self.seen {
            self.line_start = 0;
        } else if size == self.seen {
            return Ok(());
        }
        self.seen = size;
        file.seek(SeekFrom::Start(self.line_start))?;
        let mut file = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let count = file.read_until(b'\n', &mut line)? as u64;
            let whole = line.ends_with(b"\n");
            if count == 0 || !(whole || last) {
                self.seen = self.seen.max(self.line_start + count);
                return Ok(());
            }
            self.line_start += count;
            if let Ok(record) = json(&String::from_utf8_lossy(&line)) {
                each(if self.claude {
                    self.turn.claude(&record)
                } else {
                    self.turn.codex(&record).into_iter().collect()
                });
            }
        }
    }
}

struct Viewer {
    worktree: PathBuf,
    home: PathBuf,
    once: bool,
    color: bool,
    tail: usize,
    width: i64,
    tty: bool,
    size: (i64, i64),
    header: String,
    session: Option<Session>,
    scanned: Option<Instant>,
    cwds: HashMap<PathBuf, String>,
}

impl Viewer {
    fn newest(&mut self) -> Option<(SystemTime, PathBuf, bool)> {
        let slug: String = self
            .worktree
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let claude = entries(&self.home.join(".claude/projects").join(slug))
            .filter(|path| is_transcript(path, ""))
            .map(|path| (mtime(&path), path, true))
            .max();
        let mut rollouts: Vec<_> = entries(&self.home.join(".codex/sessions"))
            .flat_map(|year| entries(&year))
            .flat_map(|month| entries(&month))
            .flat_map(|day| entries(&day))
            .filter(|path| is_transcript(path, "rollout-"))
            .map(|path| (mtime(&path), path, false))
            .collect();
        rollouts.sort_unstable_by(|a, b| b.cmp(a));
        let target = real(&self.worktree);
        let codex = rollouts.into_iter().take(CODEX_SCAN_LIMIT).find(|row| {
            if !self.cwds.contains_key(&row.1) {
                if let Some(cwd) = codex_cwd(&row.1) {
                    self.cwds.insert(row.1.clone(), cwd);
                }
            }
            self.cwds.get(&row.1).is_some_and(|cwd| {
                let cwd = Path::new(cwd);
                cwd == self.worktree || real(cwd) == target
            })
        });
        claude.max(codex)
    }

    /// Everything to write for one refresh.
    fn frame(&mut self) -> String {
        let size = terminal(self.width);
        let width = size.0.saturating_sub(1).max(10) as usize;
        let mut out = vec![];
        if self.session.is_none() || self.scanned.is_none_or(|at| at.elapsed() >= RESCAN) {
            let first = self.scanned.replace(Instant::now()).is_none();
            let newer = self.newest().filter(|(changed, path, _)| {
                let current = self.session.as_ref().map(|session| &session.path);
                current.is_none_or(|current| current != path && *changed > mtime(current))
            });
            let banner = if let Some((_, path, claude)) = newer {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                let start = stem.char_indices().rev().nth(7).map_or(0, |at| at.0);
                let harness = if claude { "claude" } else { "codex" };
                let banner = format!("── {harness} {}", &stem[start..]);
                self.session = Some(Session::open(path, claude));
                Some(banner)
            } else {
                (first && self.session.is_none()).then(|| "waiting for transcript…".into())
            };
            if let Some(banner) = banner {
                render(&(Meta, banner), width, self.color, &mut out);
            }
        }
        let name = self.worktree.file_name().unwrap_or_default();
        let name = name.to_string_lossy();
        let lane = name.strip_prefix("claude-").unwrap_or(&name);
        let title = if let Some(session) = &mut self.session {
            let banner = out.len();
            let backlog = std::mem::take(&mut session.backlog) && self.tail > 0;
            // An unreadable transcript is retried on the next refresh.
            let _ = session.read(self.once, |events| {
                for event in &events {
                    render(event, width, self.color, &mut out);
                }
                if backlog && out.len() - banner > self.tail {
                    out.drain(banner..out.len() - self.tail);
                }
            });
            session.changed = match mtime(&session.path) {
                SystemTime::UNIX_EPOCH => session.changed,
                changed => changed,
            };
            let age = session.changed.elapsed().unwrap_or_default().as_secs();
            header(lane, &session.turn, Some(age), width)
        } else {
            header(lane, &Turn::default(), None, width)
        };
        let mut frame = String::new();
        let resized = self.tty && size != self.size;
        if resized {
            let rows = size.1;
            frame = format!("\x1b[2J\x1b[2;{rows}r\x1b[{rows};1H");
            self.size = size;
        }
        if resized || title != self.header {
            frame += &match (self.tty, self.color) {
                (false, _) => format!("{title}\n"),
                (true, false) => format!("\x1b7\x1b[1;1H\x1b[2K{title}\x1b8"),
                (true, true) => {
                    // Not a format width: that panics above 65535.
                    let pad = " ".repeat(size.0.clamp(11, 1 << 16) as usize - 1);
                    let pad: String = pad.chars().skip(title.chars().count()).collect();
                    format!("\x1b7\x1b[1;1H\x1b[2K\x1b[1;30;43m{title}{pad}{RESET}\x1b8")
                }
            };
            self.header = title;
        }
        for line in out {
            frame += &line;
            frame.push('\n');
        }
        frame
    }

    /// Sleep until the transcript is written, the pane is resized, or the clock in the header moves on.
    fn wait(&self) {
        let watch = self.session.as_ref().and_then(|s| s.watch.as_ref());
        let mut poll = libc::pollfd {
            fd: watch.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut events = [0u8; 4096];
        // SAFETY: both buffers outlive the calls, and poll skips a negative descriptor.
        unsafe {
            if libc::poll(&mut poll, 1, 1000) > 0 {
                libc::read(poll.fd, events.as_mut_ptr().cast(), events.len());
            }
        }
    }
}

/// Columns and rows; `width` replaces the columns unless it is 0.
fn terminal(width: i64) -> (i64, i64) {
    // SAFETY: winsize is plain integers and TIOCGWINSZ fills it or leaves it zero.
    let window = unsafe {
        let mut window: libc::winsize = std::mem::zeroed();
        libc::ioctl(1, libc::TIOCGWINSZ, &mut window);
        window
    };
    let side = |name: &str, measured: u16, fallback: i64| {
        let named = std::env::var(name).ok().and_then(|v| v.parse().ok());
        named
            .filter(|side| *side > 0)
            .or(Some(i64::from(measured)).filter(|side| *side > 0))
            .unwrap_or(fallback)
    };
    let columns = side("COLUMNS", window.ws_col, 80);
    let rows = side("LINES", window.ws_row, 24);
    (if width == 0 { columns } else { width }, rows)
}

/// SIGINT is the normal way to close the viewer; SIGWINCH only has to interrupt `Viewer::wait`.
extern "C" fn on_signal(signal: libc::c_int) {
    if signal == libc::SIGINT {
        // SAFETY: isatty, write and _exit are async-signal-safe.
        unsafe {
            if libc::isatty(1) == 1 {
                libc::write(1, RELEASE.as_ptr().cast(), RELEASE.len());
            }
            libc::_exit(0);
        }
    }
}

fn parse(args: &[String]) -> Result<Option<Viewer>, String> {
    let (mut target, mut root, mut home) = (None, String::new(), String::new());
    let (mut once, mut plain, mut tail, mut width) = (false, false, 40i64, 0i64);
    let mut args = args.iter();
    let mut only_target = false;
    while let Some(arg) = args.next() {
        if only_target || !arg.starts_with('-') || arg == "-" {
            if target.replace(arg.clone()).is_some() {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        match (name, &inline) {
            ("--", None) => only_target = true,
            ("-h" | "--help", None) => return Ok(None),
            ("--once", None) => once = true,
            ("--no-color", None) => plain = true,
            ("--root" | "--home" | "--tail" | "--width", _) => {
                let number = |value: &str| {
                    let bad = |_| format!("argument {name}: invalid int value: '{value}'");
                    value.trim().parse::<i64>().map_err(bad)
                };
                let value = inline
                    .or_else(|| args.next().cloned())
                    .filter(|v| arg.contains('=') || !v.starts_with('-') || number(v).is_ok())
                    .ok_or_else(|| format!("argument {name}: expected one argument"))?;
                match name {
                    "--root" => root = value,
                    "--home" => home = value,
                    "--tail" => tail = number(&value)?,
                    _ => width = number(&value)?,
                }
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    let target = target.ok_or("the following arguments are required: target")?;
    let home = if home.is_empty() {
        std::env::home_dir().unwrap_or_else(|| "/".into())
    } else {
        real(Path::new(&home))
    };
    let root = if root.is_empty() {
        find_root(&home)
    } else {
        root.into()
    };
    Ok(Some(Viewer {
        worktree: resolve_worktree(&target, &root),
        home,
        once,
        color: !plain && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        tail: usize::try_from(tail).unwrap_or(0),
        width,
        tty: std::io::stdout().is_terminal(),
        size: (0, 0),
        header: String::new(),
        session: None,
        scanned: None,
        cwds: HashMap::new(),
    }))
}

fn main(args: &[String]) -> i32 {
    let mut viewer = match parse(args) {
        Ok(Some(viewer)) => viewer,
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(error) => {
            eprintln!("{USAGE}\nmios-lane-view: error: {error}");
            return 2;
        }
    };
    if !viewer.once {
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: the handler only makes async-signal-safe calls. An inherited "ignore" stays.
        unsafe {
            if libc::signal(libc::SIGINT, handler) == libc::SIG_IGN {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
            }
            libc::signal(libc::SIGWINCH, handler);
        }
    }
    let mut out = std::io::stdout();
    loop {
        let frame = viewer.frame();
        if let Err(error) = out.write_all(frame.as_bytes()).and_then(|()| out.flush()) {
            eprintln!("mios-lane-view: {error}");
            return 1;
        }
        if viewer.once {
            return 0;
        }
        viewer.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = r#"{"type":"user","message":{"role":"user","content":"do the thing"}}
{"type":"assistant","message":{"model":"claude-x-1","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Starting now"},{"type":"tool_use","name":"Bash","input":{"timeout":5,"command":"ls -la /very/long/path/xxxxxxxx"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","content":"line1\nline2\nline3","is_error":true}]}}
"#;

    fn viewer(dir: &Path, extra: &[&str]) -> Viewer {
        fs::create_dir_all(dir.join("repo/.devloop/worktrees/claude-lane-a")).unwrap();
        let (home, root) = (dir.join("home"), dir.join("repo"));
        fs::create_dir_all(&home).unwrap();
        let mut args = vec!["--home", home.to_str().unwrap(), "--root"];
        args.extend([root.to_str().unwrap(), "--width", "28", "lane-a"]);
        args.extend(extra);
        let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
        let mut viewer = parse(&args).unwrap().unwrap();
        viewer.tty = false;
        viewer
    }

    fn transcript(viewer: &Viewer, name: &str, text: &str) -> PathBuf {
        let slug = viewer
            .worktree
            .to_str()
            .unwrap()
            .replace(['/', '.', '_'], "-");
        let dir = viewer.home.join(".claude/projects").join(slug);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(name), text).unwrap();
        dir.join(name)
    }

    fn append(path: &Path, text: &str) {
        let mut file = fs::File::options().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn renders_what_the_python_rendered() {
        let dir = tempfile::tempdir().unwrap();
        let mut plain = viewer(dir.path(), &["--once", "--no-color"]);
        let unfinished = format!("{START}not json\n{{\"type\": \"assistant\", \"mess");
        transcript(&plain, "0123456789.jsonl", &unfinished);
        assert_eq!(
            plain.frame(),
            "lane-a x-1 running 1 tools\n── claude 23456789\n▶ do the thing\n✻ hmm\nStarting now\n\
             ● Bash ls -la /very/long/p…\n  ⎿ line1\n  ⎿ line2\n"
        );
        let mut tinted = viewer(dir.path(), &["--once", "--tail", "3"]);
        tinted.color = true;
        assert_eq!(
            tinted.frame(),
            "lane-a x-1 running 1 tools\n\x1b[2;33m── claude 23456789\x1b[0m\n\
             \x1b[36m● Bash\x1b[0m ls -la /very/long/p…\n\
             \x1b[31m  ⎿ line1\x1b[0m\n\x1b[31m  ⎿ line2\x1b[0m\n"
        );
    }

    #[test]
    fn follows_partial_lines_rotation_and_a_newer_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut view = viewer(dir.path(), &["--no-color"]);
        assert_eq!(
            view.frame(),
            "lane-a waiting 0 tools\nwaiting for transcript…\n"
        );
        let first = transcript(&view, "a.jsonl", START);
        assert!(view.frame().contains("── claude a\n"));
        append(&first, r#"{"type":"user","message":{"content":"mid"#);
        assert_eq!(view.frame(), "");
        append(&first, "dle\"}}\n");
        assert_eq!(view.frame(), "▶ middle\n");
        fs::write(
            &first,
            "{\"type\":\"user\",\"message\":{\"content\":\"rotated\"}}\n",
        )
        .unwrap();
        assert_eq!(view.frame(), "▶ rotated\n");

        let day = view.home.join(".codex/sessions/2026/12/17");
        fs::create_dir_all(&day).unwrap();
        let later = SystemTime::now() + Duration::from_secs(5);
        for (name, cwd, after) in [
            ("a", view.worktree.to_str().unwrap(), 0),
            ("b", "/other", 9),
        ] {
            let path = day.join(format!("rollout-{name}.jsonl"));
            let text = format!(
                r#"{{"type":"session_meta","payload":{{"cwd":"{cwd}"}}}}
{{"type":"turn_context","payload":{{"model":"m"}}}}
{{"type":"response_item","payload":{{"type":"function_call","name":"exec","namespace":"n","arguments":"{{\"cmd\":\"\\nls\\nx\"}}"}}}}
{{"type":"response_item","payload":{{"type":"function_call_output","output":"Wall time: 1\nOutput:\n"}}}}
"#
            );
            fs::write(&path, text).unwrap();
            let file = fs::File::options().append(true).open(&path).unwrap();
            file.set_modified(later + Duration::from_secs(after))
                .unwrap();
        }
        view.scanned = None;
        assert_eq!(
            view.frame(),
            "lane-a m running 1 tools\n── codex ollout-a\n● n.exec ls\n  ⎿ (no output)\n"
        );
    }

    #[test]
    fn half_a_surrogate_pair_does_not_lose_the_record() {
        let said = |text: &str| json(text).ok().and_then(|v| Some(v.as_str()?.to_owned()));
        assert_eq!(
            said(r#""a\ud83d b\uDE00\ud83d\ude00""#).unwrap(),
            "a\u{fffd} b\u{fffd}\u{1f600}"
        );
        assert_eq!(said(r#""\\ud83d\ud83d""#).unwrap(), "\\ud83d\u{fffd}");
        for bad in [r#""a\ud83d"#, r#""\"#, r#""\é"#, "\\"] {
            assert_eq!(said(bad), None);
        }
    }

    #[test]
    fn only_the_tool_name_is_coloured() {
        let mut out = vec![];
        for call in ["Bash ls", "StructuredOut {}", "StructuredOutputs {}"] {
            render(&(Tool, call.into()), 16, true, &mut out);
        }
        let expected = [
            "Bash\x1b[0m ls",
            "StructuredOut\x1b[0m…",
            "StructuredOut…\x1b[0m",
        ];
        assert_eq!(out, expected.map(|call| format!("\x1b[36m● {call}")));
    }

    #[test]
    fn a_write_ends_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let mut view = viewer(dir.path(), &["--no-color"]);
        let path = transcript(&view, "a.jsonl", START);
        view.frame();
        append(&path, "{}\n");
        let start = Instant::now();
        view.wait();
        assert!(start.elapsed() < Duration::from_millis(900));
    }

    #[test]
    fn the_header_shortens_and_drops_control_characters() {
        let mut turn = Turn {
            model: "claude-opus".into(),
            tools: 12,
            closed: false,
        };
        assert_eq!(
            header("l", &turn, Some(40), 60),
            "l opus idle for 40s 12 tools"
        );
        assert_eq!(
            header("a-very-long-lane-identifier-x", &turn, Some(0), 27),
            "a-very-long-lane-i… run 12t"
        );
        turn.closed = true;
        assert_eq!(header("l", &turn, Some(100), 18), "l done 12t");
        assert_eq!(clip("a \x1b[31mred\x07\n b", 40), "a [31mred b");
    }

    #[test]
    fn bad_arguments_are_refused() {
        for (args, error) in [
            (vec![], "the following arguments are required: target"),
            (vec!["a", "b"], "unrecognized arguments: b"),
            (
                vec!["--tail", "x", "a"],
                "argument --tail: invalid int value: 'x'",
            ),
            (
                vec!["--home", "--once", "a"],
                "argument --home: expected one argument",
            ),
        ] {
            let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
            assert_eq!(parse(&args).err().unwrap(), error);
        }
    }
}
