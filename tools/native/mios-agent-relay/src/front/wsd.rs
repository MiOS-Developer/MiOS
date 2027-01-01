// AI-hint: The workspace dispatch service: wakes the verified recipient of existing work and keeps the delivery journal.
// AI-related: usr/libexec/mios/mios-workspace-dispatch, usr/lib/systemd/user/mios-workspace-dispatch.service
//! Never creates a run, takes a lease, or forwards raw journal or pane text.
use super::{
    argv,
    common::*,
    desk, fleet,
    ledger::{self, descendant, process_identity},
    nested::Sessions,
    panes::Desktop,
};
use crate::{arr, obj};
use mios_runtime::{shared::sqlite::Sqlite, support::Json};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

const NAME: &str = "mios-workspace-dispatch";
/// How long a pass waits for a client that writes its queue.
const QUEUE_WAIT: Duration = Duration::from_millis(100);
const CLIENTS: &str = "/usr/lib/mios/agent-cli";
const HEAD_TITLE: &str = "MiOS Head · Orchestrator";
const REFILL_WAKE: &str =
    "MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.";
/// Added to a typed head wake while finished or reported work waits for it.
const REVIEW: &str = " Review/refill via --worker-next.";
const LEASE_WAKE: &str = "Renew the same bound head via mios_agent_register; no new identity.";
const RENEWAL: &str = "head-lease-renewal";
const QUEUE_PROMPT: &str = "› ask codex to do anything";
const NO_SLOTS: &str = "Native slot lookup unavailable.";
const NO_REGISTRY: &str = "Task registry unavailable. Keep existing claims.";
/// What a client shows while a turn runs or a question is open.
#[rustfmt::skip]
const CLIENT_BUSY: [&str; 8] = [
    "press esc", "allow once", "allow always", "thinking", "waiting for response", "running tool",
    "approve", "deny",
];
/// A client's survey: its input line is not a prompt.
#[rustfmt::skip]
const SURVEY: [&str; 3] = ["submit feedback", "review submission data", "how's the cli experience"];
#[rustfmt::skip]
const NO_QUEUE: [&str; 7] = [
    "compacting context", "enter to submit", "esc to cancel", "would you like",
    "conversation interrupted", "allow the mios", "queued message",
];
#[rustfmt::skip]
const NO_WAKE: [&str; 14] = [
    "compacting context", "making room to continue", "messages to be submitted", "queued message",
    "approval request", "would you like", "esc to cancel", "enter to submit",
    "conversation interrupted", "goal paused", "goal stalled", "allow the mios",
    "remote control requires", "ctrl+c to",
];
const ASKING: [&str; 5] = [
    "allow once",
    "allow always",
    "waiting for permission",
    "do you want to",
    "approve",
];
const HEAD_ASKING: [&str; 5] = [
    "goal stalled",
    "allow the ",
    "allow once",
    "allow always",
    "waiting for permission",
];
const HEAD_RUNNING: [&str; 4] = ["esc to interrupt", "thinking", "running tool", "press esc"];
#[rustfmt::skip]
const FILLER: [&str; 12] = [
    "a", "an", "the", "and", "to", "of", "in", "one", "mios", "add", "keep", "fix",
];
const ECHO: Duration = Duration::from_millis(150);
static NONE: Json = Json::Null;

/// One pane that can be woken.
#[derive(Clone, Default)]
struct Slot {
    pane: String,
    kind: String,
    pid: i64,
    cwd: String,
    /// The task it was launched for; a later handoff is in `Worker::current`.
    task: String,
    /// A head's workspace generation.
    generation: String,
    /// The expiry of a head's registration once that is near or past.
    expiry: Option<Json>,
}
#[derive(Clone, Default)]
struct Worker {
    id: String,
    slot: Slot,
    current: Option<String>,
    launch: Option<String>,
    /// When the handoff to `current` happened.
    changed: f64,
    checkout: Option<Json>,
    activity: &'static str,
    brief: String,
}
impl Worker {
    fn task(&self) -> &str {
        self.current.as_deref().unwrap_or(&self.slot.task)
    }
}
type Team = [Worker];
fn member<'a>(team: &'a Team, id: &str) -> Option<&'a Worker> {
    team.iter().find(|w| w.id == id)
}

/// The wakes typed for one recipient's unread mail.
#[derive(Default)]
struct Typed {
    count: i64,
    at: i64,
    first: i64,
    reason: String,
    flagged: bool,
    /// The sorted receipts it counts for; none is known from an old journal.
    ids: Option<Vec<String>>,
    draft: Option<TypedDraft>,
}
/// A line of ours that was typed but not seen in time to submit it. An old journal names no process or text.
#[derive(Clone)]
struct TypedDraft {
    pane: String,
    task: String,
    at: i64,
    ids: Vec<String>,
    pid: Option<i64>,
    hash: Option<String>,
}
/// Our own line left in a head's input: whose it is, the chat and its start, and when it was typed.
#[derive(Clone)]
struct Draft {
    owner: String,
    client: (String, u64),
    at: i64,
}
fn rotates(ids: &[String]) -> bool {
    ids.iter().any(|id| id.starts_with("rotation:"))
}
/// Pane, what is wrong there, and what makes this occurrence new.
type Alert = (String, String, String);

/// What the service asks of the machine around it; a test answers in its place.
trait Host {
    /// `-u`: without a UTF-8 locale tmux would print the glyphs these checks look for as "_".
    fn tmux(&self, socket: &str, args: &[&str]) -> Res<String> {
        let limit = Duration::from_secs(3);
        let at = if socket.starts_with('/') { "-S" } else { "-L" };
        output(&[&["tmux", "-u", at, socket], args].concat(), limit)
    }
    /// The workspace binding of a pane.
    fn binding(&self, socket: &str, pane: &str) -> Res<Json> {
        let ui = desk::human_tmux_context(Some(socket), Some(pane))?;
        ui.ok_or_else(|| "no workspace binding".into())
    }
    fn workspace(&self, action: &str, ui: &Json, arguments: Json) -> Res<Json> {
        desk::workspace_call(action, Some(ui), arguments)
    }
    fn chat(&self, pid: i64, cwd: &str) -> Res<Option<String>> {
        chat(&home(), pid, cwd)
    }
    fn client(&self, pid: i64, kind: &str) -> Res<Option<PathBuf>> {
        installed_client(pid, kind)
    }
    fn registry(&self, cwd: &str, issues: &mut Vec<String>) -> Res<Json> {
        let root = fleet::fleet_registry(&obj! { "head_worktree" => cwd })?;
        fleet::registry_state(&root, Path::new(cwd), Some(issues))
    }
    /// What every head's identity here starts with.
    fn base(&self) -> Res<String> {
        let data = config()?;
        let policy = need(&data, "mcp.tmux.workspace.head")?;
        let (_, vars) = argv::head_brief_args("", policy, &["context".into()])?;
        let base = vars.into_iter().find(|var| var.0 == "MIOS_HEAD_RELAY_ID");
        Ok(base.ok_or("no head relay identity")?.1)
    }
}
struct Machine;
impl Host for Machine {}

pub(super) struct Service {
    host: Box<dyn Host>,
    state: PathBuf,
    /// Where the clients keep their queue databases.
    queues: PathBuf,
    socket: String,
    idle_prompt: Vec<Regex>,
    busy: Vec<String>,
    caption: [Regex; 2],
    tool: Regex,
    poll: i64,
    head_every: i64,
    worker_every: i64,
    busy_every: i64,
    period: i64,
    evidence: i64,
    deliverable: i64,
    wake: Json,
    wake_text: String,
    report: String,
    retry: i64,
    attempts: i64,
    idle_exit: i64,
    seen: HashSet<String>,
    last: HashMap<String, i64>,
    drafts: HashMap<String, Draft>,
    /// The latest review sample, by head.
    reviews: HashMap<String, Json>,
    typed: HashMap<String, Typed>,
    layout: HashMap<String, String>,
}

fn sha(text: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(text))
}
fn flat(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ").to_lowercase()
}
fn shows(text: &str, marks: &[&str]) -> bool {
    marks.iter().any(|mark| text.contains(mark))
}
fn filled(text: &str) -> Vec<&str> {
    text.split(|c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'))
        .filter(|line| !line.trim().is_empty())
        .collect()
}
fn tail<T>(rows: &[T], count: usize) -> &[T] {
    &rows[rows.len().saturating_sub(count)..]
}
fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}
fn time_label(seconds: i64) -> String {
    if seconds % 60 == 0 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}
fn read(path: &Path) -> Res<Json> {
    Ok(strict_json(&fs::read_to_string(path)?)?)
}
fn agent<'a>(state: &'a Json, id: &str) -> &'a Json {
    state.get("agents").and_then(|a| a.get(id)).unwrap_or(&NONE)
}
fn flag(row: &Json, key: &str) -> bool {
    row.get(key).is_some_and(Json::truthy)
}
fn live(row: &Json) -> bool {
    !flag(row, "closed") && row.get("expires").and_then(Json::number) > Some(now())
}
fn created(message: &Json) -> i64 {
    message.int("created").unwrap_or_default()
}
/// Startup and attach notices are not work reports.
fn is_report(message: &Json) -> bool {
    let id = message.s("message_id");
    !id.starts_with("startup-") && !id.starts_with("attached-")
}
/// A registry number as text; some registries hold it as a string.
fn plain(number: &Json) -> String {
    let text = number.as_str().map(str::to_owned);
    text.unwrap_or_else(|| number.dumps(false, false))
}
fn is_name(text: &str) -> bool {
    matches(r"[A-Za-z0-9][A-Za-z0-9 .+/-]{1,17}", text)
}

/// The first words of a title, never anything that could be a credential.
fn label(title: &str) -> String {
    let title = title.lines().next().unwrap_or_default();
    if matches(
        r"(?is).*(?:password|secret|token|bearer|[A-Za-z0-9_-]{32,}).*",
        title,
    ) {
        return "Worker".into();
    }
    let (mut words, mut rest) = (Vec::new(), title);
    while let Some(at) = rest.find(|c: char| c.is_ascii_alphabetic()) {
        rest = &rest[at..];
        let size = rest
            .bytes()
            .take(16)
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        if size > 1 && words.len() < 3 {
            words.push(&rest[..size]);
        }
        rest = &rest[size..];
    }
    let label = cut(&words.join(" "), 22);
    if label.is_empty() {
        "Worker".into()
    } else {
        label
    }
}

/// A tmux capture as (all text, text that is not dimmed, whether it carried escapes).
/// `wake` keeps the line breaks of a dimmed run, so it cannot join two lines, and only drops CSI escapes.
fn decode(raw: &str, wake: bool) -> (String, String, bool) {
    let (mut full, mut typed) = (String::new(), String::new());
    let (mut dim, mut escaped, mut rest) = (false, false, raw);
    let mut push = |run: &str, dim: bool| {
        full.push_str(run);
        if !dim {
            typed.push_str(run);
        } else if wake {
            typed.extend(run.chars().filter(|c| *c == '\n'));
        }
    };
    while let Some(at) = rest.find('\x1b') {
        push(&rest[..at], dim);
        rest = &rest[at + 1..];
        let mut next = rest.chars();
        match next.next() {
            Some('[') => {
                let body = next.as_str();
                let end = body.find(|c: char| !(c.is_ascii_digit() || c == ';' || c == ':'));
                let end = end.unwrap_or(body.len());
                if body[end..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                    if body[end..].starts_with('m') {
                        dim = faint(&body[..end], dim, wake);
                    }
                    escaped = true;
                    rest = &body[end + 1..];
                    continue;
                }
            }
            Some(_) if !wake => {
                escaped = true;
                rest = next.as_str();
                continue;
            }
            _ => {}
        }
        push("\x1b", dim);
    }
    push(rest, dim);
    let plain = |text: String| text.replace('\u{a0}', " ");
    (plain(full), plain(typed), escaped)
}
fn faint(codes: &str, mut dim: bool, wake: bool) -> bool {
    let codes: Vec<&str> = codes.split([';', ':']).collect();
    let mut at = 0;
    while at < codes.len() {
        // An extended colour carries its own numbers; a 2 there is not "faint".
        if matches!(codes[at], "38" | "48") || wake && codes[at] == "58" {
            at += match codes.get(at + 1) {
                Some(&"5") => 3,
                Some(&"2") => 5,
                _ if wake => 1,
                _ => 5,
            };
            continue;
        }
        match codes[at] {
            "2" => dim = true,
            "" | "0" | "22" => dim = false,
            _ => {}
        }
        at += 1;
    }
    dim
}
/// An empty input line that shows one of the known hints.
fn is_hint(line: &str) -> bool {
    matches(
        r#"(?i)\s*[│|]?\s*[>❯›]\s*(?:Type your message|Try ["']|Type @|Ask anything|Ask |Message |Send a message|Enter a prompt|What would you like)[^│|]*[│|]?\s*"#,
        line,
    )
}

/// The one chat PID holds open in CWD.
fn chat(home: &Path, pid: i64, cwd: &str) -> Res<Option<String>> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    if fs::metadata(&proc)?.uid() != uid()
        || proc.join("cwd").canonicalize()? != Path::new(cwd).canonicalize()?
    {
        return Ok(None);
    }
    let sessions = home.join(".codex/sessions");
    let mut found: Option<String> = None;
    for link in fs::read_dir(proc.join("fd"))? {
        let Ok(path) = link?.path().canonicalize() else {
            continue;
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if !path.starts_with(&sessions)
            || !matches(
                r"rollout-.*-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\.jsonl",
                &name,
            )
        {
            continue;
        }
        let id = &name[name.len() - 42..name.len() - 6];
        let mut line = String::new();
        BufReader::new(File::open(&path)?).read_line(&mut line)?;
        let first = strict_json(&line)?;
        let meta = first.get("payload").ok_or("a chat has no payload")?;
        // The approval reviewer keeps a chat open in the same process and
        // directory. It cannot receive workspace messages.
        let guardian = obj! { "subagent" => obj! { "other" => "guardian" } };
        if meta.s("thread_source") == "guardian_review" && meta.get("source") == Some(&guardian) {
            continue;
        }
        if meta.s("id") == id && meta.s("cwd") == cwd {
            if found.as_deref().is_some_and(|held| held != id) {
                return Ok(None);
            }
            found = Some(id.into());
        }
    }
    Ok(found)
}

/// An interactive client proves itself by the MiOS tools it was seen to use, in this process and generation.
fn interactive_witness(r: &Json) -> bool {
    let int = |key: &str| r.int(key);
    let (Some(cli), Some(start)) = (int("cli_pid"), int("cli_start")) else {
        return false;
    };
    r.s("execution") == "interactive"
        && int("interactive_mcp_observed_ns") > Some(0)
        && r.s("interactive_mcp_evidence") == "context_receive_send_observed"
        && r.get("interactive_mcp_cli") == Some(&arr![cli, start, r.get("generation")])
}
fn activity(r: &Json) -> &'static str {
    let goal = r.s("native_goal");
    if flag(r, "paused") || goal == "paused" {
        return "parked";
    }
    let interactive = r.s("execution") == "interactive";
    let proved = match interactive {
        true => interactive_witness(r),
        false => flag(r, "mcp_verified"),
    };
    if !proved || flag(r, "blocker") {
        return "error";
    }
    if !interactive && r.s("headless_status") == "running" {
        return "running";
    }
    match goal {
        "blocked" | "goal_dispatch_deferred_blocked" | "usageLimited" | "budgetLimited" => {
            "blocked"
        }
        "complete" => "done",
        _ => "waiting",
    }
}
/// A size gap no even split makes: tmux distorted the grid between two resize hooks.
fn distorted(sizes: &[(i64, i64)]) -> bool {
    let uneven = |sides: Vec<i64>| {
        let (low, high) = (sides.iter().min(), sides.iter().max());
        low < Some(&2) || high > low.map(|low| low + 2).as_ref()
    };
    let (widths, heights) = sizes.iter().copied().unzip();
    sizes.len() > 1 && (uneven(widths) || uneven(heights))
}
/// The client that runs a head's registered server, and its folder.
fn runtime(entry: &Json) -> Option<(i64, String)> {
    let (cli, start) = process_identity(entry.int("runtime_pid")?).ok()?;
    let cwd = fs::read_link(format!("/proc/{cli}/cwd")).ok()?;
    let same = entry.int("runtime_start") == i64::try_from(start).ok();
    same.then(|| (cli, cwd.to_string_lossy().into_owned()))
}
fn verified_adapter(r: &Json, state: &Json, key: &str) -> bool {
    let row = agent(state, r.s("worker_id"));
    let headless = r.s("execution") == "headless"
        && r.is_true("mcp_verified")
        && r.has("cli_pid")
        && r.get("verified_reviewer_pid") == r.get("cli_pid");
    (headless || interactive_witness(r)) && row.s("parent_agent_id") == key && live(row)
}
fn bind(r: &Json, state: &Json, key: &str, slot: Slot) -> Worker {
    let (cli, task) = (r.get("cli_pid"), r.s("current_task_id"));
    let handoff = match r.s("execution") {
        "interactive" => interactive_witness(r),
        _ => r.get("handoff_capable_pid") == cli,
    };
    let launch = Some(r.s("launch_id").to_owned()).filter(|id| handoff && !id.is_empty());
    let moved = handoff && !task.is_empty() && task != slot.task && verified_adapter(r, state, key);
    let changed = r.get("handoff_at").and_then(Json::number);
    Worker {
        id: r.s("worker_id").into(),
        checkout: (launch.is_some() && r.get("auto_update_pid") == cli)
            .then(|| r.get("checkout_status").cloned())
            .flatten(),
        launch,
        current: moved.then(|| task.into()),
        changed: changed.filter(|_| moved).unwrap_or(0.0),
        activity: activity(r),
        brief: cut(r.s("task"), 22),
        slot,
    }
}
/// The head's identity in this workspace generation, as its own server registers it.
fn generation_head_id(base: &str, generation: &str) -> String {
    let tag: String = generation
        .to_lowercase()
        .chars()
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9'))
        .take(8)
        .collect();
    if tag.is_empty() {
        base.into()
    } else {
        format!("{base}-{tag}")
    }
}

/// (journal text, prompt text) of the native ownership check.
fn slot_summary(snapshot: &Json, pane: &str, team: &Team) -> (String, String) {
    if !snapshot.is_true("visible") || snapshot.s("headPane") != pane {
        return (NO_SLOTS.into(), NO_SLOTS.into());
    }
    let mut panes: Vec<&str> = snapshot
        .list("slots")
        .iter()
        .filter(|row| {
            member(team, row.s("workerId")).is_some_and(|w| {
                row.s("source") == "fleet"
                    && row.is_true("isAlive")
                    && row.s("paneId") == w.slot.pane
                    && row.s("taskId") == w.slot.task
                    && is_pane(&w.slot.pane)
            })
        })
        .map(|row| row.s("paneId"))
        .collect();
    panes.sort_by_key(|pane| pane[1..].parse::<u64>().unwrap_or(u64::MAX));
    panes.dedup();
    let count = format!("{}/{}", panes.len(), team.len());
    let more = if panes.len() > 64 { ",…" } else { "" };
    panes.truncate(64);
    (
        format!(
            "Fresh native ownership check for {pane}: {count} worker panes matched [{}{more}]. \
             Ownership alone does not show task progress.",
            panes.join(",")
        ),
        format!("Bound {count}."),
    )
}

fn pending<'a>(messages: &'a [Json], dest: &str, sources: &[&str]) -> Vec<&'a Json> {
    let held = |m: &&Json| {
        m.s("status") == "queued"
            && m.s("to") == dest
            && sources.contains(&m.s("from"))
            && !m.s("message_id").is_empty()
    };
    messages.iter().filter(held).collect()
}

/// The registry as the fleet module returns it, indexed by task ID.
struct Registry<'a> {
    eligible: &'a [Json],
    rows: &'a [(String, Json)],
    by_id: HashMap<&'a str, &'a Json>,
}
impl<'a> Registry<'a> {
    fn new(state: &'a Json) -> Res<Registry<'a>> {
        let Json::List(parts) = state else {
            return fail("malformed task registry");
        };
        let [Json::List(eligible), rows] = &parts[..] else {
            return fail("malformed task registry");
        };
        let rows = rows.rows();
        let by_id = rows.iter().map(|row| (row.0.as_str(), &row.1)).collect();
        Ok(Registry {
            eligible,
            rows,
            by_id,
        })
    }
    fn get(&self, id: &str) -> Option<&'a Json> {
        self.by_id.get(id).copied()
    }
    /// The open tasks nobody owns, in roadmap order.
    fn unowned(&self) -> impl Iterator<Item = &'a Json> + '_ {
        let open = self.eligible.iter().filter(|row| !flag(row, "owner"));
        open.filter_map(|row| self.get(row.s("id")).filter(|task| !flag(task, "owner")))
    }
}
/// (journal text, prompt text) from existing claims and evidence, never a saved pane roster.
fn task_progress(team: &Team, registry: &Registry) -> (String, String) {
    let (mut finished, mut awaiting) = (0, 0);
    for w in team {
        let Some(row) = registry.get(w.task()) else {
            continue;
        };
        let owner = row.s("owner");
        if owner != w.id && (w.current.is_some() || !owner.is_empty()) {
            continue;
        }
        if ["completed", "done"].contains(&row.s("status")) {
            if row.s("verification_evidence").trim().is_empty() {
                awaiting += 1;
            } else {
                finished += 1;
            }
        }
    }
    let available = registry.unowned().count();
    (
        format!(
            "Registry sample: {finished} attached tasks marked done with evidence, {awaiting} missing evidence, \
             {available} unowned candidates before scope checks."
        ),
        format!("Done {finished}, unverified {awaiting}, unowned {available}."),
    )
}
/// The live roster against registry ownership. Never infers a reassignment; holds no task prose.
fn claim_review(team: &Team, registry: &Registry) -> Json {
    let open: HashSet<&str> = registry.eligible.iter().map(|row| row.s("id")).collect();
    let mut found: Vec<(&Worker, bool, Vec<Json>)> = Vec::new();
    for (id, row) in registry.rows {
        let Some(w) = member(team, row.s("owner")).filter(|w| w.slot.task != *id) else {
            continue;
        };
        if ["completed", "done", "cancelled", "canceled"].contains(&row.s("status")) {
            continue;
        }
        let at = found.iter().position(|held| held.0.id == w.id);
        let at = at.unwrap_or_else(|| {
            found.push((w, false, Vec::new()));
            found.len() - 1
        });
        found[at].1 |= w.current.as_ref() == Some(id);
        found[at].2.push(obj! {
            "id" => id, "number" => row.get("number"), "status" => row.get("status"),
            "eligible" => open.contains(id.as_str()),
        });
    }
    Json::Dict(
        found
            .into_iter()
            .map(|(w, bound, claims)| {
                let mut entry =
                    obj! { "pane" => w.slot.pane, "launch" => w.slot.task, "claims" => claims };
                if bound {
                    entry.put("current", &w.current);
                }
                (w.id.clone(), entry)
            })
            .collect(),
    )
}
fn review_hint(review: &Json) -> String {
    let rows = review.rows();
    if rows.is_empty() {
        return String::new();
    }
    let bound = rows.iter().filter(|r| r.1.has("current")).count();
    let counts: Vec<usize> = rows.iter().map(|r| r.1.list("claims").len()).collect();
    format!(
        " {} additional claims across {} workers ({} with multiple). {bound} explicitly bound. \
         Check claim_review in workspace-delivery.jsonl before reassignment.",
        counts.iter().sum::<usize>(),
        rows.len(),
        counts.iter().filter(|n| **n > 1).count()
    )
}

fn prompt(head: bool, count: usize) -> String {
    if !head {
        return "MiOS Workspace. Read and acknowledge your pending head message via MiOS MCP. \
                Honor pauses. Use the bound task and worktree only. Send evidence or a precise blocker \
                to the head before yielding. Do not sleep to wait."
            .into();
    }
    let inbox = match count {
        0 => String::new(),
        _ => format!("Read and ack {count} reports as recipient. "),
    };
    format!(
        "MiOS head. {inbox}No new authority. Honor pauses. Refill cheapest ready roadmap work first. \
         Send /goal <current_task_id> <objective> via MCP. Verify native_goal and goal_task_id."
    )
}
fn compact_checks(checks: &[(String, String)]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for (_, item) in checks {
        let (pane, check) = item.split_once(' ').unwrap_or((item, ""));
        match groups.iter_mut().find(|group| group.0 == check) {
            Some(group) => group.1.push(pane),
            None => groups.push((check, vec![pane])),
        }
    }
    let ends = |end: &str| groups.iter().any(|group| group.0.ends_with(end));
    let mut out: Vec<String> = groups
        .iter()
        .map(|(check, panes)| match (&panes[..], *check) {
            ([pane], _) => format!("{pane} {check}"),
            (_, "refill-review") => format!("Review idle {}", panes.join(",")),
            _ => format!("{check} {}", panes.join(",")),
        })
        .collect();
    if ends("-receipt-pending") {
        out.push("Check oldest ID with recipient. Never replay or ack for peers".into());
    }
    if ends("-verify-delivery") {
        out.push("Verify tested output or blocker".into());
    }
    out.join(". ") + "."
}
/// (receipt tag when finished or reported work waits for a review, shortlist text). Only registry
/// numbers enter a prompt.
fn roadmap_hint(snapshot: &Json) -> (String, String) {
    let numbers: Vec<String> = snapshot
        .list("candidates")
        .iter()
        .filter_map(|task| task.int("number").filter(|n| *n > 0))
        .take(24)
        .map(|n| n.to_string())
        .collect();
    let hint = match numbers.len() {
        0 => String::new(),
        _ => format!(
            " Roadmap shortlist {}. Recheck --worker-next, review and release before --worker-refill and MCP /goal.",
            numbers.join(", ")
        ),
    };
    // An acknowledged report still needs its review, also when no task is ready.
    let reports: Vec<Json> = snapshot
        .list("waiting")
        .iter()
        .map(|row| {
            Json::List(
                ["worker_id", "from_task_id", "report_id"]
                    .map(|key| row.get(key).to_json())
                    .to_vec(),
            )
        })
        .collect();
    if reports.is_empty() && (numbers.is_empty() || snapshot.list("completed").is_empty()) {
        return (String::new(), hint);
    }
    let payload = arr![
        snapshot.get("head"),
        snapshot.get("completed"),
        reports,
        numbers
    ];
    (
        format!("rotation:{}", sha(payload.dumps(false, true))),
        hint,
    )
}
/// Names only acknowledged completions from this sample, in report order.
fn rotation_review(snapshot: &Json, team: &Team, ready: &[&str]) -> String {
    let complete = snapshot.list("completed");
    let panes: Vec<&str> = snapshot
        .list("waiting")
        .iter()
        .filter(|row| {
            let (id, launch) = (row.s("worker_id"), row.s("launch_id"));
            ready.contains(&id)
                && member(team, id).is_some_and(|w| {
                    w.slot.pane == row.s("pane")
                        && w.activity == "done"
                        && w.launch.as_deref() == Some(launch)
                })
                && row.is_true("acknowledged")
                && complete.contains(&arr![id, row.s("from_task_id"), launch])
                && ["current", "updated"].contains(&row.s("checkout"))
                && is_pane(row.s("pane"))
        })
        .map(|row| row.s("pane"))
        .take(8)
        .collect();
    if panes.is_empty() {
        return String::new();
    }
    format!(
        " Review {} now. Verify output and claims before release. Refill eligible slots alongside blocker work.",
        panes.join(",")
    )
}
/// Joins completion review and blockers without issuing a worker goal.
fn recovery_prompt(
    team: &Team,
    ready: &[&str],
    inbox: usize,
    checks: usize,
    rotation: &str,
) -> String {
    let mut blocked: Vec<&str> = team
        .iter()
        .filter(|w| w.activity == "blocked" && ready.contains(&w.id.as_str()))
        .map(|w| w.slot.pane.as_str())
        .collect();
    blocked.sort_unstable();
    let shown = blocked[..blocked.len().min(12)].join(",");
    let scope = match blocked.len() {
        0 => String::new(),
        1..=12 => format!(" Blocked {shown}."),
        n => format!(" Blocked {shown} +{}.", n - 12),
    };
    format!(
        "MiOS MCP: {inbox} mail, {checks} checks.{rotation}{scope} Run /usr/libexec/mios/mios-mcp-server --worker-recovery. \
         Review --worker-next --brief and claim blockers. Use confirmed mios_agent_plan refill for a reviewed report and owned successor. Verify native goal readback. \
         Only reply with new resolutions. Verify edits. Honor pauses and current scope."
    )
}

