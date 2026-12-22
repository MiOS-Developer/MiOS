// AI-hint: Wakes the verified head and worker panes of a workspace that have relay work waiting, and journals each delivery privately.
// AI-related: usr/libexec/mios/mios-workspace-dispatch, usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_worker_launch.py, usr/share/mios/mios.toml
use crate::support::{self, Json, Outcome};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-workspace-dispatch", main)];

const ADAPTER: &str = "/usr/libexec/mios/mios-mcp-server";
const OBSERVER: &str = "/usr/bin/mios agents --watch";
const TASK_CLI: &str = "/usr/bin/mios-task";
const CLI_ROOT: &str = "/usr/lib/mios/agent-cli";
const REFILL_WAKE: &str =
    "MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.";
const NO_INVENTORY: &str = "Native slot lookup unavailable.";
const CLIENT_BUSY: &[&str] = &[
    "press esc",
    "allow once",
    "allow always",
    "thinking",
    "waiting for response",
    "running tool",
    "approve",
    "deny",
];
/// Read-only tools whose approval dialog the dispatcher may accept for a verified chat.
const AUTO_TOOLS: &[&str] = &[
    "mios_agent_worker_context",
    "mios_agent_receive",
    "mios_agent_ack",
    "mios_agent_send",
    "mios_agent_list",
    "mios_agent_register",
    "mios_agent_observe",
    "mios_workspace_slots",
    "mios_tmux_worker_context",
    "mios_tmux_worker_status",
    "tool_search",
    "system_status",
    "service_status",
    "mios_recipe__service_status",
    "mios_recipe__os_control_health",
    "linux_desktop_window_list",
    "linux_desktop_find_element_by_name",
    "list_installed_apps",
    "sys_env_snapshot",
];

/// A pattern this file owns; the tests compile each one.
macro_rules! pattern {
    ($text:expr) => {{
        static HELD: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new($text).ok());
        HELD.as_ref().ok_or("invalid built-in pattern")
    }};
}

/// A command that ran and failed: the workspace is not up, which is not worth a log line.
#[derive(Debug)]
struct Failed;
impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a command failed")
    }
}
impl std::error::Error for Failed {}

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs() as i64)
}
fn uid() -> u32 {
    // SAFETY: getuid has no failure mode.
    unsafe { libc::getuid() }
}
fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}
fn text<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or("")
}
fn number(row: &Json, key: &str) -> Option<i64> {
    match row.get(key)? {
        Json::Int(n) => Some(*n),
        Json::Float(n) => Some(*n as i64),
        _ => None,
    }
}
fn need(row: &Json, key: &str) -> Outcome<i64> {
    number(row, key).ok_or_else(|| format!("no number {key}").into())
}
fn list<'a>(row: &'a Json, key: &str) -> &'a [Json] {
    match row.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}
fn entries<'a>(row: &'a Json, key: &str) -> &'a [(String, Json)] {
    match row.get(key) {
        Some(Json::Dict(rows)) => rows,
        _ => &[],
    }
}
fn set(row: &Json, key: &str) -> bool {
    !matches!(
        row.get(key),
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0))
    ) && !matches!(row.get(key), Some(Json::Str(s)) if s.is_empty())
}
fn agent<'a>(state: &'a Json, key: &str) -> &'a Json {
    state
        .get("agents")
        .and_then(|a| a.get(key))
        .unwrap_or(&Json::Null)
}
fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(k, v)| (k.to_owned(), v)).into())
}
fn with<const N: usize>(event: &Json, more: [(&str, Json); N]) -> Json {
    let mut rows = match event {
        Json::Dict(rows) => rows.clone(),
        _ => vec![],
    };
    rows.extend(more.map(|(k, v)| (k.to_owned(), v)));
    Json::Dict(rows)
}
fn string(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}
fn strings(values: &[String]) -> Json {
    Json::List(values.iter().map(string).collect())
}
fn count(n: usize) -> Json {
    Json::Int(n as i64)
}
fn read(path: &Path) -> Outcome<Json> {
    Json::parse(&fs::read_to_string(path)?)
}
fn joined(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn shown(text: &str) -> Vec<&str> {
    text.lines().filter(|l| !l.trim().is_empty()).collect()
}
fn tail<'a, 'b>(lines: &'a [&'b str], keep: usize) -> &'a [&'b str] {
    &lines[lines.len().saturating_sub(keep)..]
}
fn holds(text: &str, any: &[&str]) -> bool {
    any.iter().any(|part| text.contains(part))
}
fn check(argv: &[&str], seconds: u64) -> Outcome<String> {
    let done = support::run(argv, None, Some(Duration::from_secs(seconds)))?;
    if done.timed_out {
        return Err("a command timed out".into());
    }
    if done.code != 0 {
        return Err(Failed.into());
    }
    Ok(String::from_utf8(done.stdout)?)
}
/// Run a client command for its exit status only: a process it leaves behind cannot hold this one up.
fn finishes(command: &mut Command, seconds: u64) -> Outcome<bool> {
    let quiet = command.stdin(Stdio::null()).stdout(Stdio::null());
    let mut child = quiet.stderr(Stdio::null()).spawn()?;
    let end = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= end {
            let _ = child.kill();
            child.wait()?;
            return Err("a command timed out".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn time_label(seconds: i64) -> String {
    if seconds % 60 == 0 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}
fn is_id(text: &str, mark: char) -> bool {
    text.strip_prefix(mark)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The account's own home, whatever $HOME says.
fn account_home() -> Outcome<PathBuf> {
    // SAFETY: one thread calls getpwuid, and the entry is copied before any other call.
    let home = unsafe {
        let entry = libc::getpwuid(uid());
        (!entry.is_null()).then(|| std::ffi::CStr::from_ptr((*entry).pw_dir).to_owned())
    };
    Ok(home.ok_or("no account entry")?.into_string()?.into())
}
fn from_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}
fn home() -> Outcome<PathBuf> {
    from_env("HOME").map_or_else(account_home, Ok)
}

/// Parent pid and start time of a live process of this user.
fn process_identity(pid: i64) -> Outcome<(i64, i64)> {
    let root = PathBuf::from(format!("/proc/{pid}"));
    if root.metadata()?.uid() != uid() {
        return Err("process_owner_changed".into());
    }
    let stat = fs::read_to_string(root.join("stat"))?;
    let fields: Vec<_> = stat
        .rsplit_once(") ")
        .ok_or("no process state")?
        .1
        .split_whitespace()
        .collect();
    match fields.as_slice() {
        ["Z", ..] => Err("process_exited".into()),
        f if f.len() > 19 => Ok((f[1].parse()?, f[19].parse()?)),
        _ => Err("no process state".into()),
    }
}
fn descendant(mut pid: i64, ancestor: i64) -> bool {
    for _ in 0..128 {
        let Ok((parent, _)) = process_identity(pid) else {
            return false;
        };
        if pid == ancestor {
            return pid > 1;
        }
        if parent <= 1 {
            return false;
        }
        pid = parent;
    }
    false
}

/// A capture with escapes as (all text, text that is not dim). `breaks` keeps the line breaks of dim runs.
fn decode(raw: &str, breaks: bool) -> Outcome<(String, String)> {
    let escape = pattern!(r"\x1b\[([0-9;:]*)([A-Za-z])|\x1b[^\[]")?;
    let (mut full, mut typed, mut dim, mut at) = (String::new(), String::new(), false, 0);
    let mut put = |part: &str, dim: bool| {
        full.push_str(part);
        if !dim {
            typed.push_str(part);
        } else if breaks {
            typed.push_str(&"\n".repeat(part.matches('\n').count()));
        }
    };
    for found in escape.captures_iter(raw) {
        let Some(all) = found.get(0) else { continue };
        put(&raw[at..all.start()], dim);
        at = all.end();
        if found.get(2).is_none_or(|m| m.as_str() != "m") {
            continue;
        }
        let codes: Vec<_> = found[1].split([';', ':']).collect();
        let mut i = 0;
        while i < codes.len() {
            // An extended colour carries its own numbers; a 2 there is not "dim".
            i += match (codes[i], codes.get(i + 1)) {
                ("38" | "48" | "58", Some(&"5")) => 3,
                ("38" | "48" | "58", Some(&"2")) => 5,
                (code, _) => {
                    dim = code == "2" || dim && !matches!(code, "" | "0" | "22");
                    1
                }
            };
        }
    }
    put(&raw[at..], dim);
    Ok((full.replace('\u{a0}', " "), typed.replace('\u{a0}', " ")))
}
fn idle_hint(line: &str) -> Outcome<bool> {
    Ok(pattern!(
        r#"(?i)^\s*[│|]?\s*[>❯›]\s*(?:Type your message|Try ["']|Type @|Ask anything|Ask |Message |Send a message|Enter a prompt|What would you like)[^│|]*[│|]?\s*$"#
    )?
    .is_match(line))
}

/// The one chat a codex client of `home` holds open in `cwd`, never its guardian reviewer's.
fn chat(home: &Path, pid: i64, cwd: &str) -> Outcome<Option<String>> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    if proc.metadata()?.uid() != uid()
        || fs::canonicalize(proc.join("cwd"))? != fs::canonicalize(cwd)?
    {
        return Ok(None);
    }
    let sessions = home.join(".codex/sessions");
    let rollout = pattern!(r"^rollout-.*-([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl$")?;
    let mut chats = BTreeSet::new();
    for link in fs::read_dir(proc.join("fd"))? {
        let Ok(path) = fs::canonicalize(link?.path()) else {
            continue;
        };
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let Some(id) = rollout
            .captures(name)
            .filter(|_| path.starts_with(&sessions))
        else {
            continue;
        };
        let mut line = String::new();
        BufReader::new(File::open(&path)?).read_line(&mut line)?;
        let first = Json::parse(&line)?;
        let meta = first.get("payload").ok_or("no chat header")?;
        let guardian = text(meta, "thread_source") == "guardian_review"
            && meta
                .get("source")
                .is_some_and(|s| s.compact(true, true) == r#"{"subagent":{"other":"guardian"}}"#);
        if !guardian && text(meta, "id") == &id[1] && text(meta, "cwd") == cwd {
            chats.insert(id[1].to_owned());
        }
    }
    Ok(if chats.len() == 1 {
        chats.pop_first()
    } else {
        None
    })
}

fn be(bytes: &[u8], at: usize, size: usize) -> Outcome<usize> {
    let part = bytes.get(at..at + size).ok_or("short database page")?;
    Ok(part.iter().fold(0, |n, b| n << 8 | usize::from(*b)))
}
fn varint(bytes: &[u8], at: &mut usize) -> Outcome<usize> {
    let mut value = 0usize;
    for i in 0..9 {
        let byte = be(bytes, *at, 1)?;
        *at += 1;
        if i == 8 {
            return Ok(value << 8 | byte);
        }
        value = value << 7 | byte & 0x7f;
        if byte < 0x80 {
            break;
        }
    }
    Ok(value)
}

#[derive(Debug, PartialEq)]
enum Cell {
    Null,
    Int(i64),
    Text(String),
    Other,
}
fn cells(record: &[u8]) -> Outcome<Vec<Cell>> {
    let mut at = 0;
    let mut data = varint(record, &mut at)?;
    let end = data;
    let mut row = vec![];
    while at < end {
        let kind = varint(record, &mut at)?;
        let size = match kind {
            0 | 8 | 9 => 0,
            1..=4 => kind,
            5 => 6,
            6 | 7 => 8,
            _ => kind.saturating_sub(12) / 2,
        };
        let body = record
            .get(data..data.saturating_add(size))
            .ok_or("short database row")?;
        data += size;
        row.push(match kind {
            0 => Cell::Null,
            1..=6 => {
                let unused = 64 - 8 * size as u32;
                Cell::Int(((be(body, 0, size)? as i64) << unused) >> unused)
            }
            8 | 9 => Cell::Int(kind as i64 - 8),
            k if k >= 13 && k % 2 == 1 => Cell::Text(String::from_utf8_lossy(body).into()),
            _ => Cell::Other,
        });
    }
    Ok(row)
}

/// A read-only look at an SQLite file and its committed write-ahead log. It takes no lock and writes nothing.
struct Database {
    file: File,
    wal: Option<File>,
    frames: HashMap<usize, u64>,
    page: usize,
    usable: usize,
}
impl Database {
    fn open(path: &Path) -> Outcome<Self> {
        // A live rollback journal means a write is under way or was cut short.
        let mut mark = [0; 1];
        if File::open(beside(path, "-journal")).is_ok_and(|f| f.read_exact_at(&mut mark, 0).is_ok())
            && mark != [0]
        {
            return Err("database is being written".into());
        }
        let file = File::open(path)?;
        let mut head = [0; 100];
        file.read_exact_at(&mut head, 0)?;
        if !head.starts_with(b"SQLite format 3\0") {
            return Err("not a readable database".into());
        }
        let page = match be(&head, 16, 2)? {
            1 => 65536,
            n => n,
        };
        let usable = page - usize::from(head[20]).min(page);
        if usable < 480 {
            return Err("invalid database page size".into());
        }
        let wal = File::open(beside(path, "-wal")).ok();
        let mut db = Database {
            file,
            wal,
            frames: HashMap::new(),
            page,
            usable,
        };
        db.index_log()?;
        // A new database holds its text encoding (1 is UTF-8) only in the log until the first checkpoint.
        if be(&db.load(1)?, 56, 4)? != 1 {
            return Err("not a readable database".into());
        }
        Ok(db)
    }
    fn index_log(&mut self) -> Outcome<()> {
        let Some(wal) = &self.wal else {
            return Ok(());
        };
        let mut log = BufReader::new(wal);
        let mut head = [0; 32];
        if log.read_exact(&mut head).is_err()
            || be(&head, 0, 4)? & !1 != 0x377f_0682
            || be(&head, 8, 4)? != self.page
        {
            return Ok(());
        }
        let big = head[3] & 1 == 1;
        let sum = |(mut a, mut b): (u32, u32), data: &[u8]| {
            let word = |w: &[u8]| {
                let w = [w[0], w[1], w[2], w[3]];
                if big {
                    u32::from_be_bytes(w)
                } else {
                    u32::from_le_bytes(w)
                }
            };
            for pair in data.as_chunks::<8>().0 {
                a = a.wrapping_add(word(pair)).wrapping_add(b);
                b = b.wrapping_add(word(&pair[4..])).wrapping_add(a);
            }
            (a, b)
        };
        let stated = |b: &[u8], at| -> Outcome<(u32, u32)> {
            Ok((be(b, at, 4)? as u32, be(b, at + 4, 4)? as u32))
        };
        let mut running = sum((0, 0), &head[..24]);
        if running != stated(&head, 24)? {
            return Ok(());
        }
        let (mut frame, mut at, mut open) = (vec![0; 24 + self.page], 32, vec![]);
        while log.read_exact(&mut frame).is_ok() {
            running = sum(sum(running, &frame[..8]), &frame[24..]);
            if frame[8..16] != head[16..24] || running != stated(&frame, 16)? {
                break;
            }
            open.push((be(&frame, 0, 4)?, at + 24));
            at += frame.len() as u64;
            if be(&frame, 4, 4)? != 0 {
                self.frames.extend(open.drain(..));
            }
        }
        Ok(())
    }
    fn load(&self, number: usize) -> Outcome<Vec<u8>> {
        let mut bytes = vec![0; self.page];
        match (self.frames.get(&number), &self.wal) {
            (Some(at), Some(wal)) => wal.read_exact_at(&mut bytes, *at)?,
            _ => self.file.read_exact_at(
                &mut bytes,
                (number.checked_sub(1).ok_or("invalid database page")? * self.page) as u64,
            )?,
        }
        Ok(bytes)
    }
    fn rows(&self, root: usize) -> Outcome<Vec<Vec<Cell>>> {
        let (mut pages, mut rows, mut visited) = (vec![root], vec![], HashSet::new());
        while let Some(number) = pages.pop() {
            if !visited.insert(number) {
                return Err("database page cycle".into());
            }
            let page = self.load(number)?;
            let base = if number == 1 { 100 } else { 0 };
            let cell = |table: usize, i: usize| be(&page, base + table + 2 * i, 2);
            let total = be(&page, base + 3, 2)?;
            match page[base] {
                5 => {
                    pages.push(be(&page, base + 8, 4)?);
                    for i in 0..total {
                        pages.push(be(&page, cell(12, i)?, 4)?);
                    }
                }
                13 => {
                    for i in 0..total {
                        rows.push(cells(&self.payload(&page, cell(8, i)?)?)?);
                    }
                }
                _ => return Err("unsupported database table".into()),
            }
        }
        Ok(rows)
    }
    fn payload(&self, page: &[u8], mut at: usize) -> Outcome<Vec<u8>> {
        let size = varint(page, &mut at)?;
        varint(page, &mut at)?;
        if size > 64 << 20 {
            return Err("database row too large".into());
        }
        let (most, least) = (self.usable - 35, (self.usable - 12) * 32 / 255 - 23);
        let local = if size <= most {
            size
        } else {
            let spill = least + (size - least) % (self.usable - 4);
            if spill <= most { spill } else { least }
        };
        let mut data = page
            .get(at..at + local)
            .ok_or("short database cell")?
            .to_vec();
        let mut next = if local < size {
            be(page, at + local, 4)?
        } else {
            0
        };
        while data.len() < size {
            let more = self.load(next)?;
            next = be(&more, 0, 4)?;
            data.extend_from_slice(&more[4..self.usable.min(4 + size - data.len())]);
        }
        Ok(data)
    }
    /// Every queued item of `thread`: its `updated_at_ms` when `dated`, else NULL.
    fn queued(&self, thread: &str, dated: bool) -> Outcome<Vec<Cell>> {
        let table = |row: &Vec<Cell>| {
            let is = |i: usize, name: &str| matches!(row.get(i), Some(Cell::Text(t)) if t == name);
            is(0, "table") && is(1, "queued_items")
        };
        let schema = self.rows(1)?;
        let Some([_, _, _, Cell::Int(root), Cell::Text(sql)]) =
            schema.iter().find(|r| table(r)).map(Vec::as_slice)
        else {
            return Err("no queued_items table".into());
        };
        let (mut depth, mut quoted, mut names) = (0, None, vec![String::new()]);
        for c in sql.chars() {
            match (quoted, c) {
                (Some(q), _) if q == c => quoted = None,
                (None, '\'' | '"' | '`') => quoted = Some(c),
                (None, '(') => depth += 1,
                (None, ')') => depth -= 1,
                (None, ',') if depth == 1 => {
                    names.push(String::new());
                    continue;
                }
                _ => {}
            }
            if depth > 0 {
                if let Some(name) = names.last_mut() {
                    name.push(c);
                }
            }
        }
        let column = |name: &str| {
            names
                .iter()
                .position(|n| {
                    n.trim_start_matches(|c: char| c == '(' || c.is_whitespace())
                        .split_whitespace()
                        .next()
                        .is_some_and(|w| {
                            w.trim_matches(['"', '`', '[', ']'])
                                .eq_ignore_ascii_case(name)
                        })
                })
                .ok_or("queued_items has another shape")
        };
        let owner = column("thread_id")?;
        let updated = if dated {
            column("updated_at_ms")?
        } else {
            usize::MAX
        };
        Ok(self
            .rows(usize::try_from(*root)?)?
            .into_iter()
            .filter(|row| matches!(row.get(owner), Some(Cell::Text(t)) if t == thread))
            .map(|mut row| {
                if updated < row.len() {
                    row.swap_remove(updated)
                } else {
                    Cell::Null
                }
            })
            .collect())
    }
}
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Backpressure only: does the client's own queue hold items for `thread`, all older than `stale_before` when given?
/// The client has no queue listing; an unknown format leaves the time-based throttling.
fn queue_busy(thread: &str, home: &Path, stale_before: Option<i64>) -> Outcome<bool> {
    let mut files = vec![];
    for entry in fs::read_dir(home)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("queue_") && name.ends_with(".sqlite") {
            files.push((fs::metadata(&path)?.modified()?, path));
        }
    }
    files.sort_by_key(|file| std::cmp::Reverse(file.0));
    for (_, path) in files {
        let info = fs::symlink_metadata(&path)?;
        if !info.is_file() || info.uid() != uid() {
            continue;
        }
        // A checkpoint during the scan would mix two versions, so scan again.
        let version = || {
            [path.clone(), beside(&path, "-wal")].map(|p| {
                fs::metadata(p)
                    .ok()
                    .map(|m| (m.len(), m.mtime(), m.mtime_nsec()))
            })
        };
        for _ in 0..3 {
            let before = version();
            let found =
                Database::open(&path).and_then(|db| db.queued(thread, stale_before.is_some()));
            if before != version() {
                continue;
            }
            let Ok(items) = found else { break };
            let Some(limit) = stale_before else {
                return Ok(!items.is_empty());
            };
            // Text and blobs sort above every number, so one of them is the newest.
            let newest = items.iter().try_fold(0, |top, cell| match cell {
                Cell::Int(n) => Some(top.max(*n)),
                Cell::Null => Some(top),
                _ => None,
            });
            return Ok(newest.is_some_and(|n| n > 0 && n <= limit * 1000));
        }
    }
    Ok(false)
}

fn label(task: &str) -> Outcome<String> {
    let title = task.lines().next().unwrap_or("");
    if pattern!(r"(?i)password|secret|token|bearer|[A-Za-z0-9_-]{32,}")?.is_match(title) {
        return Ok("Worker".into());
    }
    let words: Vec<_> = pattern!(r"[A-Za-z][A-Za-z0-9-]{1,15}")?
        .find_iter(title)
        .take(3)
        .map(|m| m.as_str())
        .collect();
    let name: String = words.join(" ").chars().take(22).collect();
    Ok(if name.is_empty() {
        "Worker".into()
    } else {
        name
    })
}
/// The subject of a registry title, never pane text or a worker prompt.
fn task_caption(title: &str, number: Option<i64>) -> Outcome<String> {
    let title = pattern!(r"^Recovery review of #[0-9]+ +")?.replace(title, "Review ");
    let title = pattern!(r"^(?:[MPQF]\d+(?:-\d+)?[ :]+|task_\d+[: ]+)+")?.replace(&title, "");
    let named = label(&title)?;
    let words: Vec<_> = named
        .split_whitespace()
        .filter(|w| {
            let skipped = [
                "a", "an", "the", "and", "to", "of", "in", "one", "mios", "add", "keep", "fix",
            ];
            !skipped.contains(&w.to_lowercase().as_str())
        })
        .collect();
    let name = if !words.is_empty() {
        words.join(" ")
    } else {
        number
            .filter(|n| *n != 0)
            .map_or("Worker".into(), |n| format!("Task {n}"))
    };
    let cut: String = name.chars().take(18).collect();
    Ok(cut.trim_end().to_owned())
}

#[derive(Clone, Debug, Default)]
struct Slot {
    pane: String,
    kind: String,
    pid: i64,
    cwd: String,
    task: String,
}
/// One worker pane: its fixed slot and the task changes the relay has witnessed.
#[derive(Debug, Default)]
struct Worker {
    id: String,
    slot: Slot,
    current: Option<String>,
    changed: i64,
    launch: Option<String>,
    checkout: Option<Json>,
    activity: &'static str,
    brief: String,
}
impl Worker {
    fn task(&self) -> &str {
        self.current.as_deref().unwrap_or(&self.slot.task)
    }
}
fn worker<'a>(workers: &'a [Worker], id: &str) -> Option<&'a Worker> {
    workers.iter().find(|w| w.id == id)
}
struct Group {
    key: String,
    workers: Vec<Worker>,
    head: Slot,
}
struct Ui {
    socket: String,
    pane: String,
    window: String,
    session: String,
}