/// An empty head input, or one that holds exactly our wake (`draft`), with nothing pending around it.
fn wake_screen(screen: &str, draft: bool) -> bool {
    let lines: Vec<&str> = filled(screen).into_iter().map(str::trim).collect();
    // The queue editor shortcut is chrome, not another pending draft.
    let shown: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| *line != "shift+← edit last queued message")
        .collect();
    let text = shown.join(" ").to_lowercase();
    let (expected, hint) = if draft {
        (format!("› {REFILL_WAKE}"), "tab to queue message")
    } else {
        ("› Ask Codex to do anything".into(), "← for agents")
    };
    let Some(at) = lines.iter().rposition(|line| *line == expected) else {
        return false;
    };
    if at + 4 < lines.len() {
        return false;
    }
    let hinted = |line: &str| line.to_lowercase().starts_with(hint);
    let goal = |line: &str| line.to_lowercase().contains("pursuing goal");
    // The client may wrap the workspace title above its key hints. A turn without
    // a persistent goal counts only while it is visibly running.
    let footer = match lines[at + 1..] {
        [last] => goal(last),
        [title, last] => {
            title.contains(" · ")
                && (goal(last) || hinted(last) && text.contains("esc to interrupt"))
        }
        [title, _, last] => {
            hinted(last)
                && title.contains(" · ")
                && (goal(last) || text.contains("esc to interrupt"))
        }
        _ => false,
    };
    footer && !shows(&text, &NO_WAKE)
}
/// The head's input holds our line and nothing else, also while the client compacts its context.
fn exact_feeder(screen: &str) -> bool {
    let lines: Vec<&str> = filled(screen).into_iter().map(str::trim_start).collect();
    let typed: Vec<&&str> = tail(&lines, 4)
        .iter()
        .filter(|line| line.starts_with('›'))
        .collect();
    let bare = screen
        .replace("Compacting context", "")
        .replace("Making room to continue", "");
    matches!(typed[..], [line] if line.strip_prefix("› ") == Some(REFILL_WAKE))
        && wake_screen(&bare, true)
}
/// Tab would queue our line. Enter could steer the running turn instead.
fn queue_hint(screen: &str) -> bool {
    let last = filled(screen).last().map(|line| line.trim().to_lowercase());
    wake_screen(screen, true) && last.is_some_and(|line| line.starts_with("tab to queue message"))
}
/// The workspace's tmux namespace. An older projection has only the keybindings name; two that
/// differ are refused, so a wake never goes to another desktop.
fn workspace_socket(data: &Json) -> Res<&str> {
    static EMPTY: Json = Json::Dict(Vec::new());
    let table = |row: Option<&'_ Json>| -> bool { matches!(row, None | Some(Json::Dict(_))) };
    let (terminal, legacy) = (data.get("terminal"), data.get("keybindings"));
    let desktop = terminal.and_then(|row| row.get("desktop"));
    if ![terminal, legacy, desktop].into_iter().all(table) {
        return fail("invalid workspace socket settings");
    }
    let old = legacy.unwrap_or(&EMPTY).get("socket_name");
    let name = desktop.unwrap_or(&EMPTY).get("namespace").or(old);
    match name.and_then(Json::as_str) {
        Some(text) if matches("[A-Za-z0-9_-]+", text) && (old.is_none() || old == name) => Ok(text),
        _ => fail("invalid or conflicting workspace socket"),
    }
}
/// This client is the root-owned one MiOS installed.
fn installed_client(pid: i64, kind: &str) -> Res<Option<PathBuf>> {
    let exe = Path::new(&format!("/proc/{pid}/exe")).canonicalize()?;
    let ours = exe.file_name().is_some_and(|name| name == kind)
        && exe.metadata()?.uid() == 0
        && exe.starts_with(CLIENTS);
    Ok(ours.then_some(exe))
}

impl Service {
    /// The checks and the journal, for one pane of the tmux server at the path SOCKET.
    pub(super) fn at(data: &Json, socket: &str) -> Res<Service> {
        let mut service = Service::open(data)?;
        service.socket = socket.into();
        Ok(service)
    }
    fn open(data: &Json) -> Res<Service> {
        let state =
            env("XDG_STATE_HOME").map_or_else(|| home().join(".local/state"), PathBuf::from);
        Service::new(data, &state)
    }
    fn new(data: &Json, state_home: &Path) -> Res<Service> {
        let workspace = need(data, "mcp.tmux.workspace")?;
        let policy = need(workspace, "dispatch")?;
        let words = |table: &Json, key: &str| -> Res<Vec<String>> {
            let rows = table.list(key).iter();
            let rows: Option<Vec<String>> = rows
                .map(|row| Some(row.as_str().filter(|s| !s.is_empty())?.to_owned()))
                .collect();
            rows.filter(|rows| !rows.is_empty()).ok_or_else(|| {
                "invalid [mcp.tmux.workspace.feed].idle_prompt or dispatch.busy_markers".into()
            })
        };
        let regex = |pattern: &str| Regex::new(pattern).map_err(|error| error.to_string());
        let prompts = words(need(workspace, "feed")?, "idle_prompt")?;
        let busy = words(policy, "busy_markers")?;
        let positive = |key: &str| policy.int(key).filter(|v| *v > 0);
        let every = |key| positive(key).ok_or("invalid workspace dispatch intervals");
        let (evidence, deliverable) = (every("evidence_s")?, every("deliverable_s")?);
        if deliverable <= evidence {
            return fail("invalid workspace dispatch intervals");
        }
        let socket = workspace_socket(data)?;
        let relative = Path::new(need(data, "mcp.agents")?.s("state_directory"));
        let named = |part| matches!(part, Component::Normal(_));
        if !relative.components().any(named)
            || !relative
                .components()
                .all(|part| named(part) || part == Component::CurDir)
        {
            return fail("invalid workspace socket or relay directory");
        }
        let bad = "invalid [mcp.tmux.workspace.dispatch] wake policy";
        let (wake, text, report) = (
            need(policy, "wake")?,
            policy.s("wake_text"),
            policy.s("undeliverable_text"),
        );
        // Also refuses invisible characters, such as a direction override.
        let printable =
            |text: &str| !text.trim().is_empty() && matches(r"(?:[^\p{C}\p{Z}]| )+", text);
        let methods = wake.rows().iter().map(|row| row.1.as_str());
        if !matches!(wake, Json::Dict(_))
            || methods
                .into_iter()
                .any(|m| !matches!(m, Some("queue" | "type")))
            || !printable(text)
            || !printable(report)
            || text != text.trim()
            || report.matches("{panes}").count() != 1
        {
            return fail(bad);
        }
        Ok(Service {
            host: Box::new(Machine),
            state: state_home.join(relative),
            queues: env("CODEX_HOME").map_or_else(|| home().join(".codex"), PathBuf::from),
            socket: socket.into(),
            idle_prompt: prompts.iter().map(|p| regex(p)).collect::<Result<_, _>>()?,
            busy: busy.iter().map(|m| m.to_lowercase()).collect(),
            caption: [
                regex(r"^Recovery review of #[0-9]+ +")?,
                regex(r"^(?:[MPQF][0-9]+(?:-[0-9]+)?[ :]+|task_[0-9]+[: ]+)+")?,
            ],
            tool: regex(r#"Allow the mios-control MCP server to run tool "([a-z0-9_]{1,70})"\?"#)?,
            poll: every("poll_s")?,
            head_every: every("head_interval_s")?,
            worker_every: every("worker_interval_s")?,
            busy_every: every("busy_interval_s")?,
            period: every("health_interval_s")?,
            evidence,
            deliverable,
            wake: wake.clone(),
            wake_text: text.into(),
            report: report.into(),
            retry: positive("wake_retry_s").ok_or(bad)?,
            attempts: positive("wake_attempts").ok_or(bad)?,
            idle_exit: positive("idle_exit_s").ok_or(bad)?,
            seen: HashSet::new(),
            last: HashMap::new(),
            drafts: HashMap::new(),
            reviews: HashMap::new(),
            typed: HashMap::new(),
            layout: HashMap::new(),
        })
    }
    fn say(&self, text: &str) {
        let line = format!("{text}\n");
        let _ = std::io::stdout().write_all(line.as_bytes());
    }
    fn tm(&self, args: &[&str]) -> Res<String> {
        self.host.tmux(&self.socket, args)
    }
    /// The `|`-separated fields tmux prints for PANE.
    fn show(&self, pane: &str, format: &str) -> Res<Vec<String>> {
        let line = self.tm(&["display-message", "-pt", pane, format])?;
        Ok(line.trim().split('|').map(str::to_owned).collect())
    }
    fn set(&self, pane: &str, option: &str, value: &str) -> Res<()> {
        self.tm(&["set-option", "-p", "-t", pane, option, value])
            .map(drop)
    }
    fn since(&self, key: &str, now: i64) -> i64 {
        now - self.last.get(key).copied().unwrap_or(0)
    }
    fn journal(&self) -> PathBuf {
        self.state.join("workspace-delivery.jsonl")
    }
    pub(super) fn record(&self, event: Json) -> Res<()> {
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.journal())?;
        file.write_all((event.compact(false, true) + "\n").as_bytes())?;
        Ok(file.sync_all()?)
    }

    fn is_empty_prompt(&self, line: &str) -> bool {
        self.idle_prompt.iter().any(|p| p.is_match(line))
    }
    /// A turn is running or a question is open. In the last lines the input hint does not count as one.
    fn is_busy(&self, screen: &str) -> bool {
        let lines = filled(screen);
        let split = lines.len().saturating_sub(8);
        let check: Vec<String> = lines
            .iter()
            .enumerate()
            .map(|(at, line)| {
                let low = line.to_lowercase();
                if at >= split && is_hint(line) {
                    low.replace("what would you like", "")
                } else {
                    low
                }
            })
            .collect();
        let check = flat(&check.join(" "));
        shows(&check, &CLIENT_BUSY) || self.busy.iter().any(|mark| check.contains(mark))
    }
    /// Busy marks count in every cell; only the empty-prompt test ignores dimmed text. A capture
    /// without escapes cannot show dimming, so there the known hint wordings stand in.
    fn idle(&self, raw: &str) -> bool {
        let (full, typed, escaped) = decode(raw, false);
        !self.is_busy(&full)
            && (!escaped && tail(&filled(&full), 8).iter().any(|l| is_hint(l))
                || flat(&full).contains(QUEUE_PROMPT)
                || tail(&filled(&typed), 8)
                    .iter()
                    .any(|l| self.is_empty_prompt(l)))
    }
    /// Backpressure only: whether the client still holds queued items for this chat, or with
    /// `stale_before` whether its newest one is that old. Unknown formats keep time-based throttling.
    fn queue_busy(&self, thread: &str, stale_before: Option<i64>) -> bool {
        queued_in(&self.queues, thread, stale_before).unwrap_or(false)
    }
    /// Queue only. Never interrupts a running turn, submits a draft or resumes a stopped chat.
    fn can_notify(&self, raw: &str, head: bool, urgent: bool, elapsed: i64) -> bool {
        if self.idle(raw) {
            return true;
        }
        let text = flat(&decode(raw, false).0);
        head && (urgent || elapsed >= self.busy_every)
            && text.contains("esc to interrupt")
            && text.contains(QUEUE_PROMPT)
            && !shows(&text, &NO_QUEUE)
    }
    fn stalled(&self, raw: &str) -> bool {
        self.idle(raw) && flat(&decode(raw, false).0).contains("goal stalled (/goal resume)")
    }