fn activity(r: &Json) -> &'static str {
    match text(r, "native_goal") {
        goal if set(r, "paused") || goal == "paused" => "parked",
        _ if !set(r, "mcp_verified") || set(r, "blocker") => "error",
        _ if text(r, "headless_status") == "running" => "running",
        "blocked" | "goal_dispatch_deferred_blocked" | "usageLimited" | "budgetLimited" => {
            "blocked"
        }
        "complete" => "done",
        _ => "waiting",
    }
}
fn verified_adapter(r: &Json, state: &Json, key: &str) -> bool {
    let owner = agent(state, text(r, "worker_id"));
    text(r, "execution") == "headless"
        && r.get("mcp_verified") == Some(&Json::Bool(true))
        && number(r, "verified_reviewer_pid").is_some_and(|p| Some(p) == number(r, "cli_pid"))
        && text(owner, "parent_agent_id") == key
        && !set(owner, "closed")
        && number(owner, "expires").unwrap_or(0) > now()
}
fn bind(r: &Json, slot: Slot, state: &Json, key: &str) -> Worker {
    let pid = Some(slot.pid);
    let capable = number(r, "handoff_capable_pid") == pid;
    let task = text(r, "current_task_id");
    let moved = !task.is_empty() && task != slot.task && capable && verified_adapter(r, state, key);
    let launch = text(r, "launch_id");
    Worker {
        id: text(r, "worker_id").into(),
        current: moved.then(|| task.into()),
        changed: number(r, "handoff_at").filter(|_| moved).unwrap_or(0),
        launch: (capable && !launch.is_empty()).then(|| launch.into()),
        checkout: r
            .get("checkout_status")
            .filter(|_| capable && number(r, "auto_update_pid") == pid)
            .cloned(),
        activity: activity(r),
        brief: text(r, "task").chars().take(22).collect(),
        slot,
    }
}

/// The task registry: unclaimed work in roadmap order, and every row by its id and `task_N` alias.
struct Registry {
    eligible: Vec<Json>,
    rows: Vec<Json>,
    index: HashMap<String, usize>,
}
impl Registry {
    fn new(eligible: Vec<Json>, rows: Vec<Json>) -> Self {
        let id = |(i, r): (usize, &Json)| (text(r, "id").to_owned(), i);
        let index = rows.iter().enumerate().map(id).collect();
        Registry {
            eligible,
            rows,
            index,
        }
    }
    fn get(&self, id: &str) -> Option<&Json> {
        self.index.get(id).map(|i| &self.rows[*i])
    }
    fn numbered(&self, alias: &str) -> Option<usize> {
        let wanted: i64 = alias.strip_prefix("task_")?.parse().ok()?;
        (self.rows.iter()).rposition(|r| number(r, "number") == Some(wanted))
    }
}
fn status_in(row: &Json, any: &[&str]) -> bool {
    any.contains(&text(row, "status"))
}

fn slot_summary(pane: &str, matched: &BTreeSet<u64>, total: usize) -> String {
    let named: Vec<_> = matched.iter().take(64).map(|p| format!("%{p}")).collect();
    let more = if matched.len() > 64 { ",…" } else { "" };
    format!(
        "Fresh native ownership check for {pane}: {}/{total} worker panes matched [{}{more}]. \
         Ownership alone does not show task progress.",
        matched.len(),
        named.join(",")
    )
}
/// How many attached tasks are done, from claims and evidence rather than a saved pane roster.
fn task_progress(workers: &[Worker], registry: &Registry) -> String {
    let (mut finished, mut awaiting) = (0, 0);
    for w in workers {
        let Some(row) = registry.get(w.task()) else {
            continue;
        };
        let owner = text(row, "owner");
        if owner != w.id && (w.current.is_some() || !owner.is_empty())
            || !status_in(row, &["completed", "done"])
        {
            continue;
        }
        if text(row, "verification_evidence").trim().is_empty() {
            awaiting += 1;
        } else {
            finished += 1;
        }
    }
    let available = (registry.eligible.iter())
        .filter(|t| {
            !set(t, "owner") && (registry.get(text(t, "id"))).is_some_and(|row| !set(row, "owner"))
        })
        .count();
    format!(
        "Registry sample: {finished} attached tasks marked done with evidence, {awaiting} missing evidence, \
         {available} unowned candidates before scope checks."
    )
}
/// Claims beyond each worker's own slot. Identifiers and flags only; it never infers a reassignment.
fn claim_review(workers: &[Worker], registry: &Registry) -> Json {
    let available: HashSet<_> = registry.eligible.iter().map(|t| text(t, "id")).collect();
    let mut extra: Vec<(&Worker, Vec<Json>, Option<&str>)> = vec![];
    for row in &registry.rows {
        let id = text(row, "id");
        let Some(w) = worker(workers, text(row, "owner")).filter(|w| w.slot.task != id) else {
            continue;
        };
        if status_in(row, &["completed", "done", "cancelled", "canceled"]) {
            continue;
        }
        let at = (extra.iter().position(|e| e.0.id == w.id)).unwrap_or_else(|| {
            extra.push((w, vec![], None));
            extra.len() - 1
        });
        let field = |key| row.get(key).cloned().unwrap_or(Json::Null);
        extra[at].1.push(dict([
            ("id", string(id)),
            ("number", field("number")),
            ("status", field("status")),
            ("eligible", Json::Bool(available.contains(id))),
        ]));
        if w.current.as_deref() == Some(id) {
            extra[at].2 = Some(id);
        }
    }
    let entry = |(w, claims, current): (&Worker, Vec<Json>, Option<&str>)| {
        let row = dict([
            ("pane", string(&w.slot.pane)),
            ("launch", string(&w.slot.task)),
            ("claims", Json::List(claims)),
        ]);
        let row = match current {
            Some(id) => with(&row, [("current", string(id))]),
            None => row,
        };
        (w.id.clone(), row)
    };
    Json::Dict(extra.into_iter().map(entry).collect())
}
fn review_hint(review: &Json) -> String {
    let Json::Dict(rows) = review else {
        return String::new();
    };
    if rows.is_empty() {
        return String::new();
    }
    let claims: Vec<_> = rows.iter().map(|r| list(&r.1, "claims").len()).collect();
    format!(
        " {} additional claims across {} workers ({} with multiple). {} explicitly bound. \
         Check claim_review in workspace-delivery.jsonl before reassignment.",
        claims.iter().sum::<usize>(),
        rows.len(),
        claims.iter().filter(|n| **n > 1).count(),
        (rows.iter())
            .filter(|r| r.1.get("current").is_some())
            .count()
    )
}

fn prompt(head: bool, reports: usize) -> String {
    if !head {
        return "MiOS Workspace. Read and acknowledge your pending head message via MiOS MCP. \
                Honor pauses. Use the bound task and worktree only. Send evidence or a precise blocker \
                to the head before yielding. Do not sleep to wait."
            .into();
    }
    let inbox = if reports > 0 {
        format!("Read and ack {reports} reports as recipient. ")
    } else {
        String::new()
    };
    format!(
        "MiOS head. {inbox}No new authority. Honor pauses. Refill cheapest ready roadmap work first. \
         Send /goal <current_task_id> <objective> via MCP. Verify native_goal and goal_task_id."
    )
}
/// Shorten the two known summaries; anything else stays as it is.
fn compact_sample(sample: &str, claims: &str) -> Outcome<String> {
    let bound = pattern!(r"(\d+/\d+) worker panes matched")?
        .captures(sample)
        .map_or(sample.to_owned(), |m| format!("Bound {}.", &m[1]));
    let done = pattern!(
        r"^Registry sample: (\d+) attached tasks marked done with evidence, (\d+) missing evidence, (\d+) unowned candidates before scope checks\.$"
    )?
    .captures(claims)
    .map_or(claims.to_owned(), |m| {
        format!("Done {}, unverified {}, unowned {}.", &m[1], &m[2], &m[3])
    });
    Ok(format!("{bound} {done}").trim().to_owned())
}
fn compact_checks(notices: &[(String, String)]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = vec![];
    for (_, item) in notices {
        let (pane, check) = item.split_once(' ').unwrap_or((item, ""));
        match groups.iter_mut().find(|g| g.0 == check) {
            Some(group) => group.1.push(pane),
            None => groups.push((check, vec![pane])),
        }
    }
    let mut out: Vec<String> = (groups.iter())
        .map(|(check, panes)| match (panes.as_slice(), *check) {
            ([pane], _) => format!("{pane} {check}"),
            (_, "refill-review") => format!("Review idle {}", panes.join(",")),
            _ => format!("{check} {}", panes.join(",")),
        })
        .collect();
    if groups.iter().any(|g| g.0.ends_with("-receipt-pending")) {
        out.push("Check oldest ID with recipient. Never replay or ack for peers".into());
    }
    if groups.iter().any(|g| g.0.ends_with("-verify-delivery")) {
        out.push("Verify tested output or blocker".into());
    }
    out.join(". ") + "."
}
/// The shortlist and the receipt that names this set of completions; only registry numbers reach a prompt.
fn roadmap_hint(review: &Json) -> (String, String) {
    let numbers: Vec<_> = (list(review, "candidates").iter())
        .filter_map(|t| match t.get("number") {
            Some(Json::Int(n)) if *n > 0 => Some(n.to_string()),
            _ => None,
        })
        .take(24)
        .collect();
    if numbers.is_empty() {
        return Default::default();
    }
    let hint = format!(
        " Roadmap shortlist {}. Recheck --worker-next, review and release before --worker-refill and MCP /goal.",
        numbers.join(",")
    );
    let completed = list(review, "completed");
    if completed.is_empty() {
        return (String::new(), hint);
    }
    let payload = Json::List(vec![
        string(text(review, "head")),
        Json::List(completed.to_vec()),
        strings(&numbers),
    ]);
    (
        format!("rotation:{}", hash(&payload.dumps(false, true))),
        hint,
    )
}
/// Name only the acknowledged completions of this sample, in report order.
fn rotation_review(review: Option<&Json>, workers: &[Worker], ready: &BTreeSet<String>) -> String {
    let Some(review) = review else {
        return String::new();
    };
    let named = |row: &&Json| {
        let (id, pane, launch) = (
            text(row, "worker_id"),
            text(row, "pane"),
            text(row, "launch_id"),
        );
        let complete = strings(&[id.into(), text(row, "from_task_id").into(), launch.into()]);
        ready.contains(id)
            && is_id(pane, '%')
            && worker(workers, id).is_some_and(|w| {
                w.slot.pane == pane && w.activity == "done" && w.launch.as_deref() == Some(launch)
            })
            && set(row, "acknowledged")
            && list(review, "completed").contains(&complete)
            && matches!(text(row, "checkout"), "current" | "updated")
    };
    let panes: Vec<_> = (list(review, "waiting").iter())
        .filter(named)
        .take(8)
        .map(|row| text(row, "pane"))
        .collect();
    if panes.is_empty() {
        return String::new();
    }
    format!(
        " Review {} now. Verify output and claims before release. Refill eligible slots alongside blocker work.",
        panes.join(",")
    )
}
fn recovery_prompt(
    workers: &[Worker],
    ready: &BTreeSet<String>,
    inbox: usize,
    checks: usize,
    rotation: &str,
) -> String {
    let mut blocked: Vec<_> = (workers.iter())
        .filter(|w| ready.contains(&w.id) && w.activity == "blocked")
        .map(|w| w.slot.pane.as_str())
        .collect();
    blocked.sort_unstable();
    let scope = match blocked.len() {
        0 => String::new(),
        n if n > 12 => format!(" Blocked {} +{}.", blocked[..12].join(","), n - 12),
        _ => format!(" Blocked {}.", blocked.join(",")),
    };
    format!(
        "MiOS MCP: {inbox} mail, {checks} checks.{rotation}{scope} Run {ADAPTER} --worker-recovery. \
         Send eligible batches via mios_agent_plan. Review outputs, refill cheapest roadmap tasks, coordinate disjoint ownership. \
         Only reply with new resolutions. Verify edits. Honor pauses and current scope."
    )
}
fn is_report(message: &Json) -> bool {
    let id = text(message, "message_id");
    !id.starts_with("startup-") && !id.starts_with("attached-")
}

fn wake_screen(screen: &str, draft: bool) -> bool {
    let lines: Vec<_> = (screen.lines().map(str::trim))
        .filter(|l| !l.is_empty())
        .collect();
    // The queue editor shortcut is chrome, not another pending draft.
    let said: Vec<_> = (lines.iter().copied())
        .filter(|l| *l != "shift+← edit last queued message")
        .collect();
    let said = said.join(" ").to_lowercase();
    let expected = format!(
        "› {}",
        if draft {
            REFILL_WAKE
        } else {
            "Ask Codex to do anything"
        }
    );
    let Some(at) = lines.iter().rposition(|l| *l == expected) else {
        return false;
    };
    if at + 4 < lines.len() || lines.len() < 2 {
        return false;
    }
    let hint = if draft {
        "tab to queue message"
    } else {
        "← for agents"
    };
    let hinted = |line: &str| line.to_lowercase().starts_with(hint);
    // The client may wrap the workspace title above its key hints.
    let footer = match &lines[at + 1..] {
        [title, _, last] if hinted(last) => vec![*title, *last],
        rest => rest.to_vec(),
    };
    let (Some(last), 1..=2) = (footer.last(), footer.len()) else {
        return false;
    };
    // A head turn can run without a goal footer: only steer one that is visibly busy.
    let busy = footer.len() == 2 && hinted(last) && said.contains("esc to interrupt");
    (busy || last.to_lowercase().contains("pursuing goal"))
        && (footer.len() == 1 || footer[0].contains(" · "))
        && !holds(
            &said,
            &[
                "compacting context",
                "making room to continue",
                "messages to be submitted",
                "queued message",
                "approval request",
                "would you like",
                "esc to cancel",
                "enter to submit",
                "conversation interrupted",
                "goal paused",
                "goal stalled",
                "allow the mios",
                "remote control requires",
                "ctrl+c to",
            ],
        )
}
fn routine_prompt(title: &str, screen: &str) -> Outcome<Option<String>> {
    if !title.starts_with("[ ! ] Action Required") {
        return Ok(None);
    }
    let dialog = pattern!(
        r#"^Field 1/1 Allow the mios-control MCP server to run tool "([a-z0-9_]+)"\? (?:[^›]{0,350} )?› 1\. Allow Run the tool and continue .{0,360}enter to submit.*$"#
    )?;
    Ok(dialog
        .captures(&joined(screen))
        .map(|m| m[1].to_owned())
        .filter(|name| AUTO_TOOLS.contains(&name.as_str())))
}

/// Attempts to type a wake into one recipient's pane.
#[derive(Clone, Debug, Default)]
struct Typed {
    count: i64,
    at: i64,
    first: i64,
    reason: String,
    flagged: bool,
}
/// What this process remembers between passes; the journal restores all but `drafts` and `layouts`.
#[derive(Default)]
struct Memory {
    seen: HashSet<String>,
    last: HashMap<String, i64>,
    typed: HashMap<String, Typed>,
    drafts: HashMap<String, (String, i64, String)>,
    layouts: HashMap<String, String>,
}
impl Memory {
    fn last(&self, key: &str) -> i64 {
        self.last.get(key).copied().unwrap_or(0)
    }
    fn replay(&mut self, e: &Json) -> Outcome<()> {
        // An accepted tool dialog names a pane, not a recipient.
        let Some(who) = e.get("recipient").and_then(Json::as_str) else {
            return Ok(());
        };
        let at = need(e, "at")?;
        let fresh = Typed {
            first: at,
            ..Typed::default()
        };
        match text(e, "status") {
            "wake-attempt" => {
                self.last.insert(format!("wake:{who}"), at);
            }
            "wake-submitted" | "wake-unverified" if text(e, "method") == "type" => {
                let entry = self.typed.entry(who.into()).or_insert(fresh);
                entry.count += 1;
                entry.at = at;
            }
            "undeliverable" => self.typed.entry(who.into()).or_insert(fresh).flagged = true,
            "wake-cleared" => {
                self.typed.remove(who);
            }
            "queued" => {
                let receipts = list(e, "receipts").iter().filter_map(Json::as_str);
                self.seen.extend(receipts.map(str::to_owned));
                self.last.insert(who.into(), at);
                if set(e, "health") {
                    self.last.insert(format!("health:{who}"), at);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

struct Dispatcher {
    config: Json,
    socket: String,
    state: PathBuf,
    idle_prompt: Vec<Regex>,
    busy_markers: Vec<String>,
    poll: i64,
    head_interval: i64,
    worker_interval: i64,
    busy_interval: i64,
    period: i64,
    evidence: i64,
    deliverable: i64,
    wake_retry: i64,
    wake_attempts: i64,
    idle_exit: i64,
    wake: HashMap<String, String>,
    wake_text: String,
    undeliverable_text: String,
    task_cli: PathBuf,
    cli_root: PathBuf,
    cli_owner: u32,
    home: PathBuf,
    client_home: PathBuf,
    dry: bool,
}

fn dig<'a>(row: &'a Json, path: &str) -> Outcome<&'a Json> {
    (path.split('.').try_fold(row, |r, key| r.get(key)))
        .ok_or_else(|| format!("missing [{path}]").into())
}
/// The merged SSOT, kept to the tables this program reads or passes on.
fn load_config() -> Outcome<Json> {
    fn convert(value: &toml::Value) -> Json {
        match value {
            toml::Value::String(s) => string(s),
            toml::Value::Integer(n) => Json::Int(*n),
            toml::Value::Float(n) => Json::Float(*n),
            toml::Value::Boolean(b) => Json::Bool(*b),
            toml::Value::Datetime(d) => string(d.to_string()),
            toml::Value::Array(rows) => Json::List(rows.iter().map(convert).collect()),
            toml::Value::Table(rows) => {
                Json::Dict(rows.iter().map(|(k, v)| (k.clone(), convert(v))).collect())
            }
        }
    }
    let merged = support::config()?;
    let kept = ["keybindings", "mcp", "workspace", "terminal"];
    Ok(Json::Dict(
        (kept.iter())
            .filter_map(|key| Some(((*key).to_owned(), convert(merged.get(key)?))))
            .collect(),
    ))
}
fn state_home() -> Outcome<PathBuf> {
    from_env("XDG_STATE_HOME").map_or_else(|| Ok(home()?.join(".local/state")), Ok)
}

impl Dispatcher {
    fn configure(config: Json) -> Outcome<Self> {
        let workspace = dig(&config, "mcp.tmux.workspace")?;
        let policy = dig(workspace, "dispatch")?;
        let words = |row: &Json, key: &str| -> Outcome<Vec<String>> {
            let found: Option<Vec<_>> = (list(row, key).iter())
                .map(|w| w.as_str().filter(|w| !w.is_empty()).map(str::to_owned))
                .collect();
            found.filter(|w| !w.is_empty()).ok_or_else(|| {
                "invalid [mcp.tmux.workspace.feed].idle_prompt or dispatch.busy_markers".into()
            })
        };
        let prompts = words(dig(workspace, "feed")?, "idle_prompt")?;
        let markers = words(policy, "busy_markers")?;
        let limit = |key: &str, message: &str| match policy.get(key) {
            Some(Json::Int(n)) if *n > 0 => Ok(*n),
            _ => Err(message.to_owned()),
        };
        let interval = |key| limit(key, "invalid workspace dispatch intervals");
        let (evidence, deliverable) = (interval("evidence_s")?, interval("deliverable_s")?);
        if deliverable <= evidence {
            return Err("invalid workspace dispatch intervals".into());
        }
        let socket = text(dig(&config, "keybindings")?, "socket_name").to_owned();
        let relative = PathBuf::from(text(dig(&config, "mcp.agents")?, "state_directory"));
        let plain = |c| matches!(c, std::path::Component::Normal(_));
        if !pattern!(r"^[A-Za-z0-9_-]+$")?.is_match(&socket)
            || relative.components().next().is_none()
            || !relative.components().all(plain)
        {
            return Err("invalid workspace socket or relay directory".into());
        }
        const WAKE: &str = "invalid [mcp.tmux.workspace.dispatch] wake policy";
        let (wake_text, undeliverable_text) = (
            text(policy, "wake_text"),
            text(policy, "undeliverable_text"),
        );
        // These texts are typed into a terminal: no control, format or separator character but a space.
        let hidden = pattern!(r"[\p{C}\p{Z}--[ ]]")?;
        let printable = |t: &str| !t.trim().is_empty() && !hidden.is_match(t);
        let wake: Option<HashMap<_, _>> = (entries(policy, "wake").iter())
            .map(|(kind, how)| {
                let how = how.as_str().filter(|h| matches!(*h, "queue" | "type"))?;
                Some((kind.clone(), how.to_owned()))
            })
            .collect();
        if !matches!(policy.get("wake"), Some(Json::Dict(_)))
            || !printable(wake_text)
            || !printable(undeliverable_text)
            || wake_text != wake_text.trim()
            || undeliverable_text.matches("{panes}").count() != 1
        {
            return Err(WAKE.into());
        }
        // Without a home no chat is found, so nothing is queued.
        let home = home().unwrap_or_default();
        Ok(Dispatcher {
            idle_prompt: (prompts.iter().map(|p| Regex::new(p))).collect::<Result<_, _>>()?,
            busy_markers: markers.iter().map(|m| m.to_lowercase()).collect(),
            poll: interval("poll_s")?,
            head_interval: interval("head_interval_s")?,
            worker_interval: interval("worker_interval_s")?,
            busy_interval: interval("busy_interval_s")?,
            period: interval("health_interval_s")?,
            evidence,
            deliverable,
            wake_retry: limit("wake_retry_s", WAKE)?,
            wake_attempts: limit("wake_attempts", WAKE)?,
            idle_exit: limit("idle_exit_s", WAKE)?,
            wake: wake.ok_or(WAKE)?,
            wake_text: wake_text.into(),
            undeliverable_text: undeliverable_text.into(),
            state: state_home()?.join(relative),
            socket,
            task_cli: TASK_CLI.into(),
            cli_root: CLI_ROOT.into(),
            cli_owner: 0,
            client_home: from_env("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            home,
            dry: false,
            config,
        })
    }
    fn tm(&self, args: &[&str]) -> Outcome<String> {
        // -u: titles must survive a service environment without a locale.
        check(&[&["tmux", "-u", "-L", &self.socket], args].concat(), 3)
    }
    fn show(&self, pane: &str, format: &str) -> Outcome<String> {
        Ok((self.tm(&["display-message", "-pt", pane, format])?.trim()).to_owned())
    }
    fn mark(&self, pane: &str, option: &str, value: &str) -> Outcome<()> {
        (self.tm(&["set-option", "-p", "-t", pane, option, value])).map(drop)
    }
    fn record(&self, event: &Json) -> Outcome<()> {
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.state.join("workspace-delivery.jsonl"))?;
        file.write_all((event.compact(false, true) + "\n").as_bytes())?;
        Ok(file.sync_all()?)
    }

    /// Text that says a turn runs or a question is open. A hint's own words do not count.
    fn is_busy(&self, lines: &[&str]) -> Outcome<bool> {
        let asks = pattern!(r"(?i)what would you like")?;
        let from = lines.len().saturating_sub(8);
        let mut kept = vec![];
        for (i, line) in lines.iter().enumerate() {
            kept.push(if i >= from && idle_hint(line)? {
                asks.replace_all(line, "")
            } else {
                (*line).into()
            });
        }
        let said = joined(&kept.join(" ").to_lowercase());
        Ok(holds(&said, CLIENT_BUSY) || self.busy_markers.iter().any(|m| said.contains(m)))
    }
    fn is_prompt(&self, line: &str) -> bool {
        self.idle_prompt.iter().any(|p| p.is_match(line))
    }
    /// An empty input line and nothing running. A dim suggestion after the prompt is a hint, not a draft;
    /// a capture without escapes cannot show that, so it falls back to the known hint wordings.
    fn idle(&self, raw: &str) -> Outcome<bool> {
        let (full, typed) = decode(raw, false)?;
        let lines = shown(&full);
        if self.is_busy(&lines)? {
            return Ok(false);
        }
        if !raw.contains('\x1b') {
            for line in tail(&lines, 8) {
                if idle_hint(line)? {
                    return Ok(true);
                }
            }
        }
        Ok(
            joined(&full.to_lowercase()).contains("› ask codex to do anything")
                || tail(&shown(&typed), 8).iter().any(|l| self.is_prompt(l)),
        )
    }
    /// Queue only: never interrupt a running turn, submit a draft or resume a stopped chat.
    fn can_notify(&self, raw: &str, head: bool, urgent: bool, elapsed: i64) -> Outcome<bool> {
        if self.idle(raw)? {
            return Ok(true);
        }
        let said = joined(&decode(raw, false)?.0.to_lowercase());
        Ok(head
            && (urgent || elapsed >= self.busy_interval)
            && said.contains("esc to interrupt")
            && said.contains("› ask codex to do anything")
            && !holds(
                &said,
                &[
                    "compacting context",
                    "enter to submit",
                    "esc to cancel",
                    "would you like",
                    "conversation interrupted",
                    "allow the mios",
                    "queued message",
                ],
            ))
    }

    /// Keep each pane's assignment caption in the pane, never in chat identity.
    fn sync_titles(
        &self,
        head: &str,
        key: &str,
        workers: &[Worker],
        registry: &Registry,
        state: &Json,
    ) -> Outcome<()> {
        struct Title {
            name: String,
            fixed: bool,
            launch: String,
            binding: String,
            status: &'static str,
        }
        let mut panes = HashMap::new();
        for w in workers {
            let Some(launch) = &w.launch else { continue };
            let task = w.task();
            let row = (registry.get(task))
                .or_else(|| registry.numbered(task).map(|i| &registry.rows[i]))
                .unwrap_or(&Json::Null);
            let owned = !set(row, "owner") || text(row, "owner") == w.id;
            let title = if owned { text(row, "title") } else { "" };
            let assigned = (list(state, "messages").iter().rev())
                .filter(|m| text(m, "from") == key && text(m, "to") == w.id)
                .find_map(|m| {
                    let rest = text(m, "message").strip_prefix("/goal ")?;
                    rest.split_once(' ').filter(|r| r.0 == task).map(|r| r.1)
                });
            let brief = assigned.unwrap_or(if w.slot.task == task { &w.brief } else { "" });
            let tag = pattern!(r"^\[([A-Za-z0-9][A-Za-z0-9 .+/-]{1,17})\]")?.captures(brief);
            let title = Title {
                fixed: tag.is_some(),
                name: match tag {
                    Some(tag) => tag[1].to_owned(),
                    None => task_caption(title, number(row, "number"))?,
                },
                launch: launch.clone(),
                binding: hash(&format!("{launch}:{task}"))[..20].to_owned(),
                status: w.activity,
            };
            panes.insert(w.slot.pane.as_str(), title);
        }
        let format = "#{pane_id}|#{@mios-agent-role}|#{@mios-worker-launch-id}|#{@mios-workspace-task-tag}|\
                      #{@mios-workspace-short-name}|#{@mios-agent-state}|#{@mios-task-caption}|#{pane_title}";
        for line in self.tm(&["list-panes", "-a", "-F", format])?.lines() {
            let fields: Vec<_> = line.splitn(8, '|').collect();
            let [pane, role, launch, old, short, prior, caption, current] = fields[..] else {
                continue;
            };
            if current.starts_with("[ ! ]") {
                continue;
            }
            let (name, status) = if pane == head && role == "head" {
                let screen = self.tm(&["capture-pane", "-pt", pane])?;
                let said = joined(&screen.to_lowercase());
                let asks = [
                    "goal stalled",
                    "allow the ",
                    "allow once",
                    "allow always",
                    "waiting for permission",
                ];
                let runs = ["esc to interrupt", "thinking", "running tool", "press esc"];
                let status = if holds(&said, &asks) {
                    "blocked"
                } else if holds(&said, &runs) && !self.idle(&screen)? {
                    "running"
                } else {
                    "waiting"
                };
                ("MiOS Head · Orchestrator", status)
            } else {
                let Some(title) = panes
                    .get(pane)
                    .filter(|t| pane != head && role == "worker" && launch == t.launch)
                else {
                    continue;
                };
                let words = pattern!(r"^[A-Za-z0-9][A-Za-z0-9 .+/-]{1,17}$")?;
                let name = (caption.split_once(':'))
                    .filter(|c| !title.fixed && c.0 == title.binding && words.is_match(c.1))
                    .map_or(title.name.as_str(), |c| c.1);
                if short != name {
                    self.mark(pane, "@mios-workspace-short-name", name)?;
                }
                (name, title.status)
            };
            if prior != status {
                self.mark(pane, "@mios-agent-state", status)?;
            }
            if old != name {
                self.mark(pane, "@mios-workspace-task-tag", name)?;
            }
            if current != name {
                self.tm(&["select-pane", "-t", pane, "-T", name])?;
            }
        }
        Ok(())
    }

    /// Bind a pane to its private, caller-owned desktop server and its managed main window.
    fn context(&self, pane: &str) -> Outcome<Ui> {
        let socket = self.show(pane, "#{socket_path}")?;
        let path = Path::new(&socket);
        let native = path.file_name().and_then(|n| n.to_str())
            == Some(text(dig(&self.config, "keybindings")?, "socket_name"));
        if !path.is_absolute()
            || socket.len() >= 104
            || !native
            || fs::canonicalize(path)? != path
            || !is_id(pane, '%')
        {
            return Err("invalid native MiOS desktop tmux binding".into());
        }
        let node = fs::symlink_metadata(path)?;
        let parent = fs::symlink_metadata(path.parent().ok_or("no socket directory")?)?;
        if !node.file_type().is_socket()
            || node.uid() != uid()
            || parent.uid() != uid()
            || parent.mode() & 0o077 != 0
        {
            return Err("MiOS desktop socket must be private and owned by the caller".into());
        }
        let ask = |target: &str, format: &str| {
            let argv = [
                "tmux",
                "-u",
                "-S",
                &socket,
                "display-message",
                "-p",
                "-t",
                target,
                format,
            ];
            check(&argv, 3).map(|out| out.trim_end_matches('\n').to_owned())
        };
        let seen = ask(
            pane,
            "#{socket_path}|#{session_name}|#{pane_id}|#{window_id}|#{pid}",
        )?;
        let fields: Vec<_> = seen.split('|').collect();
        let [bound, session, id, window, server] = fields[..] else {
            return Err("desktop pane is not in the native MiOS session".into());
        };
        let (mut session, mut window) = (session.to_owned(), window.to_owned());
        if session.starts_with("mios-workspace-") {
            // A compact view parks panes in a storage session: accept one only when its main window names the same head.
            let tags = ask(
                pane,
                "#{@mios-workspace-head}|#{@mios-workspace-worker}|#{@mios-workspace-window}",
            )?;
            let tags: Vec<_> = tags.split('|').collect();
            let head = (tags.iter().take(2).find(|t| !t.is_empty())).map_or("", |t| *t);
            let mut main = (tags.get(2).filter(|w| is_id(w, '@')))
                .map_or("", |t| *t)
                .to_owned();
            if main.is_empty() && is_id(head, '%') {
                main = ask(head, "#{@mios-workspace-window}")?;
            }
            if is_id(&main, '@') {
                let witness = ask(&main, "#{session_name}|#{@mios-workspace-head}")?;
                if let Some((name, owner)) = witness.trim().split_once('|') {
                    if head.is_empty() || owner == head {
                        session = name.to_owned();
                        window = main;
                    }
                }
            }
        }
        // $TMUX of a head that started this process also witnesses the server's pid.
        let ambient = std::env::var("TMUX").unwrap_or_default();
        let ambient: Vec<_> = ambient.rsplitn(3, ',').collect();
        let moved = matches!(ambient[..], [_, pid, path] if path == socket && pid != server
            && pid.bytes().all(|b| b.is_ascii_digit()))
            && std::env::var("TMUX_PANE").is_ok_and(|p| p == pane);
        if bound != socket
            || id != pane
            || !is_id(&window, '@')
            || moved
            || session.starts_with("mios-workspace-")
        {
            return Err("desktop pane is not in the native MiOS session".into());
        }
        Ok(Ui {
            pane: pane.into(),
            socket,
            window,
            session,
        })
    }
    /// One request to the native workspace helper, with the policy it applies.
    fn workspace(&self, action: &str, ui: &Ui, observer: bool) -> Outcome<Json> {
        let usable = |p: &PathBuf| p.is_absolute() && p.is_dir();
        let start = || {
            let start = dig(&self.config, "terminal").map_or("", |t| text(t, "start_directory"));
            Some(PathBuf::from(if start.is_empty() { "/" } else { start })).filter(usable)
        };
        let directory = (std::env::current_dir().ok().filter(usable))
            .or_else(start)
            .unwrap_or("/tmp".into());
        let mut rows = vec![
            ("action", string(action)),
            ("adapter", string(ADAPTER)),
            ("adapter_python", dig(&self.config, "mcp.python")?.clone()),
            (
                "workspace",
                dig(&self.config, "mcp.tmux.workspace")?.clone(),
            ),
            (
                "human_socket",
                dig(&self.config, "keybindings.socket_name")?.clone(),
            ),
            ("session", string(&ui.session)),
            ("socket", string(&ui.socket)),
            ("directory", string(directory.to_string_lossy())),
            ("head", string(&ui.pane)),
        ];
        if observer {
            rows.push(("observer_command", string(OBSERVER)));
        }
        let request = Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect());
        let done = support::run(
            &[
                text(dig(&self.config, "mcp.agents")?, "binary"),
                "--workspace",
            ],
            Some(request.dumps(false, true).as_bytes()),
            Some(Duration::from_secs(15)),
        )?;
        let receipt = Json::parse(std::str::from_utf8(&done.stdout)?)?;
        if done.timed_out || done.code != 0 || !set(&receipt, "ok") {
            return Err("the workspace helper refused".into());
        }
        Ok(receipt.get("result").cloned().unwrap_or(Json::Null))
    }
    /// The workspace generation, when `ui` is the visible managed head.
    fn generation(&self, ui: &Ui) -> Outcome<Option<String>> {
        let ctx = self.workspace("launch-context", ui, false)?;
        let bound = set(&ctx, "managed")
            && text(&ctx, "head") == ui.pane
            && text(&ctx, "window") == ui.window;
        Ok(bound.then(|| text(&ctx, "generation").to_owned()))
    }
    /// Rebuild the grid after a missed resize hook, or when a shrink and regrow left it distorted.
    fn retile(&mut self, ui: &Ui, workers: &[Worker], memory: &mut Memory) -> Outcome<()> {
        let current = self.show(
            &ui.pane,
            "#{window_width}x#{window_height}|#{@mios-workspace-viewport}|#{window_zoomed_flag}|\
             #{@mios-workspace-view}|#{@mios-workspace-layout}",
        )?;
        let fields: Vec<_> = current.split('|').collect();
        let [size, cached, zoom, view, layout] = fields[..] else {
            return Err("unexpected workspace layout".into());
        };
        let known = ["desktop", "portrait", "compact", "workers_expanded"];
        if zoom != "0" || !matches!(view, "" | "auto") || !known.contains(&layout) {
            return Ok(());
        }
        let grid = matches!(layout, "desktop" | "workers_expanded");
        let mut signature = None;
        if size == cached {
            if !grid {
                memory.layouts.remove(&ui.window);
                return Ok(());
            }
            let format = "#{pane_id}|#{pane_width}|#{pane_height}|#{@mios-workspace-worker}";
            let mut sizes: Vec<(i64, i64)> = vec![];
            for line in (self.tm(&["list-panes", "-t", &ui.window, "-F", format])?).lines() {
                let fields: Vec<_> = line.split('|').collect();
                let [pane, width, height, parent] = fields[..] else {
                    return Err("unexpected pane row".into());
                };
                if parent == ui.pane && workers.iter().any(|w| w.slot.pane == pane) {
                    sizes.push((width.parse()?, height.parse()?));
                }
            }
            let spread = |side: fn(&(i64, i64)) -> i64| {
                let all = sizes.iter().map(side);
                let least = all.clone().min().unwrap_or(0);
                least < 2 || all.max().unwrap_or(0) - least > 2
            };
            let distorted = sizes.len() > 1 && (spread(|s| s.0) || spread(|s| s.1));
            if !distorted && sizes.len() == workers.len() {
                memory.layouts.remove(&ui.window);
                return Ok(());
            }
            let mark = format!("{current}{sizes:?}{}", workers.len());
            if memory.layouts.get(&ui.window) == Some(&mark) {
                return Ok(());
            }
            signature = Some(mark);
        }
        // Lay out with the palette and geometry the SSOT holds now, not those from startup.
        self.config = load_config()?;
        self.workspace("resize", ui, true)?;
        match signature {
            Some(mark) => memory.layouts.insert(ui.window.clone(), mark),
            None => memory.layouts.remove(&ui.window),
        };
        Ok(())
    }

    fn receipts(&self) -> PathBuf {
        self.state.join("worker-launches")
    }
    fn head_id(&self, generation: &str) -> Outcome<String> {
        let head = dig(&self.config, "mcp.tmux.workspace.head")?;
        let prefix = match head.get("relay_id_prefix") {
            None => "head-",
            Some(p) => p.as_str().unwrap_or(""),
        };
        if !text(head, "prompt_file").starts_with('/') {
            return Err("[mcp.tmux.workspace.head].prompt_file must be an absolute path".into());
        }
        if !pattern!(r"^[a-z][a-z0-9-]*$")?.is_match(prefix) {
            return Err("[mcp.tmux.workspace.head].relay_id_prefix is invalid".into());
        }
        let node = fs::read_to_string("/proc/sys/kernel/hostname")?
            .trim()
            .to_lowercase();
        let host = pattern!(r"[^a-z0-9-]")?
            .replace_all(node.split('.').next().unwrap_or(""), "-")
            .into_owned();
        let host = if host.is_empty() { "node" } else { &host };
        let tag: String = (generation.to_lowercase().chars())
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        let dash = if tag.is_empty() { "" } else { "-" };
        Ok(format!("{prefix}{host}{dash}{tag}"))
    }
    /// One worker pane of a verified head, from its launch receipt and live process tree.
    fn bind_worker(
        &self,
        row: &[&str],
        key: &str,
        ui: &Ui,
        generation: &str,
        state: &Json,
    ) -> Outcome<Option<Worker>> {
        let [pane, role, kind, boot, _, _, launch, ..] = row else {
            return Ok(None);
        };
        let r = read(&self.receipts().join(format!("{launch}.json")))?;
        let (pid, booted) = (need(&r, "cli_pid")?, boot.parse()?);
        let expected = [
            ("state", "cli_started"),
            ("launch_id", launch),
            ("pane", pane),
            ("head_id", key),
            ("head_pane", &ui.pane),
            ("generation", generation),
            ("socket", &ui.socket),
            ("window", &ui.window),
        ];
        if set(&r, "adopted")
            || expected
                .iter()
                .any(|(field, value)| text(&r, field) != *value)
            || need(&r, "bootstrap_pid")? != booted
            || process_identity(booted)?.1 != need(&r, "bootstrap_start")?
            || !descendant(pid, booted)
        {
            return Ok(None);
        }
        let adapter = verified_adapter(&r, state, key);
        if role.is_empty() {
            // The pane lost its role tag: give it back only while every other witness still holds.
            let format = "#{pane_dead}|#{pane_pid}|#{@mios-agent-role}|#{@mios-worker-launch-id}|\
                          #{@mios-mcp-owner}|#{@mios-workspace-worker}";
            let witness = format!("0|{booted}||{launch}|{launch}|{}", ui.pane);
            if !adapter || self.show(pane, format)? != witness {
                return Ok(None);
            }
            if !self.dry {
                self.mark(pane, "@mios-agent-role", "worker")?;
            }
        }
        // A stdio adapter reads its own mailbox: never drive its output pane as a client.
        let kind = if text(&r, "headless_status") == "waiting" && !set(&r, "paused") && adapter {
            "headless-waiting"
        } else if text(&r, "execution") == "headless" {
            "headless"
        } else if kind.is_empty() {
            text(&r, "agent")
        } else {
            kind
        };
        let slot = Slot {
            pane: (*pane).into(),
            kind: kind.into(),
            pid,
            cwd: text(&r, "worktree").into(),
            task: text(&r, "task_id").into(),
        };
        Ok(Some(bind(&r, slot, state, key)))
    }
    fn bind_head(
        &mut self,
        row: &[&str],
        panes: &[Vec<&str>],
        state: &Json,
        memory: &mut Memory,
    ) -> Outcome<Option<Group>> {
        let [pane, _, kind, pid, ..] = row else {
            return Ok(None);
        };
        let ui = self.context(pane)?;
        let Some(generation) = self.generation(&ui)? else {
            return Ok(None);
        };
        let key = self.head_id(&generation)?;
        let entry = agent(state, &key);
        if number(entry, "expires").unwrap_or(0) <= now() || set(entry, "closed") {
            return Ok(None);
        }
        let server = need(entry, "runtime_pid")?;
        let (cli, start) = process_identity(server)?;
        if start != need(entry, "runtime_start")? || !descendant(server, pid.parse()?) {
            return Ok(None);
        }
        const HEADER: &str = "@mios-pane-header-agent-nerd";
        if !self.dry
            && (self
                .tm(&["show-options", "-pqv", "-t", pane, HEADER])?
                .trim())
            .is_empty()
        {
            let format = self.tm(&["show-options", "-gqv", HEADER])?;
            let format = format.trim();
            let start = format.find("#{?#{&&:").unwrap_or(0);
            let end = (format.find("#{E:@mios-tiled-state-nerd}"))
                .and_then(|at| format[..at].rfind(" #[fg="))
                .unwrap_or(0);
            if 0 < start && start < end {
                let named = format!(
                    "{}MiOS Head · Orchestrator{}",
                    &format[..start],
                    &format[end..]
                );
                self.mark(pane, HEADER, &named)?;
            }
        }
        let mut workers: Vec<Worker> = vec![];
        for row in panes {
            let [_, role, _, _, dead, _, launch, parent, owner] = row[..] else {
                continue;
            };
            if !matches!(role, "worker" | "")
                || dead != "0"
                || parent != *pane
                || launch != owner
                || !is_launch(launch)
            {
                continue;
            }
            // One unreadable receipt or finished process leaves only that pane out.
            if let Ok(Some(w)) = self.bind_worker(row, &key, &ui, &generation, state) {
                match workers.iter_mut().find(|old| old.id == w.id) {
                    Some(old) => *old = w,
                    None => workers.push(w),
                }
            }
        }
        if !workers.is_empty() && !self.dry && self.retile(&ui, &workers, memory).is_err() {
            say(&format!("workspace resize deferred {pane}"));
        }
        let head = Slot {
            pane: (*pane).into(),
            kind: (*kind).into(),
            pid: cli,
            cwd: (fs::read_link(format!("/proc/{cli}/cwd"))?
                .into_os_string()
                .into_string())
            .map_err(|_| "head directory is not text")?,
            task: "head".into(),
        };
        Ok(Some(Group { key, workers, head }))
    }

    /// Count the worker panes whose receipts, slots and processes still match, from one topology snapshot.
    fn inventory(&self, pane: &str, workers: &[Worker]) -> String {
        let count = || -> Outcome<String> {
            for table in ["mcp.agents", "mcp.tmux"] {
                if !set(dig(&self.config, table)?, "enabled") {
                    return Err("the workspace is disabled".into());
                }
            }
            let ui = self.context(pane)?;
            let format = "#{pane_id}|#{@mios-mcp-owner}|#{@mios-workspace-worker}|#{@mios-workspace-slot}|\
                          #{pane_dead}|#{pane_pid}|#{@mios-worker-launch-id}|#{window_id}|#{session_name}|\
                          #{@mios-workspace-storage-for}|#{window_panes}";
            let argv = [
                "tmux",
                "-u",
                "-S",
                &ui.socket,
                "list-panes",
                "-a",
                "-F",
                format,
            ];
            let listed = check(&argv, 3)?;
            let mut matched = BTreeSet::new();
            let mut generation = None;
            for line in listed.lines() {
                let fields: Vec<_> = line.split('|').collect();
                let [
                    id,
                    owner,
                    head,
                    slot,
                    dead,
                    pid,
                    launch,
                    window,
                    session,
                    storage,
                    total,
                ] = fields[..]
                else {
                    continue;
                };
                let parked = format!("mios-workspace-{}", ui.pane.trim_start_matches('%'));
                let here = if window == ui.window {
                    session == ui.session
                } else {
                    storage == ui.pane && session == parked && total == "1"
                };
                if !here
                    || head != ui.pane
                    || dead != "0"
                    || owner != launch
                    || !is_launch(launch)
                    || slot.is_empty()
                    || !slot.bytes().all(|b| b.is_ascii_digit())
                {
                    continue;
                }
                if generation.is_none() {
                    generation = Some(self.generation(&ui)?.unwrap_or_default());
                }
                let generation = generation.as_deref().unwrap_or("");
                if generation.is_empty() {
                    break;
                }
                let Some(r) = self.private_receipt(launch)? else {
                    continue;
                };
                let expected = [
                    ("launch_id", launch),
                    ("generation", generation),
                    ("state", "cli_started"),
                    ("pane", id),
                    ("head_pane", &ui.pane),
                    ("socket", &ui.socket),
                    ("session", &ui.session),
                    ("window", &ui.window),
                ];
                let boot: i64 = pid.parse()?;
                let live = expected
                    .iter()
                    .all(|(field, value)| text(&r, field) == *value)
                    && r.get("adopted") != Some(&Json::Bool(true))
                    && number(&r, "bootstrap_pid") == Some(boot)
                    && process_identity(boot)
                        .is_ok_and(|p| Some(p.1) == number(&r, "bootstrap_start"))
                    && number(&r, "cli_pid").is_some_and(|cli| descendant(cli, boot));
                if live
                    && worker(workers, text(&r, "worker_id"))
                        .is_some_and(|w| w.slot.pane == id && w.slot.task == text(&r, "task_id"))
                {
                    matched.insert(id[1..].parse()?);
                }
            }
            Ok(slot_summary(pane, &matched, workers.len()))
        };
        count().unwrap_or_else(|_| {
            say("native inventory deferred");
            NO_INVENTORY.into()
        })
    }
    fn private_receipt(&self, launch: &str) -> Outcome<Option<Json>> {
        let private = |info: fs::Metadata| info.uid() == uid() && info.mode() & 0o077 == 0;
        if !private(fs::symlink_metadata(self.receipts())?) {
            return Err("unsafe_state_directory".into());
        }
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.receipts().join(format!("{launch}.json")))
        {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let info = file.metadata()?;
        if !info.is_file() || info.len() > 262_144 || !private(info) {
            return Err("unsafe_receipt".into());
        }
        Ok(Some(serde_json::from_reader(BufReader::new(file))?))
    }

    /// The configured checkout that shares its Git directory with the head's worktree.
    fn registry_root(&self, cwd: &str) -> Outcome<PathBuf> {
        let shared = |path: &Path| -> Outcome<String> {
            let name = path.to_str().ok_or("invalid_worktree")?;
            if !path.is_absolute()
                || fs::canonicalize(path)? != path
                || !path.is_dir()
                || path.metadata()?.uid() != uid()
            {
                return Err("invalid_worktree".into());
            }
            let git = |args: &[&str]| check(&[&["git", "-C", name, "rev-parse"], args].concat(), 3);
            git(&["--verify", "HEAD"])?;
            let out = git(&[
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
            ])?;
            let (top, common) = out.trim().split_once('\n').ok_or("worktree_unverified")?;
            if top != name {
                return Err("worktree_root_required".into());
            }
            Ok(common.to_owned())
        };
        let common = shared(Path::new(cwd))?;
        let named = dig(&self.config, "workspace").unwrap_or(&Json::Null);
        let mut checkouts = vec![];
        if let (Some(root), Some(primary)) = (
            named.get("root").and_then(Json::as_str),
            named.get("primary").and_then(Json::as_str),
        ) {
            checkouts.push(Path::new(root).join(primary));
        }
        let home = account_home()?;
        let trees = dig(&self.config, "mcp.tmux.workspace.worktrees")?;
        for base in list(trees, "base_repos").iter().filter_map(Json::as_str) {
            checkouts.push(match base.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => base.into(),
            });
        }
        (checkouts.iter().filter_map(|c| fs::canonicalize(c).ok()))
            .find(|root| shared(root).is_ok_and(|c| c == common))
            .ok_or_else(|| "fleet_registry_mismatch".into())
    }
    fn registry(&self, cwd: &str) -> Outcome<Registry> {
        let root = self.registry_root(cwd)?;
        let (cli, at) = (self.task_cli.to_string_lossy(), root.to_string_lossy());
        let argv = [&*cli, "next", "--json", "--limit", "5000", "--root", &*at];
        let eligible = match Json::parse(&check(&argv, 30)?)? {
            Json::List(rows) => rows,
            _ => return Err("fleet_task_store_unavailable".into()),
        };
        // `next` leaves out finished and claimed work; the store and its operator overrides hold those.
        let mut rows = vec![];
        for line in BufReader::new(File::open(root.join("tasks.jsonl"))?).lines() {
            let line = line?;
            if !line.trim().is_empty() {
                rows.push(Json::parse(&line)?);
            }
        }
        let mut registry = Registry::new(eligible, rows);
        let doc = fs::read_to_string(root.join("TASKS.md"))?;
        let section = (doc.split_once("<!-- overrides:begin -->"))
            .ok_or("no task overrides")?
            .1;
        for line in section
            .split("<!-- overrides:end -->")
            .next()
            .unwrap_or("")
            .lines()
        {
            let line = line.trim();
            let line = line.strip_prefix("- ").unwrap_or(line).trim_start();
            if !line.starts_with('{') {
                continue;
            }
            let Json::Dict(fields) = Json::parse(line)? else {
                continue;
            };
            let id = (fields.iter().find(|f| f.0 == "id"))
                .and_then(|f| f.1.as_str())
                .ok_or("an override has no id")?;
            let at = (registry.index.get(id).copied())
                .or_else(|| registry.numbered(id))
                .ok_or("an override names no task")?;
            let Json::Dict(row) = &mut registry.rows[at] else {
                continue;
            };
            for (key, value) in fields.iter().filter(|f| f.0 != "id") {
                row.retain(|f| f.0 != *key);
                row.push((key.clone(), value.clone()));
            }
        }
        let reserved = self.peer_claims()?;
        let mut eligible = std::mem::take(&mut registry.eligible);
        eligible.retain(|t| {
            let id = text(t, "id");
            let alias = registry.get(id).and_then(|r| number(r, "number"));
            !reserved.contains(id)
                && !alias.is_some_and(|n| reserved.contains(&format!("task_{n}")))
        });
        eligible.sort_by_cached_key(|t| {
            let row = registry.get(text(t, "id")).unwrap_or(t);
            let linked = ["goal", "epic"].iter().any(|k| {
                set(row, k)
                    && !row
                        .get(k)
                        .and_then(Json::as_str)
                        .is_some_and(|s| s.trim().is_empty())
            });
            let sizes = ["S", "M", "L", "XL"];
            let size = (sizes.iter().position(|s| *s == text(row, "size"))).unwrap_or(4);
            let priority = Some(text(row, "priority")).filter(|p| !p.is_empty());
            (!linked, size, priority.unwrap_or("Z").to_owned())
        });
        registry.eligible = eligible;
        Ok(registry)
    }
    /// Tasks held by workers of the other heads this node has seen.
    fn peer_claims(&self) -> Outcome<HashSet<String>> {
        let directory = from_env("MIOS_AGENT_RELAY_STATE").unwrap_or(self.state.clone());
        let mut records = vec![];
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.starts_with("peer-") || !name.ends_with("-members.json") {
                continue;
            }
            let info = fs::symlink_metadata(&path)?;
            if info.is_symlink() || info.uid() != uid() || info.mode() & 0o077 != 0 {
                continue;
            }
            let record = read(&path)?;
            if text(dig(&record, "members")?, text(&record, "peer")) == "head" {
                records.push(record);
            }
        }
        let workers = |r: &Json| -> BTreeSet<String> {
            let ids = entries(r, "members").iter().map(|m| m.0.clone());
            ids.filter(|id| id != text(r, "peer")).collect()
        };
        let age = |r: &Json| number(r, "sampled").map_or(i64::MAX, |at| now() - at);
        // Only a fresh roster of the same node that holds every earlier worker replaces a stale one.
        let replaced = |old: &Json| {
            let held = workers(old);
            !held.is_empty()
                && age(old) > 60
                && records.iter().any(|new| {
                    let node = text(new, "node");
                    let prefix = format!("head-{node}-");
                    text(new, "head") == text(old, "head")
                        && text(new, "peer") != text(old, "peer")
                        && !node.is_empty()
                        && old.get("node").is_none_or(|n| n.as_str() == Some(node))
                        && [old, new]
                            .iter()
                            .all(|r| text(r, "peer").starts_with(&prefix))
                        && (0..=60).contains(&age(new))
                        && held.is_subset(&workers(new))
                })
        };
        Ok((records.iter().filter(|r| !replaced(r)))
            .flat_map(|r| entries(r, "members"))
            .filter_map(|m| m.1.as_str())
            .filter(|task| *task != "head")
            .map(str::to_owned)
            .collect())
    }