    fn head_status(&self, screen: &str) -> &'static str {
        let text = flat(screen);
        if shows(&text, &HEAD_ASKING) {
            "blocked"
        } else if !self.idle(screen) && shows(&text, &HEAD_RUNNING) {
            "running"
        } else {
            "waiting"
        }
    }

    /// The subject of a task title, never arbitrary pane text or the worker prompt.
    fn task_caption(&self, title: &str, number: Option<&Json>) -> String {
        let title = self.caption[0].replace(title, "Review ");
        let label = label(&self.caption[1].replace(&title, ""));
        let words: Vec<&str> = label
            .split_whitespace()
            .filter(|word| !FILLER.contains(&&*word.to_lowercase()))
            .collect();
        let name = match (words.is_empty(), number.filter(|n| n.truthy())) {
            (false, _) => words.join(" "),
            (_, Some(number)) => format!("Task {}", plain(number)),
            _ => "Worker".into(),
        };
        cut(&name, 18).trim_end().into()
    }
    /// Keeps generated assignment captions in the pane, never in a chat's identity.
    fn sync_titles(
        &self,
        head: &str,
        key: &str,
        team: &Team,
        registry: &Registry,
        messages: &[Json],
    ) -> Res<()> {
        struct Shown<'a> {
            name: String,
            fixed: bool,
            launch: &'a str,
            binding: String,
            status: &'static str,
        }
        let mut panes: HashMap<&str, Shown> = HashMap::new();
        for w in team {
            let (task, Some(launch)) = (w.task(), w.launch.as_deref()) else {
                continue;
            };
            let numbered = |row: &&(String, Json)| {
                let number = row.1.get("number").filter(|n| n.truthy());
                number.is_some_and(|n| task.strip_prefix("task_") == Some(&plain(n)))
            };
            let row = registry.get(task);
            let row = row
                .or_else(|| Some(&registry.rows.iter().rev().find(numbered)?.1))
                .unwrap_or(&NONE);
            let ours = row.s("owner").is_empty() || row.s("owner") == w.id;
            let assigned = messages.iter().rev().find_map(|m| {
                let goal = m.s("message").strip_prefix("/goal ")?;
                let (id, text) = goal.split_once(' ')?;
                (m.s("from") == key && m.s("to") == w.id && id == task).then_some(text)
            });
            let first = if task == w.slot.task { &w.brief } else { "" };
            let named = assigned.unwrap_or(first).strip_prefix('[');
            let named = named.and_then(|text| Some(text.split_once(']')?.0));
            let named = named.filter(|name| is_name(name));
            panes.insert(
                &w.slot.pane,
                Shown {
                    name: named.map_or_else(
                        || {
                            let title = if ours { row.s("title") } else { "" };
                            self.task_caption(title, row.get("number"))
                        },
                        str::to_owned,
                    ),
                    fixed: named.is_some(),
                    launch,
                    binding: cut(&sha(format!("{launch}:{task}")), 20),
                    status: w.activity,
                },
            );
        }
        let format = "#{pane_id}|#{@mios-agent-role}|#{@mios-worker-launch-id}|#{@mios-workspace-task-tag}|#{@mios-workspace-short-name}|#{@mios-agent-state}|#{@mios-task-caption}|#{pane_title}";
        for line in self.tm(&["list-panes", "-a", "-F", format])?.lines() {
            let fields: Vec<&str> = line.splitn(8, '|').collect();
            let [pane, role, launch, old, short, prior, caption, current] = fields[..] else {
                continue;
            };
            if current.starts_with("[ ! ]") {
                continue;
            }
            let name = if pane == head {
                if role != "head" {
                    continue;
                }
                let screen = self.tm(&["capture-pane", "-pt", pane])?;
                let status = self.head_status(&screen);
                if prior != status {
                    self.set(pane, "@mios-agent-state", status)?;
                }
                HEAD_TITLE
            } else {
                let Some(shown) = panes.get(pane) else {
                    continue;
                };
                if role != "worker" || launch != shown.launch {
                    continue;
                }
                let own = caption.split_once(':');
                let own = own.filter(|(tag, name)| *tag == shown.binding && is_name(name));
                let name = match own {
                    Some((_, name)) if !shown.fixed => name,
                    _ => &shown.name,
                };
                if short != name {
                    self.set(pane, "@mios-workspace-short-name", name)?;
                }
                if prior != shown.status {
                    self.set(pane, "@mios-agent-state", shown.status)?;
                }
                name
            };
            if old != name {
                self.set(pane, "@mios-workspace-task-tag", name)?;
            }
            if current != name {
                self.tm(&["select-pane", "-t", pane, "-T", name])?;
            }
        }
        Ok(())
    }

    /// A dropped resize hook can leave workers parked or the grid distorted while the cached viewport
    /// matches again. Only the native layout engine decides what fits.
    fn retile(&mut self, ui: &Json, team: &Team) -> Res<()> {
        let (window, head) = (ui.s("window"), ui.s("pane"));
        let current = self.show(head, "#{window_width}x#{window_height}|#{@mios-workspace-viewport}|#{window_zoomed_flag}|#{@mios-workspace-view}|#{@mios-workspace-layout}")?;
        let [size, cached, zoom, view, layout] = &current[..] else {
            return fail("unexpected workspace view");
        };
        if zoom != "0"
            || !["", "auto"].contains(&view.as_str())
            || !["desktop", "portrait", "compact", "workers_expanded"].contains(&layout.as_str())
        {
            return Ok(());
        }
        let resize = || {
            let observer = obj! { "observer_command" => desk::WORKSPACE_OBSERVER_COMMAND };
            self.host.workspace("resize", ui, observer)
        };
        if size != cached {
            resize()?;
            self.layout.remove(window);
            return Ok(());
        }
        if !["desktop", "workers_expanded"].contains(&layout.as_str()) {
            self.layout.remove(window);
            return Ok(());
        }
        let format = "#{pane_id}|#{pane_width}|#{pane_height}|#{@mios-workspace-worker}";
        let owned: HashSet<&str> = team.iter().map(|w| w.slot.pane.as_str()).collect();
        let mut sizes = Vec::new();
        for line in self
            .tm(&["list-panes", "-t", window, "-F", format])?
            .lines()
        {
            let fields: Vec<&str> = line.split('|').collect();
            let [pane, width, height, parent] = fields[..] else {
                return fail("unexpected pane row");
            };
            if owned.contains(pane) && parent == head {
                let size = |text: &str| text.parse().map_err(|_| "unexpected pane size");
                sizes.push((size(width)?, size(height)?));
            }
        }
        if !distorted(&sizes) && sizes.len() == owned.len() {
            self.layout.remove(window);
            return Ok(());
        }
        let signature = format!("{current:?}{sizes:?}{}", owned.len());
        if self.layout.get(window) != Some(&signature) {
            resize()?;
            self.layout.insert(window.into(), signature);
        }
        Ok(())
    }

    /// Only for a worker whose workspace, generation and process tree are already verified.
    fn restore_role(&self, r: &Json, state: &Json, key: &str, dry: bool) -> Res<bool> {
        if !verified_adapter(r, state, key) {
            return Ok(false);
        }
        let (pane, launch) = (r.s("pane"), r.s("launch_id"));
        let format = "#{pane_dead}|#{pane_pid}|#{@mios-agent-role}|#{@mios-worker-launch-id}|#{@mios-mcp-owner}|#{@mios-workspace-worker}";
        let boot = r.int("bootstrap_pid").unwrap_or_default().to_string();
        if self.show(pane, format)? != ["0", &boot, "", launch, launch, r.s("head_pane")] {
            return Ok(false);
        }
        if !dry {
            self.set(pane, "@mios-agent-role", "worker")?;
        }
        Ok(true)
    }
    /// The worker that FIELDS and its launch receipt both prove, or None.
    fn worker(
        &self,
        fields: &[&str],
        state: &Json,
        key: &str,
        head: &str,
        (ui, ctx, dry): (&Json, &Json, bool),
    ) -> Res<Option<Worker>> {
        let [pane, role, kind, pid, dead, _, launch, parent, owner] = *fields else {
            return Ok(None);
        };
        if !["worker", ""].contains(&role)
            || dead != "0"
            || parent != head
            || launch != owner
            || !is_hex(launch)
        {
            return Ok(None);
        }
        let r = read(&self.state.join(format!("worker-launches/{launch}.json")))?;
        let number = |key: &str| r.int(key).ok_or("incomplete launch receipt");
        let (boot, cli) = (number("bootstrap_pid")?, number("cli_pid")?);
        let start = u64::try_from(number("bootstrap_start")?).ok();
        let expected = [
            ("state", "cli_started"),
            ("launch_id", launch),
            ("pane", pane),
            ("head_id", key),
            ("head_pane", head),
            ("generation", ctx.s("generation")),
            ("socket", ui.s("socket")),
            ("window", ui.s("window")),
        ];
        if flag(&r, "adopted")
            || expected.iter().any(|(key, value)| r.s(key) != *value)
            || boot.to_string() != pid
            || start != Some(process_identity(boot)?.1)
            || !descendant(cli, boot)
            || role.is_empty() && !self.restore_role(&r, state, key, dry)?
        {
            return Ok(None);
        }
        let text = |key: &str| r.get(key).and_then(Json::as_str).map(str::to_owned);
        let (Some(cwd), Some(task), Some(_)) =
            (text("worktree"), text("task_id"), text("worker_id"))
        else {
            return Ok(None);
        };
        // The stdio adapter reads its own mailbox: its visible output pane is never driven.
        let kind = if r.s("headless_status") == "waiting"
            && !flag(&r, "paused")
            && verified_adapter(&r, state, key)
        {
            "headless-waiting"
        } else if r.s("execution") == "headless" {
            "headless"
        } else if kind.is_empty() {
            r.s("agent")
        } else {
            kind
        };
        let slot = Slot {
            pane: pane.into(),
            kind: kind.into(),
            pid: cli,
            cwd,
            task,
            ..Slot::default()
        };
        Ok(Some(bind(&r, state, key, slot)))
    }
    /// The live head FIELDS names, with its verified workers.
    fn recipient(
        &mut self,
        fields: &[&str],
        panes: &[Vec<&str>],
        state: &Json,
        base: &str,
        dry: bool,
    ) -> Res<Option<(String, Vec<Worker>, Slot)>> {
        let [pane, "head", kind, pid, "0", marker, ..] = *fields else {
            return Ok(None);
        };
        if pane != marker {
            return Ok(None);
        }
        let socket = self.tm(&["display-message", "-pt", pane, "#{socket_path}"])?;
        let ui = self.host.binding(socket.trim(), pane)?;
        let ctx = self.host.workspace("launch-context", &ui, obj! {})?;
        if !flag(&ctx, "managed") || ctx.s("head") != pane || ctx.s("window") != ui.s("window") {
            return Ok(None);
        }
        let key = generation_head_id(base, ctx.s("generation"));
        let entry = agent(state, &key);
        let until = entry
            .get("expires")
            .and_then(Json::number)
            .filter(|at| *at > 0.0);
        let (Some(until), false) = (until, flag(entry, "closed")) else {
            return Ok(None);
        };
        let shell = pid.parse().map_err(|_| "unexpected pane process")?;
        // A head whose process is gone must not hide the others.
        let Some((cli, cwd)) =
            runtime(entry).filter(|_| descendant(entry.int("runtime_pid").unwrap_or(0), shell))
        else {
            return Ok(None);
        };
        // Early enough for the bounded retries before the registration ends.
        let margin = self
            .period
            .max(self.head_every + self.attempts * self.retry) as f64;
        let head = Slot {
            pane: pane.into(),
            kind: kind.into(),
            pid: cli,
            cwd,
            task: "head".into(),
            generation: ctx.s("generation").into(),
            expiry: entry
                .get("expires")
                .filter(|_| until <= now() + margin)
                .cloned(),
        };
        if until <= now() {
            // Only its own renewal is left to ask for: no roster, no mail, no work.
            return Ok(Some((key, Vec::new(), head)));
        }
        let header = "@mios-pane-header-agent-nerd";
        if !dry
            && self
                .tm(&["show-options", "-pqv", "-t", pane, header])?
                .trim()
                .is_empty()
        {
            let format = self.tm(&["show-options", "-gqv", header])?;
            let format = format.trim();
            let upto = format.find("#{E:@mios-tiled-state-nerd}");
            let start = format.find("#{?#{&&:").filter(|at| *at > 0);
            let end = upto.and_then(|at| format[..at].rfind(" #[fg="));
            if let (Some(start), Some(end)) = (start, end.filter(|end| Some(*end) > start)) {
                let own = format!("{}{HEAD_TITLE}{}", &format[..start], &format[end..]);
                self.set(pane, header, &own)?;
            }
        }
        let mut team: Vec<Worker> = Vec::new();
        for fields in panes {
            // A receipt that cannot be read or proved is not a worker.
            if let Ok(Some(w)) = self.worker(fields, state, &key, pane, (&ui, &ctx, dry)) {
                match team.iter_mut().find(|held| held.id == w.id) {
                    Some(held) => *held = w,
                    None => team.push(w),
                }
            }
        }
        if !team.is_empty() && !dry && self.retile(&ui, &team).is_err() {
            self.say(&format!("workspace resize deferred {pane}"));
        }
        Ok(Some((key, team, head)))
    }

    /// Asks the installation itself, even when a long-lived head client is stale.
    fn inventory(&self, pane: &str, team: &Team) -> (String, String) {
        let ask = || -> Res<Json> {
            let socket = self.tm(&["display-message", "-pt", pane, "#{socket_path}"])?;
            let ui = self.host.binding(socket.trim(), pane)?;
            let sessions = Sessions::new(need(&*config()?, "mcp.tmux")?.clone())?;
            let _ = sessions.default.desktop.set(Desktop {
                ui,
                owner_id: String::new(),
                config: Json::Null,
                env: Vec::new(),
                slots: Default::default(),
            });
            sessions.workspace_slots(&obj! {}, false)
        };
        match ask() {
            Ok(snapshot) => slot_summary(&snapshot, pane, team),
            Err(error) => {
                self.say(&format!("native inventory deferred {}", kind_of(&error)));
                (NO_SLOTS.into(), NO_SLOTS.into())
            }
        }
    }
    /// Only numeric summaries enter the head chat; service output is never quoted.
    fn health(&self) -> Res<String> {
        let sample = read(Path::new("/var/lib/mios/daemon/state.json")).ok();
        let sample = sample.and_then(|snap| {
            let age = (now() - snap.get("ts")?.number()?).max(0.0) as i64;
            let nudges = match snap.get("nudges") {
                Some(row @ Json::Dict(_)) => row.get("count").map_or(Some(0.0), Json::number)?,
                Some(_) => return None,
                None => 0.0,
            };
            Some((nudges as i64, age))
        });
        let (nudges, age) = sample.unwrap_or((-1, -1));
        let count = |filter: &[&str]| -> Res<i64> {
            let mut cmd = Command::new("journalctl");
            cmd.args(["--since", &format!("{} seconds ago", self.period)])
                .args(["-n", "3000", "-o", "json", "--output-fields=PRIORITY"])
                .arg("--no-pager")
                .args(filter);
            let done = capture(cmd, None, Duration::from_secs(10))?;
            Ok(match done.code {
                0 => done
                    .stdout
                    .split(|b| *b == b'\n')
                    .filter(|l| !l.is_empty())
                    .count() as i64,
                _ => -1,
            })
        };
        Ok(format!(
            "{} journal errors={} daemon warnings+={} nudges={nudges} age={age}s (cap 3000, -1 unknown).",
            time_label(self.period),
            count(&["-p", "err"])?,
            count(&["-u", "mios-daemon.service", "-p", "warning"])?
        ))
    }

    /// What waits for the head in this pane. Everything is checked again before a key is sent, and
    /// only a routine prompt of the MiOS server is ever answered.
    fn blocker(&self, slot: &Slot, dry: bool) -> Res<Option<Alert>> {
        let Slot {
            pane, kind, pid, ..
        } = slot;
        let look = || -> Res<(String, String)> {
            let format = "#{pane_title}|#{pane_dead}|#{pane_in_mode}|#{pane_pid}";
            let witness = self.tm(&["display-message", "-pt", pane, format])?;
            Ok((
                witness.trim().into(),
                self.tm(&["capture-pane", "-pt", pane])?,
            ))
        };
        let seen = look()?;
        let (witness, screen) = &seen;
        let mut fields = witness.rsplitn(4, '|');
        let (Some(parent), Some("0"), Some("0"), Some(title)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Ok(None);
        };
        let queued = kind == "codex";
        let text = flat(screen);
        let action = title.starts_with("[ ! ] Action Required") || !queued && shows(&text, &ASKING);
        if !action && !self.stalled(screen) {
            return Ok(None);
        }
        let parent = parent.parse().map_err(|_| "unexpected pane process")?;
        let owned = descendant(*pid, parent)
            && if queued {
                self.host.chat(*pid, &slot.cwd)?.is_some()
            } else {
                Path::new(&format!("/proc/{pid}/cwd")).canonicalize()?
                    == Path::new(&slot.cwd).canonicalize()?
            };
        if !owned {
            return Ok(None);
        }
        let alert = |check: &str, stamp: String| Ok(Some((pane.clone(), check.into(), stamp)));
        if !action {
            return alert("goal-stalled", slot.task.clone());
        }
        let routine = queued.then(|| ledger::routine_prompt(title, screen));
        let Some(tool) = routine.flatten() else {
            let named = self.tool.captures(screen).and_then(|found| found.get(1));
            return alert(named.map_or("review", |name| name.as_str()), sha(screen));
        };
        if dry {
            self.say(&format!("eligible check {pane} {tool}"));
        } else if look()? == seen && descendant(*pid, parent) {
            self.tm(&["send-keys", "-t", pane, "Enter"])?;
            self.record(obj! {
                "at" => now() as i64, "pane" => pane, "task" => slot.task,
                "status" => "routine-tool", "tool" => tool,
            })?;
        }
        Ok(None)
    }
    /// Uses relay time, not pane repaint time. An acknowledgement alone is not a work report.
    fn deadlines(&self, messages: &[Json], key: &str, team: &Team, now: i64) -> Vec<Alert> {
        let mut latest: Vec<(&Worker, i64)> = Vec::new();
        let (mut queued, mut replied) = (BTreeMap::new(), BTreeMap::new());
        for m in messages {
            let (from, to, at) = (m.s("from"), m.s("to"), created(m));
            if let Some(w) = member(team, to).filter(|_| from == key) {
                if m.s("status") == "queued" {
                    let oldest = queued.entry(to).or_insert(at);
                    *oldest = at.min(*oldest);
                }
                match latest.iter_mut().find(|held| held.0.id == to) {
                    Some(held) => held.1 = held.1.max(at),
                    None => latest.push((w, at.max(0))),
                }
            } else if to == key && member(team, from).is_some() && is_report(m) {
                let newest = replied.entry(from).or_insert(0);
                *newest = at.max(*newest);
            }
        }
        let stage = |age| {
            time_label(if age >= self.deliverable {
                self.deliverable
            } else {
                self.evidence
            })
        };
        let mut found = Vec::new();
        for (w, at) in latest {
            let (id, age) = (w.id.as_str(), now - at);
            let mut add = |check: String, stamp: i64| {
                found.push((w.slot.pane.clone(), check, format!("{id}-{stamp}")));
            };
            // A later correction must not mask an older unread delivery.
            let unread = queued.get(id);
            if let Some(oldest) = unread.filter(|oldest| now - **oldest >= self.evidence) {
                add(stage(now - oldest) + "-receipt-pending", *oldest);
            }
            if replied.get(id).is_some_and(|reply| *reply >= at) {
                if w.slot.kind == "headless-waiting" && unread.is_none() {
                    add("refill-review".into(), at);
                }
                // A report cannot prove a tested deliverable; ask once per assignment.
                if age >= self.deliverable && !w.slot.kind.is_empty() {
                    add(time_label(self.deliverable) + "-verify-delivery", at);
                }
            } else if age >= self.evidence {
                add(stage(age) + "-no-report", at);
            }
        }
        found
    }

    /// Private decision inputs. Never infers acceptance or pairs a worker with a task.
    fn review_snapshot(
        &self,
        key: &str,
        team: &Team,
        state: &Json,
        registry: &Registry,
        now: i64,
    ) -> Json {
        let messages = state.list("messages");
        let (mut waiting, mut completed) = (Vec::new(), Vec::new());
        for w in team {
            let id = w.id.as_str();
            let to_worker = || messages.iter().filter(|m| m.s("to") == id);
            let task = registry.get(w.task()).unwrap_or(&NONE);
            let Some(launch) = &w.launch else { continue };
            if w.slot.kind != "headless-waiting" && self.wake.s(&w.slot.kind) != "type"
                || to_worker().any(|m| m.s("status") == "queued")
                || flag(agent(state, id), "paused")
                || flag(agent(state, key), "paused")
                || ["paused", "suspended"].contains(&task.s("status"))
                || w.activity == "parked"
            {
                continue;
            }
            let sent = to_worker().filter(|m| m.s("from") == key).map(created);
            let sent = sent.max().unwrap_or(0);
            let reports = messages
                .iter()
                .filter(|m| m.s("from") == id && m.s("to") == key && is_report(m));
            let report = reports.clone().max_by_key(|m| created(m));
            if w.activity == "done"
                || task.s("status") == "completed"
                    && report.is_some_and(|m| m.s("status") == "received")
            {
                completed.push([id, w.task(), launch]);
            }
            // The first unanswered report keeps its place: new evidence must not send
            // a waiting worker to the back of the line.
            let open = |m: &&Json| created(m) >= sent && created(m) as f64 > w.changed;
            let first = reports.filter(open).map(created).min();
            let (Some(first), Some(report)) = (first, report) else {
                continue;
            };
            let row = obj! {
                "pane" => w.slot.pane, "worker_id" => id, "launch_id" => launch,
                "from_task_id" => w.task(), "report_id" => report.get("message_id"),
                "acknowledged" => report.s("status") == "received",
                "waiting_since" => first, "checkout" => w.checkout,
            };
            waiting.push((first, id, row));
        }
        waiting.sort_by_key(|item| (item.0, item.1));
        completed.sort_unstable();
        let open = registry.unowned().filter(|t| t.s("status") == "pending");
        let candidates = open.take(waiting.len().max(completed.len())).map(|task| {
            let keys = ["id", "number", "priority", "size", "workstream"];
            Json::Dict(
                keys.map(|key| (key.into(), task.get(key).to_json()))
                    .to_vec(),
            )
        });
        let checks = self.deadlines(state.list("messages"), key, team, now);
        let checks: Vec<[String; 2]> = checks.into_iter().map(|row| [row.0, row.1]).collect();
        obj! {
            "head" => key, "sampled" => now, "expires" => now + self.period,
            "waiting" => waiting.into_iter().map(|item| item.2).collect::<Vec<_>>(),
            "completed" => completed, "checks" => checks, "claims" => claim_review(team, registry),
            "candidates" => candidates.collect::<Vec<_>>(),
        }
    }
    /// The current sample; it is taken again once per head interval, during compaction and
    /// backpressure too. Queues nothing and prompts nobody.
    fn refresh_review(
        &mut self,
        key: &str,
        team: &Team,
        head: &Slot,
        state: &Json,
        now: i64,
    ) -> Option<Json> {
        let tag = format!("sample:{key}");
        if team.is_empty() {
            return None;
        }
        let held = self.reviews.get(key);
        if self
            .last
            .get(&tag)
            .is_some_and(|at| now - at < self.head_every)
        {
            return held.filter(|row| row.int("expires") > Some(now)).cloned();
        }
        self.last.insert(tag, now);
        let refresh = || -> Res<Json> {
            let mut issues = Vec::new();
            let rows = self.host.registry(&head.cwd, &mut issues)?;
            let registry = Registry::new(&rows)?;
            let mut snapshot = self.review_snapshot(key, team, state, &registry, now);
            if !issues.is_empty() {
                let text = issues.join(" ");
                snapshot.put("claim_blockers", issues);
                snapshot.put("registry", format!("{}/tasks.jsonl", head.cwd));
                if held.and_then(|row| row.get("claim_blockers")) != snapshot.get("claim_blockers")
                {
                    self.say(&format!("workspace refill claims held {key} {text}"));
                }
            }
            let _ = self.sync_titles(&head.pane, key, team, &registry, state.list("messages"));
            let mut out = tempfile::NamedTempFile::new_in(&self.state)?;
            out.write_all(snapshot.compact(false, true).as_bytes())?;
            out.persist(self.state.join(format!("refill-{}.json", sha(key))))
                .map_err(|error| error.error)?;
            Ok(snapshot)
        };
        match refresh() {
            Ok(snapshot) => {
                self.reviews.insert(key.into(), snapshot.clone());
                Some(snapshot)
            }
            Err(error) => {
                self.reviews.remove(key);
                let code = match &error {
                    Fail::Blocked(code) => code,
                    other => kind_of(other),
                };
                self.say(&format!("workspace refill sample unavailable {key} {code}"));
                None
            }
        }
    }

    /// The waiting workers nobody contacted lately. Backpressure belongs to the recipient, never the
    /// entire workspace.
    fn wake_candidates<'a>(
        &self,
        key: &str,
        team: &'a Team,
        state: &Json,
        now: i64,
    ) -> Vec<&'a str> {
        let waiting = team.iter().filter(|w| {
            w.slot.kind == "headless-waiting"
                && w.launch.is_some()
                && !flag(agent(state, &w.id), "paused")
                && !state.list("messages").iter().any(|m| {
                    m.s("to") == w.id
                        && (m.s("status") == "queued"
                            || m.s("from") == key && now - created(m) < self.busy_every)
                })
        });
        waiting.map(|w| w.id.as_str()).collect()
    }
    /// This is still the pane, client and registration that HEAD was read from.
    /// `shown`: its workspace must also be on a screen.
    fn head_witness(&self, key: &str, head: &Slot, state: &Json, shown: bool) -> Res<bool> {
        let entry = agent(state, key);
        if flag(entry, "closed")
            || flag(entry, "paused")
            || agent(&read(&self.state.join("state.json"))?, key) != entry
        {
            return Ok(false);
        }
        let pane = head.pane.as_str();
        let socket = self.show(pane, "#{socket_path}")?.concat();
        let ui = self.host.binding(&socket, pane)?;
        let ctx = self.host.workspace("launch-context", &ui, obj! {})?;
        if !flag(&ctx, "managed")
            || ctx.s("head") != pane
            || ctx.s("window") != ui.s("window")
            || ctx.s("generation") != head.generation
            || shown && !flag(&ctx, "visible")
            || generation_head_id(&self.host.base()?, ctx.s("generation")) != key
            || runtime(entry) != Some((head.pid, head.cwd.clone()))
        {
            return Ok(false);
        }
        let format =
            "#{pane_dead}|#{pane_in_mode}|#{@mios-agent-role}|#{@mios-agent-kind}|#{pane_pid}";
        let mut fields = self.show(pane, format)?;
        let shell = fields.pop().and_then(|pid| pid.parse().ok());
        Ok(fields == ["0", "0", "head", &head.kind]
            && shell.is_some_and(|shell| descendant(entry.int("runtime_pid").unwrap_or(0), shell)))
    }
    /// Asks the head's own client to renew its registration. A sent line proves nothing: it is sent
    /// again, a bounded number of times, only while the old expiry stands.
    fn wake_renewal(
        &mut self,
        key: &str,
        head: &Slot,
        state: &Json,
        now: i64,
        dry: bool,
    ) -> Res<()> {
        let pane = head.pane.as_str();
        if dry {
            self.say(&format!("would renew owned head {pane}"));
            return Ok(());
        }
        let tag = format!(
            "lease-renew:{}",
            sha(arr![key, head.expiry].dumps(false, true))
        );
        if !self.head_witness(key, head, state, false)? {
            return Ok(());
        }
        let method = self.wake.s(&head.kind);
        if method == "type" {
            return self
                .deliver_typed(key, head, pane, &[tag], LEASE_WAKE, (now, false))
                .map(drop);
        }
        let tries = (0..self.attempts).map(|n| format!("{tag}:{n}"));
        let Some(attempt) = tries.into_iter().find(|id| !self.seen.contains(id)) else {
            return Ok(());
        };
        if method != "queue" || self.since(key, now) < self.head_every.max(self.retry) {
            return Ok(());
        }
        let Some(thread) = self.host.chat(head.pid, &head.cwd)? else {
            return Ok(());
        };
        let free = |this: &Service| -> Res<bool> {
            Ok(this.idle(&this.tm(&["capture-pane", "-ept", pane])?)
                && !this.queue_busy(&thread, None))
        };
        if !self.wake_owner(pane, pane, true)?.0.is_empty() || !free(self)? {
            return Ok(());
        }
        let Some(exe) = self.host.client(head.pid, &head.kind)? else {
            return Ok(());
        };
        if !self.head_witness(key, head, state, false)?
            || self.host.chat(head.pid, &head.cwd)?.as_ref() != Some(&thread)
            || !free(self)?
        {
            return Ok(());
        }
        let event = obj! {
            "at" => now, "recipient" => key, "task" => head.task, "pane" => pane, "receipts" => arr![attempt],
            "health" => false, "template" => RENEWAL, "method" => "queue",
        };
        self.last.insert(key.into(), now);
        // Taken before the client answers: a timeout is no leave to repeat it.
        self.seen.insert(attempt);
        self.send(exe, &thread, LEASE_WAKE, head, event).map(drop)
    }
    /// Hands MESSAGE to the client's queue, with a journal row before and after.
    fn send(
        &self,
        exe: PathBuf,
        thread: &str,
        message: &str,
        slot: &Slot,
        event: Json,
    ) -> Res<bool> {
        self.record(event.clone().with(&obj! { "status" => "attempt" }))?;
        let mut cmd = Command::new(exe);
        cmd.args(["queue", "--thread", thread, "--message", message])
            .current_dir(&slot.cwd);
        let sent = capture(cmd, None, Duration::from_secs(10))?.code == 0;
        let status = if sent { "queued" } else { "failed" };
        self.record(event.with(&obj! { "status" => status }))?;
        Ok(sent)
    }
    /// A client can leave a queued notice unread for an entire turn; then the wake is typed. Only a
    /// line this process typed is ever submitted, never one found after a restart.
    fn wake_stalled(&mut self, key: &str, team: &Team, head: &Slot, state: &Json, now: i64) {
        let (entry, tag) = (agent(state, key), format!("wake:{key}"));
        if head.kind != "codex" || flag(entry, "closed") {
            self.drafts.remove(key);
            return;
        }
        if head.generation.is_empty() {
            return;
        }
        let Slot {
            pane,
            pid,
            cwd,
            generation,
            ..
        } = head;
        let runtime = ["runtime_pid", "runtime_start"]
            .map(|key| entry.get(key).to_json())
            .to_vec();
        let owner = arr![generation, pane, pid, cwd, runtime].dumps(false, true);
        let draft = self.drafts.get(key).cloned();
        match &draft {
            Some(held)
                if held.owner != owner
                    || Some(&held.at) != self.last.get(&tag)
                    || now < held.at =>
            {
                self.drafts.remove(key);
                return;
            }
            None if self.since(&tag, now) < self.busy_every => return,
            _ => {}
        }
        let waiting = self.wake_candidates(key, team, state, now);
        if flag(entry, "paused") || waiting.is_empty() && draft.is_none() {
            return;
        }
        if self
            .type_refill((key, team, head), state, now, &waiting, draft, owner)
            .is_err()
        {
            self.say(&format!("workspace wake deferred {pane}"));
        }
    }
    fn type_refill(
        &mut self,
        (key, team, head): (&str, &Team, &Slot),
        state: &Json,
        now: i64,
        waiting: &[&str],
        draft: Option<Draft>,
        owner: String,
    ) -> Res<()> {
        let Slot { pane, pid, cwd, .. } = head;
        let Some(thread) = self.host.chat(*pid, cwd)? else {
            return Ok(());
        };
        let client = (thread, process_identity(*pid)?.1);
        if draft.as_ref().is_some_and(|held| held.client != client)
            || self.host.client(*pid, "codex")?.is_none()
        {
            self.drafts.remove(key);
            return Ok(());
        }
        let witnessed = |this: &mut Service| -> Res<bool> {
            if waiting.is_empty()
                || !live(agent(state, key))
                || !this.queue_busy(&client.0, Some(now - this.busy_every))
                || !this.head_witness(key, head, state, true)?
            {
                return Ok(false);
            }
            let format = "#{pane_id}|#{pane_dead}|#{pane_in_mode}|#{@mios-agent-role}|#{@mios-workspace-head}|#{pane_pid}|#{pane_width}";
            let fields = this.show(pane, format)?;
            if this.host.chat(*pid, cwd)?.as_ref() != Some(&client.0)
                || process_identity(*pid)?.1 != client.1
            {
                this.drafts.remove(key);
                return Ok(false);
            }
            let number = |at: usize| fields[at].parse::<i64>().map_err(|_| "unexpected pane row");
            Ok(fields.len() == 7
                && fields[..5] == [pane, "0", "0", "head", pane]
                && number(6)? > REFILL_WAKE.len() as i64 + 4
                && descendant(*pid, number(5)?)
                && this
                    .wake_candidates(key, team, &read(&this.state.join("state.json"))?, now)
                    .iter()
                    .any(|id| waiting.contains(id)))
        };
        let look = |this: &Service| this.tm(&["capture-pane", "-pt", pane]);
        let event = |status: &str| {
            obj! {
                "at" => now, "recipient" => key, "pane" => pane, "template" => "stall-review",
                "workers" => waiting.len(), "receipts" => arr![], "health" => false, "status" => status,
            }
        };
        let fresh = draft.is_none();
        if fresh {
            if !witnessed(self)? || !wake_screen(&look(self)?, false) {
                return Ok(());
            }
            self.record(event("wake-attempt"))?;
            self.last.insert(format!("wake:{key}"), now);
            if !wake_screen(&look(self)?, false) {
                return Ok(());
            }
            self.tm(&["send-keys", "-t", pane, "-l", REFILL_WAKE])?;
            let held = Draft {
                owner,
                client: client.clone(),
                at: now,
            };
            self.drafts.insert(key.into(), held);
        }
        let typed_at = draft.map_or(now, |held| held.at);
        for _ in 0..if fresh { 8 } else { 1 } {
            if fresh {
                sleep(ECHO);
            }
            let screen = look(self)?;
            if fresh && wake_screen(&screen, false) {
                continue;
            }
            if !exact_feeder(&screen) {
                self.drafts.remove(key);
                return Ok(());
            }
            // No retry extends this: neither a pause, a redraw nor missing workers.
            if now - typed_at >= self.evidence {
                self.drafts.remove(key);
                return self.record(event("feeder-draft-blocked"));
            }
            if !queue_hint(&screen) || !witnessed(self)? {
                return Ok(());
            }
            let last = look(self)?;
            if !exact_feeder(&last) {
                self.drafts.remove(key);
                return Ok(());
            }
            if !queue_hint(&last) {
                return Ok(());
            }
            // Forgotten first: a key that failed may still have arrived, and is never sent twice.
            self.drafts.remove(key);
            self.tm(&["send-keys", "-t", pane, "Tab"])?;
            return self.record(event("wake-submitted"));
        }
        Ok(())
    }

    /// Why this pane may not be typed into ("" = it is this head's own live pane), and its width.
    fn wake_owner(&self, pane: &str, head: &str, is_head: bool) -> Res<(&'static str, usize)> {
        let format = "#{pane_id}|#{pane_dead}|#{pane_in_mode}|#{@mios-agent-role}|#{@mios-workspace-head}|#{@mios-workspace-worker}|#{pane_width}";
        let fields = self.show(pane, format)?;
        let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
        let [id, "0", mode, role, marker, parent, width] = fields[..] else {
            return Ok(("not-owned", 0));
        };
        let owned = if is_head {
            (role, marker) == ("head", pane)
        } else {
            (role, parent) == ("worker", head)
        };
        match width.parse() {
            Ok(width) if owned && id == pane => Ok((if mode == "0" { "" } else { "mode" }, width)),
            _ => Ok(("not-owned", 0)),
        }
    }
    /// The pane as (all text, typed text): a client's dimmed suggestion is on screen but was not typed.
    fn wake_capture(&self, pane: &str) -> Res<(String, String)> {
        let raw = self.idle_frame(pane, self.tm(&["capture-pane", "-ept", pane])?)?;
        let (full, typed, _) = decode(&raw, true);
        Ok((full, typed))
    }
    /// One client colours its placeholder instead of dimming it. It is taken out only in that
    /// client's exact frame, with the cursor on the empty input.
    fn idle_frame(&self, pane: &str, frame: String) -> Res<String> {
        const PROMPT: &str = "\x1b[94m>\x1b[39m \x1b[90m";
        const HINT: &str = "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
        if !frame.contains(PROMPT) {
            return Ok(frame);
        }
        let format = "#{@mios-agent-kind}|#{cursor_x}|#{cursor_flag}|#{cursor_y}|#{pane_width}|#{pane_height}";
        let fields = self.show(pane, format)?;
        let sizes: Vec<usize> = fields
            .iter()
            .skip(3)
            .filter_map(|n| n.parse().ok())
            .collect();
        let (true, &[y, width, height]) = (
            fields.starts_with(&["agy", "2", "1"].map(String::from)),
            &sizes[..],
        ) else {
            return Ok(frame);
        };
        // A narrow pane shows the hint cut short: the prompt and one last cell stay free.
        let shortest = "Auto mode: edits & safe commands".len() + 6;
        let hint = match width {
            w if w >= shortest && w < HINT.len() + 3 => format!("{}...", &HINT[..w - 6]),
            _ => HINT.into(),
        };
        let mut lines: Vec<&str> = frame.split('\n').collect();
        let plain = |at: usize| decode(lines[at], false).0;
        let rule = "─".repeat(width);
        let empty = y >= 1
            && y + 3 == height
            && y + 2 < lines.len()
            && lines[y] == format!("{PROMPT}{hint}\x1b[39m")
            && plain(y - 1) == rule
            && plain(y + 1) == rule
            && plain(y + 2).starts_with("? for shortcuts");
        if empty {
            lines[y] = "> ";
        }
        Ok(lines.join("\n"))
    }
    /// Why nothing may be typed: a running turn or open question, or no single empty input line.
    fn wake_blocker(&self, (screen, typed): &(String, String)) -> &'static str {
        if self.is_busy(screen) || shows(&flat(screen), &SURVEY) {
            return "busy";
        }
        let empty = |line: &&&str| is_hint(line) || self.is_empty_prompt(line);
        match tail(&filled(typed), 8).iter().filter(empty).count() {
            1 => "",
            _ => "input-not-empty",
        }
    }
    /// Why nothing may be put into PANE now; "" for this head's own live pane with one empty input.
    pub(super) fn input_blocker(&self, pane: &str, head: &str, is_head: bool) -> Res<&'static str> {
        match self.wake_owner(pane, head, is_head)?.0 {
            "" => Ok(self.wake_blocker(&self.wake_capture(pane)?)),
            reason => Ok(reason),
        }
    }
    /// The one input line holds the prompt plus exactly our text.
    fn wake_typed(&self, typed: &str, text: &str) -> bool {
        let lines = filled(typed);
        let ours = |line: &&&str| {
            line.matches(text).count() == 1 && self.is_empty_prompt(&line.replacen(text, "", 1))
        };
        let lines = tail(&lines, 8);
        lines.iter().filter(ours).count() == 1
            && !lines.iter().any(|line| self.is_empty_prompt(line))
    }
    /// Submits our own line, seen twice in a pane that is idle and still ours. SHOWN is what was just seen.
    fn submit(
        &self,
        pane: &str,
        head: &str,
        is_head: bool,
        text: &str,
        shown: Option<(String, String)>,
    ) -> Res<bool> {
        let mut shown = shown;
        for _ in 0..2 {
            if !self.wake_owner(pane, head, is_head)?.0.is_empty() {
                return Ok(false);
            }
            let (screen, typed) = match shown.take() {
                Some(shown) => shown,
                None => self.wake_capture(pane)?,
            };
            // The transcript can hold an earlier wake; only the last one is our line.
            let bare = typed
                .rsplit_once(text)
                .map(|(before, after)| format!("{before}{after}"));
            let Some(bare) = bare.filter(|_| self.wake_typed(&typed, text)) else {
                return Ok(false);
            };
            if !self.wake_blocker(&(screen, bare)).is_empty() {
                return Ok(false);
            }
        }
        self.tm(&["send-keys", "-t", pane, "Enter"])?;
        Ok(true)
    }
    /// Types the fixed wake into an idle pane of this head: (status, reason).
    fn typed_wake(
        &self,
        pane: &str,
        head: &str,
        is_head: bool,
        text: &str,
        event: &Json,
    ) -> Res<(&'static str, &'static str)> {
        let blocked = || -> Res<&'static str> {
            let (reason, width) = self.wake_owner(pane, head, is_head)?;
            if !reason.is_empty() {
                return Ok(reason);
            }
            if width <= text.chars().count() + 8 {
                return Ok("narrow");
            }
            Ok(self.wake_blocker(&self.wake_capture(pane)?))
        };
        let reason = blocked()?;
        if !reason.is_empty() {
            return Ok(("wake-skipped", reason));
        }
        self.record(event.clone().with(&obj! { "status" => "wake-attempt" }))?;
        // The journal write is not instantaneous, so the pane is witnessed again.
        let reason = blocked()?;
        if !reason.is_empty() {
            return Ok(("wake-skipped", reason));
        }
        self.tm(&["send-keys", "-t", pane, "-l", text])?;
        for _ in 0..8 {
            sleep(ECHO);
            let shown = self.wake_capture(pane)?;
            if self.wake_typed(&shown.1, text) {
                if self.submit(pane, head, is_head, text, Some(shown))? {
                    return Ok(("wake-submitted", ""));
                }
                break;
            }
            if !self.wake_blocker(&shown).is_empty() {
                break;
            }
        }
        Ok(("wake-unverified", "input-changed"))
    }
    /// Receipt tag and pane of each worker whose mail cannot be delivered and is not reported yet.
    fn undeliverable(&self, key: &str, team: &Team) -> Vec<(String, String)> {
        let lost = team.iter().filter_map(|w| {
            let entry = self.typed.get(&w.id).filter(|entry| entry.flagged)?;
            let tag = arr!["undeliverable", key, w.id, entry.first].dumps(false, true);
            Some((sha(tag), w.slot.pane.clone()))
        });
        lost.filter(|(tag, _)| !self.seen.contains(tag)).collect()
    }
    /// Wakes a recipient that has no queue command. True once the wake was submitted.
    fn deliver_typed(
        &mut self,
        dest: &str,
        slot: &Slot,
        head: &str,
        ids: &[String],
        text: &str,
        (now, dry): (i64, bool),
    ) -> Res<bool> {
        let (pane, is_head) = (slot.pane.as_str(), slot.pane == head);
        let types = self.wake.s(&slot.kind) == "type";
        let method = if types { "type" } else { "none" };
        let event = obj! {
            "at" => now, "recipient" => dest, "task" => slot.task, "pane" => pane, "receipts" => ids,
            "health" => false, "template" => "typed-wake", "method" => method,
        };
        let mark = "@mios-workspace-undeliverable";
        let markable = |this: &Service| -> Res<bool> {
            Ok(!is_head && this.wake_owner(pane, head, false)?.0.is_empty())
        };
        if ids.is_empty() {
            if let Some(entry) = self.typed.get(dest).filter(|_| !dry) {
                if entry.count > 0 || entry.flagged {
                    self.record(event.with(&obj! { "status" => "wake-cleared" }))?;
                }
                // Also when newer mail started the count again: the mark is older than that.
                if markable(self)? {
                    self.tm(&["set-option", "-pqu", "-t", pane, mark])?;
                }
            }
            self.typed.remove(dest);
            return Ok(false);
        }
        if dry {
            self.say(&format!("would wake {pane} {} {method}", ids.len()));
            return Ok(false);
        }
        let hash = sha(text);
        let mut marks = ids.to_vec();
        marks.sort_unstable();
        let ours =
            |held: &TypedDraft| held.pid == Some(slot.pid) && held.hash.as_ref() == Some(&hash);
        let entry = self.typed.entry(dest.into()).or_default();
        // New mail joins a line that still waits. A review's digest may change under the same wake.
        let same = entry.draft.as_ref().is_some_and(|held| {
            let known = entry.ids.as_deref().unwrap_or_default();
            known.iter().all(|id| marks.contains(id))
                || is_head
                    && ours(held)
                    && text == format!("{}{REVIEW}", self.wake_text)
                    && rotates(&held.ids)
                    && rotates(&marks)
        });
        if same {
            entry.ids = Some(marks.clone());
        } else if entry.ids.as_ref() != Some(&marks) {
            *entry = Typed {
                first: now,
                ids: Some(marks.clone()),
                ..Typed::default()
            };
        }
        if let Some(held) = entry.draft.clone() {
            let bound =
                held.pane == pane && held.task == slot.task && now - held.at < self.deliverable;
            // An old journal proves only a head's wake for one review.
            let old = is_head
                && held.pid.is_none()
                && held.hash.is_none()
                && matches!(&held.ids[..], [id] if rotates(&held.ids) && ids.contains(id));
            if bound && !(types && (ours(&held) || old)) {
                return Ok(false);
            }
            if bound {
                let count = entry.count;
                if self.submit(pane, head, is_head, text, None)? {
                    if let Some(entry) = self.typed.get_mut(dest) {
                        (entry.draft, entry.at, entry.reason) = (None, now, String::new());
                    }
                    self.last.insert(dest.into(), now);
                    self.record(event.with(&obj! {
                        "status" => "wake-submitted", "attempts" => count, "delayed" => true,
                    }))?;
                    return Ok(true);
                }
                // Nothing is typed while an unsubmitted line may still be there.
                if !self.wake_owner(pane, head, is_head)?.0.is_empty()
                    || !self.wake_blocker(&self.wake_capture(pane)?).is_empty()
                {
                    return Ok(false);
                }
            }
        }
        let entry = self.typed.entry(dest.into()).or_default();
        entry.draft = None;
        let spent = entry.count >= self.attempts;
        let rested = now - entry.at >= self.retry;
        let reason = if !types {
            "no-method"
        } else if spent && rested {
            "unanswered"
        } else if rested && now - entry.first >= self.deliverable {
            Some(entry.reason.as_str())
                .filter(|reason| !reason.is_empty())
                .unwrap_or("unanswered")
        } else {
            ""
        }
        .to_owned();
        let (count, known) = (entry.count, entry.reason.clone());
        if !reason.is_empty() && !entry.flagged {
            entry.flagged = true;
            self.record(event.clone().with(&obj! {
                "status" => "undeliverable", "reason" => reason, "attempts" => count,
            }))?;
            if markable(self)? {
                self.set(pane, mark, &reason)?;
            }
        }
        let interval = if is_head {
            self.head_every
        } else {
            self.worker_every
        };
        if !types || spent || !rested || self.since(dest, now) < interval {
            return Ok(false);
        }
        let (status, reason) = self.typed_wake(pane, head, is_head, text, &event)?;
        let skipped = status == "wake-skipped";
        let mut event = event.with(&obj! { "status" => status });
        if !skipped {
            event.put("attempts", count + 1);
            self.last.insert(dest.into(), now);
        }
        if !reason.is_empty() {
            event.put("reason", reason);
        }
        if let Some(entry) = self.typed.get_mut(dest) {
            entry.reason = reason.into();
            if !skipped {
                (entry.count, entry.at) = (count + 1, now);
            }
            if status == "wake-unverified" {
                event.put("draft_pid", slot.pid);
                event.put("draft_text_hash", &hash);
                entry.draft = Some(TypedDraft {
                    pane: pane.into(),
                    task: slot.task.clone(),
                    at: now,
                    ids: marks,
                    pid: Some(slot.pid),
                    hash: Some(hash),
                });
            }
        }
        if !skipped || known != reason {
            self.record(event)?;
        }
        Ok(status == "wake-submitted")
    }

    fn head_alive(&self) -> bool {
        let format = "#{pane_id}|#{pane_dead}|#{@mios-agent-role}|#{@mios-workspace-head}";
        let rows = self.tm(&["list-panes", "-a", "-F", format]);
        rows.unwrap_or_default().lines().any(|row| {
            let fields: Vec<&str> = row.split('|').collect();
            matches!(fields[..], [pane, "0", "head", marker] if pane == marker)
        })
    }

    /// One pass over every live head.
    fn dispatch(&mut self, state: &Json, dry: bool) -> Res<()> {
        if !state.has("agents")
            || !matches!(state.get("messages"), Some(Json::List(rows)) if rows.iter().all(|m| m.int("created").is_some()))
        {
            return fail("malformed relay state");
        }
        let now = now() as i64;
        let format = "#{pane_id}|#{@mios-agent-role}|#{@mios-agent-kind}|#{pane_pid}|#{pane_dead}|#{@mios-workspace-head}|#{@mios-worker-launch-id}|#{@mios-workspace-worker}|#{@mios-mcp-owner}";
        let listed = match self.tm(&["list-panes", "-a", "-F", format]) {
            // A stale socket between desktop sessions.
            Err(error) if no_answer(&error) => return Ok(()),
            listed => listed?,
        };
        let panes: Vec<Vec<&str>> = listed.lines().map(|l| l.split('|').collect()).collect();
        if !panes.iter().any(|row| row.len() == 9 && row[1] == "head") {
            return Ok(());
        }
        if panes.iter().any(|row| row.len() != 9) {
            return fail("unexpected pane row");
        }
        let base = self.host.base()?;
        for row in &panes {
            let Some((key, team, head)) = self.recipient(row, &panes, state, &base, dry)? else {
                continue;
            };
            let entry = agent(state, &key);
            if flag(entry, "paused") {
                continue;
            }
            if head.expiry.is_some() && self.wake_renewal(&key, &head, state, now, dry).is_err() {
                self.say(&format!("workspace head renewal deferred {}", head.pane));
            }
            if live(entry) {
                self.serve(&key, &team, &head, state, now, dry);
            }
        }
        Ok(())
    }
    fn serve(&mut self, key: &str, team: &Team, head: &Slot, state: &Json, now: i64, dry: bool) {
        let mut snapshot = None;
        if !dry {
            snapshot = self.refresh_review(key, team, head, state, now);
            self.wake_stalled(key, team, head, state, now);
        }
        let messages = state.list("messages");
        let slots = || std::iter::once(head).chain(team.iter().map(|w| &w.slot));
        let mut alerts: Vec<Alert> = slots()
            .filter(|slot| !["", "headless", "headless-waiting"].contains(&slot.kind.as_str()))
            .filter_map(|slot| self.blocker(slot, dry).ok().flatten())
            .collect();
        alerts.extend(self.deadlines(messages, key, team, now));
        if dry {
            self.say(&self.inventory(&head.pane, team).0);
            let checks: Vec<String> = alerts
                .iter()
                .map(|(pane, check, _)| format!("('{pane}', '{check}')"))
                .collect();
            self.say(&format!(
                "workspace {} workers {} checks [{}]",
                head.pane,
                team.len(),
                checks.join(", ")
            ));
        }
        let agents = state.get("agents").map_or(&[][..], Json::rows);
        let operators = agents.iter().filter(|(_, row)| {
            let expires = row.get("expires").and_then(Json::number);
            row.s("kind") == "operator" && expires > Some(now as f64)
        });
        let operators: Vec<&str> = operators.map(|row| row.0.as_str()).collect();
        let ids = std::iter::once(key).chain(team.iter().map(|w| w.id.as_str()));
        for (dest, slot) in ids.zip(slots()) {
            let is_head = dest == key;
            // An empty inbox would clear the count of its renewal wakes.
            if is_head && slot.expiry.is_some() {
                continue;
            }
            let sources = if is_head {
                let workers = team.iter().map(|w| w.id.as_str());
                workers.chain(operators.iter().copied()).collect()
            } else {
                vec![key]
            };
            let inbox = pending(messages, dest, &sources);
            let mut ids: Vec<String> = inbox
                .iter()
                .map(|m| sha(arr![dest, m.get("from"), m.get("message_id")].dumps(false, true)))
                .collect();
            ids.sort_unstable();
            if slot.kind.is_empty() || slot.kind.starts_with("headless") {
                continue;
            }
            let lost = if is_head {
                self.undeliverable(key, team)
            } else {
                Vec::new()
            };
            if self.wake.s(&slot.kind) != "queue" {
                let mut text = self.wake_text.clone();
                let review = snapshot
                    .as_ref()
                    .filter(|_| is_head)
                    .map(|row| roadmap_hint(row).0);
                let review = review.filter(|tag| !tag.is_empty());
                if review.is_some() {
                    text += REVIEW;
                }
                if !lost.is_empty() {
                    let mut panes: Vec<&str> = lost.iter().map(|row| row.1.as_str()).collect();
                    panes.sort_unstable();
                    text += &self.report.replace("{panes}", &panes.join(","));
                }
                let mut tags: Vec<String> = lost.into_iter().map(|row| row.0).collect();
                tags.sort_unstable();
                ids.extend(tags.iter().cloned());
                ids.extend(review);
                match self.deliver_typed(dest, slot, &head.pane, &ids, &text, (now, dry)) {
                    Ok(true) => self.seen.extend(tags),
                    Ok(false) => {}
                    Err(_) => self.say(&format!("workspace wake deferred {}", slot.pane)),
                }
                continue;
            }
            let notice = Notice {
                key,
                team,
                state,
                dest,
                slot,
                sources: &sources,
                ids,
                lost,
                urgent: is_head && inbox.iter().any(|m| operators.contains(&m.s("from"))),
                inbox,
                alerts: if is_head { &alerts } else { &[] },
                snapshot: snapshot.take().filter(|_| is_head),
                now,
                dry,
            };
            if self.queue(notice).is_err() {
                self.say(&format!("workspace dispatch deferred {}", slot.pane));
            }
        }
    }
    /// Hands one notice to the client's own queue, when it is due and the pane can take it.
    fn queue(&mut self, notice: Notice) -> Res<()> {
        let Notice {
            key,
            team,
            state,
            dest,
            slot,
            sources,
            inbox,
            mut ids,
            lost,
            urgent,
            alerts,
            mut snapshot,
            now,
            dry,
        } = notice;
        let (pane, is_head) = (slot.pane.as_str(), dest == key);
        let elapsed = self.since(dest, now);
        let interval = if is_head {
            self.head_every
        } else {
            self.worker_every
        };
        if elapsed < interval {
            return Ok(());
        }
        let beat = format!("health:{dest}");
        let due = is_head && !team.is_empty() && self.since(&beat, now) >= self.period;
        let (rotation, mut shortlist) = snapshot.as_ref().map(roadmap_hint).unwrap_or_default();
        let (mut notices, mut ready) = (Vec::<(String, String)>::new(), Vec::new());
        if is_head {
            for (at, check, stamp) in alerts {
                let tag = sha(format!("{key}-{at}-{check}-{stamp}"));
                if !self.seen.contains(&tag) && !notices.iter().any(|held| held.0 == tag) {
                    notices.push((tag, format!("{at} {check}")));
                }
            }
            if !rotation.is_empty() && !self.seen.contains(&rotation) {
                notices.push((rotation, "completion review".into()));
            }
            notices.extend(
                lost.into_iter()
                    .map(|(tag, at)| (tag, format!("{at} undeliverable"))),
            );
            ids.extend(notices.iter().map(|held| held.0.clone()));
            if elapsed >= self.busy_every {
                ready = self.wake_candidates(key, team, state, now);
                if !ready.is_empty() {
                    let text = format!("{} waiting for head", ready.len());
                    notices.push(("refill".into(), text));
                    ids.push(format!("refill:{key}:{}", now / self.busy_every));
                }
            }
        }
        if !due && ids.iter().all(|id| self.seen.contains(id)) {
            return Ok(());
        }
        let Some(thread) = self.host.chat(slot.pid, &slot.cwd)? else {
            return Ok(());
        };
        if self.show(pane, "#{pane_in_mode}")? != ["0"] {
            return Ok(());
        }
        let look = |this: &Service| this.tm(&["capture-pane", "-ept", pane]);
        let screen = look(self)?;
        let fresh = ids.iter().any(|id| !self.seen.contains(id));
        if is_head && !urgent && !fresh && !self.idle(&screen)
            || !self.can_notify(&screen, is_head, urgent, elapsed)
            || is_head && self.queue_busy(&thread, None)
        {
            return Ok(());
        }
        let mut message = prompt(is_head, inbox.len());
        let mut evidence = obj! {};
        if is_head && !dry {
            let (sample, sample_short) = self.inventory(pane, team);
            let (mut claims, mut review) = ((String::new(), String::new()), obj! {});
            if !team.is_empty() {
                claims = (NO_REGISTRY.into(), NO_REGISTRY.into());
                if let Ok(rows) = self.host.registry(&slot.cwd, &mut Vec::new()) {
                    let registry = Registry::new(&rows)?;
                    claims = task_progress(team, &registry);
                    review = claim_review(team, &registry);
                    let taken = self.review_snapshot(key, team, state, &registry, now);
                    shortlist = roadmap_hint(&taken).1;
                    snapshot = Some(taken);
                }
            }
            message += format!(" {sample_short} {}", claims.1).trim_end();
            if !inbox.is_empty() || !notices.is_empty() {
                message += " Resolve blockers first. Claim the next eligible task only within operator scope.";
            }
            let summary = review_hint(&review);
            evidence = obj! {
                "inventory" => sample, "registry" => claims.0, "claim_review" => review, "summary" => summary,
            };
        }
        if !notices.is_empty() {
            message += &format!(" {}", compact_checks(&notices));
        }
        if is_head {
            let sampled = snapshot.as_ref().unwrap_or(&NONE);
            if ready.is_empty() && !sampled.list("completed").is_empty() {
                ready = self.wake_candidates(key, team, state, now);
            }
            if !ready.is_empty() || message.chars().count() > 400 || notices.is_empty() {
                let rotation = rotation_review(sampled, team, &ready);
                message = recovery_prompt(team, &ready, inbox.len(), notices.len(), &rotation);
            }
            message += &shortlist;
        }
        if due {
            message += &format!(" {}", self.health()?);
        }
        if dry {
            self.say(&format!("would wake {pane} {}", ids.len()));
            return Ok(());
        }
        let current = read(&self.state.join("state.json"))?;
        let unread = pending(current.list("messages"), dest, sources);
        if agent(&current, key) != agent(state, key)
            || !due && notices.is_empty() && !inbox.iter().any(|m| unread.contains(m))
        {
            return Ok(());
        }
        let checks: Vec<&String> = notices.iter().map(|held| &held.1).collect();
        let event = obj! {
            "at" => now, "recipient" => dest, "task" => slot.task, "pane" => pane, "receipts" => ids,
            "health" => due, "template" => if is_head { "head-review" } else { "worker-inbox" },
            "checks" => checks, "workers" => team.len(),
        }
        .with(&evidence);
        if self.host.chat(slot.pid, &slot.cwd)?.as_ref() != Some(&thread)
            || !self.can_notify(&look(self)?, is_head, urgent, elapsed)
        {
            return Ok(());
        }
        let Some(exe) = self.host.client(slot.pid, &slot.kind)? else {
            return Ok(());
        };
        if is_head && self.queue_busy(&thread, None) {
            return Ok(());
        }
        self.last.insert(dest.into(), now);
        let sent = self.send(exe, &thread, &message, slot, event)?;
        if sent {
            self.seen.extend(ids);
            if due {
                self.last.insert(beat, now);
            }
        }
        Ok(())
    }

    /// Rebuilds what was delivered from the journal, so a restart repeats nothing.
    fn replay(&mut self) -> Res<()> {
        let file = match File::open(self.journal()) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            file => file?,
        };
        for line in BufReader::new(file).lines() {
            // A line cut short by a crash proves no delivery. An answered tool prompt has no recipient.
            let Ok(e) = strict_json(&line?) else { continue };
            let (status, to) = (e.s("status"), e.s("recipient"));
            let Some(at) = e
                .get("at")
                .and_then(Json::number)
                .filter(|_| !to.is_empty())
            else {
                continue;
            };
            let at = at as i64;
            let ids = match e.get("receipts") {
                Some(Json::List(rows)) => rows
                    .iter()
                    .map(|id| id.as_str().map(str::to_owned))
                    .collect(),
                _ => None::<Vec<String>>,
            };
            match status {
                "wake-attempt" => {
                    self.last.insert(format!("wake:{to}"), at);
                }
                "wake-submitted" | "wake-unverified" | "undeliverable"
                    if e.s("method") == "type" || status == "undeliverable" =>
                {
                    let mut marks = ids;
                    if let Some(marks) = &mut marks {
                        marks.sort_unstable();
                    }
                    let entry = self.typed.entry(to.into()).or_insert_with(|| Typed {
                        first: at,
                        ids: marks.clone(),
                        ..Typed::default()
                    });
                    if marks.is_some() && entry.ids != marks {
                        *entry = Typed {
                            first: at,
                            ids: marks.clone(),
                            ..Typed::default()
                        };
                    }
                    if status == "undeliverable" {
                        entry.flagged = true;
                        continue;
                    }
                    entry.at = at;
                    entry.count += i64::from(!(status == "wake-submitted" && e.is_true("delayed")));
                    if status == "wake-submitted" {
                        entry.draft = None;
                        continue;
                    }
                    entry.reason = e.s("reason").into();
                    if let Some(ids) = marks.filter(|_| entry.reason == "input-changed") {
                        entry.draft = Some(TypedDraft {
                            pane: e.s("pane").into(),
                            task: e.s("task").into(),
                            at,
                            ids,
                            pid: e.int("draft_pid"),
                            hash: e
                                .get("draft_text_hash")
                                .and_then(Json::as_str)
                                .map(str::to_owned),
                        });
                    }
                }
                "wake-cleared" => {
                    self.typed.remove(to);
                }
                "queued" | "attempt" | "failed"
                    if status == "queued" || e.s("template") == RENEWAL =>
                {
                    let Some(ids) = ids else { continue };
                    self.seen.extend(ids);
                    self.last.insert(to.into(), at);
                    if e.is_true("health") {
                        self.last.insert(format!("health:{to}"), at);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn run(mut self, check: bool, self_exit: bool) -> Res<()> {
        if !self.state.is_dir() && !check {
            fs::create_dir_all(self.state.parent().unwrap_or(&self.state))?;
            let made = DirBuilder::new().mode(0o700).create(&self.state);
            // Another program may have made it since; who owns it is checked below.
            if made.is_err() && !self.state.is_dir() {
                made?;
            }
        }
        let meta = fs::metadata(&self.state)?;
        if meta.uid() != uid() || meta.mode() & 0o077 != 0 {
            return fail("private relay directory required");
        }
        let lock = self.state.join("workspace-delivery.lock");
        let lock = OpenOptions::new().append(true).create(true).open(lock)?;
        if !check {
            match lock.try_lock() {
                Err(fs::TryLockError::WouldBlock) if self_exit => return Ok(()),
                Err(fs::TryLockError::WouldBlock) => {
                    return fail("another delivery service is running")
                }
                held => held.map_err(|error| error.to_string())?,
            }
        }
        if self_exit {
            // Started by a head's server, not by a service manager: it keeps a private log
            // and leaves when the last head pane has gone. A panic lands there too.
            let log = OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(self.state.join("workspace-delivery.log"))?;
            for to in [1, 2] {
                // SAFETY: both descriptors are open, and dup2 touches no memory.
                if unsafe { libc::dup2(log.as_raw_fd(), to) } < 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
        }
        let mut headed = Instant::now();
        self.replay()
            .map_err(|error| format!("delivery journal unreadable: {error}"))?;
        if !check {
            self.say(&format!(
                "workspace cadence poll={}s head={}s worker={}s busy={}s health={}s",
                self.poll, self.head_every, self.worker_every, self.busy_every, self.period
            ));
        }
        let (state, uid) = (self.state.join("state.json"), uid());
        loop {
            let started = Instant::now();
            // Read on every pass: the desktop's server comes and goes.
            let socket = env("TMUX_TMPDIR").unwrap_or_else(|| "/tmp".into());
            let socket = format!("{socket}/tmux-{uid}/{}", self.socket);
            // Not through a link, and never another user's server.
            let served = fs::symlink_metadata(socket)
                .is_ok_and(|node| node.file_type().is_socket() && node.uid() == uid);
            let done = match served {
                true => read(&state).and_then(|state| self.dispatch(&state, check)),
                false if check => read(&state).map(drop),
                false => Ok(()),
            };
            match done {
                Err(error) if no_answer(&error) => {
                    if check && state.exists() {
                        return Err(error);
                    }
                }
                Err(error) if check => return Err(error),
                Err(error) => self.say(&format!("workspace check deferred {}", kind_of(&error))),
                Ok(()) => {}
            }
            if check {
                return Ok(());
            }
            if self_exit {
                if served && self.head_alive() {
                    headed = Instant::now();
                } else if headed.elapsed() >= Duration::from_secs(self.idle_exit as u64) {
                    self.say("workspace delivery stopped: no live head pane");
                    return Ok(());
                }
            }
            let rest = Duration::from_secs(self.poll as u64).saturating_sub(started.elapsed());
            sleep(rest.max(Duration::from_secs(1)));
        }
    }
}
/// What `queue` decides on for one recipient.
struct Notice<'a> {
    key: &'a str,
    team: &'a Team,
    state: &'a Json,
    dest: &'a str,
    slot: &'a Slot,
    sources: &'a [&'a str],
    inbox: Vec<&'a Json>,
    ids: Vec<String>,
    /// Receipt tag and pane of each worker whose mail cannot be delivered.
    lost: Vec<(String, String)>,
    urgent: bool,
    alerts: &'a [Alert],
    snapshot: Option<Json>,
    now: i64,
    dry: bool,
}
/// The error's kind only: its text may quote a pane or a path.
fn kind_of(error: &Fail) -> &'static str {
    match error {
        Fail::Blocked(_) => "Blocked",
        Fail::Timeout(_) => "TimeoutExpired",
        Fail::Other(_) => "Error",
    }
}
/// tmux has no such server or pane, or a file is not there (yet): the next pass asks again.
fn no_answer(error: &Fail) -> bool {
    matches!(error, Fail::Other(text) if text.starts_with("tmux exited ") || text.contains("(os error 2)"))
}

fn queued_in(home: &Path, thread: &str, stale_before: Option<i64>) -> Res<bool> {
    let mut files = Vec::new();
    for entry in fs::read_dir(home)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("queue_") && name.ends_with(".sqlite") {
            files.push((fs::metadata(&path)?.modified()?, path));
        }
    }
    files.sort_by_key(|file| std::cmp::Reverse(file.0));
    for (_, path) in files {
        let node = fs::symlink_metadata(&path)?;
        if !node.is_file() || node.uid() != uid() {
            continue;
        }
        let sought = match stale_before {
            None => "count(*)",
            Some(_) => "max(updated_at_ms)",
        };
        let owner = thread.replace('\'', "''");
        let sql = format!("SELECT {sought} AS n FROM queued_items WHERE thread_id = '{owner}';");
        let queue = Sqlite {
            path: &path,
            wait: QUEUE_WAIT,
            limit: None,
        };
        let Ok(rows) = queue.read(&sql) else {
            continue;
        };
        return Ok(match rows.first().and_then(|row| row.get("n")) {
            Some(Json::Int(n)) => *n > 0 && stale_before.is_none_or(|limit| *n <= limit * 1000),
            _ => false,
        });
    }
    Ok(false)
}