    fn health(&self) -> Outcome<String> {
        // Only counts enter the head chat, never service output.
        let snapshot = read(Path::new("/var/lib/mios/daemon/state.json")).ok();
        let (nudges, age) = (snapshot.as_ref())
            .and_then(|s| {
                let nudges = s.get("nudges").map_or(Some(0), |n| match n.get("count") {
                    None => Some(0),
                    Some(_) => number(n, "count"),
                });
                Some((nudges?, (now() - number(s, "ts")?).max(0)))
            })
            .unwrap_or((-1, -1));
        let since = format!("{} seconds ago", self.period);
        let lines = |more: &[&str]| -> Outcome<i64> {
            let fixed = [
                "journalctl",
                "--since",
                &since,
                "-n",
                "3000",
                "-o",
                "json",
                "--output-fields=PRIORITY",
                "--no-pager",
            ];
            match check(&[&fixed, more].concat(), 10) {
                Ok(out) => Ok(out.lines().count() as i64),
                Err(e) if e.is::<Failed>() => Ok(-1),
                Err(e) => Err(e),
            }
        };
        Ok(format!(
            "{} journal errors={} daemon warnings+={} nudges={nudges} age={age}s (cap 3000, -1 unknown).",
            time_label(self.period),
            lines(&["-p", "err"])?,
            lines(&["-u", "mios-daemon.service", "-p", "warning"])?
        ))
    }

    /// Panes that wait for an answer. Only a verified chat's routine tool dialog is accepted, after a second look.
    fn blocker(&self, slot: &Slot) -> Outcome<Option<(String, String, String)>> {
        let Slot {
            pane,
            kind,
            pid,
            cwd,
            task,
        } = slot;
        let format = "#{pane_title}|#{pane_dead}|#{pane_in_mode}|#{pane_pid}";
        let witness = self.show(pane, format)?;
        let fields: Vec<_> = witness.rsplitn(4, '|').collect();
        let [parent, "0", "0", title] = fields[..] else {
            return Ok(None);
        };
        let screen = self.tm(&["capture-pane", "-pt", pane])?;
        let said = joined(&screen.to_lowercase());
        let asks = [
            "allow once",
            "allow always",
            "waiting for permission",
            "do you want to",
            "approve",
        ];
        let codex = kind == "codex";
        let action = title.starts_with("[ ! ] Action Required") || (!codex && holds(&said, &asks));
        if !action && !(said.contains("goal stalled (/goal resume)") && self.idle(&screen)?) {
            return Ok(None);
        }
        let parent = parent.parse()?;
        if !descendant(*pid, parent)
            || codex && self.chat(*pid, cwd)?.is_none()
            || !codex && fs::canonicalize(format!("/proc/{pid}/cwd"))? != fs::canonicalize(cwd)?
        {
            return Ok(None);
        }
        if !action {
            return Ok(Some((pane.clone(), "goal-stalled".into(), task.clone())));
        }
        let routine = if codex {
            routine_prompt(title, &screen)?
        } else {
            None
        };
        let Some(name) = routine else {
            let tool =
                pattern!(r#"Allow the mios-control MCP server to run tool "([a-z0-9_]{1,70})"\?"#)?
                    .captures(&screen)
                    .map_or("review".into(), |m| m[1].to_owned());
            return Ok(Some((pane.clone(), tool, hash(&screen))));
        };
        if self.dry {
            say(&format!("eligible check {pane} {name}"));
        } else if self.show(pane, format)? == witness
            && self.tm(&["capture-pane", "-pt", pane])? == screen
            && descendant(*pid, parent)
        {
            self.tm(&["send-keys", "-t", pane, "Enter"])?;
            self.record(&dict([
                ("at", Json::Int(now())),
                ("pane", string(pane)),
                ("task", string(task)),
                ("status", string("routine-tool")),
                ("tool", string(name)),
            ]))?;
        }
        Ok(None)
    }

    /// Overdue mail and reports as (pane, stage, stamp), by relay time. An acknowledgement alone is not a report.
    fn deadlines(
        &self,
        messages: &[Json],
        key: &str,
        workers: &[Worker],
        now: i64,
    ) -> Vec<(String, String, String)> {
        #[derive(Default)]
        struct Mail {
            sent: i64,
            queued: Option<i64>,
            replied: Option<i64>,
        }
        let (mut mail, mut order): (HashMap<&str, Mail>, Vec<&Worker>) = Default::default();
        for m in messages {
            let (from, to) = (text(m, "from"), text(m, "to"));
            let stamp = number(m, "created").unwrap_or(0);
            if let Some(w) = worker(workers, to).filter(|_| from == key) {
                if !order.iter().any(|o| o.id == w.id) {
                    order.push(w);
                }
                let entry = mail.entry(&w.id).or_default();
                entry.sent = entry.sent.max(stamp);
                if text(m, "status") == "queued" {
                    entry.queued = Some(entry.queued.map_or(stamp, |q| q.min(stamp)));
                }
            } else if let Some(w) = worker(workers, from).filter(|_| to == key && is_report(m)) {
                let entry = mail.entry(&w.id).or_default();
                entry.replied = entry.replied.max(Some(stamp.max(0)));
            }
        }
        let stage = |age| {
            time_label(if age >= self.deliverable {
                self.deliverable
            } else {
                self.evidence
            })
        };
        let mut found = vec![];
        for w in order {
            let mail = &mail[w.id.as_str()];
            let mut add = |stage: String, at| {
                found.push((w.slot.pane.clone(), stage, format!("{}-{at}", w.id)))
            };
            let age = now - mail.sent;
            // A later correction or heartbeat must not mask an older unread delivery.
            if let Some(at) = mail.queued.filter(|at| now - at >= self.evidence) {
                add(stage(now - at) + "-receipt-pending", at);
            }
            if mail.replied.is_some_and(|at| at >= mail.sent) {
                if w.slot.kind == "headless-waiting" && mail.queued.is_none() {
                    add("refill-review".into(), mail.sent);
                }
                // Reports cannot prove a tested deliverable: ask once per assignment.
                if age >= self.deliverable && !w.slot.kind.is_empty() {
                    add(time_label(self.deliverable) + "-verify-delivery", mail.sent);
                }
            } else if age >= self.evidence {
                add(stage(age) + "-no-report", mail.sent);
            }
        }
        found
    }

    /// Private inputs for the head's decisions. It never infers acceptance or pairs a worker with a task.
    fn review_snapshot(
        &self,
        key: &str,
        workers: &[Worker],
        relay: &Json,
        registry: &Registry,
        now: i64,
    ) -> Json {
        let messages = list(relay, "messages");
        let created = |m: &Json| number(m, "created").unwrap_or(0);
        let (mut waiting, mut completed) = (vec![], vec![]);
        for w in workers {
            let Some(launch) = &w.launch else { continue };
            let task = w.task();
            let row = registry.get(task).unwrap_or(&Json::Null);
            if w.slot.kind != "headless-waiting"
                || (messages.iter()).any(|m| text(m, "to") == w.id && text(m, "status") == "queued")
                || set(agent(relay, &w.id), "paused")
                || set(agent(relay, key), "paused")
                || status_in(row, &["paused", "suspended"])
                || w.activity == "parked"
            {
                continue;
            }
            if w.activity == "done" {
                completed.push(vec![w.id.clone(), task.to_owned(), launch.clone()]);
            }
            let sent = (messages.iter())
                .filter(|m| text(m, "from") == key && text(m, "to") == w.id)
                .map(created)
                .fold(0, i64::max);
            let reports = (messages.iter()).filter(|m| {
                text(m, "from") == w.id
                    && text(m, "to") == key
                    && is_report(m)
                    && created(m) >= sent
                    && created(m) > w.changed
            });
            let Some(report) = reports.clone().max_by_key(|m| created(m)) else {
                continue;
            };
            // Order by the first unanswered report: new evidence must not send a worker to the back.
            let since = reports.map(created).min().unwrap_or(0);
            waiting.push((
                since,
                w.id.as_str(),
                dict([
                    ("pane", string(&w.slot.pane)),
                    ("worker_id", string(&w.id)),
                    ("launch_id", string(launch)),
                    ("from_task_id", string(task)),
                    ("report_id", string(text(report, "message_id"))),
                    (
                        "acknowledged",
                        Json::Bool(text(report, "status") == "received"),
                    ),
                    ("waiting_since", Json::Int(since)),
                    ("checkout", w.checkout.clone().unwrap_or(Json::Null)),
                ]),
            ));
        }
        waiting.sort_by_key(|item| (item.0, item.1));
        completed.sort();
        let slots = waiting.len().max(completed.len());
        let candidates = (registry.eligible.iter())
            .filter(|t| !set(t, "owner"))
            .filter_map(|t| registry.get(text(t, "id")))
            .filter(|row| text(row, "status") == "pending" && !set(row, "owner"))
            .take(slots)
            .map(|row| {
                dict(
                    ["id", "number", "priority", "size", "workstream"]
                        .map(|k| (k, row.get(k).cloned().unwrap_or(Json::Null))),
                )
            })
            .collect();
        let checks = (self.deadlines(messages, key, workers, now).into_iter())
            .map(|(pane, stage, _)| strings(&[pane, stage]))
            .collect();
        dict([
            ("head", string(key)),
            ("sampled", Json::Int(now)),
            ("expires", Json::Int(now + self.period)),
            (
                "waiting",
                Json::List(waiting.into_iter().map(|w| w.2).collect()),
            ),
            (
                "completed",
                Json::List(completed.iter().map(|c| strings(c)).collect()),
            ),
            ("checks", Json::List(checks)),
            ("claims", claim_review(workers, registry)),
            ("candidates", Json::List(candidates)),
        ])
    }
    /// Refresh the private sample even while the head is busy. No queue change and no extra prompt.
    fn refresh_review(
        &self,
        group: &Group,
        state: &Json,
        memory: &mut Memory,
        now: i64,
    ) -> Option<Json> {
        let Group { key, workers, head } = group;
        let tag = format!("sample:{key}");
        let sampled = memory.last.get(&tag);
        if workers.is_empty() || sampled.is_some_and(|at| now - at < self.head_interval) {
            return None;
        }
        memory.last.insert(tag, now);
        let sample = || -> Outcome<Json> {
            let registry = self.registry(&head.cwd)?;
            let review = self.review_snapshot(key, workers, state, &registry, now);
            let _ = self.sync_titles(&head.pane, key, workers, &registry, state);
            let mut file = tempfile::NamedTempFile::new_in(&self.state)?;
            file.write_all(review.compact(false, true).as_bytes())?;
            file.persist(self.state.join(format!("refill-{}.json", hash(key))))?;
            Ok(review)
        };
        let review = sample();
        if review.is_err() {
            say("workspace refill sample unavailable");
        }
        review.ok()
    }

    /// Waiting workers with nothing unread and no recent word from the head. One busy worker blocks only itself.
    fn wake_candidates(
        &self,
        key: &str,
        workers: &[Worker],
        state: &Json,
        now: i64,
    ) -> BTreeSet<String> {
        let contacted = |m: &Json| {
            text(m, "status") == "queued"
                || text(m, "from") == key
                    && now - number(m, "created").unwrap_or(0) < self.busy_interval
        };
        (workers.iter())
            .filter(|w| {
                w.slot.kind == "headless-waiting"
                    && w.launch.is_some()
                    && !set(agent(state, &w.id), "paused")
                    && !(list(state, "messages").iter())
                        .any(|m| text(m, "to") == w.id && contacted(m))
            })
            .map(|w| w.id.clone())
            .collect()
    }
    fn chat(&self, pid: i64, cwd: &str) -> Outcome<Option<String>> {
        chat(&self.home, pid, cwd)
    }
    /// The installed client binary a process runs, when root owns it.
    fn client(&self, pid: i64, kind: &str) -> Outcome<Option<PathBuf>> {
        let exe = fs::canonicalize(format!("/proc/{pid}/exe"))?;
        let trusted = exe.file_name().is_some_and(|n| n == kind)
            && exe.metadata()?.uid() == self.cli_owner
            && exe.starts_with(&self.cli_root);
        Ok(trusted.then_some(exe))
    }
    fn queue_busy(&self, thread: &str, stale_before: Option<i64>) -> bool {
        queue_busy(thread, &self.client_home, stale_before).unwrap_or(false)
    }
    /// A client may leave its own queued notice unread for a whole turn: type a fixed wake into the verified head.
    fn wake_stalled(
        &self,
        group: &Group,
        state: &Json,
        memory: &mut Memory,
        now: i64,
    ) -> Outcome<()> {
        let Group { key, workers, head } = group;
        let (pane, pid) = (&head.pane, head.pid);
        let tag = format!("wake:{key}");
        let rested = now - memory.last(&tag);
        let held = memory.drafts.remove(key);
        let expired =
            |d: &(String, i64, String)| (&d.0, d.1) != (pane, pid) || rested >= self.evidence;
        if held.as_ref().is_some_and(expired)
            || head.kind != "codex"
            || (held.is_none() && rested < self.busy_interval)
            || set(agent(state, key), "paused")
        {
            return Ok(());
        }
        let waiting = self.wake_candidates(key, workers, state, now);
        if waiting.is_empty() {
            return Ok(());
        }
        let Some(thread) = self.chat(pid, &head.cwd)? else {
            return Ok(());
        };
        if !self.queue_busy(&thread, Some(now - self.busy_interval))
            || self.client(pid, "codex")?.is_none()
        {
            return Ok(());
        }
        let witnessed = || -> Outcome<bool> {
            let seen = self.show(
                pane,
                "#{pane_id}|#{pane_dead}|#{pane_in_mode}|#{@mios-agent-role}|#{@mios-workspace-head}|\
                 #{pane_pid}|#{pane_width}",
            )?;
            let fields: Vec<_> = seen.split('|').collect();
            let [id, "0", "0", "head", owner, parent, width] = fields[..] else {
                return Ok(false);
            };
            Ok(id == pane
                && owner == pane
                && width.parse::<usize>()? > REFILL_WAKE.len() + 4
                && descendant(pid, parent.parse()?)
                && self.chat(pid, &head.cwd)?.as_ref() == Some(&thread)
                && self.unchanged(key, state)?.is_some())
        };
        if !witnessed()? || held.as_ref().is_some_and(|d| d.2 != thread) {
            return Ok(());
        }
        let event = dict([
            ("at", Json::Int(now)),
            ("recipient", string(key)),
            ("pane", string(pane)),
            ("template", string("stall-review")),
            ("workers", count(waiting.len())),
            ("receipts", Json::List(vec![])),
            ("health", Json::Bool(false)),
        ]);
        let status = |s: &str| with(&event, [("status", string(s))]);
        let capture = || self.tm(&["capture-pane", "-pt", pane]);
        if held.is_none() {
            if !wake_screen(&capture()?, false) {
                return Ok(());
            }
            memory.last.insert(tag, now);
            self.record(&status("wake-attempt"))?;
            self.tm(&["send-keys", "-t", pane, "-l", REFILL_WAKE])?;
        }
        for _ in 0..if held.is_some() { 1 } else { 8 } {
            if held.is_none() {
                std::thread::sleep(Duration::from_millis(150));
            }
            let screen = capture()?;
            if held.is_none() && wake_screen(&screen, false) {
                continue;
            }
            if wake_screen(&screen, true) {
                if witnessed()? && wake_screen(&capture()?, true) {
                    // In a busy turn Enter could steer the turn, so queue our own draft instead.
                    let last = shown(&screen).pop().unwrap_or("").trim().to_lowercase();
                    let press = if last.starts_with("tab to queue message") {
                        "Tab"
                    } else {
                        "Enter"
                    };
                    self.tm(&["send-keys", "-t", pane, press])?;
                    return self.record(&status("wake-submitted"));
                }
            } else {
                let settled = screen
                    .replace("Compacting context", "")
                    .replace("Making room to continue", "");
                if !screen.contains("Compacting context") || !wake_screen(&settled, true) {
                    return Ok(());
                }
            }
            // Our draft can outlive a redraw. Remember it only here, for this head, chat and attempt.
            (memory.drafts).insert(key.clone(), (pane.clone(), pid, thread));
            break;
        }
        Ok(())
    }
    /// The relay state now, if the head's own entry still reads as it did in `state`.
    fn unchanged(&self, key: &str, state: &Json) -> Outcome<Option<Json>> {
        let current = read(&self.state.join("state.json"))?;
        let same =
            agent(&current, key).compact(true, true) == agent(state, key).compact(true, true);
        Ok(same.then_some(current))
    }

    /// Why this pane may not be typed into ("" = it is this head's own live pane), and its width.
    fn wake_owner(&self, pane: &str, head: &str, is_head: bool) -> Outcome<(&'static str, usize)> {
        let seen = self.show(
            pane,
            "#{pane_id}|#{pane_dead}|#{pane_in_mode}|#{@mios-agent-role}|#{@mios-workspace-head}|\
             #{@mios-workspace-worker}|#{pane_width}",
        )?;
        let fields: Vec<_> = seen.split('|').collect();
        let [id, "0", mode, role, marker, parent, width] = fields[..] else {
            return Ok(("not-owned", 0));
        };
        let owned = if is_head {
            (role, marker) == ("head", pane)
        } else {
            (role, parent) == ("worker", head)
        };
        Ok(match width.parse() {
            Ok(width) if id == pane && owned => (if mode == "0" { "" } else { "mode" }, width),
            _ => ("not-owned", 0),
        })
    }
    /// Why nothing may be typed: a running turn, an open question, or no single empty input line.
    fn wake_blocker(&self, screen: &str, typed: &str) -> Outcome<&'static str> {
        if self.is_busy(&shown(screen))? {
            return Ok("busy");
        }
        let mut empty = 0;
        for line in tail(&shown(typed), 8) {
            empty += usize::from(idle_hint(line)? || self.is_prompt(line));
        }
        Ok(if empty == 1 { "" } else { "input-not-empty" })
    }
    /// True only when the one input line holds the prompt plus exactly our text.
    fn wake_typed(&self, typed: &str, text: &str) -> bool {
        let lines = shown(typed);
        let lines = tail(&lines, 8);
        let ours =
            |l: &&&str| l.matches(text).count() == 1 && self.is_prompt(&l.replacen(text, "", 1));
        lines.iter().filter(ours).count() == 1 && !lines.iter().any(|l| self.is_prompt(l))
    }
    /// Type the fixed wake into an idle pane of this head: (status, reason).
    fn typed_wake(
        &self,
        pane: &str,
        head: &str,
        is_head: bool,
        text: &str,
        event: &Json,
    ) -> Outcome<(&'static str, &'static str)> {
        let capture = || decode(&self.tm(&["capture-pane", "-ept", pane])?, true);
        let blocked = || -> Outcome<&'static str> {
            Ok(match self.wake_owner(pane, head, is_head)? {
                ("", width) if width <= text.chars().count() + 8 => "narrow",
                ("", _) => {
                    let (screen, typed) = capture()?;
                    self.wake_blocker(&screen, &typed)?
                }
                (reason, _) => reason,
            })
        };
        let reason = blocked()?;
        if !reason.is_empty() {
            return Ok(("wake-skipped", reason));
        }
        self.record(&with(event, [("status", string("wake-attempt"))]))?;
        // Look again: the journal write above is not instantaneous.
        let reason = blocked()?;
        if !reason.is_empty() {
            return Ok(("wake-skipped", reason));
        }
        self.tm(&["send-keys", "-t", pane, "-l", text])?;
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(150));
            let (screen, typed) = capture()?;
            if self.wake_typed(&typed, text) {
                // Enter submits only our own line in a pane that is still ours.
                if !self.wake_owner(pane, head, is_head)?.0.is_empty()
                    || !self.wake_typed(&capture()?.1, text)
                {
                    break;
                }
                self.tm(&["send-keys", "-t", pane, "Enter"])?;
                return Ok(("wake-submitted", ""));
            }
            if !self.wake_blocker(&screen, &typed)?.is_empty() {
                break;
            }
        }
        Ok(("wake-unverified", "input-changed"))
    }
    /// Wake a recipient that has no queue command. True once the wake was submitted.
    #[allow(clippy::too_many_arguments)]
    fn deliver_typed(
        &self,
        dest: &str,
        slot: &Slot,
        head: &str,
        is_head: bool,
        ids: &[String],
        text: &str,
        memory: &mut Memory,
        now: i64,
    ) -> Outcome<bool> {
        const FLAG: &str = "@mios-workspace-undeliverable";
        let pane = &slot.pane;
        let method = self.wake.get(&slot.kind).map_or("none", String::as_str);
        let event = dict([
            ("at", Json::Int(now)),
            ("recipient", string(dest)),
            ("task", string(&slot.task)),
            ("pane", string(pane)),
            ("receipts", strings(ids)),
            ("health", Json::Bool(false)),
            ("template", string("typed-wake")),
            ("method", string(method)),
        ]);
        let owned = || -> Outcome<bool> {
            Ok(!is_head && self.wake_owner(pane, head, false)?.0.is_empty())
        };
        if ids.is_empty() {
            if let Some(e) =
                (memory.typed.get(dest)).filter(|e| !self.dry && (e.count > 0 || e.flagged))
            {
                self.record(&with(&event, [("status", string("wake-cleared"))]))?;
                if e.flagged && owned()? {
                    self.tm(&["set-option", "-pqu", "-t", pane, FLAG])?;
                }
            }
            memory.typed.remove(dest);
            return Ok(false);
        }
        if self.dry {
            say(&format!("would wake {pane} {} {method}", ids.len()));
            return Ok(false);
        }
        let interval = if is_head {
            self.head_interval
        } else {
            self.worker_interval
        };
        let recent = now - memory.last(dest) < interval;
        let entry = memory.typed.entry(dest.into()).or_insert(Typed {
            first: now,
            ..Typed::default()
        });
        let spent = entry.count >= self.wake_attempts;
        let rested = now - entry.at >= self.wake_retry;
        let reason = if method != "type" {
            "no-method"
        } else if spent && rested || entry.reason.is_empty() {
            "unanswered"
        } else {
            &entry.reason
        };
        let due = method != "type" || rested && (spent || now - entry.first >= self.deliverable);
        if due && !entry.flagged {
            entry.flagged = true;
            self.record(&with(
                &event,
                [
                    ("status", string("undeliverable")),
                    ("reason", string(reason)),
                    ("attempts", Json::Int(entry.count)),
                ],
            ))?;
            if owned()? {
                self.mark(pane, FLAG, reason)?;
            }
        }
        if method != "type" || spent || !rested || recent {
            return Ok(false);
        }
        let (status, reason) = self.typed_wake(pane, head, is_head, text, &event)?;
        let skipped = status == "wake-skipped";
        let news = entry.reason != reason;
        entry.reason = reason.into();
        let mut event = with(&event, [("status", string(status))]);
        if skipped {
            if news {
                self.record(&with(&event, [("reason", string(reason))]))?;
            }
            return Ok(false);
        }
        entry.count += 1;
        entry.at = now;
        event = with(&event, [("attempts", Json::Int(entry.count))]);
        if !reason.is_empty() {
            event = with(&event, [("reason", string(reason))]);
        }
        memory.last.insert(dest.into(), now);
        self.record(&event)?;
        Ok(status == "wake-submitted")
    }
    fn head_alive(&self) -> bool {
        let format = "#{pane_id}|#{pane_dead}|#{@mios-agent-role}|#{@mios-workspace-head}";
        self.tm(&["list-panes", "-a", "-F", format])
            .is_ok_and(|rows| {
                rows.lines().any(|row| {
                    let fields: Vec<_> = row.split('|').collect();
                    matches!(fields[..], [pane, "0", "head", marker] if pane == marker)
                })
            })
    }

    /// Queue one prompt in a client's own queue, when the recipient has new work and the chat can take it.
    fn deliver_queued(&self, turn: Turn, memory: &mut Memory) -> Outcome<()> {
        let Turn {
            group,
            state,
            dest,
            slot,
            inbox,
            sources,
            mut review,
            mut shortlist,
            notices,
            mut ready,
            ids,
            due,
            urgent,
            now,
        } = turn;
        let (key, workers) = (&group.key, &group.workers);
        let (pane, is_head) = (&slot.pane, dest == key);
        let elapsed = now - memory.last(dest);
        let Some(thread) = self.chat(slot.pid, &slot.cwd)? else {
            return Ok(());
        };
        let capture = || self.tm(&["capture-pane", "-ept", pane]);
        if self.show(pane, "#{pane_in_mode}")? != "0" {
            return Ok(());
        }
        let screen = capture()?;
        let news = ids.iter().any(|id| !memory.seen.contains(id));
        if is_head && !urgent && !news && !self.idle(&screen)?
            || !self.can_notify(&screen, is_head, urgent, elapsed)?
            || is_head && self.queue_busy(&thread, None)
        {
            return Ok(());
        }
        let mut message = prompt(is_head, inbox.len());
        let (mut sample, mut claims, mut claimed) =
            (String::new(), String::new(), Json::Dict(vec![]));
        if is_head && !self.dry {
            sample = self.inventory(pane, workers);
            if !workers.is_empty() {
                claims = match self.registry(&slot.cwd) {
                    Ok(registry) => {
                        claimed = claim_review(workers, &registry);
                        let fresh = self.review_snapshot(key, workers, state, &registry, now);
                        shortlist = roadmap_hint(&fresh).1;
                        review = Some(fresh);
                        task_progress(workers, &registry)
                    }
                    Err(_) => "Task registry unavailable. Keep existing claims.".into(),
                };
            }
            message += &format!(" {}", compact_sample(&sample, &claims)?);
            if !inbox.is_empty() || !notices.is_empty() {
                message += " Resolve blockers first. Claim the next eligible task only within operator scope.";
            }
        }
        if !notices.is_empty() {
            message += &format!(" {}", compact_checks(&notices));
        }
        if is_head {
            let done = |r: &Json| !list(r, "completed").is_empty();
            if ready.is_empty() && review.as_ref().is_some_and(done) {
                ready = self.wake_candidates(key, workers, state, now);
            }
            if !ready.is_empty() || message.chars().count() > 400 || notices.is_empty() {
                let rotation = rotation_review(review.as_ref(), workers, &ready);
                message = recovery_prompt(workers, &ready, inbox.len(), notices.len(), &rotation);
            }
            message += &shortlist;
        }
        if due {
            message += &format!(" {}", self.health()?);
        }
        if self.dry {
            say(&format!("would wake {pane} {}", ids.len()));
            return Ok(());
        }
        let Some(current) = self.unchanged(key, state)? else {
            return Ok(());
        };
        let unread = pending(&current, dest, &sources);
        if !due && notices.is_empty() && !inbox.iter().any(|m| unread.contains(m)) {
            return Ok(());
        }
        let mut event = dict([
            ("at", Json::Int(now)),
            ("recipient", string(dest)),
            ("task", string(&slot.task)),
            ("pane", string(pane)),
            ("receipts", strings(&ids)),
            ("health", Json::Bool(due)),
            (
                "template",
                string(if is_head {
                    "head-review"
                } else {
                    "worker-inbox"
                }),
            ),
            (
                "checks",
                Json::List(notices.iter().map(|n| string(&n.1)).collect()),
            ),
            ("workers", count(workers.len())),
        ]);
        if is_head {
            let summary = string(review_hint(&claimed));
            event = with(
                &event,
                [
                    ("inventory", string(sample)),
                    ("registry", string(claims)),
                    ("claim_review", claimed),
                    ("summary", summary),
                ],
            );
        }
        if self.chat(slot.pid, &slot.cwd)?.as_ref() != Some(&thread)
            || !self.can_notify(&capture()?, is_head, urgent, elapsed)?
        {
            return Ok(());
        }
        let Some(exe) = self.client(slot.pid, &slot.kind)? else {
            return Ok(());
        };
        if is_head && self.queue_busy(&thread, None) {
            return Ok(());
        }
        self.record(&with(&event, [("status", string("attempt"))]))?;
        memory.last.insert(dest.into(), now);
        let ok = finishes(
            Command::new(exe)
                .args(["queue", "--thread", &thread, "--message", &message])
                .current_dir(&slot.cwd),
            10,
        )?;
        let status = if ok { "queued" } else { "failed" };
        self.record(&with(&event, [("status", string(status))]))?;
        if ok {
            memory.seen.extend(ids);
            if due {
                memory.last.insert(format!("health:{dest}"), now);
            }
        }
        Ok(())
    }

    fn dispatch(&mut self, state: &Json, memory: &mut Memory) -> Outcome<()> {
        let now = now();
        let server = from_env("TMUX_TMPDIR").unwrap_or("/tmp".into());
        let server = server.join(format!("tmux-{}", uid())).join(&self.socket);
        if !fs::metadata(server).is_ok_and(|m| m.file_type().is_socket()) {
            return Ok(());
        }
        let format = "#{pane_id}|#{@mios-agent-role}|#{@mios-agent-kind}|#{pane_pid}|#{pane_dead}|\
                      #{@mios-workspace-head}|#{@mios-worker-launch-id}|#{@mios-workspace-worker}|#{@mios-mcp-owner}";
        let listed = match self.tm(&["list-panes", "-a", "-F", format]) {
            // A stale socket between desktop sessions.
            Err(e) if e.is::<Failed>() => return Ok(()),
            other => other?,
        };
        let panes: Vec<Vec<&str>> = listed.lines().map(|l| l.split('|').collect()).collect();
        for row in &panes {
            if !matches!(row[..], [pane, "head", _, _, "0", marker, _, _, _] if pane == marker) {
                continue;
            }
            if let Some(group) = self.bind_head(row, &panes, state, memory)? {
                self.serve(&group, state, memory, now)?;
            }
        }
        Ok(())
    }
    fn serve(&self, group: &Group, state: &Json, memory: &mut Memory, now: i64) -> Outcome<()> {
        let Group { key, workers, head } = group;
        if set(agent(state, key), "paused") {
            return Ok(());
        }
        let mut review = None;
        if !self.dry {
            review = self.refresh_review(group, state, memory, now);
            if self.wake_stalled(group, state, memory, now).is_err() {
                say(&format!("workspace wake deferred {}", head.pane));
            }
        }
        let (rotation, shortlist) = review.as_ref().map(roadmap_hint).unwrap_or_default();
        let mut alerts = vec![];
        for slot in [head].into_iter().chain(workers.iter().map(|w| &w.slot)) {
            if !slot.kind.is_empty() && !slot.kind.starts_with("headless") {
                alerts.extend(self.blocker(slot).ok().flatten());
            }
        }
        alerts.extend(self.deadlines(list(state, "messages"), key, workers, now));
        if self.dry {
            let checks: Vec<_> = (alerts.iter())
                .map(|a| format!("('{}', '{}')", a.0, a.1))
                .collect();
            say(&self.inventory(&head.pane, workers));
            say(&format!(
                "workspace {} workers {} checks [{}]",
                head.pane,
                workers.len(),
                checks.join(", ")
            ));
        }
        let operators: Vec<_> = (entries(state, "agents").iter())
            .filter(|(_, a)| {
                text(a, "kind") == "operator" && number(a, "expires").unwrap_or(0) > now
            })
            .map(|(id, _)| id.as_str())
            .collect();
        let recipients = (workers.iter()).map(|w| (w.id.as_str(), &w.slot));
        for (dest, slot) in [(key.as_str(), head)].into_iter().chain(recipients) {
            let is_head = dest == key;
            if slot.kind.is_empty() || slot.kind.starts_with("headless") {
                continue;
            }
            let sources: Vec<_> = if is_head {
                let ids = workers.iter().map(|w| w.id.as_str());
                ids.chain(operators.iter().copied()).collect()
            } else {
                vec![key.as_str()]
            };
            let inbox = pending(state, dest, &sources);
            let receipt = |m: &&Json| {
                let row = [dest, text(m, "from"), text(m, "message_id")].map(string);
                hash(&Json::List(row.into()).dumps(false, true))
            };
            let mut ids: Vec<_> = inbox.iter().map(receipt).collect();
            ids.sort();
            // Workers whose mail cannot be delivered: the head hears of each one once.
            let mut lost: Vec<(String, &str)> = vec![];
            for w in workers.iter().filter(|_| is_head) {
                if let Some(entry) = memory.typed.get(&w.id).filter(|e| e.flagged) {
                    let row = Json::List(vec![
                        string("undeliverable"),
                        string(key),
                        string(&w.id),
                        Json::Int(entry.first),
                    ]);
                    let tag = hash(&row.dumps(false, true));
                    if !memory.seen.contains(&tag) {
                        lost.push((tag, &w.slot.pane));
                    }
                }
            }
            if self.wake.get(&slot.kind).is_none_or(|how| how != "queue") {
                let mut said = self.wake_text.clone();
                if !lost.is_empty() {
                    let mut panes: Vec<_> = lost.iter().map(|l| l.1).collect();
                    panes.sort_unstable();
                    said += &self.undeliverable_text.replace("{panes}", &panes.join(","));
                }
                lost.sort();
                ids.extend(lost.iter().map(|l| l.0.clone()));
                match self.deliver_typed(dest, slot, &head.pane, is_head, &ids, &said, memory, now)
                {
                    Ok(true) => memory.seen.extend(lost.into_iter().map(|l| l.0)),
                    Ok(false) => {}
                    Err(_) => say(&format!("workspace wake deferred {}", slot.pane)),
                }
                continue;
            }
            let elapsed = now - memory.last(dest);
            let interval = if is_head {
                self.head_interval
            } else {
                self.worker_interval
            };
            if elapsed < interval {
                continue;
            }
            let (mut notices, mut ready) = (Vec::<(String, String)>::new(), BTreeSet::new());
            if is_head {
                let mut add = |tag: String, notice: String| {
                    if !memory.seen.contains(&tag) && !notices.iter().any(|n| n.0 == tag) {
                        notices.push((tag, notice));
                    }
                };
                for (pane, check, stamp) in &alerts {
                    let tag = hash(&format!("{key}-{pane}-{check}-{stamp}"));
                    add(tag, format!("{pane} {check}"));
                }
                if !rotation.is_empty() {
                    add(rotation.clone(), "completion review".into());
                }
                for (tag, pane) in lost {
                    add(tag, format!("{pane} undeliverable"));
                }
                ids.extend(notices.iter().map(|n| n.0.clone()));
                if elapsed >= self.busy_interval {
                    ready = self.wake_candidates(key, workers, state, now);
                }
                if !ready.is_empty() {
                    notices.push(("refill".into(), format!("{} waiting for head", ready.len())));
                    ids.push(format!("refill:{key}:{}", now / self.busy_interval));
                }
            }
            let due = is_head
                && !workers.is_empty()
                && now - memory.last(&format!("health:{dest}")) >= self.period;
            if !due && ids.iter().all(|id| memory.seen.contains(id)) {
                continue;
            }
            let turn = Turn {
                urgent: is_head && inbox.iter().any(|m| operators.contains(&text(m, "from"))),
                review: review.clone().filter(|_| is_head),
                shortlist: shortlist.clone(),
                group,
                state,
                dest,
                slot,
                inbox,
                sources,
                notices,
                ready,
                ids,
                due,
                now,
            };
            if self.deliver_queued(turn, memory).is_err() {
                say(&format!("workspace dispatch deferred {}", slot.pane));
            }
        }
        Ok(())
    }
}
/// What one pass holds for one queue recipient.
struct Turn<'a> {
    group: &'a Group,
    state: &'a Json,
    dest: &'a str,
    slot: &'a Slot,
    inbox: Vec<&'a Json>,
    sources: Vec<&'a str>,
    review: Option<Json>,
    shortlist: String,
    notices: Vec<(String, String)>,
    ready: BTreeSet<String>,
    ids: Vec<String>,
    due: bool,
    urgent: bool,
    now: i64,
}
fn pending<'a>(state: &'a Json, dest: &str, sources: &[&str]) -> Vec<&'a Json> {
    (list(state, "messages").iter())
        .filter(|m| {
            text(m, "status") == "queued"
                && text(m, "to") == dest
                && sources.contains(&text(m, "from"))
                && !text(m, "message_id").is_empty()
        })
        .collect()
}
fn is_launch(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn serve(check: bool, self_exit: bool) -> Outcome<()> {
    let mut dispatcher = Dispatcher::configure(load_config()?)?;
    dispatcher.dry = check;
    let state = dispatcher.state.clone();
    if !state.is_dir() && !check {
        use std::os::unix::fs::DirBuilderExt;
        fs::create_dir_all(state.parent().ok_or("no relay directory")?)?;
        fs::DirBuilder::new().mode(0o700).create(&state)?;
    }
    let info = fs::metadata(&state)?;
    if info.uid() != uid() || info.mode() & 0o077 != 0 {
        return Err("private relay directory required".into());
    }
    let lock = (OpenOptions::new().append(true).create(true))
        .open(state.join("workspace-delivery.lock"))?;
    if !check {
        match lock.try_lock() {
            Err(fs::TryLockError::WouldBlock) if self_exit => return Ok(()),
            other => other?,
        }
    }
    if self_exit {
        // A head's own server starts this, not a service manager: keep a private log and leave with the last head.
        let log = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(state.join("workspace-delivery.log"))?;
        for fd in [1, 2] {
            // SAFETY: both descriptors are open for the whole call.
            if unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(&log), fd) } < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
    }
    let mut memory = Memory::default();
    match File::open(state.join("workspace-delivery.jsonl")) {
        Ok(journal) => {
            for line in BufReader::new(journal).lines() {
                memory.replay(&Json::parse(&line?)?)?;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let path = state.join("state.json");
    if check {
        let once = read(&path).and_then(|relay| dispatcher.dispatch(&relay, &mut memory));
        return once.or_else(|e| {
            if absent(&*e) && !path.exists() {
                Ok(())
            } else {
                Err(e)
            }
        });
    }
    say(&format!(
        "workspace cadence poll={}s head={}s worker={}s busy={}s health={}s",
        dispatcher.poll,
        dispatcher.head_interval,
        dispatcher.worker_interval,
        dispatcher.busy_interval,
        dispatcher.period
    ));
    let mut headed = Instant::now();
    loop {
        let started = Instant::now();
        if let Err(e) = read(&path).and_then(|relay| dispatcher.dispatch(&relay, &mut memory)) {
            if !absent(&*e) {
                say(&format!("workspace check deferred {e}"));
            }
        }
        if self_exit {
            if dispatcher.head_alive() {
                headed = Instant::now();
            } else if headed.elapsed().as_secs() as i64 >= dispatcher.idle_exit {
                say("workspace delivery stopped: no live head pane");
                return Ok(());
            }
        }
        let rest = Duration::from_secs(dispatcher.poll as u64).saturating_sub(started.elapsed());
        std::thread::sleep(rest.max(Duration::from_secs(1)));
    }
}
/// No relay state or no desktop session yet: the normal state between sessions.
fn absent(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    error.is::<Failed>()
        || (error.downcast_ref::<std::io::Error>())
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn main(args: &[String]) -> i32 {
    const USAGE: &str = "usage: mios-workspace-dispatch [-h] [--check] [--self-exit]";
    let (mut check, mut self_exit) = (false, false);
    for arg in args {
        match arg.as_str() {
            "--check" => check = true,
            "--self-exit" => self_exit = true,
            "-h" | "--help" => {
                say(&format!(
                    "{USAGE}\n\noptions:\n  -h, --help   show this help message and exit\n  --check\n  --self-exit"
                ));
                return 0;
            }
            other => {
                eprintln!(
                    "{USAGE}\nmios-workspace-dispatch: error: unrecognized arguments: {other}"
                );
                return 2;
            }
        }
    }
    match serve(check, self_exit) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mios-workspace-dispatch: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatcher(state: &Path) -> Dispatcher {
        let config = r#"{"keybindings":{"socket_name":"s"},"mcp":{"agents":{"state_directory":"a/b"},"tmux":{"workspace":{
            "feed":{"idle_prompt":["^\\s*[│|]\\s*[>❯›]\\s*[│|]?\\s*$","^\\s*[>❯›]\\s*$"]},
            "dispatch":{"poll_s":5,"head_interval_s":30,"worker_interval_s":10,"busy_interval_s":120,"health_interval_s":300,
            "evidence_s":300,"deliverable_s":900,"wake_retry_s":120,"wake_attempts":1,"idle_exit_s":600,
            "wake_text":"Read your inbox.","undeliverable_text":" Undeliverable: {panes}.",
            "wake":{"codex":"queue","claude":"type"},"busy_markers":["esc to interrupt","would you like","do you want to","conversation interrupted"]},"worktrees":{"base_repos":[]}}}},
            "workspace":{"root":"/srv/checkouts","primary":"repo"}}"#;
        let mut d = Dispatcher::configure(Json::parse(config).unwrap()).unwrap();
        d.state = state.into();
        d
    }
    fn member(id: &str, pane: &str, kind: &str) -> Worker {
        Worker {
            id: id.into(),
            slot: Slot {
                pane: pane.into(),
                kind: kind.into(),
                task: "first".into(),
                ..Slot::default()
            },
            launch: Some("run".into()),
            activity: "done",
            checkout: Some(string("current")),
            ..Worker::default()
        }
    }

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }
    /// A registry of `rows`, in which `eligible` can be claimed.
    fn registry(eligible: &[&str], rows: &str) -> Registry {
        let Json::List(rows) = json(rows) else {
            panic!("rows")
        };
        let free = eligible.iter().map(|id| dict([("id", string(*id))]));
        Registry::new(free.collect(), rows)
    }
    /// One message as (id, from, to, created, status).
    fn mail(rows: &[(&str, &str, &str, i64, &str)]) -> Vec<Json> {
        let row = |(id, from, to, at, status): &(&str, &str, &str, i64, &str)| {
            dict([
                ("message_id", string(*id)),
                ("from", string(*from)),
                ("to", string(*to)),
                ("created", Json::Int(*at)),
                ("status", string(*status)),
            ])
        };
        rows.iter().map(row).collect()
    }
    fn relay(agents: &str, messages: Vec<Json>) -> Json {
        dict([("agents", json(agents)), ("messages", Json::List(messages))])
    }
    fn panes(review: &Json, key: &str) -> Vec<String> {
        let rows = list(review, key).iter();
        rows.map(|r| text(r, "worker_id").to_owned()).collect()
    }

    /// Copied by another process, so no thread here holds the file open for writing when it runs.
    fn install(from: &Path, to: &Path) {
        let done = Command::new("install")
            .args(["-Dm755"])
            .args([from, to])
            .status();
        assert!(done.unwrap().success());
    }
    fn program(path: &Path, body: &str) {
        let draft = beside(path, ".draft");
        fs::write(&draft, body).unwrap();
        install(&draft, path);
    }

    const CHAT: &str = "01234567-1234-4321-a123-000000000001";
    const OTHER: &str = "01234567-1234-4321-a123-000000000002";
    // A queue client: one input line (@@), hints that depend on it, one open chat, a log of the keys it was sent.
    const CLIENT: &str = r#"