/// Why a worker's pane is not free for its head's next task ("" = it is). It reads and never types.
pub fn hand_blocker(data: &Json, socket: &str, pane: &str, head: &str) -> Res<&'static str> {
    let mut service = Service::new(data, Path::new(""))?;
    service.socket = socket.into();
    let (why, _) = service.wake_owner(pane, head, false)?;
    if !why.is_empty() {
        return Ok(why);
    }
    Ok(service.wake_blocker(&service.wake_capture(pane)?))
}

/// ARGS is argv with the program name first; the exit status.
pub fn main(args: &[String]) -> i32 {
    let usage = format!("usage: {NAME} [-h] [--check] [--self-exit]");
    let (mut check, mut self_exit, mut unknown) = (false, false, Vec::new());
    for arg in args.iter().skip(1).map(String::as_str) {
        let short = |name: &str| arg.len() > 2 && name.starts_with(arg);
        if arg == "-h" || short("--help") {
            println!("{usage}\n\noptions:\n  -h, --help   show this help message and exit\n  --check\n  --self-exit");
            return 0;
        } else if short("--check") {
            check = true;
        } else if short("--self-exit") {
            self_exit = true;
        } else {
            unknown.push(arg);
        }
    }
    if !unknown.is_empty() {
        eprintln!(
            "{usage}\n{NAME}: error: unrecognized arguments: {}",
            unknown.join(" ")
        );
        return 2;
    }
    let done = config().and_then(|data| Service::open(&data));
    match done.and_then(|service| service.run(check, self_exit)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{NAME}: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    const VENDOR: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../usr/share/mios/mios.toml"
    );

    const DATA: &str = r##"{"terminal": {"desktop": {"namespace": "s"}}, "mcp": {"agents": {"state_directory": "relay"}, "tmux": {"workspace": {
        "feed": {"idle_prompt": ["^\\s*[│|]\\s*[>❯›]\\s*[│|]?\\s*$", "^\\s*[>❯›]\\s*$"]},
        "dispatch": {"poll_s": 5, "head_interval_s": 30, "worker_interval_s": 10, "busy_interval_s": 120,
            "health_interval_s": 300, "evidence_s": 300, "deliverable_s": 900, "wake_retry_s": 120, "wake_attempts": 2,
            "idle_exit_s": 600, "wake_text": "Read your inbox.", "undeliverable_text": " Undeliverable: {panes}.",
            "wake": {"stub": "type", "codex": "queue"},
            "busy_markers": ["Esc to interrupt", "would you like", "do you want to", "compacting context"]}}}}}"##;
    fn service() -> (tempfile::TempDir, Service) {
        service_of(&strict_json(DATA).unwrap())
    }
    fn service_of(data: &Json) -> (tempfile::TempDir, Service) {
        // Outside $TMPDIR, whose path can be too long for a socket.
        let dir = tempfile::Builder::new()
            .prefix("wsd")
            .tempdir_in("/tmp")
            .unwrap();
        let service = Service::new(data, dir.path()).unwrap();
        fs::create_dir_all(&service.state).unwrap();
        (dir, service)
    }
    fn worker(id: &str, pane: &str, kind: &str, task: &str) -> Worker {
        Worker {
            id: id.into(),
            slot: Slot {
                pane: pane.into(),
                kind: kind.into(),
                pid: 1,
                cwd: "/nonexistent".into(),
                task: task.into(),
                ..Slot::default()
            },
            activity: "waiting",
            ..Worker::default()
        }
    }

    const RELAY: &str = r##"[{"agents": {"h": {}, "w": {}, "x": {}, "y": {}, "z": {}}, "messages": [{"from": "h", "to": "w", "created": 10, "status": "received", "message_id": "m10"}, {"from": "w", "to": "h", "created": 20, "status": "received", "message_id": "m20"}, {"from": "h", "to": "x", "created": 1000, "status": "received", "message_id": "m1000"}, {"from": "x", "to": "h", "created": 1004, "status": "received", "message_id": "m1004"}, {"from": "x", "to": "h", "created": 1003, "status": "queued", "message_id": "m1003"}, {"from": "h", "to": "y", "created": 30, "status": "queued", "message_id": "m30", "message": "/goal t4 [Ship it] now"}, {"from": "y", "to": "h", "created": 40, "status": "received", "message_id": "startup-1"}, {"from": "h", "to": "z", "created": 990, "status": "received", "message_id": "m990"}]}, [[{"id": "t5"}, {"id": "t6"}, {"id": "t7"}, {"id": "gone"}], {"t1": {"id": "t1", "number": 1, "status": "done", "owner": "w", "verification_evidence": "ok"}, "t2": {"id": "t2", "number": 2, "status": "pending", "owner": "x"}, "t3": {"id": "t3", "number": 3, "status": "done", "owner": "x"}, "t4": {"id": "t4", "number": 4, "status": "pending", "owner": "y", "title": "Task title"}, "t5": {"id": "t5", "number": 5, "status": "pending", "owner": null, "priority": "P1", "size": "S", "title": "private"}, "t6": {"id": "t6", "number": 6, "status": "pending", "owner": "x"}, "t7": {"id": "t7", "number": "n", "status": "pending"}}]]"##;
    const SNAPSHOT: &str = r##"{"head": "h", "sampled": 1200, "expires": 1500, "waiting": [{"pane": "%3", "worker_id": "w", "launch_id": "L1", "from_task_id": "t1", "report_id": "m20", "acknowledged": true, "waiting_since": 20, "checkout": "current"}, {"pane": "%10", "worker_id": "x", "launch_id": "L2", "from_task_id": "t3", "report_id": "m1004", "acknowledged": true, "waiting_since": 1003, "checkout": null}], "completed": [["w", "t1", "L1"]], "checks": [["%3", "refill-review"], ["%3", "15m-verify-delivery"], ["%10", "refill-review"], ["%2", "15m-receipt-pending"], ["%2", "15m-no-report"]], "claims": {"x": {"pane": "%10", "launch": "t2", "claims": [{"id": "t6", "number": 6, "status": "pending", "eligible": true}]}}, "candidates": [{"id": "t5", "number": 5, "priority": "P1", "size": "S", "workstream": null}, {"id": "t7", "number": "n", "priority": null, "size": null, "workstream": null}]}"##;
    const HINT: &str = r##"["rotation:ccc192f2b651b10ca749389279730365ccf392d70a7fac4f90e4608dfa934349", " Roadmap shortlist 5. Recheck --worker-next, review and release before --worker-refill and MCP /goal."]"##;
    fn team() -> Vec<Worker> {
        let headless = "headless-waiting";
        let (mut w, mut x) = (
            worker("w", "%3", headless, "t1"),
            worker("x", "%10", headless, "t2"),
        );
        let mut y = worker("y", "%2", "codex", "t4");
        (w.launch, w.activity, w.checkout) = (Some("L1".into()), "done", Some("current".to_json()));
        (x.launch, x.activity) = (Some("L2".into()), "blocked");
        (x.current, x.changed) = (Some("t3".into()), 5.0);
        (y.launch, y.activity, y.brief) = (Some("L4".into()), "running", "[Edge fix] do it".into());
        vec![w, x, y, worker("z", "%11", "stub", "t9")]
    }
    /// Bytes from a hex text where `xx*N ` repeats one byte.
    fn unpack(text: &str) -> Vec<u8> {
        let (mut bytes, mut rest) = (Vec::new(), text);
        while !rest.is_empty() {
            let byte = u8::from_str_radix(&rest[..2], 16).unwrap();
            rest = &rest[2..];
            let mut count = 1;
            if let Some(tail) = rest.strip_prefix('*') {
                let (times, after) = tail.split_once(' ').unwrap();
                (count, rest) = (times.parse().unwrap(), after);
            }
            bytes.resize(bytes.len() + count, byte);
        }
        bytes
    }
    /// Made by SQLite: 512-byte pages, one 700-byte body, and seven more rows only in the log.
    const QUEUE: &str = "53514c69746520666f726d61742033000200020200402020000000020000000300*11 010000000400*11 0100*35 02002e9d980d00000001014a00014a00*220 813301071725250182297461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d7328696420696e7465676572207072696d617279206b65792c20626f647920746578742064656661756c742027612c2862272c202d2d206e6f74652c20780a207468726561645f696420746578742c20757064617465645f61745f6d7320696e74656765722c207072696d6172795f782074657874290d00000001012b00012b00*289 854a0107008b050f050078*199 0000000300*4 78*501 68018bcfe56be8";
    const LOG: &str = "377f0682002de21800000200*4 01385e34ab00dda3a580ff614bdf7d15f00000000100*4 385e34ab00dda3a59ab7af778a4e2d9c53514c69746520666f726d61742033000200020200402020000000020000000700*11 010000000400*11 0100*35 02002e9d980d00000001014a00014a00*220 813301071725250182297461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d7328696420696e7465676572207072696d617279206b65792c20626f647920746578742064656661756c742027612c2862272c202d2d206e6f74652c20780a207468726561645f696420746578742c20757064617465645f61745f6d7320696e74656765722c207072696d6172795f782074657874290000000200*4 385e34ab00dda3a5861e9af8a5eb805e050000000301f100*4 0701fb01f601f100*69 8151020700831d0f010079*200 6f02854a0107008b050f050078*188 0000000606000000050400000004020000000400*4 385e34ab00dda3a5b5981b92238637be0d00000002005700012b005700*75 8151020700831d0f010079*200 6f02854a0107008b050f050078*199 000000030000000500*4 385e34ab00dda3a5e1e984e55d00baa10d00000002005800012c005800*76 8151040700831d0f010079*200 6f048151030700831d0f010079*200 6f030000000600*4 385e34ab00dda3a554eb9f4095fb2a410d00000002005800012c005800*76 8151060700831d0f010079*200 6f068151050700831d0f010079*200 6f050000000700000007385e34ab00dda3a5be35e53aaf28ec880d00000001012c00012c00*290 8151070700831d0f010079*200 6f070000000700000007385e34ab00dda3a58bae68409e884c770d00000002011b00012c011b00*271 0f0906000f0f050f6e68018bcfe573b87a8151070700831d0f010079*200 6f07";
    #[test]
    fn policies_screens_captions_reviews_and_queues_are_judged() {
        let (dir, service) = service();
        let interval = "invalid workspace dispatch intervals";
        let place = "invalid workspace socket or relay directory";
        let socket = "invalid or conflicting workspace socket";
        let wake = "invalid [mcp.tmux.workspace.dispatch] wake policy";
        let feed = "invalid [mcp.tmux.workspace.feed].idle_prompt or dispatch.busy_markers";
        #[rustfmt::skip]
        let policies = [
            (r#""poll_s": 5"#, r#""poll_s": 0"#, interval),
            (r#""deliverable_s": 900"#, r#""deliverable_s": 300"#, interval),
            (r#""namespace": "s""#, r#""namespace": """#, socket),
            (r#""namespace": "s""#, r#""namespace": "a/b""#, socket),
            (r#""namespace": "s""#, r#""schema": 1"#, socket),
            (r#"{"terminal""#, r#"{"keybindings": {"socket_name": "t"}, "terminal""#, socket),
            (r#""relay""#, r#""../relay""#, place),
            (r#""relay""#, r#"".""#, place),
            ("Read your", "Read\u{202e} your", wake),
            (r#""type""#, r#""shell""#, wake),
            ("{panes}", "", wake),
            (r#""would you like""#, r#""""#, feed),
        ];
        for (from, to, error) in policies {
            let data = DATA.replace(from, to);
            assert_ne!(data, DATA, "{from}");
            let refused = Service::new(&strict_json(&data).unwrap(), Path::new("/x"));
            assert_eq!(refused.err().unwrap().to_string(), error, "{from} -> {to}");
        }
        // Settings written before [terminal.desktop] still name the socket.
        let old = r#"{"keybindings": {"socket_name": "s"}, "mcp""#;
        let old = DATA.replace(
            r#"{"terminal": {"desktop": {"namespace": "s"}}, "mcp""#,
            old,
        );
        assert_ne!(old, DATA);
        assert_eq!(service_of(&strict_json(&old).unwrap()).1.socket, "s");

        let named = |name: &str| {
            json(&format!(
                r#"{{"terminal": {{"desktop": {{"namespace": {name}}}}}}}"#
            ))
        };
        let legacy = json(r#"{"keybindings": {"socket_name": "owned-1"}}"#);
        let current = named(r#""owned-1""#);
        for data in [&current, &legacy, &current.clone().with(&legacy)] {
            assert_eq!(workspace_socket(data).unwrap(), "owned-1");
        }
        for data in [r#""""#, r#""../foreign""#, r#""other""#, "null", "3"] {
            assert!(
                workspace_socket(&legacy.clone().with(&named(data))).is_err(),
                "{data}"
            );
        }
        for data in [
            r#"{}"#,
            r#"{"keybindings": {"socket_name": "../bad"}}"#,
            r#"{"keybindings": {"socket_name": "s"}, "terminal": null}"#,
        ] {
            assert!(workspace_socket(&json(data)).is_err(), "{data}");
        }

        let bit = |held: bool| if held { '1' } else { '0' };
        // Screen; idle, notify urgent, notify after 119 s, stalled, empty input, own draft; blocker; typed text.
        #[rustfmt::skip]
        let cases = [
            ("› Ask Codex to do anything", "111000", "", "› Ask Codex to do anything"),
            ("› a draft", "000000", "input-not-empty", "› a draft"),
            ("│ > │", "111000", "", "│ > │"),
            ("esc to interrupt\n│ > │", "000000", "busy", "esc to interrupt\n│ > │"),
            ("│ > Type your message... │", "111000", "", "│ > Type your message... │"),
            ("> What would you like to do?", "111000", "", "> What would you like to do?"),
            ("What would you like to run?\n│ > What would you like to do? │", "000000", "busy", "What would you like to run?\n│ > What would you like to do? │"),
            ("Would you like to run shell?\n│ > │", "000000", "busy", "Would you like to run shell?\n│ > │"),
            ("output\n\x1b[38;5;248m❯ \x1b[39m\x1b[2mTry \"fix\"\x1b[22m", "111000", "", "output\n❯ "),
            ("output\n\x1b[38;5;248m❯ \x1b[39mTry \"fix\"", "000000", "", "output\n❯ Try \"fix\""),
            ("output\n\x1b[38;5;248m❯ \x1b[39m\x1b[2mghost\x1b[22m typed", "000000", "input-not-empty", "output\n❯  typed"),
            ("\x1b[2mdo you want to\x1b[0m\n\x1b[38;5;248m❯ \x1b[39m", "000000", "busy", "\n❯ "),
            ("\x1b[1mWorking\x1b[0m (esc to interrupt)\n\x1b[2m› Ask Codex to do anything\x1b[0m", "010000", "busy", "Working (esc to interrupt)\n"),
            ("\x1b[31mGoal stalled (/goal resume)\x1b[0m\n› Ask Codex to do anything", "111100", "", "Goal stalled (/goal resume)\n› Ask Codex to do anything"),
            ("\x1b[48;2;1;2;3m> \x1b[2mline\none\x1b[0m\n> ", "111000", "input-not-empty", "> \n\n> "),
            ("\x1b(B> \x1b[58;5;2mx", "000000", "input-not-empty", "\x1b(B> x"),
            ("> \x1b[38:2::2:2:2mz\x1b]8;;u\x1b\\", "111000", "", "> "),
            ("busy above\nl0\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n> ", "111000", "", "busy above\nl0\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n> "),
            ("Reviewing (5m • esc to interrupt)\nshift+← edit last queued message\n› Ask Codex to do anything\nGPT · ~/work\nleases\n← for agents · ?", "000010", "busy", "Reviewing (5m • esc to interrupt)\nshift+← edit last queued message\n› Ask Codex to do anything\nGPT · ~/work\nleases\n← for agents · ?"),
            ("› Ask Codex to do anything\nPursuing goal", "111010", "", "› Ask Codex to do anything\nPursuing goal"),
            ("› MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.\nPursuing goal", "000001", "input-not-empty", "› MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.\nPursuing goal"),
            ("› MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.\nModel · /work\nworkspace\ntab to queue message   Pursuing goal", "000001", "input-not-empty", "› MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.\nModel · /work\nworkspace\ntab to queue message   Pursuing goal"),
            ("› MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.\nxx\nPursuing goal", "000000", "input-not-empty", "› MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.\nxx\nPursuing goal"),
            ("Goal paused\n› Ask Codex to do anything\nPursuing goal", "111000", "", "Goal paused\n› Ask Codex to do anything\nPursuing goal"),
            ("Approval request\n\n› Ask Codex to do anything\na · b\n← for agents esc to interrupt", "010000", "busy", "Approval request\n\n› Ask Codex to do anything\na · b\n← for agents esc to interrupt"),
            ("", "000000", "input-not-empty", ""),
        ];
        for (raw, verdicts, reason, typed) in cases {
            let found: String = [
                service.idle(raw),
                service.can_notify(raw, true, true, 0),
                service.can_notify(raw, true, false, 119),
                service.stalled(raw),
                wake_screen(raw, false),
                wake_screen(raw, true),
            ]
            .map(bit)
            .iter()
            .collect();
            let shown = decode(raw, true);
            let shown = (shown.0, shown.1);
            assert_eq!(
                (&*found, service.wake_blocker(&shown), &*shown.1),
                (verdicts, reason, typed),
                "{raw:?}"
            );
        }
        for (screen, typed) in [
            ("a\n│ > Read your inbox. │", true),
            ("> Read your inbox. x", false),
            ("> Read your inbox.\n> ", false),
        ] {
            assert_eq!(
                service.wake_typed(screen, "Read your inbox."),
                typed,
                "{screen:?}"
            );
        }

        // The head's own state, by the vendor's prompts and busy marks.
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let vendor: toml::Value = toml::from_str(&fs::read_to_string(vendor).unwrap()).unwrap();
        let shipped = Service::new(&from_toml(&vendor), dir.path()).unwrap();
        for (screen, status) in [
            ("Thinking...\n> ", "running"),
            ("Running tool bash\n│ > │", "running"),
            ("Press Esc", "running"),
            ("Allow once\n> Type your message", "blocked"),
            ("Allow always\n> Enter a prompt", "blocked"),
            ("Waiting for permission\n❯ ", "blocked"),
            ("│ > Type your message... │", "waiting"),
        ] {
            assert_eq!(shipped.head_status(screen), status, "{screen:?}");
        }
        for (goal, status) in [
            ("complete", "done"),
            ("blocked", "blocked"),
            ("paused", "parked"),
        ] {
            let row = obj! { "mcp_verified" => true, "native_goal" => goal };
            assert_eq!(activity(&row), status, "{goal}");
        }

        let seen = r#"{"execution": "interactive", "cli_pid": 7, "cli_start": 8, "generation": "g", "headless_status": "running",
            "interactive_mcp_observed_ns": 1, "interactive_mcp_evidence": "context_receive_send_observed", "interactive_mcp_cli": [7, 8, "g"]}"#;
        for (from, to, status) in [
            ("", "", "waiting"),
            ("\"cli_start\": 8", "\"cli_start\": 9", "error"),
            ("ns\": 1", "ns\": 0", "error"),
            ("send_observed", "observed", "error"),
            ("[7, 8, \"g\"]", "[7, 8, \"old\"]", "error"),
        ] {
            assert_eq!(activity(&json(&seen.replacen(from, to, 1))), status, "{to}");
        }

        #[rustfmt::skip]
        let captions = [
            ("Recovery review of #12  Fix the Portal login", Some(Json::Int(3)), "Review"),
            ("M12-3: task_9: Add tokenless mode", Some(Json::Int(4)), "Worker"),
            ("P1 Keep MiOS", Some(Json::Int(7)), "Task 7"),
            ("Tune portal navigation", Some(Json::Int(9)), "Tune portal naviga"),
            ("Tune portal navigation bar", Some(Json::Int(0)), "Tune portal naviga"),
            ("supercalifragilisticexpialidocious x", Some(Json::Int(1)), "Worker"),
            ("", None, "Worker"),
            ("a-b Edge_node 9z go", Some(Json::Int(2)), "a-b Edge node"),
            ("Rotate the API token now", None, "Worker"),
            ("Keep MiOS", Some("R7".to_json()), "Task R7"),
        ];
        for (title, number, name) in captions {
            assert_eq!(
                service.task_caption(title, number.as_ref()),
                name,
                "{title}"
            );
        }

        let (data, team) = (strict_json(RELAY).unwrap(), team());
        let [state, rows] = [0, 1].map(|at| match &data {
            Json::List(parts) => parts[at].clone(),
            _ => Json::Null,
        });
        let registry = Registry::new(&rows).unwrap();
        let snapshot = service.review_snapshot("h", &team, &state, &registry, 1200);
        assert_eq!(snapshot.dumps(false, true), SNAPSHOT);
        let (tag, hint) = roadmap_hint(&snapshot);
        assert_eq!(arr![tag, hint].dumps(false, true), HINT);
        let stamps: Vec<String> = service
            .deadlines(state.list("messages"), "h", &team, 1200)
            .into_iter()
            .map(|row| row.2)
            .collect();
        assert_eq!(stamps, ["w-10", "w-10", "x-1000", "y-30", "y-30"]);
        let (full, short) = task_progress(&team, &registry);
        assert_eq!(full, "Registry sample: 1 attached tasks marked done with evidence, 1 missing evidence, 2 unowned candidates before scope checks.");
        assert_eq!(short, "Done 1, unverified 1, unowned 2.");
        assert_eq!(review_hint(snapshot.get("claims").unwrap()), " 1 additional claims across 1 workers (0 with multiple). 0 explicitly bound. Check claim_review in workspace-delivery.jsonl before reassignment.");
        let ready = service.wake_candidates("h", &team, &state, 1200);
        assert_eq!(ready, ["w", "x"]);
        let rotation = rotation_review(&snapshot, &team, &ready);
        assert_eq!(rotation, " Review %3 now. Verify output and claims before release. Refill eligible slots alongside blocker work.");
        assert_eq!(rotation_review(&snapshot, &team, &["x"]), "");
        assert_eq!(recovery_prompt(&team, &ready, 2, 3, &rotation), "MiOS MCP: 2 mail, 3 checks. Review %3 now. Verify output and claims before release. Refill eligible slots alongside blocker work. Blocked %10. Run /usr/libexec/mios/mios-mcp-server --worker-recovery. Review --worker-next --brief and claim blockers. Use confirmed mios_agent_plan refill for a reviewed report and owned successor. Verify native goal readback. Only reply with new resolutions. Verify edits. Honor pauses and current scope.");
        let checks = [
            "%1 refill-review",
            "%2 refill-review",
            "%3 5m-receipt-pending",
            "2 waiting for head",
            "completion review",
            "%9 15m-verify-delivery",
        ];
        let checks = checks.map(|text| (String::new(), text.to_owned()));
        assert_eq!(compact_checks(&checks), "Review idle %1,%2. %3 5m-receipt-pending. 2 waiting for head. completion review. %9 15m-verify-delivery. Check oldest ID with recipient. Never replay or ack for peers. Verify tested output or blocker.");

        let busy = |thread, before| queued_in(dir.path(), thread, before).unwrap();
        assert!(!busy("h", None));
        let path = dir.path().join("queue_1.sqlite");
        fs::write(&path, unpack(QUEUE)).unwrap();
        // The overflowing row alone, then with the log's newer ones.
        assert_eq!(
            [
                busy("h", None),
                busy("o", None),
                busy("h", Some(1_700_000_001)),
                busy("h", Some(1_700_000_000))
            ],
            [true, false, true, false]
        );
        let log = unpack(LOG);
        fs::write(dir.path().join("queue_1.sqlite-wal"), &log).unwrap();
        for (thread, held) in [
            ("h", [true, false, true]),
            ("o", [true; 3]),
            ("q", [false; 3]),
        ] {
            let found = [None, Some(1_700_000_002), Some(1_700_000_003)].map(|at| busy(thread, at));
            assert_eq!(found, held, "{thread}");
        }
        // A transaction without its last frame was never committed; a damaged file is no answer.
        fs::write(dir.path().join("queue_1.sqlite-wal"), &log[..log.len() - 1]).unwrap();
        assert!(busy("h", Some(1_700_000_002)));
        for size in [0, 90, 300, 700, 1100] {
            fs::write(&path, &unpack(QUEUE)[..size]).unwrap();
            fs::remove_file(dir.path().join("queue_1.sqlite-wal")).ok();
            assert!(!busy("h", None), "{size}");
        }

        // The shared fixture's relay directory is open to others.
        let refused = service.run(true, false).unwrap_err().to_string();
        assert_eq!(refused, "private relay directory required");

        deadlines_follow_reports_not_acknowledgements();
        screens_are_read_with_the_shipped_markers();
        notices_name_panes_and_tasks_but_no_prose();
        samples_are_fair_fresh_and_private();
        only_proved_panes_are_named_and_repaired();
        a_client_queue_gets_one_notice();
        a_stalled_head_gets_one_line_it_owns();
        an_expiring_head_is_asked_to_renew();
        a_late_line_is_submitted_once();
        a_typed_wake_is_submitted_only_when_the_line_is_ours();
    }

    /// The settings MiOS ships.
    fn vendor() -> &'static Json {
        static DATA: std::sync::OnceLock<Json> = std::sync::OnceLock::new();
        DATA.get_or_init(|| {
            let data: toml::Table = fs::read_to_string(VENDOR).unwrap().parse().unwrap();
            let kept = ["terminal", "mcp", "agent_cli"];
            Json::Dict(kept.map(|key| (key.into(), from_toml(&data[key]))).to_vec())
        })
    }
    fn policy() -> &'static Json {
        vendor().at("mcp.tmux.workspace.dispatch").unwrap()
    }
    fn words(key: &str) -> Vec<&'static str> {
        let rows = policy().list(key).iter();
        rows.map(|word| word.as_str().unwrap()).collect()
    }
    /// A tmux, client and task registry that answer from the test.
    type Answer = Box<dyn Fn(&Fake, &[&str]) -> String>;
    struct Fake {
        answer: RefCell<Answer>,
        /// Every key, option and resize, in order.
        sent: RefCell<Vec<String>>,
        /// What was typed and not submitted.
        draft: RefCell<Option<String>>,
        captures: Cell<usize>,
        /// The chats the client holds, look by look; the last one stays.
        chats: RefCell<Vec<Option<&'static str>>>,
        looks: Cell<usize>,
        client: PathBuf,
        registry: RefCell<Option<Json>>,
        issues: Cell<Option<String>>,
        samples: Cell<usize>,
    }
    impl Fake {
        fn answers(&self, answer: impl Fn(&Fake, &[&str]) -> String + 'static) {
            *self.answer.borrow_mut() = Box::new(answer);
        }
        fn sent(&self) -> Vec<String> {
            self.sent.take()
        }
    }
    impl Host for Rc<Fake> {
        fn tmux(&self, _: &str, args: &[&str]) -> Res<String> {
            if ["send-keys", "set-option"].contains(&args[0]) {
                self.sent.borrow_mut().push(args.join(" "));
            }
            if args[0] == "send-keys" && args[3] == "-l" {
                *self.draft.borrow_mut() = Some(args[4].into());
            }
            Ok((self.answer.borrow())(self, args))
        }
        fn binding(&self, socket: &str, _: &str) -> Res<Json> {
            Ok(obj! { "socket" => socket, "window" => "@1" })
        }
        fn workspace(&self, action: &str, ui: &Json, extra: Json) -> Res<Json> {
            if action == "resize" {
                let observer = extra.s("observer_command") == desk::WORKSPACE_OBSERVER_COMMAND;
                let line = format!("resize {} {} {observer}", ui.s("window"), ui.s("pane"));
                self.sent.borrow_mut().push(line);
            }
            Ok(
                obj! { "managed" => true, "head" => "%1", "window" => "@1", "generation" => "g1", "visible" => true },
            )
        }
        fn chat(&self, _: i64, _: &str) -> Res<Option<String>> {
            let chats = self.chats.borrow();
            let at = self.looks.replace(self.looks.get() + 1);
            Ok(chats[at.min(chats.len() - 1)].map(str::to_owned))
        }
        fn client(&self, _: i64, _: &str) -> Res<Option<PathBuf>> {
            Ok(Some(self.client.clone()))
        }
        fn base(&self) -> Res<String> {
            Ok("head".into())
        }
        fn registry(&self, _: &str, issues: &mut Vec<String>) -> Res<Json> {
            issues.extend(self.issues.take());
            self.samples.set(self.samples.get() + 1);
            let held = self.registry.borrow().clone();
            held.ok_or_else(|| Fail::Blocked("fleet_registry_mismatch".into()))
        }
    }
    /// The shipped service on a fake machine. Its client writes its folder and arguments to `sent`.
    fn faked() -> (tempfile::TempDir, Rc<Fake>, Service) {
        let (dir, mut service) = service_of(vendor());
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        // Written by a shell: a file this process holds open for writing cannot be run.
        let stub = format!(
            "#!/bin/sh\n{{ pwd; printf '%s\\n' \"$@\"; }} >> {}\n",
            at("sent")
        );
        let write = r#"printf %s "$1" > "$2" && chmod +x "$2""#;
        output(
            &["sh", "-c", write, "sh", &stub, &at("client")],
            Duration::from_secs(5),
        )
        .unwrap();
        let fake = Rc::new(Fake {
            answer: RefCell::new(Box::new(|_, _| String::new())),
            sent: Default::default(),
            draft: Default::default(),
            captures: Default::default(),
            chats: RefCell::new(vec![Some("a")]),
            looks: Default::default(),
            client: at("client").into(),
            registry: Default::default(),
            issues: Default::default(),
            samples: Default::default(),
        });
        service.host = Box::new(fake.clone());
        service.queues = dir.path().join("queues");
        fs::create_dir(&service.queues).unwrap();
        (dir, fake, service)
    }
    /// Sender, recipient, time, status and ID of each message.
    fn mail(rows: &[(&str, &str, i64, &str, &str)]) -> Vec<Json> {
        let row = |(from, to, at, status, id): &(&str, &str, i64, &str, &str)| {
            obj! { "from" => from, "to" => to, "created" => at, "status" => status, "message_id" => id, "message" => "private text" }
        };
        rows.iter().map(row).collect()
    }
    fn relay(agents: &[&str], messages: Vec<Json>) -> Json {
        let agents = agents.iter().map(|id| (id.to_string(), obj! {})).collect();
        obj! { "agents" => Json::Dict(agents), "messages" => messages }
    }
    fn put(state: &mut Json, agent: &str, key: &str, value: impl ToJson) {
        let mut agents = state.take("agents").unwrap();
        let row = agents.get(agent).cloned().unwrap_or(obj! {});
        agents.put(agent, row.with(&obj! { key => value }));
        state.put("agents", agents);
    }
    fn waiting(id: &str, pane: &str, task: &str) -> Worker {
        Worker {
            launch: Some(id.into()),
            ..worker(id, pane, "headless-waiting", task)
        }
    }
    fn json(text: &str) -> Json {
        strict_json(text).unwrap()
    }
    fn own() -> (i64, String) {
        let cwd = std::env::current_dir().unwrap();
        (std::process::id().into(), cwd.to_str().unwrap().into())
    }
    /// STATUS and reason of each journal row for ID.
    fn journal(service: &Service, id: &str) -> Vec<String> {
        let text = fs::read_to_string(service.journal()).unwrap_or_default();
        let rows = text.lines().map(|line| strict_json(line).unwrap());
        rows.filter(|row| row.s("recipient") == id)
            .map(|row| {
                let shown = format!("{} {}", row.s("status"), row.s("reason"));
                shown.trim().into()
            })
            .collect()
    }

    fn deadlines_follow_reports_not_acknowledgements() {
        let (_dir, service) = service_of(vendor());
        let own = [
            "agy", "claude", "gemini", "opencode", "copilot", "vibe", "headless",
        ];
        let late = [("h", "w", 10, "received", ""), ("w", "h", 20, "", "p")];
        for kind in own {
            check_deadline(&service, kind, &late, 909, &[]);
            check_deadline(&service, kind, &late, 910, &["15m-verify-delivery w-10"]);
        }
        let ready = "headless-waiting";
        let sent = ("h", "w", 10, "received", "");
        let unread = ("h", "w", 10, "queued", "");
        let reply = ("w", "h", 11, "", "report");
        let attached = ("w", "h", 15, "", "attached-id");
        let later = ("h", "w", 900, "received", "");
        let review = ("w", "h", 901, "", "review");
        let quiet = ("h", "w", 50, "", "");
        let unsaid = [("h", "w", 10, "", ""), ("w", "h", 20, "", "")];
        let answered = ("w", "h", 100, "", "");
        type Row<'a> = (
            &'a str,
            i64,
            &'a [(&'a str, &'a str, i64, &'a str, &'a str)],
            &'a [&'a str],
        );
        #[rustfmt::skip]
        let cases: [Row; 16] = [
            // A report asks for a refill only while the worker waits with an empty mailbox.
            (ready, 15, &[sent, reply], &["refill-review w-10"]),
            (ready, 15, &[sent, ("w", "h", 11, "", "startup-a")], &[]),
            (ready, 15, &[unread, reply], &[]),
            (ready, 15, &[sent, reply, ("h", "w", 12, "received", "")], &[]),
            ("headless", 15, &[sent, reply], &[]),
            ("headless", 909, &unsaid, &[]),
            ("headless", 910, &unsaid, &["15m-verify-delivery w-10"]),
            // Neither an attach notice nor later mail hides an unread assignment.
            (ready, 310, &[unread, attached], &["5m-receipt-pending w-10", "5m-no-report w-10"]),
            (ready, 910, &[unread, later, review], &["15m-receipt-pending w-10"]),
            (ready, 910, &[sent, later, review], &["refill-review w-900"]),
            ("", 349, &[quiet], &[]),
            ("", 350, &[quiet], &["5m-no-report w-50"]),
            ("", 950, &[quiet], &["15m-no-report w-50"]),
            ("", 950, &[quiet, answered], &[]),
            ("", 910, &late, &[]),
            ("", 910, &[], &[]),
        ];
        for (kind, now, rows, found) in cases {
            check_deadline(&service, kind, rows, now, found);
        }

        // The cadence is the configured one.
        let mut data = DATA.replace(r#""poll_s": 5"#, r#""poll_s": 7"#);
        for (key, from, to) in [
            ("busy_interval_s", 120, 65),
            ("evidence_s", 300, 65),
            ("deliverable_s", 900, 111),
        ] {
            data = data.replace(&format!("\"{key}\": {from}"), &format!("\"{key}\": {to}"));
        }
        let (_dir, service) = service_of(&json(&data));
        assert_eq!((service.poll, service.busy_every), (7, 65));
        let sent = ("h", "w", 0, "", "");
        check_deadline(&service, "", &[sent], 66, &["65s-no-report w-0"]);
    }
    fn check_deadline(
        service: &Service,
        kind: &str,
        rows: &[(&str, &str, i64, &str, &str)],
        now: i64,
        expected: &[&str],
    ) {
        let found = service.deadlines(&mail(rows), "h", &[worker("w", "%5", kind, "t")], now);
        let found: Vec<String> = found
            .into_iter()
            .map(|(pane, check, stamp)| {
                assert_eq!(pane, "%5");
                format!("{check} {stamp}")
            })
            .collect();
        assert_eq!(found, expected, "{kind} {now} {rows:?}");
    }

    fn screens_are_read_with_the_shipped_markers() {
        let (_dir, service) = service_of(vendor());
        let ask = "› Ask Codex to do anything";
        let goal = vendor().at("mcp.tmux.workspace.feed").unwrap();
        let goal = goal.s("global_goal");
        assert!(!goal.is_empty());
        // tmux capture-pane -e: a prompt glyph, a no-break space, then maybe a dimmed suggestion.
        let glyph = "\x1b[38;5;248m❯\u{a0}\x1b[39m";
        let ghost = format!("{glyph}\x1b[2mTry \"fix lint errors\"\x1b[22m");
        let odd = format!("output\n{glyph}\x1b[2mrefactor the parser\x1b[22m");
        #[rustfmt::skip]
        let mut cases = vec![
            (ask.into(), true),
            ("› a draft".into(), false),
            (format!("{goal}\n│ > │"), true),
            (format!("{goal}\n│ > {goal} │"), false),
            (format!("output\n{glyph}"), true),
            (format!("output\n{ghost}"), true),
            (format!("output\n{glyph}Try \"fix lint errors\""), false),
            (format!("output\n{glyph}typed\x1b[2m ghost\x1b[0m"), false),
            (format!("output\n{glyph}\x1b[2mghost\x1b[22m typed"), false),
            // Undimmed, a hint in no known wording is a draft.
            (odd.clone(), true),
            (decode(&odd, false).0, false),
            ("Making room to continue. › Ask Codex to do anything".into(), false),
            ("│ > my edit │".into(), false),
            ("› draft text".into(), false),
            ("❯ some user draft".into(), false),
            ("> editing\n> second line".into(), false),
            ("Would you like to run shell?\n│ > │".into(), false),
            (format!("Do you want to proceed? Would you like to apply?\n{ask}"), false),
            ("Would you like to allow?\n> Type your message".into(), false),
            ("What would you like to run?\n│ > What would you like to do? │".into(), false),
        ];
        for screen in [
            "│ > Type your message... │",
            "❯ Try \"fix tests\"",
            "> Type your message",
            "> Ask anything",
            "> Enter a prompt",
            "> What would you like to do?",
            "Ready\n│ > What would you like to do? │",
            "│ > │",
        ] {
            cases.push((screen.into(), true));
        }
        for mark in [
            "esc to interrupt",
            "enter to submit",
            "Conversation interrupted",
        ] {
            cases.push((format!("{mark} {ask}"), false));
        }
        for mark in CLIENT_BUSY {
            cases.push((format!("{mark}\n│ > Type your message... │"), false));
        }
        let marks = words("busy_markers");
        assert!(!marks.is_empty());
        for mark in marks {
            cases.push((format!("{mark}\n│ > │"), false));
            cases.push((format!("{mark}\n> Enter a prompt"), false));
            cases.push((format!("\x1b[2m{mark}\x1b[0m\n{ghost}"), false));
        }
        for (screen, idle) in &cases {
            assert_eq!(service.idle(screen), *idle, "{screen:?}");
        }
        for line in ["│ > │", "❯ "] {
            assert!(service.is_empty_prompt(line), "{line}");
        }
        let raw = "\x1b[38;5;2mgreen\x1b[0m \x1b[38;2;1;2;3;2mdim\x1b[22m plain\u{a0}end";
        let decoded = decode(raw, false);
        assert_eq!(
            (&*decoded.0, &*decoded.1),
            ("green dim plain end", "green  plain end")
        );
        // 38;5;2 is a palette index, not the faint attribute.
        assert_eq!(decode("\x1b[38;5;2mkept\x1b[0m", false).1, "kept");

        let busy = format!("Working (6m • esc to interrupt) {ask}");
        let dimmed = format!("\x1b[1mWorking\x1b[0m (esc to interrupt)\n\x1b[2m{ask}\x1b[0m");
        let mut cases = vec![
            // Screen, head, urgent, seconds since the last notice; may it be told now.
            (busy.clone(), true, true, 30, true),
            (busy.clone(), true, false, 119, false),
            (busy.clone(), true, false, 120, true),
            (busy.clone(), false, true, 999, false),
            (
                busy.replace("Ask Codex to do anything", "draft"),
                true,
                true,
                999,
                false,
            ),
            (dimmed.clone(), false, true, 1_000_000, false),
            (dimmed, true, true, 0, true),
        ];
        for mark in [
            "Conversation interrupted",
            "esc to cancel",
            "Enter to submit",
            "Queued message",
            "Compacting context",
        ] {
            cases.push((format!("{mark} {busy}"), true, true, 999, false));
        }
        for (screen, head, urgent, elapsed, told) in cases {
            let found = service.can_notify(&screen, head, urgent, elapsed);
            assert_eq!(found, told, "{screen:?} {head} {urgent} {elapsed}");
        }
        let stalled = format!("{ask} Goal stalled (/goal resume)");
        for (screen, held) in [
            (stalled.clone(), true),
            (format!("Conversation interrupted {stalled}"), false),
            (stalled.replace("stalled", "paused"), false),
            (
                format!("\x1b[31mGoal stalled (/goal resume)\x1b[0m\n{ask}"),
                true,
            ),
        ] {
            assert_eq!(service.stalled(&screen), held, "{screen:?}");
        }

        // A head in a visible turn, whose client shows no goal footer.
        let turn = "Reviewing (5m • esc to interrupt)\n• Queued follow-up inputs\nshift+← edit last queued message\n› Ask Codex to do anything\nGPT medium · ~/work · Investigate worker\nleases\n← for agents · ? for shortcuts";
        let empty = format!("{ask}\nPursuing goal");
        let draft = empty.replace("Ask Codex to do anything", REFILL_WAKE);
        let footer = "Model · /work · MiOS AI\nworkspace\ntab to queue message   Pursuing";
        let wrapped = draft.replace("Pursuing", footer);
        let bare = wrapped
            .replace(REFILL_WAKE, "Ask Codex to do anything")
            .replace("tab to queue message", "← for agents");
        #[rustfmt::skip]
        let mut cases = vec![
            (turn.to_owned(), false, true),
            (turn.replace("esc to interrupt", "finished"), false, false),
            (turn.replace("Ask Codex to do anything", "my pending edit"), false, false),
            (format!("Approval request\n{turn}"), false, false),
            (wrapped.clone(), true, true),
            (bare.clone(), false, true),
            (bare.replace("← for agents", "unknown footer"), false, false),
            (wrapped.replace("Model · /work · MiOS AI", "user draft"), true, false),
            (draft.replace("pauses.", "pauses. edited"), true, false),
            (ask.into(), false, false),
            (draft.replace("Pursuing", "extra line\nPursuing"), true, false),
        ];
        for block in [
            "Compacting context",
            "Reviewing approval request",
            "Goal paused",
            "Queued message",
            "Messages to be submitted",
            "Conversation interrupted",
            "Esc to cancel",
        ] {
            cases.push((format!("{block}\n{empty}"), false, false));
        }
        for (screen, own, held) in cases {
            assert_eq!(wake_screen(&screen, own), held, "{own} {screen:?}");
        }

        for (sizes, held) in [
            (&[(14, 8), (69, 9)][..], true),
            (&[(41, 8), (42, 9)], false),
        ] {
            assert_eq!(distorted(sizes), held, "{sizes:?}");
        }

        // Every catalogued client that can run as an interactive worker or head can be woken.
        let workspace = vendor().at("mcp.tmux.workspace").unwrap();
        let takes_prompt = |name: &str| {
            ["head.prompt_args", "worker_prompt_args"]
                .iter()
                .any(|key| workspace.at(key).is_some_and(|args| args.has(name)))
        };
        let tools = vendor().get("agent_cli").unwrap().list("tools").iter();
        let tools = tools.filter(|row| flag(row, "mcp") && row.s("kind") != "cloud");
        let names: Vec<&str> = tools.map(|row| row.s("name")).collect();
        let mut names = names
            .into_iter()
            .filter(|name| takes_prompt(name))
            .peekable();
        assert!(names.peek().is_some());
        for name in names {
            assert!(service.wake.has(name), "{name}");
        }
        assert!(!typed_kinds().is_empty());
    }
    /// The shipped client kinds that are woken by typing.
    fn typed_kinds() -> Vec<&'static str> {
        let wake = policy().get("wake").unwrap().rows().iter();
        let typed = wake.filter(|row| row.1.as_str() == Some("type"));
        typed.map(|row| row.0.as_str()).collect()
    }

    fn notices_name_panes_and_tasks_but_no_prose() {
        let (_dir, service) = service_of(vendor());
        let slot = obj! { "workerId" => "w", "paneId" => "%3", "taskId" => "task", "source" => "fleet", "isAlive" => true };
        let team = [worker("w", "%3", "codex", "task")];
        let bad = |key: &str, value: Json| vec![slot.clone().with(&obj! { key => value })];
        for (head, slots, shown) in [
            (
                "%1",
                vec![slot.clone(), slot.clone()],
                "1/1 worker panes matched [%3]",
            ),
            ("%0", vec![slot.clone()], "unavailable"),
            ("%1", bad("workerId", "other".to_json()), "0/1 worker panes"),
            ("%1", bad("paneId", "%4".to_json()), "0/1 worker panes"),
            ("%1", bad("source", "helper".to_json()), "0/1 worker panes"),
            ("%1", bad("taskId", "other".to_json()), "0/1 worker panes"),
            ("%1", bad("isAlive", false.to_json()), "0/1 worker panes"),
        ] {
            let snapshot = obj! { "visible" => true, "headPane" => head, "slots" => slots };
            let found = slot_summary(&snapshot, "%1", &team).0;
            assert!(found.contains(shown), "{shown}: {found}");
        }
        let many: Vec<Worker> = (0..25)
            .map(|n| worker(&n.to_string(), &format!("%{n}"), "codex", "task"))
            .collect();
        let slots = many[..24].iter().map(|w| {
            slot.clone()
                .with(&obj! { "workerId" => w.id, "paneId" => w.slot.pane })
        });
        let slots: Vec<Json> = slots.collect();
        let snapshot = obj! { "visible" => true, "headPane" => "%1", "slots" => slots };
        assert_eq!(slot_summary(&snapshot, "%1", &many).1, "Bound 24/25.");

        // Live claims with evidence count; nobody else's do.
        let two = [
            worker("one", "%8", "codex", "a"),
            worker("two", "%7", "codex", "b"),
        ];
        for (owner, evidence, done, missing) in [
            ("one", "", 0, 1),
            ("one", "tests and release receipts", 1, 0),
            ("other", "tests and release receipts", 0, 0),
        ] {
            let a =
                obj! { "status" => "done", "owner" => owner, "verification_evidence" => evidence };
            let rows = json(
                r#"{"b": {"status": "pending", "owner": "two"}, "c": {"status": "pending"}, "d": {"status": "pending", "owner": "other"}}"#,
            );
            let state = arr![
                json(r#"[{"id": "c"}, {"id": "d"}]"#),
                rows.with(&obj! { "a" => a })
            ];
            let found = task_progress(&two, &Registry::new(&state).unwrap()).0;
            assert_eq!(found, format!("Registry sample: {done} attached tasks marked done with evidence, {missing} missing evidence, 1 unowned candidates before scope checks."));
        }

        let blocked =
            json(r#"{"mcp_verified": true, "native_goal": "goal_dispatch_deferred_blocked"}"#);
        assert_eq!(activity(&blocked), "blocked");
        let mut many: Vec<Worker> = (0..20)
            .map(|n| waiting(&n.to_string(), &format!("%{n}"), "t"))
            .collect();
        many.iter_mut().for_each(|w| w.activity = "blocked");
        many[0].activity = "running";
        let ready: Vec<&str> = many
            .iter()
            .map(|w| &*w.id)
            .filter(|id| *id != "1")
            .collect();
        let shown = recovery_prompt(&many, &ready, 2, 4, "");
        assert!(shown.chars().count() < 400, "{shown}");
        for part in [
            "--worker-recovery",
            "mios_agent_plan",
            "+6",
            "Honor pauses",
            "Review --worker-next",
            "Only reply with new resolutions",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(!shown.contains("%0,") && !shown.contains("%1,"), "{shown}");

        // A reviewed completion is named beside the blockers, only for this very launch.
        let mut team = [waiting("w", "%9", "t"), waiting("b", "%4", "t")];
        (team[0].activity, team[1].activity) = ("done", "blocked");
        team[0].launch = Some("current-launch".into());
        let row = json(
            r#"{"worker_id": "w", "pane": "%9", "launch_id": "current-launch", "from_task_id": "original", "checkout": "updated", "acknowledged": true}"#,
        );
        let snapshot = |row: Json| obj! { "waiting" => arr![row], "completed" => arr![arr!["w", "original", "current-launch"]] };
        let hint = rotation_review(&snapshot(row.clone()), &team, &["w", "b"]);
        let shown = recovery_prompt(&team, &["w", "b"], 1, 2, &hint);
        for part in ["Review %9", "Blocked %4", "before release"] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(
            !shown.contains("first") && !shown.contains("original"),
            "{shown}"
        );
        assert_eq!(rotation_review(&snapshot(row.clone()), &team, &["b"]), "");
        assert_eq!(rotation_review(&NONE, &team, &["w", "b"]), "");
        for (key, value) in [
            ("checkout", "edit-conflict".to_json()),
            ("acknowledged", false.to_json()),
            ("launch_id", "stale".to_json()),
            ("from_task_id", "other".to_json()),
            ("pane", "%44".to_json()),
        ] {
            let old = snapshot(row.clone().with(&obj! { key => value }));
            assert_eq!(rotation_review(&old, &team, &["w", "b"]), "", "{key}");
        }

        for text in [
            REFILL_WAKE,
            &prompt(true, 0),
            &prompt(true, 1),
            &prompt(true, 2),
        ] {
            assert!(
                text.contains("/goal <current_task_id> <objective>"),
                "{text}"
            );
            assert!(text.contains("Honor pauses"), "{text}");
        }
        assert!(prompt(true, 0).contains("No new authority"));
        assert!(!prompt(false, 0).contains("/goal"));
        let mut checks: Vec<(String, String)> = (0..25)
            .map(|n| (String::new(), format!("%{n} refill-review")))
            .collect();
        checks.push((String::new(), "%3 5m-receipt-pending".into()));
        let shown = compact_checks(&checks);
        let panes: Vec<String> = (0..25).map(|n| format!("%{n}")).collect();
        assert!(shown.chars().count() < 220, "{shown}");
        for part in ["%3 5m-receipt-pending", "Never replay", &panes.join(",")] {
            assert!(shown.contains(part), "{part}: {shown}");
        }

        // Another claim of a worker is reported, never taken for its assignment.
        let team = [waiting("w", "%3", "orig")];
        let task = |status: &str, owner: &str| obj! { "owner" => owner, "status" => status, "title" => "private text" };
        let rows = obj! {
            "orig" => task("pending", "w"), "next" => task("pending", "w"), "hold" => task("paused", "w"),
            "done" => task("completed", "w"), "foreign" => task("pending", "other"),
        };
        let state = arr![arr![obj! { "id" => "next" }], rows];
        let review = claim_review(&team, &Registry::new(&state).unwrap());
        assert_eq!(
            review.dumps(false, true),
            r#"{"w": {"pane": "%3", "launch": "orig", "claims": [{"id": "next", "number": null, "status": "pending", "eligible": true}, {"id": "hold", "number": null, "status": "paused", "eligible": false}]}}"#
        );
        assert!(review_hint(&review).contains("1 with multiple"));
        assert_eq!(review_hint(&obj! {}), "");

        // A verified handoff moves the progress count, not the slot.
        let state = json(r#"{"agents": {"w": {"parent_agent_id": "h", "expires": 100000000000}}}"#);
        let row = json(
            r#"{"worker_id": "w", "task_id": "orig", "current_task_id": "next", "cli_pid": 12, "execution": "headless", "mcp_verified": true, "verified_reviewer_pid": 12, "handoff_capable_pid": 12}"#,
        );
        let slot = || worker("w", "%3", "headless-waiting", "orig").slot;
        let old = row.clone().with(&obj! { "handoff_capable_pid" => 11 });
        for (row, key, current) in [
            (&old, "h", None),
            (&row, "wrong", None),
            (&row, "h", Some("next")),
        ] {
            let bound = bind(row, &state, key, slot());
            assert_eq!(bound.current.as_deref(), current, "{key}");
            assert_eq!(bound.slot.task, "orig");
        }
        let team = [bind(&row, &state, "h", slot())];
        for (owner, status, evidence, done) in [
            ("w", "pending", "", 0),
            ("w", "done", "new", 1),
            ("", "done", "new", 0),
        ] {
            let next =
                obj! { "owner" => owner, "status" => status, "verification_evidence" => evidence };
            let orig =
                obj! { "owner" => "w", "status" => "done", "verification_evidence" => "prior" };
            let state = arr![arr![], obj! { "orig" => orig, "next" => next }];
            let registry = Registry::new(&state).unwrap();
            let found = task_progress(&team, &registry).0;
            assert!(found.contains(&format!("{done} attached tasks")), "{found}");
            if status == "pending" {
                let review = claim_review(&team, &registry);
                assert_eq!(review.get("w").unwrap().s("current"), "next");
                assert!(review_hint(&review).contains("1 explicitly bound"));
            }
        }

        let sent = mail(&[("head", "worker", 0, "queued", "n")]);
        let read = mail(&[("head", "worker", 0, "received", "n")]);
        for (rows, dest, source, held) in [
            (&sent, "worker", "head", 1),
            (&sent, "head", "worker", 0),
            (&sent, "worker", "other", 0),
            (&read, "worker", "head", 0),
        ] {
            assert_eq!(
                pending(rows, dest, &[source]).len(),
                held,
                "{dest} {source}"
            );
        }

        // One busy or paused mailbox does not hold back the others.
        let mut team =
            ["fresh", "queued", "paused", "overdue", "busy"].map(|id| waiting(id, "%3", "t"));
        team[4].slot.kind = "headless-running".into();
        let mut state = relay(
            &["paused"],
            mail(&[
                ("h", "fresh", 9999, "received", ""),
                ("h", "queued", 1, "queued", ""),
                ("h", "overdue", 1, "received", ""),
            ]),
        );
        put(&mut state, "paused", "paused", true);
        assert_eq!(
            service.wake_candidates("h", &team, &state, 10_000),
            ["overdue"]
        );
    }

    fn samples_are_fair_fresh_and_private() {
        let (_dir, fake, mut service) = faked();
        let none = arr![arr![], obj! {}];
        let empty = Registry::new(&none).unwrap();
        // The oldest unanswered report keeps its place when new evidence arrives.
        let team = [
            waiting("later", "%0", "later"),
            waiting("first", "%1", "first"),
        ];
        let mut rows = vec![
            ("later", "h", 1, "received", "1"),
            ("first", "h", 2, "received", "2"),
            ("h", "later", 3, "received", "3"),
            ("later", "h", 4, "received", "4"),
            ("first", "h", 5, "received", "5"),
        ];
        for order in [
            &[("first", 2, "5"), ("later", 4, "4")][..],
            &[("later", 4, "4")],
        ] {
            let snapshot =
                service.review_snapshot("h", &team, &relay(&["h"], mail(&rows)), &empty, 10);
            let found: Vec<_> = snapshot
                .list("waiting")
                .iter()
                .map(|r| {
                    (
                        r.s("worker_id"),
                        r.int("waiting_since").unwrap(),
                        r.s("report_id"),
                    )
                })
                .collect();
            assert_eq!(found, order);
            rows.push(("h", "first", 6, "received", "6"));
        }

        let task = |id: &str, owner: Option<&str>, status: &str| {
            obj! { "id" => id, "owner" => owner, "status" => status, "title" => "private text", "priority" => "P1", "size" => "S" }
        };
        let registry = |active: &str| {
            arr![
                json(r#"[{"id": "blocked"}, {"id": "next"}]"#),
                obj! {
                    "active" => task("active", Some("w"), active), "next" => task("next", None, "pending"),
                    "blocked" => task("blocked", Some("w"), "pending"),
                }
            ]
        };
        let report = ("w", "h", 9, "received", "r");
        let mut team = [waiting("w", "%3", "orig")];
        team[0].current = Some("active".into());
        for (active, changed, extra, held) in [
            ("pending", 0.0, None, true),
            ("pending", 9.0, None, false),
            ("pending", 0.0, Some(("h", "w", 11, "queued", "r")), false),
            ("pending", 0.0, Some(("h", "w", 11, "received", "r")), false),
            ("paused", 0.0, None, false),
        ] {
            team[0].changed = changed;
            let state = registry(active);
            let mail = mail(
                &[Some(report), extra]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
            );
            let snapshot = service.review_snapshot(
                "h",
                &team,
                &relay(&["h", "w"], mail),
                &Registry::new(&state).unwrap(),
                10,
            );
            let shown = snapshot.dumps(false, true);
            assert_eq!(
                !snapshot.list("waiting").is_empty(),
                held,
                "{active} {changed} {extra:?}"
            );
            assert!(!shown.contains("private text"));
            if held {
                let row = &snapshot.list("waiting")[0];
                assert_eq!(
                    (row.s("from_task_id"), row.has("task_id")),
                    ("active", false)
                );
                let next: Vec<&str> = snapshot
                    .list("candidates")
                    .iter()
                    .map(|t| t.s("id"))
                    .collect();
                assert_eq!(next, ["next"]);
            }
        }
        // It is sampled once per head interval and written for the owner only.
        team[0].changed = 0.0;
        *fake.registry.borrow_mut() = Some(registry("pending"));
        let state = relay(&["h", "w"], mail(&[report]));
        let head = worker("h", "%0", "codex", "head").slot;
        let taken = service
            .refresh_review("h", &team, &head, &state, 10)
            .unwrap();
        let held = service.refresh_review("h", &team, &head, &state, 11);
        assert_eq!(held.as_ref(), Some(&taken));
        assert_eq!(fake.samples.get(), 1);
        let files = fs::read_dir(&service.state).unwrap();
        let files: Vec<PathBuf> = files.map(|entry| entry.unwrap().path()).collect();
        let [file] = &files[..] else {
            panic!("{files:?}")
        };
        assert!(file
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("refill-"));
        assert_eq!(fs::metadata(file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(read(file).unwrap(), taken);
        let rows = registry("pending");
        let again = service.review_snapshot("h", &team, &state, &Registry::new(&rows).unwrap(), 10);
        assert_eq!(taken, again);
        assert_eq!(taken.list("waiting").len(), 1);
        // A blocked claim store is named in the next one; without a store the sample is dropped.
        fake.issues.set(Some("peer_roster_stale".into()));
        let again = service
            .refresh_review("h", &team, &head, &state, 1000)
            .unwrap();
        assert_eq!(
            again.list("claim_blockers"),
            ["peer_roster_stale".to_json()]
        );
        assert_eq!(again.s("registry"), "/nonexistent/tasks.jsonl");
        *fake.registry.borrow_mut() = None;
        for now in [2000, 2001] {
            assert!(service
                .refresh_review("h", &team, &head, &state, now)
                .is_none());
        }

        // A client that is woken by typing is reviewed too, and so is a finished task whose report was read.
        let rows = registry("completed");
        for (kind, status, waits, done) in [
            ("agy", "received", 1, 1),
            ("agy", "queued", 1, 0),
            ("codex", "received", 0, 0),
        ] {
            let mut team = team.clone();
            team[0].slot.kind = kind.into();
            let state = relay(&["h", "w"], mail(&[("w", "h", 9, status, "r")]));
            let shown =
                service.review_snapshot("h", &team, &state, &Registry::new(&rows).unwrap(), 10);
            let found = (shown.list("waiting").len(), shown.list("completed").len());
            assert_eq!(found, (waits, done), "{kind} {status}");
            // A report alone asks for a review, also without a shortlist.
            let bare = shown.with(&obj! { "candidates" => arr![] });
            let (tag, hint) = roadmap_hint(&bare);
            assert_eq!(
                (tag.is_empty(), &*hint),
                (waits == 0, ""),
                "{kind} {status}"
            );
        }

        // Finished work without mail asks once per shortlist; only a number may be named.
        let mut team = [waiting("w", "%3", "old")];
        team[0].activity = "done";
        let hint = |number: Json, owner: Option<&str>, paused: bool, now: i64| {
            let row = obj! { "id" => "next", "number" => number, "status" => "pending", "title" => "private", "owner" => owner };
            let rows = arr![arr![row], obj! { "next" => row }];
            let mut state = relay(&["h", "w"], vec![]);
            put(&mut state, "w", "paused", paused);
            let registry = Registry::new(&rows).unwrap();
            roadmap_hint(&service.review_snapshot("h", &team, &state, &registry, now))
        };
        let (tag, shown) = hint(110.to_json(), None, false, 30);
        assert!(!tag.is_empty() && shown.contains("110") && !shown.contains("private"));
        assert_eq!(hint(110.to_json(), None, false, 60).0, tag);
        assert_ne!(hint(120.to_json(), None, false, 90).0, tag);
        for (number, owner, paused) in [
            (120.to_json(), None, true),
            (120.to_json(), Some("peer"), false),
            ("untrusted".to_json(), None, false),
        ] {
            assert_eq!(
                hint(number, owner, paused, 120),
                Default::default(),
                "{owner:?} {paused}"
            );
        }
    }

    fn only_proved_panes_are_named_and_repaired() {
        let (dir, fake, mut service) = faked();
        // A lost role comes back only for the live adapter of this launch and head.
        let row = json(
            r#"{"worker_id": "w", "execution": "headless", "mcp_verified": true, "cli_pid": 12, "verified_reviewer_pid": 12, "pane": "%2", "launch_id": "a", "bootstrap_pid": 9, "head_pane": "%1"}"#,
        );
        let set = "set-option -p -t %2 @mios-agent-role worker";
        let far = 100_000_000_000_i64;
        #[rustfmt::skip]
        let cases = [
            ("0|9||a|a|%1", "h", 12, far, true, true),
            ("0|9||a|a|%1", "h", 12, far, false, true),
            ("0|9|head|a|a|%1", "h", 12, far, false, false),
            ("0|10||a|a|%1", "h", 12, far, false, false),
            ("0|9||a|b|%1", "h", 12, far, false, false),
            ("0|9||a|a|%1", "other", 12, far, false, false),
            ("0|9||a|a|%1", "h", 13, far, false, false),
            ("0|9||a|a|%1", "h", 12, 0, false, false),
        ];
        for (witness, key, cli, expires, dry, held) in cases {
            fake.answers(move |_, _| witness.into());
            let agent = obj! { "parent_agent_id" => "h", "expires" => expires };
            let state = obj! { "agents" => obj! { "w" => agent } };
            let row = row.clone().with(&obj! { "cli_pid" => cli });
            assert_eq!(
                service.restore_role(&row, &state, key, dry).unwrap(),
                held,
                "{witness} {key} {cli}"
            );
            assert_eq!(
                fake.sent(),
                vec![set; usize::from(held && !dry)],
                "{witness}"
            );
        }

        // The state of the head's own pane is read from its screen.
        for (screen, state) in [
            ("Thinking...\n> ", "running"),
            ("Running tool read_file\n│ > │", "running"),
            ("Streaming · Press Esc", "running"),
            ("Allow once\n> Type your message", "blocked"),
            ("Allow always\n> Enter a prompt", "blocked"),
            ("Waiting for permission\n❯ ", "blocked"),
            ("Goal stalled (/goal resume)\n│ > │", "blocked"),
            ("│ > Type your message... │", "waiting"),
            ("❯ Try \"refactor\"", "waiting"),
            ("> Ask anything", "waiting"),
        ] {
            fake.answers(move |_, args| match args[0] {
                "list-panes" => "%1|head||||unknown||Old".into(),
                "capture-pane" => screen.into(),
                _ => String::new(),
            });
            let none = arr![arr![], obj! {}];
            let registry = Registry::new(&none).unwrap();
            service.sync_titles("%1", "h", &[], &registry, &[]).unwrap();
            let line = format!("set-option -p -t %1 @mios-agent-state {state}");
            assert!(fake.sent().contains(&line), "{screen}");
        }

        // A receipt names the client when the pane does not; an adopted chat is not a worker.
        let (pid, cwd) = own();
        let start = process_identity(pid).unwrap().1;
        fs::create_dir(service.state.join("worker-launches")).unwrap();
        let (active, adopted) = ("a".repeat(64), "b".repeat(64));
        for (launch, id, pane, agent, taken) in [
            (&active, "w-fallback", "%2", "claude", false),
            (&adopted, "w-adopted", "%3", "agy", true),
        ] {
            let receipt = obj! {
                "state" => "cli_started", "head_id" => "head-g1", "head_pane" => "%1", "generation" => "g1",
                "socket" => "/run/tmux/sock", "window" => "@1", "bootstrap_pid" => pid, "bootstrap_start" => start,
                "cli_pid" => pid, "execution" => "interactive", "task_id" => "task-1", "worktree" => cwd,
                "worker_id" => id, "pane" => pane, "launch_id" => launch, "agent" => agent, "adopted" => taken,
            };
            let file = service.state.join(format!("worker-launches/{launch}.json"));
            fs::write(file, receipt.dumps(false, true)).unwrap();
        }
        fake.answers(|_, _| "/run/tmux/sock\n".into());
        let panes = [
            format!("%1|head|agy|{pid}|0|%1|||"),
            format!("%2|worker||{pid}|0||{active}|%1|{active}"),
            format!("%3|worker|agy|{pid}|0||{adopted}|%1|{adopted}"),
        ];
        let panes: Vec<Vec<&str>> = panes.iter().map(|row| row.split('|').collect()).collect();
        let entry = obj! { "expires" => far, "runtime_pid" => pid, "runtime_start" => start };
        let state = obj! { "agents" => obj! { "head-g1" => entry.clone() } };
        let found = service.recipient(&panes[0], &panes, &state, "head", true);
        let (key, team, head) = found.unwrap().unwrap();
        assert_eq!((&*key, &*head.pane, &*head.kind), ("head-g1", "%1", "agy"));
        let team: Vec<_> = team.iter().map(|w| (&*w.id, &*w.slot.kind)).collect();
        assert_eq!(team, [("w-fallback", "claude")]);
        // Its renewal starts while every bounded try still fits before the end.
        let tries = service.head_every + service.attempts * service.retry;
        for (period, left, due) in [
            (1, tries - 60, true),
            (1, tries + 60, false),
            (tries + 200, tries + 60, true),
            (1, -60, true),
        ] {
            service.period = period;
            let entry = entry
                .clone()
                .with(&obj! { "expires" => now() as i64 + left });
            let state = obj! { "agents" => obj! { "head-g1" => entry } };
            let found = service.recipient(&panes[0], &panes, &state, "head", true);
            let (_, team, head) = found.unwrap().unwrap();
            assert_eq!(head.expiry.is_some(), due, "{period} {left}");
            assert_eq!(team.is_empty(), left < 0, "only a live head has a roster");
        }

        // What waits in a pane is reported, and only a client with a queue is ever answered.
        let stalled = "Goal stalled (/goal resume)\n│ > Type your message... │";
        let ask = "Allow the mios-control MCP server to run tool \"system_status\"? Allow once | Allow always";
        let goal = "› Ask Codex to do anything Goal stalled (/goal resume)";
        let action = "[ ! ] Action Required | Worker";
        let other = dir.path().to_str().unwrap();
        let mut cases = vec![
            ("codex", "Worker", goal, &*cwd, pid, "goal-stalled task-1"),
            ("codex", "Worker", goal, &cwd, 1, ""),
            ("codex", "Worker", "", &cwd, pid, ""),
        ];
        for kind in ["agy", "claude", "gemini", "opencode", "copilot"] {
            cases.extend([
                (kind, "Worker", stalled, &*cwd, pid, "goal-stalled task-1"),
                (kind, action, ask, &cwd, pid, "system_status "),
                (kind, "Worker", "Allow once", other, pid, ""),
                (kind, "Worker", "Allow once", &cwd, 1, ""),
            ]);
        }
        for (kind, title, screen, cwd, parent, found) in cases {
            fake.looks.set(0);
            fake.answers(move |_, args| match args[0] {
                "display-message" => format!("{title}|0|0|{parent}\n"),
                _ => screen.into(),
            });
            let mut slot = worker("w", "%1", kind, "task-1").slot;
            (slot.pid, slot.cwd) = (pid, cwd.into());
            let alert = service.blocker(&slot, false).unwrap();
            let shown = alert.map_or(String::new(), |(pane, check, stamp)| {
                assert_eq!(pane, "%1");
                format!("{check} {stamp}")
            });
            // The stamp of a question is a digest of its screen.
            let shown = match found.ends_with(' ') {
                true => shown.get(..found.len()).unwrap_or_default(),
                false => &shown,
            };
            assert_eq!(shown, found, "{kind} {screen}");
            assert!(fake.sent().is_empty(), "{kind} {screen}");
            assert!(kind == "codex" || fake.looks.get() == 0, "{kind} {screen}");
        }

        // The grid is repaired once per distortion, and never while a pane is zoomed.
        let ui = obj! { "window" => "@10", "pane" => "%12" };
        let team = [worker("a", "%19", "", ""), worker("b", "%20", "", "")];
        for (zoom, resized) in [("1", 0), ("0", 1), ("0", 0)] {
            fake.answers(move |_, args| match args[0] {
                "display-message" => format!("274x62|274x62|{zoom}|auto|desktop"),
                _ => "%19|14|8|%12\n%20|69|9|%12".into(),
            });
            service.retile(&ui, &team).unwrap();
            assert_eq!(fake.sent(), vec!["resize @10 %12 true"; resized], "{zoom}");
        }
        // Parked workers come back only when the viewport changed in an automatic view.
        let ui = obj! { "window" => "@3", "pane" => "%1" };
        for (view, resized) in [
            ("59x33|59x33|0|auto|portrait", 0),
            ("274x62|59x33|1|auto|portrait", 0),
            ("274x62|59x33|0|compact|compact", 0),
            ("274x62|59x33|0|workers|compact", 0),
            ("274x62|59x33|0|auto|portrait", 1),
            ("180x110|90x30|0|auto|compact", 1),
            ("274x62|152x46|0|auto|workers_expanded", 1),
        ] {
            fake.answers(move |_, _| view.into());
            service.retile(&ui, &team[..1]).unwrap();
            assert_eq!(fake.sent(), vec!["resize @3 %1 true"; resized], "{view}");
        }

        service.record(obj! { "status" => "queued" }).unwrap();
        let file = service.journal();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(read(&file).unwrap(), obj! { "status" => "queued" });

        // The approval reviewer's chat hides nothing; two chats name none.
        let sessions = dir.path().join(".codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let mut open = Vec::new();
        for (n, reviewer, found) in [(1, true, None), (2, false, Some(2)), (3, false, None)] {
            let id = |n: i64| format!("01234567-1234-4321-a123-{n:012}");
            let mut meta =
                obj! { "id" => id(n), "cwd" => cwd, "thread_source" => "user", "source" => "cli" };
            if reviewer {
                meta.put("thread_source", "guardian_review");
                meta.put(
                    "source",
                    obj! { "subagent" => obj! { "other" => "guardian" } },
                );
            }
            let path = sessions.join(format!("rollout-test-{}.jsonl", id(n)));
            fs::write(&path, obj! { "payload" => meta }.dumps(false, true) + "\n").unwrap();
            open.push(File::open(&path).unwrap());
            assert_eq!(chat(dir.path(), pid, &cwd).unwrap(), found.map(id), "{n}");
        }
    }

    /// Queue databases made by SQLite, without a write-ahead log.
    const ONE_CHAT: &str = "53514c69746520666f726d61742033000200010100402020000000030000000200*11 020000000400*11 0100*35 03002e9d980d0000000101b10001b100*323 4d0106172525015f7461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d73287468726561645f69642054455854290d0000000101fb0001fb00*497 0301020f61";
    const EMPTIED: &str = "53514c69746520666f726d61742033000200010100402020000000040000000200*11 020000000400*11 0100*35 04002e9d980d0000000101b10001b100*323 4d0106172525015f7461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d73287468726561645f69642054455854290d00*4 02000001fb00*497 0301020f61";
    const OLD: &str = "53514c69746520666f726d61742033000200010100402020000000030000000200*11 020000000400*11 0100*35 03002e9d980d00000001019a00019a00*300 64010717252501810b7461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d73287468726561645f696420544558542c757064617465645f61745f6d7320494e5445474552290d0000000101f80001f800*494 0601030f026803e8";
    const OLD_AND_NEW: &str = "53514c69746520666f726d61742033000200010100402020000000030000000200*11 020000000400*11 0100*35 03002e9d980d00000001019a00019a00*300 64010717252501810b7461626c657175657565645f6974656d737175657565645f6974656d7302435245415445205441424c45207175657565645f6974656d73287468726561645f696420544558542c757064617465645f61745f6d7320494e5445474552290d0000000201f00001f801f000*484 0602030f02680bb80601030f026803e8";

    fn a_client_queue_gets_one_notice() {
        let (dir, fake, mut service) = faked();
        let queue = service.queues.join("queue_1.sqlite");
        assert!(!service.queue_busy("a", None));
        // Database; chat, stale limit in seconds, busy. Looking changes nothing in the file.
        for (bytes, thread, before, held) in [
            (ONE_CHAT, "a", None, true),
            (ONE_CHAT, "b", None, false),
            (EMPTIED, "a", None, false),
            (OLD, "h", Some(2), true),
            (OLD_AND_NEW, "h", Some(2), false),
            (OLD_AND_NEW, "x", Some(2), false),
        ] {
            fs::write(&queue, unpack(bytes)).unwrap();
            assert_eq!(
                service.queue_busy(thread, before),
                held,
                "{thread} {before:?}"
            );
            assert_eq!(fs::read(&queue).unwrap(), unpack(bytes));
        }

        // A stalled goal reaches the busy head once, when its queue is free.
        let now = 1_000_000;
        let (pid, _) = own();
        let folder = |name: &str| {
            let path = dir.path().join(name);
            fs::create_dir_all(&path).unwrap();
            path.canonicalize().unwrap().to_str().unwrap().to_owned()
        };
        let in_folder = |mut w: Worker| {
            (w.slot.pid, w.slot.cwd) = (pid, folder(w.slot.pane.trim_start_matches('%')));
            w
        };
        let head = in_folder(worker("h", "%0", "codex", "head")).slot;
        let team = [in_folder(worker("w", "%1", "codex", "task"))];
        let told = || {
            let text = fs::read_to_string(dir.path().join("sent")).unwrap_or_default();
            let _ = fs::remove_file(dir.path().join("sent"));
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            lines.chunks(6).map(<[String]>::to_vec).collect::<Vec<_>>()
        };
        let notice = |slot: &Slot, message: &str| {
            [&slot.cwd, "queue", "--thread", "a", "--message", message].map(str::to_owned)
        };
        fake.answers(move |_, args| match (args[0], args[2]) {
            ("display-message", _) if args[3].starts_with("#{pane_title}") => {
                format!("Worker|0|0|{pid}")
            }
            ("display-message", _) => "0".into(),
            ("capture-pane", "%0") => {
                "Working (esc to interrupt) › Ask Codex to do anything".into()
            }
            _ => "› Ask Codex to do anything Goal stalled (/goal resume)".into(),
        });
        let quiet = |service: &mut Service, ids: &[&str]| {
            for id in ["sample:h", "health:h"].iter().chain(ids) {
                service.last.insert(id.to_string(), now);
            }
        };
        let state = relay(&["h"], vec![]);
        fs::write(service.state.join("state.json"), state.dumps(false, true)).unwrap();
        quiet(&mut service, &[]);
        fs::write(&queue, unpack(ONE_CHAT)).unwrap();
        service.serve("h", &team, &head, &state, now, false);
        assert!(told().is_empty() && service.seen.is_empty());
        fs::remove_file(&queue).unwrap();
        service.serve("h", &team, &head, &state, now, false);
        service.last.remove("h");
        service.serve("h", &team, &head, &state, now, false);
        // Without a registry the notice still goes out and says so.
        let message = format!(
            "{} Native slot lookup unavailable. Task registry unavailable. Keep existing claims. Resolve blockers first. Claim the next eligible task only within operator scope. %1 goal-stalled.",
            prompt(true, 0)
        );
        assert_eq!(told(), [notice(&head, &message)]);
        assert_eq!(journal(&service, "h"), ["attempt", "queued"]);
        let text = fs::read_to_string(service.journal()).unwrap();
        let event = strict_json(text.lines().last().unwrap()).unwrap();
        assert_eq!(event.s("registry"), NO_REGISTRY);
        assert_eq!(event.get("claim_review"), Some(&obj! {}));
        // With one, the live claims are in it.
        *fake.registry.borrow_mut() = Some(arr![
            arr![],
            obj! { "task" => obj! { "owner" => "w", "status" => "done", "verification_evidence" => "x" } }
        ]);
        service.seen.clear();
        service.last.remove("h");
        service.serve("h", &team, &head, &state, now, false);
        let sent = told();
        assert!(
            sent[0][5].contains("Done 1, unverified 0, unowned 0."),
            "{sent:?}"
        );

        // Unread mail is told once, to its own recipient only and without head checks; a client
        // without a queue gets the typed line and a headless one nothing.
        let (dir, fake, mut service) = faked();
        let ask = "│ > Type your message... │";
        fake.answers(move |fake, args| {
            let pane = args.get(2).copied().unwrap_or_default();
            match (args[0], pane) {
                ("display-message", _) if args[3].starts_with("#{pane_title}") => {
                    format!("T|0|0|{pid}")
                }
                ("display-message", "%3") => "%3|0|0|worker|%0|%0|120".into(),
                ("display-message", _) => "0".into(),
                ("capture-pane", "%3") => match &*fake.draft.borrow() {
                    Some(draft) => format!("│ > {draft} │"),
                    None => ask.into(),
                },
                ("capture-pane", _) => "› Ask Codex to do anything".into(),
                _ => String::new(),
            }
        });
        let team = [
            in_folder(worker("wc", "%2", "codex", "t1")),
            in_folder(worker("wa", "%3", "agy", "t2")),
            in_folder(worker("wh", "%4", "headless-waiting", "t3")),
        ];
        let state = relay(
            &["h"],
            mail(&[
                ("h", "wc", now - 5, "queued", "m-codex"),
                ("h", "wa", now - 5, "queued", "m-agy"),
                ("h", "wh", now - 5, "queued", "m-hl"),
            ]),
        );
        fs::write(service.state.join("state.json"), state.dumps(false, true)).unwrap();
        quiet(&mut service, &["h"]);
        let told = || fs::read_to_string(dir.path().join("sent")).unwrap();
        for _ in 0..2 {
            service.serve("h", &team, &head, &state, now, false);
            let sent = notice(&team[0].slot, &prompt(false, 1)).join("\n") + "\n";
            assert_eq!(told(), sent);
            service.last.remove("wc");
        }
        let text = policy().s("wake_text");
        assert_eq!(
            fake.sent(),
            [
                format!("send-keys -t %3 -l {text}"),
                "send-keys -t %3 Enter".into()
            ]
        );
        assert_eq!((service.seen.len(), journal(&service, "wh").len()), (1, 0));
    }
    /// A head with a running child as its server; the child ends with the pipe that this returns.
    fn headed(kind: &str) -> (Slot, Json, std::process::Child) {
        let (pid, cwd) = own();
        let server = Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let child = i64::from(server.id());
        let mut head = worker("h", "%1", kind, "head").slot;
        (head.pid, head.cwd, head.generation) = (pid, cwd, "g1".into());
        let entry = obj! {
            "expires" => 100_000_000_000_i64, "runtime_pid" => child, "runtime_start" => process_identity(child).unwrap().1,
        };
        (head, entry, server)
    }
    /// What tmux says of that head's pane.
    fn of_head(format: &str, kind: &str) -> String {
        let pid = own().0;
        let fields = format.split('|').map(|field| match field {
            "#{pane_dead}" | "#{pane_in_mode}" => "0".into(),
            "#{pane_pid}" => pid.to_string(),
            "#{@mios-agent-role}" => "head".into(),
            "#{@mios-agent-kind}" => kind.into(),
            "#{pane_id}" | "#{@mios-workspace-head}" => "%1".into(),
            "#{pane_width}" => "120".into(),
            _ => String::new(),
        });
        fields.collect::<Vec<String>>().join("|")
    }
    fn a_stalled_head_gets_one_line_it_owns() {
        let (_dir, fake, mut service) = faked();
        let queue = service.queues.join("queue_1.sqlite");
        fs::write(&queue, unpack(OLD)).unwrap();
        *fake.chats.borrow_mut() = vec![Some("h")];
        let empty = "› Ask Codex to do anything\nPursuing goal";
        let bare = empty.replace("Ask Codex to do anything", REFILL_WAKE);
        let hinted = bare.replace(
            "Pursuing",
            "Model · /work · MiOS AI\nworkspace\ntab to queue message   Pursuing",
        );
        // The screen once something was typed.
        let shows = |after: &str| {
            let after = after.to_owned();
            fake.answers(move |fake, args| match args[0] {
                "display-message" => of_head(args[3], "codex"),
                "capture-pane" if fake.sent.borrow().is_empty() => empty.into(),
                "capture-pane" => after.clone(),
                _ => String::new(),
            });
        };
        let (mut head, entry, mut server) = headed("codex");
        let key = "head-g1";
        let with = |extra: Json, mail: Vec<Json>| {
            obj! { "agents" => obj! { key => entry.clone().with(&extra), "w" => obj! {} }, "messages" => mail }
        };
        let idle = waiting("w", "%3", "orig");
        let busy = worker("busy", "%4", "headless", "another");
        let evidence = service.evidence;
        let tick = |service: &mut Service, team: &[Worker], head: &Slot, state: &Json, now: i64| {
            let file = service.state.join("state.json");
            fs::write(file, state.dumps(false, true)).unwrap();
            service.wake_stalled(key, team, head, state, now);
        };
        let line = format!("send-keys -t %1 -l {REFILL_WAKE}");
        let sent = |tab: bool| [&line[..], "send-keys -t %1 Tab"][..1 + usize::from(tab)].to_vec();

        shows(&bare);
        let paused = with(obj! { "paused" => true }, vec![]);
        let expired = with(obj! { "expires" => 1 }, vec![]);
        let unread = with(obj! {}, mail(&[(key, "w", 0, "queued", "")]));
        for state in [&paused, &expired, &unread] {
            tick(
                &mut service,
                std::slice::from_ref(&idle),
                &head,
                state,
                10_000,
            );
            assert!(fake.sent().is_empty() && service.last.is_empty());
        }
        // A busy colleague holds nobody back. Without the hint that Tab queues it, the line is not
        // submitted, and after the evidence time it is given up, not typed again.
        let both = [idle.clone(), busy];
        let state = with(obj! {}, mail(&[(key, "busy", 9999, "received", "")]));
        for now in [10_000, 10_000, 10_000 + evidence - 1, 10_000 + evidence] {
            assert_eq!(
                service.drafts.contains_key(key),
                now > 10_000 || !fake.sent.borrow().is_empty()
            );
            tick(&mut service, &both, &head, &state, now);
            assert_eq!(*fake.sent.borrow(), sent(false));
        }
        assert!(!service.drafts.contains_key(key));
        assert_eq!(
            journal(&service, key),
            ["wake-attempt", "feeder-draft-blocked"]
        );
        fake.sent();
        service.last.clear();
        shows(&hinted);
        tick(&mut service, &both, &head, &state, 10_000);
        assert_eq!(fake.sent(), sent(true));
        assert_eq!(journal(&service, key).last().unwrap(), "wake-submitted");

        // A redraw, a pause, mail on its way and a missing queue keep our line; an edited one is no longer ours.
        let team = [idle];
        let state = with(obj! {}, vec![]);
        let compacting = format!("Compacting context\nMaking room to continue.\n{hinted}");
        for edited in [
            "pauses.",
            "pauses. edited",
            "pauses. ",
            "pauses.\nextra line",
        ] {
            service.last.clear();
            shows(&compacting);
            for state in [&state, &paused, &unread, &state] {
                tick(&mut service, &team, &head, state, 10_000);
            }
            fs::remove_file(&queue).unwrap();
            shows(&hinted);
            tick(&mut service, &team, &head, &state, 10_000);
            fs::write(&queue, unpack(OLD)).unwrap();
            assert_eq!(*fake.sent.borrow(), sent(false), "{edited}");
            assert!(service.drafts.contains_key(key), "{edited}");
            for shown in [hinted.replace("pauses.", edited), hinted.clone()] {
                shows(&shown);
                tick(&mut service, &team, &head, &state, 10_000);
            }
            assert_eq!(fake.sent(), sent(edited == "pauses."), "{edited}");
            assert!(!service.drafts.contains_key(key));
        }
        // After a restart, in another generation, process or chat the line is not submitted.
        for change in ["restart", "generation", "start", "chat"] {
            service.last.clear();
            shows(&compacting);
            tick(&mut service, &team, &head, &state, 10_000);
            assert!(service.drafts.contains_key(key), "{change}");
            shows(&hinted);
            match change {
                "restart" => service.last.clear(),
                "generation" => head.generation = "g2".into(),
                "start" => service.drafts.get_mut(key).unwrap().client.1 += 1,
                _ => *fake.chats.borrow_mut() = vec![Some("changed")],
            }
            tick(&mut service, &team, &head, &state, 10_000);
            assert!(!service.drafts.contains_key(key), "{change}");
            assert_eq!(fake.sent(), sent(false), "{change}");
            head.generation = "g1".into();
            *fake.chats.borrow_mut() = vec![Some("h")];
        }
        server.kill().unwrap();
        server.wait().unwrap();
        service.last.clear();
        tick(&mut service, &team, &head, &state, 10_000);
        assert!(fake.sent().is_empty(), "the server is gone");
    }

    /// A head whose registration ends is asked to renew it, a bounded number of times, and gets no work.
    fn an_expiring_head_is_asked_to_renew() {
        for (kind, visible, asked) in [
            ("codex", "› Ask Codex to do anything", true),
            ("agy", "> ", true),
            ("codex", "esc to interrupt", false),
        ] {
            let (dir, fake, mut service) = faked();
            let (_, entry, mut server) = headed(kind);
            let end = now() as i64;
            fake.answers(move |fake, args| match (args[0], &*fake.draft.borrow()) {
                ("list-panes", _) => format!("%1|head|{kind}|{}|0|%1|||", own().0),
                ("display-message", _) => of_head(args[3], kind),
                ("show-options", _) => "set".into(),
                (_, Some(draft)) => format!("> {draft}"),
                _ => visible.into(),
            });
            let state = |until: i64, paused: bool| {
                let entry = entry
                    .clone()
                    .with(&obj! { "expires" => until, "paused" => paused });
                obj! { "agents" => obj! { "head-g1" => entry }, "messages" => mail(&[]) }
            };
            let pass = |service: &mut Service, until, paused| {
                let state = state(until, paused);
                fs::write(service.state.join("state.json"), state.dumps(false, true)).unwrap();
                service.dispatch(&state, false).unwrap();
                fake.draft.take();
                // The next pass comes a retry later.
                service.last.values_mut().for_each(|at| *at = 0);
                if let Some(typed) = service.typed.get_mut("head-g1") {
                    typed.at = 0;
                }
                let sent = fs::read_to_string(dir.path().join("sent")).unwrap_or_default();
                sent.matches(LEASE_WAKE).count()
                    + fake
                        .sent()
                        .iter()
                        .filter(|key| key.ends_with(LEASE_WAKE))
                        .count()
            };
            assert_eq!(
                pass(&mut service, end + 1_000_000, false),
                0,
                "{kind}: far away"
            );
            assert_eq!(pass(&mut service, end - 5, true), 0, "{kind}: paused");
            let tries = service.attempts as usize;
            let mut total = 0;
            for _ in 0..tries + 2 {
                let count = pass(&mut service, end - 5, false);
                total = if kind == "codex" {
                    count
                } else {
                    total + count
                };
            }
            assert_eq!(total, if asked { tries } else { 0 }, "{kind} {visible}");
            // A new process reads from the journal that it has asked enough.
            let seen = std::mem::take(&mut service.seen);
            service.replay().unwrap();
            assert_eq!(service.seen, seen);
            server.kill().unwrap();
            server.wait().unwrap();
            assert_eq!(
                pass(&mut service, end - 6, false),
                if kind == "codex" { total } else { 0 },
                "the server is gone"
            );
        }
    }

    /// A line that was typed but seen too late is submitted later, once, and never typed again.
    fn a_late_line_is_submitted_once() {
        let text = policy().s("wake_text").to_owned();
        let review = format!("{text}{REVIEW}");
        let (rot, other) = ("rotation:1", "rotation:2");
        let start = 1_000_000;
        // How the line was left; the text and receipts later, seconds later, the screen then; keys, held.
        let now_shown = "│ > {} │";
        #[rustfmt::skip]
        let cases = [
            ("ours", &text, vec!["m1"], 5, now_shown, vec!["Enter"], false),
            ("joined by new mail", &text, vec!["m0", "m1"], 5, now_shown, vec!["Enter"], false),
            ("not drawn yet", &text, vec!["m1"], 5, "Thinking...", vec![], true),
            ("a survey is open", &text, vec!["m1"], 5, "│ > {} │\nHow's the CLI experience?", vec![], true),
            ("another text", &review, vec!["m1"], 5, now_shown, vec![], true),
            ("other mail", &text, vec!["m2"], 5, now_shown, vec![], false),
            ("edited", &text, vec!["m1"], 5, "│ > {} x │", vec![], true),
            ("too old", &text, vec!["m1"], 1_000_000, now_shown, vec![], false),
            ("emptied", &text, vec!["m1"], 1000, "│ > │", vec!["-l"], true),
        ];
        for (what, later, ids, wait, screen, keys, held) in cases {
            let (_dir, fake, mut service) = faked();
            let slot = worker("w", "%2", "agy", "t").slot;
            service.deliverable = 2000;
            let shows = |screen: &str| {
                let (screen, text) = (screen.to_owned(), text.clone());
                fake.answers(move |_, args| match args[0] {
                    "display-message" => "%2|0|0|worker|%1|%1|200".into(),
                    _ => screen.replace("{}", &text),
                });
            };
            shows("│ > │");
            let give = |service: &mut Service, ids: &[&str], text: &str, now: i64| {
                let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
                service
                    .deliver_typed("w", &slot, "%1", &ids, text, (now, false))
                    .unwrap()
            };
            assert!(!give(&mut service, &["m1"], &text, start), "{what}");
            fake.sent();
            // The same after a restart that has only the journal.
            let kept = (
                std::mem::take(&mut service.typed),
                std::mem::take(&mut service.last),
            )
                .0;
            service.replay().unwrap();
            let of = |typed: &HashMap<String, Typed>| {
                let (row, draft) = (&typed["w"], typed["w"].draft.clone().unwrap());
                (
                    row.count,
                    row.at,
                    row.ids.clone(),
                    draft.pid,
                    draft.hash,
                    draft.pane,
                    draft.task,
                )
            };
            assert_eq!(of(&kept), of(&service.typed));
            shows(screen);
            give(&mut service, &ids, later, start + wait);
            let sent = fake.sent();
            let sent = sent.iter().filter(|line| line.starts_with("send-keys"));
            let sent: Vec<&str> = sent.map(|line| line.split(' ').nth(3).unwrap()).collect();
            assert_eq!(sent, keys, "{what}");
            assert_eq!(service.typed["w"].draft.is_some(), held, "{what}");
            // A late Enter is no second try, also not for the next process; new mail counts anew.
            if ids == ["m1"] {
                let count = service.typed["w"].count;
                service.typed.clear();
                service.replay().unwrap();
                assert_eq!(service.typed["w"].count, count, "{what}");
            }
        }

        // A head's review wake outlives a changed review, also from a journal without process and text.
        for (pid, hash, first, to, submitted) in [
            (Some(1), Some(sha(&review)), rot, other, true),
            (None, None, rot, rot, true),
            (None, None, rot, other, false),
            (Some(2), Some(sha(&review)), rot, other, false),
            (Some(1), Some(sha(&review)), "m1", other, false),
        ] {
            let (_dir, fake, mut service) = faked();
            let line = format!("│ > {review} │");
            fake.answers(move |_, args| match args[0] {
                "display-message" => "%1|0|0|head|%1||200".into(),
                _ => line.clone(),
            });
            let ids = vec![first.to_owned()];
            let draft = TypedDraft {
                pane: "%1".into(),
                task: "head".into(),
                at: start,
                ids: ids.clone(),
                pid,
                hash,
            };
            service.typed.insert(
                "h".into(),
                Typed {
                    count: 1,
                    at: start,
                    first: start,
                    ids: Some(ids),
                    draft: Some(draft),
                    ..Typed::default()
                },
            );
            let slot = worker("h", "%1", "agy", "head").slot;
            let done = service
                .deliver_typed("h", &slot, "%1", &[to.into()], &review, (start + 5, false))
                .unwrap();
            assert_eq!(done, submitted, "{pid:?} {first} {to}");
            assert_eq!(fake.sent().len(), usize::from(submitted));
        }

        // One client colours its placeholder; it counts as empty only in that client's exact frame.
        let (_dir, fake, service) = faked();
        let rule = "─".repeat(80);
        let hint = "Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
        let frame = |hint: &str, rule: &str| {
            format!(
                "out\n{rule}\n\x1b[94m>\x1b[39m \x1b[90m{hint}\x1b[39m\n{rule}\n? for shortcuts"
            )
        };
        let (short, narrow) = ("─".repeat(50), format!("{}...", &hint[..44]));
        for (meta, shown, reason) in [
            ("agy|2|1|2|80|5", frame(hint, &rule), ""),
            ("agy|2|1|2|50|5", frame(&narrow, &short), ""),
            ("agy|3|1|2|80|5", frame(hint, &rule), "busy"),
            ("agy|2|0|2|80|5", frame(hint, &rule), "busy"),
            ("agy|2|1|2|80|6", frame(hint, &rule), "busy"),
            ("claude|2|1|2|80|5", frame(hint, &rule), "busy"),
            ("agy|2|1|2|80|5", frame("do it", &rule), "input-not-empty"),
            ("agy|2|1|2|80|5", frame(hint, &short), "busy"),
        ] {
            fake.answers(move |_, args| {
                if args[0] == "display-message" {
                    meta.into()
                } else {
                    shown.clone()
                }
            });
            assert_eq!(
                service.wake_blocker(&service.wake_capture("%1").unwrap()),
                reason,
                "{meta}"
            );
        }
    }

    fn a_typed_wake_is_submitted_only_when_the_line_is_ours() {
        let now = 1_000_000;
        let text = policy().s("wake_text");
        let (hint, boxed, ours) = ("❯ Try \"fix\"", "│ > Type your message... │", "│ > {} │");
        let (sent, lost) = (
            ["wake-attempt", "wake-submitted"],
            ["wake-attempt", "wake-unverified input-changed"],
        );
        // Kind, is it the head, its owner, the screens in order; keys, journal, screens looked at (0 = any).
        type Row<'a> = (
            &'a str,
            bool,
            &'a str,
            Vec<&'a str>,
            usize,
            &'a [&'a str],
            usize,
        );
        #[rustfmt::skip]
        let mut cases: Vec<Row> = vec![
            ("claude", false, "%1", vec![hint], 1, &lost, 0),
            ("claude", false, "%1", vec![hint, hint, "Allow once MiOS Workspace"], 1, &lost, 0),
            ("claude", false, "%1", vec!["Thinking...\n❯ "], 0, &["wake-skipped busy"], 0),
            ("claude", false, "%1", vec![hint, "❯ user typed something"], 0, &["wake-attempt", "wake-skipped input-not-empty"], 0),
            ("claude", false, "%999", vec![hint], 0, &["wake-skipped not-owned"], 0),
            ("headless", false, "%1", vec![hint], 0, &[], 0),
            ("headless-waiting", false, "%1", vec![hint], 0, &[], 0),
            // A slow echo is awaited; a question that opens meanwhile ends it.
            ("claude", false, "%1", vec![boxed, boxed, boxed, boxed, ours], 2, &sent, 6),
            ("claude", false, "%1", vec![boxed, boxed, boxed, "Allow once\n│ > Type your message... │"], 1, &lost, 4),
        ];
        for (kind, idle, is_head) in [
            ("agy", boxed, false),
            ("claude", "❯ Try \"fix tests\"", false),
            ("gemini", "> Type your message", false),
            ("opencode", "> Enter a prompt", false),
            ("copilot", "> Ask anything", false),
            ("agy", boxed, true),
            ("claude", "❯ Try \"review\"", true),
        ] {
            cases.push((kind, is_head, "%1", vec![idle, idle, ours], 2, &sent, 0));
        }
        for (kind, is_head, owner, screens, keys, rows, looks) in cases {
            let (_dir, fake, mut service) = faked();
            let what = format!("{kind} {is_head} {owner} {screens:?}");
            let (pane, role, dest, source) = if is_head {
                ("%1", "head", "h", "w")
            } else {
                ("%2", "worker", "w", "h")
            };
            let shown: Vec<String> = screens.into_iter().map(str::to_owned).collect();
            let owner = owner.to_owned();
            fake.answers(move |fake, args| match (args[0], args.get(1)) {
                ("display-message", _) if args[3].starts_with("#{pane_title}") => "T|0|0|1".into(),
                ("display-message", _) => format!("{pane}|0|0|{role}|{owner}|{owner}|120"),
                ("capture-pane", Some(&"-ept")) => {
                    let at = fake.captures.replace(fake.captures.get() + 1);
                    let draft = fake.draft.borrow().clone().unwrap_or_default();
                    shown[at.min(shown.len() - 1)].replace("{}", &draft)
                }
                _ => String::new(),
            });
            let team = [worker("w", "%2", kind, "task-1")];
            let head = worker("h", "%1", if is_head { kind } else { "agy" }, "head").slot;
            let state = relay(
                &["h", "w"],
                mail(&[(source, dest, now - 5, "queued", "m1")]),
            );
            for id in ["sample:h", "health:h", source] {
                service.last.insert(id.into(), now);
            }
            service.serve("h", &team, &head, &state, now, false);
            let wanted = [
                format!("send-keys -t {pane} -l {text}"),
                format!("send-keys -t {pane} Enter"),
            ];
            assert_eq!(fake.sent(), wanted[..keys], "{what}");
            assert_eq!(journal(&service, dest), rows, "{what}");
            assert!(looks == 0 || fake.captures.get() == looks, "{what}");
            assert_eq!(service.journal().exists(), !rows.is_empty(), "{what}");
        }
    }

    /// A private tmux server with the head in %0; dropping it ends the server.
    struct Desk {
        dir: tempfile::TempDir,
        service: Service,
        head_kind: &'static str,
    }
    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = self.service.tm(&["kill-server"]);
        }
    }
    const STUB: &str = r#"stty -echo -icanon; b=$2
d() { s=$b; e=; case $3 in *upper*) s=${b^^};; esac; case $3 in *box*) printf -v s '%-60s' "$s"; e=' │'; p='│ > ';; *) p='> ';; esac
printf '\033[2J\033[H%s\r\n%s' "$1" "$p"; case $3,$b in *ghost*,) printf '\302\240\033[2mold text\033[0m%40s%s' '' "$e";; *) printf %s "$s$e";; esac; }
d "$@"; while IFS= read -rN1 c; do case $c in $'\n') echo "$b" >> "$4"; b=;; *) b+=$c;; esac; d "$@"; done"#;
    impl Desk {
        fn new() -> Desk {
            Desk::of(&strict_json(DATA).unwrap())
        }
        /// Under the shipped policy, with clients of the first kind that is woken by typing.
        fn shipped() -> Desk {
            let mut desk = Desk::of(vendor());
            desk.head_kind = typed_kinds()[0];
            desk
        }
        fn of(data: &Json) -> Desk {
            let (dir, mut service) = service_of(data);
            // `tmux -L` joins the name to its own directory, so this one leads to ours.
            let name = dir.path().file_name().unwrap().to_str().unwrap();
            service.socket = format!("../{name}/s");
            fs::write(dir.path().join("stub"), STUB).unwrap();
            let desk = Desk {
                dir,
                service,
                head_kind: "stub",
            };
            desk.tmux(
                &[
                    "-f",
                    "/dev/null",
                    "new-session",
                    "-d",
                    "-x",
                    "120",
                    "-y",
                    "20",
                ],
                ["ready", "", ""],
                "head",
            );
            desk.tag(
                "%0",
                &[("@mios-agent-role", "head"), ("@mios-workspace-head", "%0")],
            );
            desk
        }
        /// Runs the stub client: STATUS line, typed text, mode; it appends each submitted line to LOG.
        fn tmux(&self, words: &[&str], [status, typed, mode]: [&str; 3], log: &str) {
            let file = |name: &str| self.dir.path().join(name).to_str().unwrap().to_owned();
            let (stub, log) = (file("stub"), file(log));
            self.service
                .tm(&[words, &["bash", &stub, status, typed, mode, &log]].concat())
                .unwrap();
        }
        fn client(&self, id: &str, pane: &str, shape: [&str; 3]) -> Worker {
            self.tmux(&["new-window", "-d"], shape, id);
            self.tag(
                pane,
                &[
                    ("@mios-agent-role", "worker"),
                    ("@mios-workspace-worker", "%0"),
                ],
            );
            for _ in 0..100 {
                if self
                    .service
                    .tm(&["capture-pane", "-pt", pane])
                    .unwrap()
                    .contains('>')
                {
                    break;
                }
                sleep(Duration::from_millis(50));
            }
            worker(id, pane, self.head_kind, "task")
        }
        fn tag(&self, pane: &str, options: &[(&str, &str)]) {
            for (option, value) in options {
                self.service.set(pane, option, value).unwrap();
            }
        }
        fn log(&self, id: &str, lines: usize) -> Vec<String> {
            for _ in 0..60 {
                let text = fs::read_to_string(self.dir.path().join(id)).unwrap_or_default();
                if text.lines().count() >= lines {
                    return text.lines().map(str::to_owned).collect();
                }
                sleep(Duration::from_millis(50));
            }
            Vec::new()
        }
        fn serve(&mut self, team: &[Worker], mail: &[(&str, &str)], now: i64) {
            let messages = mail.iter().map(|(from, to)| {
                obj! { "from" => from, "to" => to, "message_id" => format!("m-{to}"), "created" => now, "status" => "queued" }
            });
            let state = obj! { "agents" => obj! {}, "messages" => messages.collect::<Vec<_>>() };
            // No task registry here.
            self.service.last.insert("sample:h".into(), now);
            let head = worker("h", "%0", self.head_kind, "head").slot;
            self.service.serve("h", team, &head, &state, now, false);
        }
        fn rows(&self, id: &str) -> Vec<String> {
            journal(&self.service, id)
        }
    }

    fn only_an_idle_empty_pane_of_this_head_is_typed_into() {
        let mut desk = Desk::shipped();
        let marks = words("busy_markers");
        let (busy, dialog) = (marks[0], marks[marks.len() - 2]);
        let text = policy().s("wake_text");
        let after = |key: &str| 1000 + policy().int(key).unwrap();
        // Client; status line, typed text, mode; its journal after two passes, and after the delivery deadline.
        let woken = ["wake-attempt", "wake-submitted"];
        let changed = ["wake-attempt", "wake-unverified input-changed"];
        type Row<'a> = (&'a str, [&'a str; 3], &'a [&'a str], &'a [&'a str]);
        #[rustfmt::skip]
        let cases: [Row; 12] = [
            ("idle", ["ready", "", ""], &woken, &[]),
            ("ghost", ["ready", "", "ghost"], &woken, &[]),
            ("busy", [busy, "", ""], &["wake-skipped busy"], &["undeliverable busy"]),
            ("draft", ["ready", "operator text", ""], &["wake-skipped input-not-empty"], &["undeliverable input-not-empty"]),
            ("foreign", ["ready", "", ""], &["wake-skipped not-owned"], &["undeliverable not-owned"]),
            ("scroll", ["ready", "", ""], &["wake-skipped mode"], &["undeliverable mode"]),
            ("dialog", [dialog, "", "box"], &["wake-skipped busy"], &["undeliverable busy"]),
            ("boxed", ["ready", "", "box"], &woken, &[]),
            ("faint", ["ready", "", "box ghost"], &woken, &[]),
            ("mangled", ["ready", "", "upper"], &changed, &[]),
            ("orphan", ["ready", "", ""], &["undeliverable no-method"], &[]),
            ("quiet", ["ready", "", ""], &[], &[]),
        ];
        let mut team = Vec::new();
        for (at, (id, shape, ..)) in cases.into_iter().enumerate() {
            team.push(desk.client(id, &format!("%{}", at + 1), shape));
        }
        team[10].slot.kind = "no-such-kind".into();
        desk.tag("%5", &[("@mios-workspace-worker", "%99")]);
        desk.service.tm(&["copy-mode", "-t", "%6"]).unwrap();
        let mail: Vec<_> = cases[..11].iter().map(|case| ("h", case.0)).collect();
        let screen = |desk: &Desk, w: &Worker| {
            let shown = desk.service.tm(&["capture-pane", "-pt", &w.slot.pane]);
            shown.unwrap()
        };
        let still = [2, 3, 4, 6, 10, 11];
        let before = still.map(|at| screen(&desk, &team[at]));
        assert!(screen(&desk, &team[1]).contains("old text"));
        desk.serve(&team, &mail, 1000);
        // Neither a woken nor a skipped pane is journalled again on every pass.
        desk.serve(&team, &mail, after("poll_s"));
        for (id, _, rows, _) in cases {
            assert_eq!(desk.rows(id), rows, "{id}");
            if rows == woken {
                assert_eq!(desk.log(id, 1), [text], "{id}");
            } else {
                assert!(!desk.dir.path().join(id).exists(), "{id}");
            }
        }
        assert_eq!(still.map(|at| screen(&desk, &team[at])), before);
        assert!(screen(&desk, &team[9]).contains(&text.to_uppercase()));
        // The head's next wake names the pane whose client nobody can wake.
        let report = text.to_owned() + &policy().s("undeliverable_text").replace("{panes}", "%11");
        assert_eq!(desk.log("head", 1), [report]);
        desk.serve(&team[2..7], &mail[2..7], after("deliverable_s"));
        for (id, _, rows, late) in &cases[2..7] {
            assert_eq!(desk.rows(id), [*rows, late].concat(), "{id}");
            assert!(!desk.dir.path().join(id).exists(), "{id}");
        }
        let mode = fs::metadata(desk.service.journal()).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    fn every_shipped_kind_and_an_idle_head_get_exactly_one_wake() {
        let mut desk = Desk::shipped();
        let text = policy().s("wake_text");
        let mut team = Vec::new();
        for (at, kind) in typed_kinds().into_iter().enumerate() {
            let shape = ["", "box"][at % 2];
            team.push(desk.client(kind, &format!("%{}", at + 1), ["ready", "", shape]));
            team[at].slot.kind = kind.into();
        }
        let mail: Vec<_> = typed_kinds().into_iter().map(|kind| ("h", kind)).collect();
        desk.serve(&team, &mail, 10_000);
        // The same unread mail is not typed again before the retry spacing.
        desk.serve(
            &team,
            &mail,
            10_000 + policy().int("worker_interval_s").unwrap(),
        );
        for (_, kind) in mail {
            assert_eq!(desk.log(kind, 1), [text], "{kind}");
            assert_eq!(
                desk.rows(kind),
                ["wake-attempt", "wake-submitted"],
                "{kind}"
            );
        }

        let team = [worker("w", "%998", typed_kinds()[0], "task")];
        desk.serve(&team, &[("w", "h")], 20_000);
        assert_eq!(desk.log("head", 1), [text]);
        // Text the operator is typing there means no wake.
        desk.service
            .tm(&["send-keys", "-t", "%0", "-l", "operator is typing"])
            .unwrap();
        let screen = |desk: &Desk| desk.service.tm(&["capture-pane", "-pt", "%0"]).unwrap();
        for _ in 0..100 {
            if screen(&desk).contains("operator is typing") {
                break;
            }
            sleep(Duration::from_millis(50));
        }
        let before = screen(&desk);
        assert!(before.contains("operator is typing"));
        desk.serve(
            &team,
            &[("w", "h")],
            20_000 + policy().int("wake_retry_s").unwrap(),
        );
        assert_eq!(screen(&desk), before);
        assert_eq!(desk.log("head", 1), [text]);
        assert_eq!(
            desk.rows("h"),
            [
                "wake-attempt",
                "wake-submitted",
                "wake-skipped input-not-empty"
            ]
        );
    }

    fn unanswered_wakes_stop_and_the_head_is_told_once_even_after_a_restart() {
        let mut desk = Desk::shipped();
        let every = |key: &str| policy().int(key).unwrap();
        let (text, retry) = (policy().s("wake_text"), every("wake_retry_s"));
        let attempts = every("wake_attempts") as usize;
        let team = [desk.client("deaf", "%1", ["ready", "", ""])];
        let mail = [("h", "deaf")];
        let mark = |desk: &Desk| {
            let ask = "show-options -pqv -t %1 @mios-workspace-undeliverable";
            let ask: Vec<_> = ask.split(' ').collect();
            desk.service.tm(&ask).unwrap().trim().to_owned()
        };
        let mut now = 1000;
        for sent in 1..=attempts {
            desk.serve(&team, &mail, now);
            // Nothing is typed again before the retry spacing.
            desk.serve(&team, &mail, now + retry - 1);
            assert_eq!(desk.log("deaf", sent), vec![text; sent]);
            now += retry;
        }
        desk.serve(&team, &mail, now);
        assert_eq!(desk.log("deaf", attempts), vec![text; attempts]);
        let mut told = ["wake-attempt", "wake-submitted"].repeat(attempts);
        told.push("undeliverable unanswered");
        assert_eq!(desk.rows("deaf"), told);
        let rows = fs::read_to_string(desk.service.journal()).unwrap();
        let last = strict_json(rows.lines().last().unwrap()).unwrap();
        assert_eq!(last.int("attempts"), Some(every("wake_attempts")));
        assert_eq!(mark(&desk), "unanswered");
        assert!(desk.service.head_alive());

        // The journal alone says what a new process must not repeat.
        (desk.service.typed, desk.service.last) = Default::default();
        desk.service
            .record(obj! { "at" => 1, "pane" => "%1", "status" => "routine-tool" })
            .unwrap();
        desk.service.replay().unwrap();
        now += every("head_interval_s");
        desk.serve(&team, &mail, now);
        let report = text.to_owned() + &policy().s("undeliverable_text").replace("{panes}", "%1");
        assert_eq!(desk.log("head", 1), [report]);
        now += retry;
        desk.serve(&team, &mail, now);
        assert_eq!(
            (desk.log("head", 1).len(), desk.log("deaf", 2).len()),
            (1, attempts)
        );
        desk.serve(&team, &[], now + every("poll_s"));
        assert_eq!(desk.rows("deaf").last().unwrap(), "wake-cleared");
        assert_eq!(mark(&desk), "");
    }

    fn captions_follow_the_assignment_and_only_in_bound_panes() {
        let desk = Desk::new();
        for pane in ["%1", "%2", "%3"] {
            desk.client("any", pane, ["Thinking...", "", ""]);
        }
        let mut team = team();
        for (w, pane) in team.iter_mut().zip(["%1", "%2", "%3", "%4"]) {
            w.slot.pane = pane.into();
        }
        let own = format!("{}:My name", cut(&sha("L1:t1"), 20));
        desk.tag("%1", &[("@mios-task-caption", &own)]);
        for (pane, launch) in [("%1", "L1"), ("%2", "other"), ("%3", "L4")] {
            desk.tag(pane, &[("@mios-worker-launch-id", launch)]);
        }
        let rows = strict_json(
            r#"[[], {"t4": {"id": "t4", "number": 4, "owner": "y", "title": "Task title"}}]"#,
        )
        .unwrap();
        let registry = Registry::new(&rows).unwrap();
        let goal = [obj! { "from" => "h", "to" => "y", "message" => "/goal t4 [Ship it] now" }];
        let names = |desk: &Desk| {
            let format = "#{pane_title}|#{@mios-agent-state}|#{@mios-workspace-task-tag}|#{@mios-workspace-short-name}";
            let rows = desk
                .service
                .tm(&["list-panes", "-a", "-F", format])
                .unwrap();
            rows.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        let sync = |team: &[Worker], goal: &[Json]| {
            let done = desk.service.sync_titles("%0", "h", team, &registry, goal);
            done.unwrap();
            names(&desk)
        };
        let shown = [
            format!("{HEAD_TITLE}|waiting|{HEAD_TITLE}|"),
            "My name|done|My name|My name".into(),
            names(&desk)[2].clone(),
            "Ship it|running|Ship it|Ship it".into(),
        ];
        assert_eq!(sync(&team, &goal), shown);
        // Without a goal the launch brief names it, and a handoff takes the task's title.
        assert!(sync(&team, &[])[3].starts_with("Edge fix|"));
        team[2].current = Some("task_4".into());
        assert!(sync(&team, &[])[3].starts_with("Task title|"));
        assert!(desk.service.head_alive());
        desk.service.tm(&["kill-server"]).unwrap();
        assert!(!desk.service.head_alive());
    }

    fn a_self_started_service_leaves_with_the_head_and_logs_privately() {
        let desk = Desk::new();
        let dir = desk.dir.path();
        assert!(desk.service.head_alive());
        let role = ["set-option", "-pu", "-t", "%0", "@mios-agent-role"];
        desk.service.tm(&role).unwrap();
        assert!(!desk.service.head_alive());

        let toml = dir.join("mios.toml");
        let own = "terminal.desktop.namespace = \"s\"\n[mcp.agents]\nstate_directory = \"a/relay\"\n[mcp.tmux.workspace.dispatch]\nidle_exit_s = 1\npoll_s = 1\n";
        fs::write(&toml, own).unwrap();
        // Where `tmux -L s` looks for this server.
        let place = dir.join(format!("tmux-{}", uid()));
        DirBuilder::new().mode(0o700).create(&place).unwrap();
        std::os::unix::fs::symlink(dir.join("s"), place.join("s")).unwrap();
        let state = dir.join("a/relay");
        let log = state.join("workspace-delivery.log");
        // Journal, is another instance running; exit status, what the log says.
        for (journal, held, status, said) in [
            // A line cut short by a crash is no receipt; text that is not UTF-8 is not a journal.
            (
                &b"{\"at\""[..],
                false,
                0,
                "workspace delivery stopped: no live head pane",
            ),
            (&b""[..], true, 0, ""),
            (
                &b"\xff\n"[..],
                false,
                1,
                "mios-workspace-dispatch: delivery journal unreadable: ",
            ),
        ] {
            let _ = fs::remove_dir_all(&state);
            DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&state)
                .unwrap();
            fs::write(state.join("workspace-delivery.jsonl"), journal).unwrap();
            let lock = File::create(state.join("workspace-delivery.lock")).unwrap();
            if held {
                lock.lock().unwrap();
            }
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "--nocapture", LIVE])
                .env("MIOS_WSD_CHILD", status.to_string())
                .env("TMUX_TMPDIR", dir)
                .env("XDG_STATE_HOME", dir)
                .env("MIOS_VENDOR_TOML", VENDOR)
                .env("MIOS_HOST_TOML", dir.join("absent"))
                .env("MIOS_USER_TOML", &toml);
            let done = capture(child, None, Duration::from_secs(15)).unwrap();
            // An instance that finds another one leaves before it opens the log.
            assert_eq!(log.exists(), !held);
            let shown = fs::read_to_string(&log).unwrap_or_default();
            assert_eq!(done.code, 0, "{shown}{}", text(&done.stderr));
            assert!(shown.contains(said), "{shown}");
            assert!(!text(&done.stderr).contains("journal"));
            if !held {
                assert_eq!(fs::metadata(&log).unwrap().mode() & 0o777, 0o600);
            }
        }
    }

    const LIVE: &str = "front::wsd::tests::a_live_service_wakes_names_and_logs";
    /// Starts itself again, by name and with MIOS_WSD_CHILD, as the service with its own environment.
    #[test]
    fn a_live_service_wakes_names_and_logs() {
        if let Some(status) = env("MIOS_WSD_CHILD") {
            let done = main(&[NAME.into(), "--self-exit".into()]);
            assert_eq!(done.to_string(), status);
            return;
        }
        only_an_idle_empty_pane_of_this_head_is_typed_into();
        unanswered_wakes_stop_and_the_head_is_told_once_even_after_a_restart();
        captions_follow_the_assignment_and_only_in_bound_panes();
        every_shipped_kind_and_an_idle_head_get_exactly_one_wake();
        a_self_started_service_leaves_with_the_head_and_logs_privately();
    }
}