stty -echo -icanon min 0 time 1
dir=$1 name=$2
while :; do
    chat=$(<"$dir/$name.chat")
    if [ "$chat" != "$open" ]; then
        exec 3<"$dir/home/.codex/sessions/rollout-t-$chat.jsonl"
        open=$chat
    fi
    screen=$(<"$dir/$name.screen")
    screen=${screen//@@/"${buf:-Ask Codex to do anything}"}
    hint='← for agents'; [ -z "$buf" ] || hint='tab to queue message'
    screen=${screen//HINT/"$hint"}
    screen=${screen//COMPACT/"${buf:+Compacting context$'\n'Making room to continue.}"}
    # Drawn over the old screen, so a capture never finds it blank.
    [ "$screen" = "$seen" ] || printf '\033[H%s\033[K\033[J' "${screen//$'\n'/$'\033[K\r\n'}"
    seen=$screen
    # All that is typed so far; the builtin read can lose a key when it times out.
    keys=$(dd bs=4096 count=1 2>/dev/null; echo .)
    keys=${keys%.}
    while [ -n "$keys" ]; do
        key=${keys:0:1} keys=${keys:1}
        case $key in
            $'\n') echo "Enter $buf" >>"$dir/$name.keys"; buf= ;;
            $'\t') echo "Tab $buf" >>"$dir/$name.keys"; buf= ;;
            *) buf+=$key ;;
        esac
    done
done
"#;

    /// A private tmux server with stub clients, and a dispatcher that trusts them.
    struct Desk {
        root: tempfile::TempDir,
        d: Dispatcher,
    }
    impl Desk {
        fn new(name: &str) -> Option<Desk> {
            if !support::run(&["tmux", "-V"], None, None).is_ok_and(|v| v.code == 0) {
                eprintln!("no tmux here: not exercised");
                return None;
            }
            let root = tempfile::tempdir().unwrap();
            let at = root.path();
            for part in ["state", "work", "home/.codex/sessions"] {
                fs::create_dir_all(at.join(part)).unwrap();
            }
            let mut d = dispatcher(&at.join("state"));
            d.socket = format!("mios-dispatch-{name}-{}", std::process::id());
            d.home = at.join("home");
            d.client_home = at.join("home/.codex");
            d.cli_root = fs::canonicalize(at).unwrap().join("cli");
            d.cli_owner = uid();
            install(Path::new("/bin/bash"), &at.join("cli/codex"));
            fs::write(at.join("client"), CLIENT).unwrap();
            // `codex queue ...` runs this file.
            let queued = at.join("queued");
            let body = format!(
                "printf '%s|' \"$PWD\" \"$@\" >> '{0}'; echo >> '{0}'",
                queued.display()
            );
            fs::write(at.join("work/queue"), body).unwrap();
            Some(Desk { root, d })
        }
        fn path(&self, name: &str) -> PathBuf {
            fs::canonicalize(self.root.path()).unwrap().join(name)
        }
        fn put(&self, name: &str, body: &str) {
            fs::write(self.path("draft"), body).unwrap();
            fs::rename(self.path("draft"), self.path(name)).unwrap();
        }
        fn chat(&self, name: &str, id: &str) {
            let work = self.path("work");
            let head = format!(
                r#"{{"payload":{{"id":"{id}","cwd":"{}"}}}}"#,
                work.display()
            );
            let file = format!("home/.codex/sessions/rollout-t-{id}.jsonl");
            // A client may hold it open already.
            if !self.path("").join(&file).exists() {
                self.put(&file, &head);
            }
            self.put(&format!("{name}.chat"), id);
        }
        fn open(&self, name: &str, kind: &str, chat: &str, screen: &str) -> Slot {
            self.chat(name, chat);
            self.put(&format!("{name}.screen"), screen);
            let (work, dir) = (self.path("work"), self.path(""));
            let (work, dir) = (work.to_str().unwrap(), dir.to_str().unwrap());
            let new: &[&str] = if self.d.tm(&["has-session"]).is_ok() {
                &["new-window", "-d"]
            } else {
                &["-f", "/dev/null", "new-session", "-d", "-x", "120"]
            };
            let (exe, client) = (self.path("cli/codex"), self.path("client"));
            let run = [
                "-c",
                work,
                "-PF",
                "#{pane_id}",
                exe.to_str().unwrap(),
                client.to_str().unwrap(),
                dir,
                name,
            ];
            let pane = self.d.tm(&[new, &run].concat()).unwrap().trim().to_owned();
            let pid = self.d.show(&pane, "#{pane_pid}").unwrap();
            let slot = Slot {
                pid: pid.parse().unwrap(),
                kind: kind.into(),
                cwd: work.into(),
                task: "first".into(),
                pane,
            };
            self.screen(name, &slot, screen);
            slot
        }
        /// Show `screen` and wait until its first words are up.
        fn screen(&self, name: &str, slot: &Slot, screen: &str) {
            self.put(&format!("{name}.screen"), &format!("{screen}\n"));
            let wanted = screen.replace("@@", "Ask Codex to do anything");
            let wanted = joined(
                &wanted
                    .replace("HINT", "← for agents")
                    .replace("COMPACT", ""),
            );
            self.until(|| {
                joined(&self.d.tm(&["capture-pane", "-pt", &slot.pane]).unwrap()) == wanted
            });
        }
        #[track_caller]
        fn until(&self, done: impl Fn() -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < end, "a stub client did not follow");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        /// The lines a client logged: at least `least`, and time for one more.
        #[track_caller]
        fn lines(&self, name: &str, least: usize) -> Vec<String> {
            let read = || fs::read_to_string(self.path(name)).unwrap_or_default();
            self.until(|| read().lines().count() >= least);
            std::thread::sleep(Duration::from_millis(200));
            read().lines().map(str::to_owned).collect()
        }
        fn tag(&self, slot: &Slot, role: &str, head: &str) {
            let marker = format!("@mios-workspace-{role}");
            self.d.mark(&slot.pane, "@mios-agent-role", role).unwrap();
            self.d.mark(&slot.pane, &marker, head).unwrap();
        }
        fn journal(&self) -> Vec<Json> {
            let rows = fs::read_to_string(self.path("state/workspace-delivery.jsonl"));
            rows.unwrap_or_default().lines().map(json).collect()
        }
    }
    impl Drop for Desk {
        fn drop(&mut self) {
            let socket = self.d.show("%0", "#{socket_path}");
            let _ = self.d.tm(&["kill-server"]);
            let _ = fs::remove_file(socket.unwrap_or_default());
        }
    }

    #[test]
    fn a_stalled_head_gets_one_wake_and_only_our_own_draft_is_sent() {
        let Some(desk) = Desk::new("stall") else {
            return;
        };
        let head = desk.open("h", "codex", CHAT, "› @@\nPursuing goal");
        desk.tag(&head, "head", &head.pane);
        fs::write(desk.path("home/.codex/queue_1.sqlite"), unpack(HELD)).unwrap();
        let group = Group {
            key: "h".into(),
            workers: vec![
                member("w", "%8", "headless-waiting"),
                member("b", "%9", "headless"),
            ],
            head: head.clone(),
        };
        let quiet = relay(r#"{"h":{},"w":{}}"#, vec![]);
        let tick = |state: &Json, memory: &mut Memory| {
            desk.put("state/state.json", &state.dumps(false, false));
            desk.d.wake_stalled(&group, state, memory, 10_000).unwrap();
        };
        let mut memory = Memory::default();
        for (agents, status, at) in [
            (r#"{"h":{"paused":true},"w":{}}"#, "received", 1),
            (r#"{"h":{},"w":{"paused":true}}"#, "received", 1),
            (r#"{"h":{},"w":{}}"#, "queued", 1),
            (r#"{"h":{},"w":{}}"#, "received", 9_999),
        ] {
            tick(
                &relay(agents, mail(&[("m", "h", "w", at, status)])),
                &mut memory,
            );
        }
        assert!(desk.journal().is_empty() && memory.last("wake:h") == 0);
        // Another worker's fresh mail does not hold this one back, and one wake is enough.
        let busy = relay(
            r#"{"h":{},"w":{}}"#,
            mail(&[("m", "h", "b", 9_999, "received")]),
        );
        tick(&busy, &mut memory);
        tick(&busy, &mut memory);
        let entered = format!("Enter {REFILL_WAKE}");
        assert_eq!(desk.lines("h.keys", 1), [entered.as_str()]);
        // In a busy turn Enter would steer the turn.
        desk.screen(
            "h",
            &head,
            "› @@\nModel · /work · MiOS AI\nworkspace\nHINT   Pursuing goal",
        );
        tick(&quiet, &mut Memory::default());
        let queued = format!("Tab {REFILL_WAKE}");
        assert_eq!(desk.lines("h.keys", 2), [entered.as_str(), &queued]);
        // A redraw may hide our draft: it is sent later, unless the text or the chat changed meanwhile.
        for change in ["", " edited", OTHER] {
            desk.screen("h", &head, "COMPACT\n› @@\nPursuing goal");
            let mut memory = Memory::default();
            tick(&quiet, &mut memory);
            assert!(memory.drafts.contains_key("h"));
            match change {
                "" => {}
                OTHER => {
                    // The new chat has stale work too: only the changed chat stops the draft.
                    let queue = desk.path("home/.codex/queue_1.sqlite");
                    fs::write(queue, held_by(OTHER)).unwrap();
                    desk.chat("h", OTHER);
                }
                edit => {
                    let args = ["send-keys", "-t", &head.pane, "-l", edit];
                    desk.d.tm(&args).unwrap();
                }
            }
            desk.put("h.screen", "› @@\nPursuing goal");
            let shown = || desk.d.tm(&["capture-pane", "-pt", &head.pane]).unwrap();
            desk.until(|| {
                !shown().contains("Compacting") && (change != " edited" || shown().contains(change))
            });
            tick(&quiet, &mut memory);
            assert_eq!(desk.lines("h.keys", 3).len(), 3, "{change}");
            assert!(memory.drafts.is_empty());
            if !change.is_empty() {
                desk.d
                    .tm(&["send-keys", "-t", &head.pane, "Enter"])
                    .unwrap();
                desk.lines("h.keys", 4);
                let kept = [entered.as_str(), &queued, &entered].join("\n") + "\n";
                fs::write(desk.path("h.keys"), kept).unwrap();
            }
        }
    }

    #[test]
    fn each_client_gets_new_mail_and_alerts_once() {
        let Some(desk) = Desk::new("queue") else {
            return;
        };
        let stalled = "› @@\nGoal stalled (/goal resume)";
        let head = desk.open("h", "codex", CHAT, "Working (esc to interrupt)\n› @@");
        let slots = [
            ("queued", desk.open("queued", "codex", OTHER, stalled)),
            (
                "typed",
                desk.open("typed", "claude", OTHER, "last reply\n> @@"),
            ),
            (
                "own",
                Slot {
                    kind: "headless-waiting".into(),
                    ..Slot::default()
                },
            ),
        ];
        let stalled = &slots[0].1.pane.clone();
        desk.tag(&head, "head", &head.pane);
        desk.tag(&slots[1].1, "worker", &head.pane);
        let now = 10_000;
        let messages = ["queued", "typed", "own"].map(|to| (to, "h", to, now - 5, "queued"));
        let state = relay(r#"{"h":{"kind":"codex"}}"#, mail(&messages));
        desk.put("state/state.json", &state.dumps(false, false));
        let group = Group {
            key: "h".into(),
            workers: slots
                .map(|(id, slot)| Worker {
                    slot,
                    ..member(id, "", "")
                })
                .into(),
            head,
        };
        let mut memory = Memory::default();
        memory.last.insert("health:h".into(), now);
        let mut serve = |queue| {
            fs::write(desk.path("home/.codex/queue_1.sqlite"), queue).unwrap();
            for id in ["h", "queued", "typed"] {
                memory.last.remove(id);
            }
            desk.d.serve(&group, &state, &mut memory, now).unwrap();
            desk.lines("queued", 1)
        };
        let work = desk.path("work");
        let line = |chat, message: &str| {
            format!("{}|--thread|{chat}|--message|{message}|", work.display())
        };
        // The head's own queue still holds an item, so only the workers hear.
        let mailed = line(OTHER, &prompt(false, 1));
        assert_eq!(serve(unpack(HELD)), std::slice::from_ref(&mailed));
        let told = serve(emptied());
        let review = format!(
            "{} Native slot lookup unavailable. Task registry unavailable. Keep existing claims. Resolve blockers first. \
             Claim the next eligible task only within operator scope. {stalled} goal-stalled.",
            prompt(true, 0)
        );
        assert_eq!(told, [mailed, line(CHAT, &review)]);
        assert_eq!(serve(emptied()), told);
        let journal = desk.journal();
        let typed = journal.iter().filter(|e| text(e, "recipient") == "typed");
        let typed: Vec<_> = typed.map(|e| text(e, "status")).collect();
        assert_eq!(typed, ["wake-attempt", "wake-submitted"]);
        assert_eq!(desk.lines("typed.keys", 1), ["Enter Read your inbox."]);
        assert!(desk.lines("queued.keys", 0).is_empty() && desk.lines("h.keys", 0).is_empty());
        let report = journal
            .iter()
            .rfind(|e| text(e, "recipient") == "h")
            .unwrap();
        assert_eq!(text(report, "status"), "queued");
        assert_eq!(text(report, "inventory"), NO_INVENTORY);
        assert_eq!(
            text(report, "registry"),
            "Task registry unavailable. Keep existing claims."
        );
        assert_eq!(
            list(report, "checks"),
            [string(format!("{stalled} goal-stalled"))]
        );
        assert!(!journal.iter().any(|e| text(e, "recipient") == "own"));
    }

    #[test]
    fn a_blocked_pane_is_reported_and_only_a_routine_dialog_answered() {
        let Some(desk) = Desk::new("block") else {
            return;
        };
        let mut slot = desk.open("w", "codex", CHAT, "› @@\nGoal stalled (/goal resume)");
        let found = |slot: &Slot| desk.d.blocker(slot).unwrap().map(|b| (b.0, b.1));
        let alert = |check: &str| Some((slot.pane.clone(), check.to_owned()));
        let stalled = alert("goal-stalled");
        let (review, routine) = (alert("run_in_shell"), alert("system_status"));
        let other = desk.open("other", "codex", OTHER, "› @@").pid;
        for kind in ["codex", "claude", "opencode"] {
            slot.kind = kind.into();
            assert_eq!(found(&slot), stalled, "{kind}");
            assert_eq!(
                found(&Slot {
                    pid: other,
                    ..slot.clone()
                }),
                None,
                "{kind}"
            );
            assert_eq!(
                found(&Slot {
                    cwd: "/".into(),
                    ..slot.clone()
                }),
                None,
                "{kind}"
            );
        }
        desk.screen(
            "w",
            &slot,
            "Conversation interrupted\n› @@\nGoal stalled (/goal resume)",
        );
        assert_eq!(found(&slot), None);
        desk.screen("w", &slot, "› @@\nGoal paused (/goal resume)");
        assert_eq!(found(&slot), None);
        let title = "[ ! ] Action Required | Worker";
        desk.d
            .tm(&["select-pane", "-t", &slot.pane, "-T", title])
            .unwrap();
        let dialog = "Field 1/1\nAllow the mios-control MCP server to run tool \"system_status\"?\n\
                      › 1. Allow Run the tool and continue\noption 1/4 | enter to submit | esc to cancel";
        desk.screen("w", &slot, dialog);
        assert_eq!(
            found(&slot),
            routine,
            "another client answers its own dialogs"
        );
        slot.kind = "codex".into();
        assert_eq!(
            found(&Slot {
                pid: other,
                ..slot.clone()
            }),
            None
        );
        assert!(desk.lines("w.keys", 0).is_empty() && desk.journal().is_empty());
        assert_eq!(found(&slot), None);
        assert_eq!(desk.lines("w.keys", 1), ["Enter "]);
        assert_eq!(text(&desk.journal()[0], "status"), "routine-tool");
        desk.screen("w", &slot, &dialog.replace("system_status", "run_in_shell"));
        assert_eq!(found(&slot), review);
        assert_eq!(desk.lines("w.keys", 1).len(), 1);
    }

    #[test]
    fn panes_carry_their_task_and_state() {
        let Some(desk) = Desk::new("title") else {
            return;
        };
        let head = desk.open("h", "agy", CHAT, "> @@");
        let bound = desk.open("w", "codex", OTHER, "> @@");
        let stale = desk.open("s", "codex", OTHER, "> @@");
        desk.d.mark(&head.pane, "@mios-agent-role", "head").unwrap();
        for (slot, launch) in [(&bound, "run"), (&stale, "older")] {
            desk.d
                .mark(&slot.pane, "@mios-agent-role", "worker")
                .unwrap();
            desk.d
                .mark(&slot.pane, "@mios-worker-launch-id", launch)
                .unwrap();
        }
        let team = [("w", &bound), ("s", &stale)].map(|(id, slot)| {
            let mut w = member(id, &slot.pane, "codex");
            w.slot.task = "task_9".into();
            w.activity = "waiting";
            w
        });
        let tasks = registry(
            &[],
            r#"[{"id":"X","number":9,"title":"Tune portal navigation"}]"#,
        );
        let sync = || {
            let state = relay("{}", vec![]);
            desk.d
                .sync_titles(&head.pane, "h", &team, &tasks, &state)
                .unwrap();
        };
        let shown = |slot: &Slot| {
            let format = "#{pane_title}|#{@mios-workspace-task-tag}|#{@mios-agent-state}";
            desk.d.show(&slot.pane, format).unwrap()
        };
        let untouched = shown(&stale);
        sync();
        assert_eq!(
            shown(&head),
            "MiOS Head · Orchestrator|MiOS Head · Orchestrator|waiting"
        );
        assert_eq!(
            shown(&bound),
            "Tune portal naviga|Tune portal naviga|waiting"
        );
        assert_eq!(shown(&stale), untouched);
        for (screen, state) in [
            ("Thinking...\n>", "running"),
            ("Running tool read_file\n│ > │", "running"),
            ("Streaming · Press Esc", "running"),
            ("Allow once\n> Type your message", "blocked"),
            ("Allow always\n> Enter a prompt", "blocked"),
            ("Waiting for permission\n❯", "blocked"),
            ("Goal stalled (/goal resume)\n│ > │", "blocked"),
            ("│ > Type your message... │", "waiting"),
            ("❯ Try \"refactor\"", "waiting"),
            ("> Ask anything", "waiting"),
        ] {
            desk.screen("h", &head, screen);
            sync();
            assert!(shown(&head).ends_with(&format!("|{state}")), "{screen}");
        }
        for (goal, state) in [
            ("complete", "done"),
            ("blocked", "blocked"),
            ("goal_dispatch_deferred_blocked", "blocked"),
            ("paused", "parked"),
            ("active", "waiting"),
        ] {
            let row = dict([
                ("mcp_verified", Json::Bool(true)),
                ("native_goal", string(goal)),
            ]);
            assert_eq!(activity(&row), state);
        }
        assert_eq!(
            activity(&dict([("native_goal", string("active"))])),
            "error"
        );
    }

    #[test]
    fn the_refill_sample_is_private_and_taken_once_per_interval() {
        let root = tempfile::tempdir().unwrap();
        let at = fs::canonicalize(root.path()).unwrap();
        let (repo, state) = (at.join("repo"), at.join("state"));
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let cwd = repo.to_str().unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "t",
            ],
        ] {
            check(&[&["git", "-C", cwd], args].concat(), 10).unwrap();
        }
        let rows = [
            r#"{"id":"first","number":1,"owner":"w","status":"pending","title":"private text"}"#,
            r#"{"id":"held","number":2,"status":"pending","title":"private text"}"#,
            r#"{"id":"next","number":3,"status":"pending","title":"private text","size":"S"}"#,
            r#"{"id":"taken","number":4,"status":"pending","title":"private text"}"#,
        ];
        let tasks = rows.join("\n");
        fs::write(repo.join("tasks.jsonl"), &tasks).unwrap();
        let held = "<!-- overrides:begin -->\n- {\"id\":\"task_2\",\"status\":\"paused\"}\n<!-- overrides:end -->";
        fs::write(repo.join("TASKS.md"), held).unwrap();
        let mut d = dispatcher(&state);
        let config = d
            .config
            .dumps(false, false)
            .replace("/srv/checkouts", at.to_str().unwrap());
        d.config = json(&config);
        d.task_cli = at.join("task");
        let calls = at.join("calls");
        let answer = format!(
            "#!/bin/sh\necho x >> '{}'\necho '[{}]'\n",
            calls.display(),
            rows[1..].join(",")
        );
        program(&d.task_cli, &answer);
        // A worker of another head already holds one of the tasks.
        let peer = state.join("peer-x-members.json");
        fs::write(
            &peer,
            r#"{"peer":"x","node":"n","members":{"x":"head","y":"task_4"}}"#,
        )
        .unwrap();
        fs::set_permissions(&peer, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let group = Group {
            key: "h".into(),
            workers: vec![
                member("w", "%3", "headless-waiting"),
                member("v", "%4", "headless-waiting"),
            ],
            head: Slot {
                cwd: cwd.into(),
                ..Slot::default()
            },
        };
        let state_now = relay(
            r#"{"h":{},"w":{}}"#,
            mail(&[("r", "w", "h", 9, "received")]),
        );
        let mut memory = Memory::default();
        let review = d
            .refresh_review(&group, &state_now, &mut memory, 100)
            .unwrap();
        assert!(
            d.refresh_review(&group, &state_now, &mut memory, 101)
                .is_none()
        );
        assert_eq!(fs::read_to_string(calls).unwrap(), "x\n");
        let ids: Vec<_> = list(&review, "candidates")
            .iter()
            .map(|t| text(t, "id"))
            .collect();
        assert_eq!(ids, ["next"]);
        assert_eq!(panes(&review, "waiting"), ["w"]);
        let sample = state.join(format!("refill-{}.json", hash("h")));
        assert_eq!(sample.metadata().unwrap().mode() & 0o777, 0o600);
        let saved = fs::read_to_string(sample).unwrap();
        assert_eq!(saved, review.compact(false, true));
        assert!(!saved.contains("private text"));
        assert_eq!(fs::read_to_string(repo.join("tasks.jsonl")).unwrap(), tasks);
        // Without a registry there is no sample, and delivery goes on.
        fs::remove_file(repo.join("TASKS.md")).unwrap();
        assert!(
            d.refresh_review(&group, &state_now, &mut memory, 200)
                .is_none()
        );
    }

    #[test]
    fn a_guardian_reviewer_does_not_hide_the_one_open_chat() {
        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join(".codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let cwd = cwd.to_str().unwrap();
        let found = || {
            chat(
                &fs::canonicalize(home.path()).unwrap(),
                std::process::id().into(),
                cwd,
            )
            .unwrap()
        };
        let open = |n: u8, source: &str| {
            let id = format!("{}{n}", &CHAT[..CHAT.len() - 1]);
            let path = sessions.join(format!("rollout-test-{id}.jsonl"));
            let head = format!(r#"{{"payload":{{"id":"{id}","cwd":"{cwd}",{source}}}}}"#);
            fs::write(&path, head + "\n").unwrap();
            (File::open(path).unwrap(), id)
        };
        let user = r#""thread_source":"user","source":"cli""#;
        let _guardian = open(
            1,
            r#""thread_source":"guardian_review","source":{"subagent":{"other":"guardian"}}"#,
        );
        assert_eq!(found(), None);
        let (_first, id) = open(2, user);
        assert_eq!(found(), Some(id));
        let _second = open(3, user);
        assert_eq!(found(), None);
    }

    #[test]
    fn overdue_mail_and_reports_are_named_by_stage() {
        let mut d = dispatcher(Path::new("/x"));
        let checks = |d: &Dispatcher, kind: &str, rows: &[(&str, &str, &str, i64, &str)], now| {
            let found = d.deadlines(&mail(rows), "h", &[member("w", "%5", kind)], now);
            assert!(found.iter().all(|f| f.0 == "%5"));
            let named = found.into_iter().map(|f| format!("{} {}", f.1, f.2));
            named.collect::<Vec<_>>().join(", ")
        };
        let sent = ("a", "h", "w", 10, "received");
        let unread = ("a", "h", "w", 10, "queued");
        let (reply, attached) = (("r", "w", "h", 11, ""), ("attached-1", "w", "h", 15, ""));
        let waiting = "headless-waiting";
        for (kind, rows, now, wanted) in [
            (waiting, &[sent, reply][..], 15, "refill-review w-10"),
            (waiting, &[sent, ("startup-a", "w", "h", 11, "")], 15, ""),
            (waiting, &[unread, reply], 15, ""),
            (
                waiting,
                &[sent, reply, ("b", "h", "w", 12, "received")],
                15,
                "",
            ),
            ("headless", &[sent, reply], 15, ""),
            // Only a report ends the wait for one.
            ("codex", &[sent], 309, ""),
            ("codex", &[sent], 310, "5m-no-report w-10"),
            ("codex", &[sent], 910, "15m-no-report w-10"),
            (
                waiting,
                &[unread, attached],
                310,
                "5m-receipt-pending w-10, 5m-no-report w-10",
            ),
            // Later mail and an answer to it do not hide the first, unread assignment.
            (
                waiting,
                &[
                    unread,
                    ("b", "h", "w", 900, "received"),
                    ("r", "w", "h", 901, ""),
                ],
                910,
                "15m-receipt-pending w-10",
            ),
            (
                waiting,
                &[
                    sent,
                    ("b", "h", "w", 900, "received"),
                    ("r", "w", "h", 901, ""),
                ],
                910,
                "refill-review w-900",
            ),
            ("headless", &[sent, reply], 909, ""),
            ("headless", &[sent, reply], 910, "15m-verify-delivery w-10"),
            ("claude", &[sent, reply], 910, "15m-verify-delivery w-10"),
            ("", &[sent, reply], 910, ""),
        ] {
            assert_eq!(checks(&d, kind, rows, now), wanted, "{kind} {now} {rows:?}");
        }
        d.evidence = 65;
        assert_eq!(checks(&d, "codex", &[sent], 75), "65s-no-report w-10");
    }

    #[test]
    fn claims_and_evidence_count_only_for_their_owner() {
        let mut team = vec![member("w", "%3", waiting()), member("v", "%4", waiting())];
        team[1].slot.task = "second".into();
        let tasks = |first: &str| {
            let rows = format!(
                r#"[{{"id":"first","status":"done",{first}}},{{"id":"second","owner":"v","status":"done"}},
                {{"id":"next","owner":"w","status":"pending","title":"private"}},{{"id":"hold","owner":"w","status":"paused"}},
                {{"id":"old","owner":"w","status":"completed"}},{{"id":"peer","owner":"p","status":"pending"}},
                {{"id":"free","status":"pending"}}]"#
            );
            registry(&["next", "peer", "free"], &rows)
        };
        let progress = |first| task_progress(&team, &tasks(first));
        assert!(progress(r#""owner":"w""#).contains(
            ": 0 attached tasks marked done with evidence, 2 missing evidence, 1 unowned"
        ));
        let proven = r#""owner":"w","verification_evidence":"receipts""#;
        assert!(
            progress(proven).contains(": 1 attached tasks marked done with evidence, 1 missing")
        );
        let lost = r#""owner":"p","verification_evidence":"receipts""#;
        assert!(progress(lost).contains(": 0 attached tasks marked done with evidence, 1 missing"));
        // Extra claims are listed; they do not move the worker.
        let review = claim_review(&team, &tasks(proven));
        let one = r#"{"w":{"pane":"%3","launch":"first","claims":[{"id":"next","number":null,"status":"pending","eligible":true},{"id":"hold","number":null,"status":"paused","eligible":false}]}}"#;
        assert_eq!(review.compact(false, true), one);
        assert!(review_hint(&review).starts_with(
            " 2 additional claims across 1 workers (1 with multiple). 0 explicitly bound."
        ));
        assert_eq!(review_hint(&Json::Dict(vec![])), "");

        // A handoff counts only when the bound adapter of this head can take one.
        let receipt = r#"{"worker_id":"w","current_task_id":"next","cli_pid":12,"execution":"headless","mcp_verified":true,"verified_reviewer_pid":12,"handoff_capable_pid":12}"#;
        let state = json(r#"{"agents":{"w":{"parent_agent_id":"h","expires":99999999999}}}"#);
        let slot = Slot {
            pid: 12,
            ..team[0].slot.clone()
        };
        let moved = |receipt: &str, key| bind(&json(receipt), slot.clone(), &state, key);
        let incapable =
            receipt.replace(r#""handoff_capable_pid":12"#, r#""handoff_capable_pid":11"#);
        assert_eq!(moved(&incapable, "h").current, None);
        assert_eq!(moved(receipt, "other").current, None);
        team[0] = moved(receipt, "h");
        assert_eq!(
            (team[0].task(), team[0].slot.task.as_str()),
            ("next", "first")
        );
        let review = claim_review(&team, &tasks(proven));
        assert_eq!(review.get("w").map(|w| text(w, "current")), Some("next"));
        assert!(review_hint(&review).contains(" 1 explicitly bound."));
        let next = |owner: &str| {
            let rows = format!(
                r#"[{{"id":"next","owner":"{owner}","status":"done","verification_evidence":"new"}}]"#
            );
            task_progress(&team, &registry(&[], &rows))
        };
        assert!(
            next("w").contains(": 1 attached tasks") && next("").contains(": 0 attached tasks")
        );
    }
    fn waiting() -> &'static str {
        "headless-waiting"
    }

    #[test]
    fn reports_wait_in_order_until_the_head_answers() {
        let d = dispatcher(Path::new("/x"));
        let mut team = [
            member("later", "%0", waiting()),
            member("first", "%1", waiting()),
        ];
        for w in &mut team {
            w.activity = "waiting";
        }
        let tasks = |status: &str| {
            let rows = format!(
                r#"[{{"id":"first","owner":"later","status":"{status}"}},{{"id":"mine","owner":"first","status":"pending"}},
                {{"id":"next","number":110,"status":"pending","title":"private"}}]"#
            );
            registry(&["mine", "next"], &rows)
        };
        let mut rows = vec![
            ("1", "later", "h", 1, "received"),
            ("2", "first", "h", 2, "received"),
            ("3", "h", "later", 3, "received"),
            ("4", "later", "h", 4, "received"),
            ("5", "first", "h", 5, "received"),
        ];
        let agents = r#"{"h":{}}"#;
        let sample = |team: &[Worker], agents, rows: &[_], tasks: &Registry| {
            d.review_snapshot("h", team, &relay(agents, mail(rows)), tasks, 10)
        };
        let review = sample(&team, agents, &rows, &tasks("pending"));
        let order: Vec<_> = (list(&review, "waiting").iter())
            .map(|r| {
                (
                    text(r, "worker_id"),
                    need(r, "waiting_since").unwrap(),
                    text(r, "report_id"),
                )
            })
            .collect();
        assert_eq!(order, [("first", 2, "5"), ("later", 4, "4")]);
        // The shortlist names numbers of unowned work only.
        assert_eq!(roadmap_hint(&review).0, "");
        assert!(
            roadmap_hint(&review)
                .1
                .starts_with(" Roadmap shortlist 110.")
        );
        let waits = |review: Json| panes(&review, "waiting").join(",");
        assert_eq!(waits(sample(&team, agents, &rows, &tasks("paused"))), "");
        assert_eq!(
            waits(sample(
                &team,
                r#"{"h":{},"first":{"paused":true}}"#,
                &rows,
                &tasks("pending")
            )),
            "later"
        );
        assert_eq!(
            waits(sample(
                &team,
                r#"{"h":{"paused":true}}"#,
                &rows,
                &tasks("pending")
            )),
            ""
        );
        team[0].changed = 4;
        assert_eq!(
            waits(sample(&team, agents, &rows, &tasks("pending"))),
            "first"
        );
        // A bound handoff is judged by its current task, not the launch task.
        team[1].current = Some("mine".into());
        let review = sample(&team, agents, &rows, &tasks("paused"));
        assert_eq!(text(&list(&review, "waiting")[0], "from_task_id"), "mine");
        for status in ["queued", "received"] {
            rows.push(("6", "h", "first", 6, status));
            assert_eq!(waits(sample(&team, agents, &rows, &tasks("pending"))), "");
            rows.pop();
        }
        // A finished worker without mail makes one receipt per shortlist.
        let done = |agents, row: &str| {
            let state = relay(agents, vec![]);
            let tasks = registry(
                &["next"],
                &format!(r#"[{{"id":"next","status":"pending",{row}}}]"#),
            );
            roadmap_hint(&d.review_snapshot(
                "h",
                &[member("w", "%3", waiting())],
                &state,
                &tasks,
                10,
            ))
        };
        let (tag, hint) = done(agents, r#""number":110,"title":"private""#);
        assert!(tag.starts_with("rotation:") && hint.contains("110") && !hint.contains("private"));
        assert_eq!(done(agents, r#""number":110"#).0, tag);
        assert_ne!(done(agents, r#""number":120"#).0, tag);
        let none = (String::new(), String::new());
        assert_eq!(
            done(r#"{"h":{},"w":{"paused":true}}"#, r#""number":110"#),
            none
        );
        assert_eq!(done(agents, r#""number":110,"owner":"p""#), none);
        assert_eq!(done(agents, r#""number":"untrusted""#), none);
    }

    #[test]
    fn a_wake_names_ready_blockers_and_acknowledged_completions() {
        let mut team: Vec<_> = (0..20)
            .map(|n| member(&n.to_string(), &format!("%{n}"), waiting()))
            .collect();
        for w in &mut team {
            w.activity = "blocked";
        }
        team[0].activity = "running";
        let ready: BTreeSet<_> = team
            .iter()
            .map(|w| w.id.clone())
            .filter(|id| id != "1")
            .collect();
        let wake = recovery_prompt(&team, &ready, 2, 4, "");
        assert!(wake.len() < 400);
        assert!(!wake.contains("%0,") && !wake.contains("%1,") && wake.contains(" +6."));
        for part in [
            "--worker-recovery",
            "mios_agent_plan",
            "Honor pauses",
            "cheapest roadmap",
            "Only reply with new resolutions",
        ] {
            assert!(wake.contains(part), "{part}");
        }

        let team = [
            member("w", "%9", waiting()),
            Worker {
                activity: "blocked",
                ..member("b", "%4", waiting())
            },
        ];
        let all = BTreeSet::from(["w".to_owned(), "b".to_owned()]);
        let review = |from: &str, to: &str| {
            let sample = r#"{"waiting":[{"worker_id":"w","pane":"%9","launch_id":"run","from_task_id":"first","checkout":"updated","acknowledged":true}],"completed":[["w","first","run"]]}"#;
            assert!(sample.contains(from));
            json(&sample.replacen(from, to, 1))
        };
        let hint = rotation_review(Some(&review("", "")), &team, &all);
        let wake = recovery_prompt(&team, &all, 1, 2, &hint);
        assert!(
            wake.contains("Review %9")
                && wake.contains("Blocked %4")
                && wake.contains("before release")
        );
        assert!(!wake.contains("first"));
        for (from, to) in [
            ("updated", "edit-conflict"),
            ("true", "false"),
            (r#""run""#, r#""stale""#),
            (r#""first""#, r#""other""#),
            ("%9", "%44"),
        ] {
            assert_eq!(
                rotation_review(Some(&review(from, to)), &team, &all),
                "",
                "{to}"
            );
        }
        let blocked = BTreeSet::from(["b".to_owned()]);
        assert_eq!(rotation_review(Some(&review("", "")), &team, &blocked), "");
        assert_eq!(rotation_review(None, &team, &all), "");

        for message in [REFILL_WAKE, &prompt(true, 1)] {
            assert!(
                message.contains("/goal <current_task_id> <objective>")
                    && message.contains("Honor pauses")
            );
        }
        assert!(
            prompt(true, 0).contains("No new authority") && !prompt(false, 0).contains("/goal")
        );
        let mut notices: Vec<_> = (0..25)
            .map(|n| (String::new(), format!("%{n} refill-review")))
            .collect();
        notices.push((String::new(), "%3 5m-receipt-pending".into()));
        let checks = compact_checks(&notices);
        let idle: Vec<_> = (0..25).map(|n| format!("%{n}")).collect();
        assert!(checks.len() < 220 && checks.contains(&idle.join(",")));
        assert!(checks.contains("%3 5m-receipt-pending") && checks.contains("Never replay"));
        let sample = slot_summary("%1", &(0..24).collect(), 25);
        assert_eq!(
            compact_sample(&sample, "Task registry unavailable. Keep existing claims.").unwrap(),
            "Bound 24/25. Task registry unavailable. Keep existing claims."
        );
    }

    #[test]
    fn only_quiet_unpaused_workers_and_queued_mail_are_due() {
        let d = dispatcher(Path::new("/x"));
        let ids = ["fresh", "queued", "paused", "overdue", "busy"];
        let team =
            ids.map(|id| member(id, "%3", if id == "busy" { "headless" } else { waiting() }));
        let messages = mail(&[
            ("a", "h", "fresh", 9_999, "received"),
            ("b", "h", "queued", 1, "queued"),
            ("c", "h", "overdue", 1, "received"),
        ]);
        let state = relay(r#"{"paused":{"paused":true}}"#, messages);
        assert_eq!(
            d.wake_candidates("h", &team, &state, 10_000),
            BTreeSet::from(["overdue".to_owned()])
        );
        let count = |to, from| pending(&state, to, &[from]).len();
        assert_eq!((count("queued", "h"), count("queued", "p")), (1, 0));
        assert_eq!((count("h", "queued"), count("fresh", "h")), (0, 0));
    }

    #[test]
    fn unsafe_policies_are_refused() {
        let good = dispatcher(Path::new("/x")).config.dumps(false, false);
        for (from, to) in [
            (r#""poll_s": 5"#, r#""poll_s": 0"#),
            (r#""deliverable_s": 900"#, r#""deliverable_s": 300"#),
            ("a/b", "../b"),
            ("a/b", "/b"),
            (r#""claude": "type""#, r#""claude": "paste""#),
            (" {panes}.", "."),
            ("Read your inbox.", "Read\\nit"),
            ("Read your inbox.", "Read\u{2028}it"),
        ] {
            let bad = good.replace(from, to);
            assert_ne!(bad, good);
            assert!(
                Dispatcher::configure(Json::parse(&bad).unwrap()).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn only_an_empty_input_line_is_idle() {
        let d = dispatcher(Path::new("/x"));
        for screen in [
            "│ > Type your message... │",
            "❯ Try \"fix tests\"",
            "Ready\n│ > What would you like to do? │",
            "│ > │",
            "› Ask Codex to do anything",
            "> Ask anything",
            "> Enter a prompt",
            "› \x1b[2mUse a skill\x1b[0m",
            "out\n\x1b[38;5;248m❯\u{a0}\x1b[39m\x1b[2mrefactor the parser\x1b[22m",
        ] {
            assert!(d.idle(screen).unwrap(), "{screen}");
        }
        for marker in CLIENT_BUSY
            .iter()
            .copied()
            .chain(d.busy_markers.iter().map(String::as_str))
        {
            for screen in [
                "{}\n│ > Type your message... │",
                "\x1b[2m{}\x1b[0m\n❯\u{a0}\x1b[2mhint\x1b[22m",
            ] {
                assert!(!d.idle(&screen.replace("{}", marker)).unwrap(), "{marker}");
            }
        }
        for screen in [
            "thinking\n│ > Type your message... │",
            "esc to interrupt\n> Enter a prompt",
            "│ > my edit │",
            "> editing\n> second line",
            "Would you like to run shell?\n│ > │",
            "What would you like to run?\n│ > What would you like to do? │",
            "› \x1b[38;5;2mtyped\x1b[0m",
            "› draft text",
            "out\n❯ refactor the parser",
            "\x1b[1m❯\u{a0}\x1b[0mTry \"fix lint errors\"",
            "❯\u{a0}typed\x1b[2m ghost\x1b[0m",
            "❯\u{a0}\x1b[2mghost\x1b[22m typed",
        ] {
            assert!(!d.idle(screen).unwrap(), "{screen}");
        }
        let busy = "Working (6m • esc to interrupt) › Ask Codex to do anything";
        assert!(d.can_notify(busy, true, false, 120).unwrap());
        assert!(!d.can_notify(busy, true, false, 119).unwrap());
        assert!(!d.can_notify(busy, false, true, 999).unwrap());
        assert!(d.can_notify(busy, true, true, 0).unwrap());
        let styled =
            "\x1b[1mWorking\x1b[0m (esc to interrupt)\n\x1b[2m› Ask Codex to do anything\x1b[0m";
        assert!(d.can_notify(styled, true, true, 0).unwrap());
        assert!(!d.can_notify(styled, false, true, 999).unwrap());
        let draft = busy.replace("Ask Codex to do anything", "draft");
        assert!(!d.can_notify(&draft, true, true, 999).unwrap());
        for veto in [
            "Conversation interrupted",
            "esc to cancel",
            "Enter to submit",
            "Queued message",
            "Compacting context",
        ] {
            let screen = format!("{veto} {busy}");
            assert!(!d.can_notify(&screen, true, true, 999).unwrap(), "{veto}");
        }
        let raw = "\x1b[38;5;2mgreen\x1b[0m \x1b[38;2;1;2;3;2mdim\x1b[22m plain\u{a0}end";
        let both = ("green dim plain end".into(), "green  plain end".into());
        assert_eq!(decode(raw, false).unwrap(), both);
    }

    #[test]
    fn keys_go_only_to_known_dialogs_and_our_own_draft() {
        let title = "[ ! ] Action Required | Worker";
        let dialog = "Field 1/1 Allow the mios-control MCP server to run tool \"system_status\"? \
                      › 1. Allow Run the tool and continue option 1/4 | enter to submit | esc to";
        let answer = |title, screen: &str| routine_prompt(title, screen).unwrap();
        assert_eq!(answer(title, dialog).as_deref(), Some("system_status"));
        assert_eq!(answer("Worker", dialog), None);
        for (from, to) in [
            ("system_status", "run_in_shell"),
            ("system_status", "powershell_run"),
            ("mios-control", "foreign"),
            ("› 1.", "› 2."),
            ("Field", "Log Field"),
        ] {
            assert_eq!(answer(title, &dialog.replace(from, to)), None, "{to}");
        }
        let screen = "Reviewing (5m • esc to interrupt)\n• Queued follow-up inputs\nshift+← edit last queued message\n\
                      › Ask Codex to do anything\nGPT · ~/work · Investigate\nleases\n← for agents · ? for shortcuts";
        assert!(wake_screen(screen, false));
        assert!(!wake_screen(screen, true));
        assert!(!wake_screen(
            &screen.replace("esc to interrupt", "done"),
            false
        ));
        assert!(!wake_screen(
            &screen.replace("Ask Codex to do anything", "my edit"),
            false
        ));
        assert!(!wake_screen(&format!("Approval request\n{screen}"), false));
        assert!(!wake_screen(
            &screen.replace("← for agents", "unknown footer"),
            false
        ));
        assert!(!wake_screen("› Ask Codex to do anything", false));
        let draft = format!("› {REFILL_WAKE}\nPursuing goal");
        assert!(wake_screen(&draft, true));
        assert!(!wake_screen(
            &draft.replace("Pursuing", "extra line\nPursuing"),
            true
        ));
        let wrapped = draft.replace(
            "Pursuing",
            "Model · /work · MiOS AI\nworkspace\ntab to queue message   Pursuing",
        );
        assert!(wake_screen(&wrapped, true));
        assert!(!wake_screen(
            &wrapped.replace("Model · /work · MiOS AI", "user draft"),
            true
        ));
        for veto in [
            "Compacting context",
            "Reviewing approval request",
            "Goal paused",
            "Queued message",
            "Messages to be submitted",
            "Conversation interrupted",
            "Esc to cancel",
        ] {
            let screen = format!("{veto}\n› Ask Codex to do anything\nPursuing goal");
            assert!(!wake_screen(&screen, false), "{veto}");
        }
        assert!(!wake_screen(&draft.replace("pauses.", "pauses. x"), true));
    }

    // A client queue as SQLite wrote it, with 512-byte pages, an overflowing row and one commit still in the log.
    const STORE: (usize, &[(usize, &str)]) = (
        3072,
        &[
            (
                0,
                "53514c69746520666f726d617420330002000202004020200000000200000006",
            ),
            (43, "0100000004"),
            (59, "01"),
            (95, "02002e9d980d00000001016a00016a"),
            (
                362,
                "811301071725250181697461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d7328696420494e5445474552205052494d415259204b45592c20227468726561645f69642220544558542c20626f64792044454641554c542027612c62272c20757064617465645f61745f6d7320494e544547455229050000000201f6000000000601fb01f6",
            ),
            (700, "811f0106000f82380268"),
            (860, "03e9811f0006000f82380268"),
            (1017, "05020000000401"),
            (1534, "03ea0d0000000200bc00015e00bc"),
            (1724, "811f0106000f82380268"),
            (1884, "03e9811f0006000f82380268"),
            (2046, "03e80d000000010068000068"),
            (2152, "870d0206000f8e140268"),
            (2559, "030d00000003001a00015e00bc001a"),
            (2586, "811f0506000f82380268"),
            (2746, "03ed811f0406000f82380268"),
            (2908, "03ec811f0306000f82380268"),
            (3070, "03eb"),
        ],
    );
    const LOG: (usize, &[(usize, &str)]) = (
        1640,
        &[
            (
                0,
                "377f0682002de21800000200000000014ca8b605779e8d53db81ab5fe7e9217b00000001000000004ca8b605779e8d53aab17581efc362e553514c69746520666f726d617420330002000202004020200000000200000007",
            ),
            (99, "0100000004"),
            (115, "01"),
            (151, "02002e9d980d00000001016a00016a"),
            (
                418,
                "811301071725250181697461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d7328696420494e5445474552205052494d415259204b45592c20227468726561645f69642220544558542c20626f64792044454641554c542027612c62272c20757064617465645f61745f6d7320494e54454745522900000002000000004ca8b605779e8d53082454b1d4670b7f050000000301f1000000000701fb01f601f1",
            ),
            (780, "811f0106000f82380268"),
            (940, "03e9811f0006000f82380268"),
            (
                1092,
                "06050000000502000000040100000007000000074ca8b605779e8d5372cdf8ba172968ba0d0000000101f30001f3",
            ),
            (1627, "0b0905001500026c6174650bb8"),
        ],
    );

    // One item of CHAT, and what the client's DELETE of it changed.
    const HELD: (usize, &[(usize, &str)]) = (
        1024,
        &[
            (
                0,
                "53514c69746520666f726d617420330002000101004020200000000200000002",
            ),
            (43, "0100000004"),
            (59, "01"),
            (95, "02002e9d980d00000001019a00019a"),
            (
                410,
                "64010717252501810b7461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d73287468726561645f696420544558542c757064617465645f61745f6d7320494e5445474552290d0000000101d50001d5",
            ),
            (
                981,
                "290103550230313233343536372d313233342d343332312d613132332d30303030303030303030303103e8",
            ),
        ],
    );
    fn held_by(chat: &str) -> Vec<u8> {
        let mut bytes = unpack(HELD);
        let at = (bytes.windows(CHAT.len()).position(|w| w == CHAT.as_bytes())).unwrap();
        bytes[at..at + chat.len()].copy_from_slice(chat.as_bytes());
        bytes
    }
    fn emptied() -> Vec<u8> {
        let mut bytes = unpack(HELD);
        bytes[27] = 3;
        bytes[95] = 3;
        bytes[516..519].copy_from_slice(&[0, 2, 0]);
        bytes
    }

    fn unpack((size, parts): (usize, &[(usize, &str)])) -> Vec<u8> {
        let mut bytes = vec![0; size];
        for (at, hex) in parts {
            for i in 0..hex.len() / 2 {
                bytes[at + i] = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
            }
        }
        bytes
    }

    #[test]
    fn a_client_queue_is_read_with_its_log() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("queue_1.sqlite");
        let busy = |thread, stale| queue_busy(thread, home.path(), stale).unwrap();
        assert!(!busy("h", None));
        fs::write(&path, unpack(STORE)).unwrap();
        assert!(!busy("late", None));
        fs::write(beside(&path, "-wal"), unpack(LOG)).unwrap();
        assert!(busy("late", None) && busy("h", None) && !busy("other", None));
        assert!(busy("h", Some(2)) && !busy("h", Some(1)));
        assert!(busy("late", Some(3)) && !busy("late", Some(2)) && !busy("other", Some(9)));
        // A torn frame was never committed.
        let mut torn = unpack(LOG);
        *torn.last_mut().unwrap() ^= 1;
        fs::write(beside(&path, "-wal"), torn).unwrap();
        assert!(!busy("late", None));
        fs::remove_file(beside(&path, "-wal")).unwrap();
        fs::write(&path, unpack(HELD)).unwrap();
        assert!(busy(CHAT, None) && !busy(OTHER, None));
        fs::write(&path, emptied()).unwrap();
        assert!(!busy(CHAT, None));
        fs::write(&path, b"another format").unwrap();
        assert!(!busy("h", None));
    }

    #[test]
    fn a_finished_worker_is_named_once_its_report_is_read() {
        let d = dispatcher(Path::new("/x"));
        let team = [member("w", "%9", "headless-waiting")];
        let relay = |status: &str| {
            Json::parse(&format!(
                r#"{{"agents":{{"h":{{}}}},"messages":[
                {{"message_id":"a","from":"h","to":"w","created":10,"status":"received"}},
                {{"message_id":"attached-1","from":"w","to":"h","created":15,"status":"received"}},
                {{"message_id":"r","from":"w","to":"h","created":20,"status":"{status}"}},
                {{"message_id":"s","from":"w","to":"h","created":30,"status":"{status}"}}]}}"#
            ))
            .unwrap()
        };
        let rows = r#"[{"id":"first","number":1,"owner":"w","status":"done","title":"private"},
            {"id":"more","number":2,"owner":"w","status":"pending","title":"private"},
            {"id":"next","number":3,"status":"pending","title":"private"}]"#;
        let Json::List(rows) = Json::parse(rows).unwrap() else {
            panic!("rows")
        };
        let registry = Registry::new(vec![rows[2].clone()], rows);
        let review = d.review_snapshot("h", &team, &relay("received"), &registry, 1000);
        assert_eq!(
            review.compact(false, true),
            r#"{"head":"h","sampled":1000,"expires":1300,"waiting":[{"pane":"%9","worker_id":"w","launch_id":"run","from_task_id":"first","report_id":"s","acknowledged":true,"waiting_since":20,"checkout":"current"}],"completed":[["w","first","run"]],"checks":[["%9","refill-review"],["%9","15m-verify-delivery"]],"claims":{"w":{"pane":"%9","launch":"first","claims":[{"id":"more","number":2,"status":"pending","eligible":false}]}},"candidates":[{"id":"next","number":3,"priority":null,"size":null,"workstream":null}]}"#
        );
        let ready = BTreeSet::from(["w".to_owned()]);
        assert!(rotation_review(Some(&review), &team, &ready).starts_with(" Review %9 now."));
        let unread = d.review_snapshot("h", &team, &relay("queued"), &registry, 1000);
        assert_eq!(rotation_review(Some(&unread), &team, &ready), "");
        assert_eq!(
            roadmap_hint(&review).0,
            "rotation:baebcc505e3b023535535adb8caf2b96e1cefaf9c3f0b65155fa68e54f6053e7"
        );
        assert_eq!(
            task_progress(&team, &registry),
            "Registry sample: 0 attached tasks marked done with evidence, 1 missing evidence, 1 unowned candidates before scope checks."
        );
    }

    #[test]
    fn the_journal_restores_receipts_and_attempts() {
        let mut memory = Memory::default();
        for line in [
            r#"{"at":1,"pane":"%2","task":"t","status":"routine-tool","tool":"x"}"#,
            r#"{"at":2,"recipient":"h","receipts":["r"],"health":true,"status":"queued"}"#,
            r#"{"at":3,"recipient":"h","receipts":["s"],"health":false,"status":"failed"}"#,
            r#"{"at":4,"recipient":"w","method":"type","status":"wake-submitted"}"#,
            r#"{"at":5,"recipient":"w","method":"type","status":"undeliverable"}"#,
        ] {
            memory.replay(&Json::parse(line).unwrap()).unwrap();
        }
        assert_eq!((memory.last("h"), memory.last("health:h")), (2, 2));
        assert!(memory.seen.contains("r") && !memory.seen.contains("s"));
        let typed = &memory.typed["w"];
        assert_eq!(
            (typed.count, typed.at, typed.first, typed.flagged),
            (1, 4, 4, true)
        );
    }

    #[test]
    fn a_pane_is_typed_into_once_and_then_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = dispatcher(dir.path());
        d.socket = format!("mios-dispatch-test-{}", std::process::id());
        let log = dir.path().join("log");
        let client = |screen: &str| {
            format!(
                "printf '{screen}'; read x; echo \"$x\" >> {}; printf '> '; sleep 60",
                log.display()
            )
        };
        if (d.tm(&[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-x",
            "99",
            &client("> "),
            ";",
        ]))
        .is_err()
        {
            eprintln!("no tmux here: not exercised");
            return;
        }
        d.tm(&["split-window", "-d", &client("esc to interrupt\\n> ")])
            .unwrap();
        for pane in ["%0", "%1"] {
            d.mark(pane, "@mios-agent-role", "worker").unwrap();
            d.mark(pane, "@mios-workspace-worker", "%7").unwrap();
        }
        std::thread::sleep(Duration::from_millis(400));
        let mut memory = Memory::default();
        let ids = ["r".to_owned()];
        let mut wake = |pane: &str, head: &str, ids: &[String], now| {
            let slot = member("w", pane, "claude").slot;
            let text = "Read your inbox.";
            d.deliver_typed(pane, &slot, head, false, ids, text, &mut memory, now)
                .unwrap()
        };
        let sent = [
            wake("%0", "%8", &ids, 1000),
            wake("%0", "%7", &ids, 1000),
            wake("%0", "%7", &ids, 1060),
            wake("%0", "%7", &ids, 1200),
            wake("%1", "%7", &ids, 1000),
        ];
        let flag = |d: &Dispatcher| d.show("%0", "#{@mios-workspace-undeliverable}").unwrap();
        let flagged = flag(&d);
        wake("%0", "%7", &[], 1300);
        let cleared = flag(&d);
        std::thread::sleep(Duration::from_millis(200));
        let socket = d.show("%0", "#{socket_path}").unwrap();
        d.tm(&["kill-server"]).unwrap();
        let _ = fs::remove_file(socket);
        assert_eq!(sent, [false, true, false, false, false]);
        assert_eq!((flagged.as_str(), cleared.as_str()), ("unanswered", ""));
        assert_eq!(fs::read_to_string(&log).unwrap(), "Read your inbox.\n");
        let journal = dir.path().join("workspace-delivery.jsonl");
        assert_eq!(journal.metadata().unwrap().mode() & 0o777, 0o600);
        let rows: Vec<_> = (fs::read_to_string(journal).unwrap().lines())
            .map(|l| Json::parse(l).unwrap())
            .map(|e| format!("{} {}", text(&e, "status"), text(&e, "reason")))
            .collect();
        assert_eq!(
            rows,
            [
                "wake-skipped not-owned",
                "wake-attempt ",
                "wake-submitted ",
                "undeliverable unanswered",
                "wake-skipped busy",
                "wake-cleared "
            ]
        );
    }
}
