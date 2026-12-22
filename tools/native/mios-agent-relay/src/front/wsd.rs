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
use mios_runtime::support::Json;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, FileExt, FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

const NAME: &str = "mios-workspace-dispatch";
const CLIENTS: &str = "/usr/lib/mios/agent-cli";
const HEAD_TITLE: &str = "MiOS Head · Orchestrator";
const REFILL_WAKE: &str =
    "MiOS: cheapest roadmap /goal <current_task_id> <objective>. Honor pauses.";
const QUEUE_PROMPT: &str = "› ask codex to do anything";
const NO_SLOTS: &str = "Native slot lookup unavailable.";
const NO_REGISTRY: &str = "Task registry unavailable. Keep existing claims.";
/// What a client shows while a turn runs or a question is open.
#[rustfmt::skip]
const CLIENT_BUSY: [&str; 8] = [
    "press esc", "allow once", "allow always", "thinking", "waiting for response", "running tool",
    "approve", "deny",
];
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
}
/// Pane, what is wrong there, and what makes this occurrence new.
type Alert = (String, String, String);

struct Service {
    state: PathBuf,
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
    /// Our own line left in a head's input, by head: pane, process and chat.
    drafts: HashMap<String, (String, i64, String)>,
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
fn chat(pid: i64, cwd: &str) -> Res<Option<String>> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    if fs::metadata(&proc)?.uid() != uid()
        || proc.join("cwd").canonicalize()? != Path::new(cwd).canonicalize()?
    {
        return Ok(None);
    }
    let sessions = home().join(".codex/sessions");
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

fn activity(r: &Json) -> &'static str {
    let goal = r.s("native_goal");
    if flag(r, "paused") || goal == "paused" {
        return "parked";
    }
    if !flag(r, "mcp_verified") || flag(r, "blocker") {
        return "error";
    }
    if r.s("headless_status") == "running" {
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
fn verified_adapter(r: &Json, state: &Json, key: &str) -> bool {
    let row = agent(state, r.s("worker_id"));
    r.s("execution") == "headless"
        && r.is_true("mcp_verified")
        && r.has("cli_pid")
        && r.get("verified_reviewer_pid") == r.get("cli_pid")
        && row.s("parent_agent_id") == key
        && live(row)
}
fn bind(r: &Json, state: &Json, key: &str, slot: Slot) -> Worker {
    let (cli, task) = (r.get("cli_pid"), r.s("current_task_id"));
    let handoff = r.get("handoff_capable_pid") == cli;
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
/// (receipt tag when finished work can rotate, shortlist text). Only registry numbers enter a prompt.
fn roadmap_hint(snapshot: &Json) -> (String, String) {
    let numbers: Vec<String> = snapshot
        .list("candidates")
        .iter()
        .filter_map(|task| task.int("number").filter(|n| *n > 0))
        .take(24)
        .map(|n| n.to_string())
        .collect();
    if numbers.is_empty() {
        return Default::default();
    }
    let hint = format!(
        " Roadmap shortlist {}. Recheck --worker-next, review and release before --worker-refill and MCP /goal.",
        numbers.join(",")
    );
    if snapshot.list("completed").is_empty() {
        return (String::new(), hint);
    }
    let payload = arr![snapshot.get("head"), snapshot.get("completed"), numbers];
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
         Send eligible batches via mios_agent_plan. Review outputs, refill cheapest roadmap tasks, coordinate disjoint ownership. \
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
/// This client is the root-owned one MiOS installed.
fn installed_client(pid: i64, kind: &str) -> Res<Option<PathBuf>> {
    let exe = Path::new(&format!("/proc/{pid}/exe")).canonicalize()?;
    let ours = exe.file_name().is_some_and(|name| name == kind)
        && exe.metadata()?.uid() == 0
        && exe.starts_with(CLIENTS);
    Ok(ours.then_some(exe))
}

impl Service {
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
        let socket = need(data, "keybindings")?.s("socket_name");
        let relative = Path::new(need(data, "mcp.agents")?.s("state_directory"));
        let named = |part| matches!(part, Component::Normal(_));
        if !matches("[A-Za-z0-9_-]+", socket)
            || !relative.components().any(named)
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
            state: state_home.join(relative),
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
            typed: HashMap::new(),
            layout: HashMap::new(),
        })
    }
    fn say(&self, text: &str) {
        let line = format!("{text}\n");
        let _ = std::io::stdout().write_all(line.as_bytes());
    }
    /// `-u`: without a UTF-8 locale tmux would print the glyphs these checks look for as "_".
    fn tm(&self, args: &[&str]) -> Res<String> {
        output(
            &[&["tmux", "-u", "-L", &self.socket], args].concat(),
            Duration::from_secs(3),
        )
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
    fn record(&self, event: Json) -> Res<()> {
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
            desk::workspace_call("resize", Some(ui), observer)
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
        let ui = desk::human_tmux_context(Some(socket.trim()), Some(pane))?;
        let ui = ui.ok_or("no workspace binding")?;
        let ctx = desk::workspace_call("launch-context", Some(&ui), obj! {})?;
        if !flag(&ctx, "managed") || ctx.s("head") != pane || ctx.s("window") != ui.s("window") {
            return Ok(None);
        }
        let key = generation_head_id(base, ctx.s("generation"));
        let entry = agent(state, &key);
        if !live(entry) {
            return Ok(None);
        }
        let mcp = entry.int("runtime_pid").ok_or("incomplete head entry")?;
        let (cli, start) = process_identity(mcp)?;
        let shell = pid.parse().map_err(|_| "unexpected pane process")?;
        if entry.int("runtime_start") != i64::try_from(start).ok() || !descendant(mcp, shell) {
            return Ok(None);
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
        let head = Slot {
            pane: pane.into(),
            kind: kind.into(),
            pid: cli,
            cwd: fs::read_link(format!("/proc/{cli}/cwd"))?
                .to_string_lossy()
                .into_owned(),
            task: "head".into(),
        };
        Ok(Some((key, team, head)))
    }

    /// Asks the installation itself, even when a long-lived head client is stale.
    fn inventory(&self, pane: &str, team: &Team) -> (String, String) {
        let ask = || -> Res<Json> {
            let socket = self.tm(&["display-message", "-pt", pane, "#{socket_path}"])?;
            let ui = desk::human_tmux_context(Some(socket.trim()), Some(pane))?;
            let sessions = Sessions::new(need(&*config()?, "mcp.tmux")?.clone())?;
            let _ = sessions.default.desktop.set(Desktop {
                ui: ui.ok_or("no workspace binding")?,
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
                chat(*pid, &slot.cwd)?.is_some()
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
            if w.slot.kind != "headless-waiting"
                || to_worker().any(|m| m.s("status") == "queued")
                || flag(agent(state, id), "paused")
                || flag(agent(state, key), "paused")
                || ["paused", "suspended"].contains(&task.s("status"))
                || w.activity == "parked"
            {
                continue;
            }
            if w.activity == "done" {
                completed.push([id, w.task(), launch]);
            }
            let sent = to_worker().filter(|m| m.s("from") == key).map(created);
            let sent = sent.max().unwrap_or(0);
            let reports = messages.iter().filter(|m| {
                m.s("from") == id && m.s("to") == key && is_report(m) && created(m) >= sent
            });
            // The first unanswered report keeps its place: new evidence must not send
            // a waiting worker to the back of the line.
            let open = reports.filter(|m| created(m) as f64 > w.changed);
            let first = open.clone().map(created).min();
            let (Some(first), Some(report)) = (first, open.max_by_key(|m| created(m))) else {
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
    /// Refreshes during compaction and backpressure too. Queues nothing and prompts nobody.
    fn refresh_review(
        &mut self,
        key: &str,
        team: &Team,
        head: &Slot,
        state: &Json,
        now: i64,
    ) -> Option<Json> {
        let tag = format!("sample:{key}");
        let sampled = self.last.get(&tag);
        if team.is_empty() || sampled.is_some_and(|at| now - at < self.head_every) {
            return None;
        }
        self.last.insert(tag, now);
        let refresh = || -> Res<Json> {
            let rows = registry_state(&head.cwd)?;
            let registry = Registry::new(&rows)?;
            let snapshot = self.review_snapshot(key, team, state, &registry, now);
            let _ = self.sync_titles(&head.pane, key, team, &registry, state.list("messages"));
            let mut out = tempfile::NamedTempFile::new_in(&self.state)?;
            out.write_all(snapshot.compact(false, true).as_bytes())?;
            out.persist(self.state.join(format!("refill-{}.json", sha(key))))
                .map_err(|error| error.error)?;
            Ok(snapshot)
        };
        let done = refresh();
        if done.is_err() {
            self.say("workspace refill sample unavailable");
        }
        done.ok()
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
    /// A client can leave a queued notice unread for an entire turn; then the wake is typed.
    fn wake_stalled(&mut self, key: &str, team: &Team, head: &Slot, state: &Json, now: i64) {
        let elapsed = self.since(&format!("wake:{key}"), now);
        let draft = self.drafts.remove(key);
        let usable = match &draft {
            Some(held) => held.0 == head.pane && held.1 == head.pid && elapsed < self.evidence,
            None => elapsed >= self.busy_every,
        };
        if !usable || head.kind != "codex" || flag(agent(state, key), "paused") {
            return;
        }
        let waiting = self.wake_candidates(key, team, state, now).len();
        if waiting > 0
            && self
                .type_refill(key, head, state, now, waiting, draft)
                .is_err()
        {
            self.say(&format!("workspace wake deferred {}", head.pane));
        }
    }
    fn type_refill(
        &mut self,
        key: &str,
        head: &Slot,
        state: &Json,
        now: i64,
        waiting: usize,
        draft: Option<(String, i64, String)>,
    ) -> Res<()> {
        let Slot { pane, pid, cwd, .. } = head;
        let Some(thread) = chat(*pid, cwd)? else {
            return Ok(());
        };
        if !queue_busy(&thread, Some(now - self.busy_every))
            || installed_client(*pid, "codex")?.is_none()
        {
            return Ok(());
        }
        let witnessed = |this: &Service| -> Res<bool> {
            let format = "#{pane_id}|#{pane_dead}|#{pane_in_mode}|#{@mios-agent-role}|#{@mios-workspace-head}|#{pane_pid}|#{pane_width}";
            let fields = this.show(pane, format)?;
            let number = |at: usize| {
                let text: &String = fields.get(at).ok_or("unexpected pane row")?;
                text.parse::<i64>().map_err(|_| "unexpected pane row")
            };
            Ok(fields.len() == 7
                && fields[..5] == [pane, "0", "0", "head", pane]
                && number(6)? > REFILL_WAKE.len() as i64 + 4
                && descendant(*pid, number(5)?)
                && chat(*pid, cwd)?.as_ref() == Some(&thread)
                && agent(&read(&this.state.join("state.json"))?, key) == agent(state, key))
        };
        let look = |this: &Service| this.tm(&["capture-pane", "-pt", pane]);
        if !witnessed(self)? || draft.as_ref().is_some_and(|held| held.2 != thread) {
            return Ok(());
        }
        let event = |status: &str| {
            obj! {
                "at" => now, "recipient" => key, "pane" => pane, "template" => "stall-review",
                "workers" => waiting, "receipts" => arr![], "health" => false, "status" => status,
            }
        };
        if draft.is_none() {
            if !wake_screen(&look(self)?, false) {
                return Ok(());
            }
            self.last.insert(format!("wake:{key}"), now);
            self.record(event("wake-attempt"))?;
            self.tm(&["send-keys", "-t", pane, "-l", REFILL_WAKE])?;
        }
        for _ in 0..if draft.is_some() { 1 } else { 8 } {
            if draft.is_none() {
                sleep(ECHO);
            }
            let screen = look(self)?;
            if draft.is_none() && wake_screen(&screen, false) {
                continue;
            }
            if wake_screen(&screen, true) {
                if witnessed(self)? && wake_screen(&look(self)?, true) {
                    // During a busy turn Enter can steer that turn; Tab queues our line.
                    let last = screen.trim_end().lines().last().unwrap_or_default();
                    let tab = last
                        .trim()
                        .to_lowercase()
                        .starts_with("tab to queue message");
                    self.tm(&["send-keys", "-t", pane, if tab { "Tab" } else { "Enter" }])?;
                    return self.record(event("wake-submitted"));
                }
            } else {
                let bare = screen
                    .replace("Compacting context", "")
                    .replace("Making room to continue", "");
                if !screen.contains("Compacting context") || !wake_screen(&bare, true) {
                    return Ok(());
                }
            }
            // Our line can outlive a redraw. It is remembered only in memory, for this exact
            // head, chat and attempt, and never reconstructed after a restart.
            self.drafts.insert(key.into(), (pane.clone(), *pid, thread));
            return Ok(());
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
        let raw = self.tm(&["capture-pane", "-ept", pane])?;
        let (full, typed, _) = decode(&raw, true);
        Ok((full, typed))
    }
    /// Why nothing may be typed: a running turn or open question, or no single empty input line.
    fn wake_blocker(&self, (screen, typed): &(String, String)) -> &'static str {
        if self.is_busy(screen) {
            return "busy";
        }
        let empty = |line: &&&str| is_hint(line) || self.is_empty_prompt(line);
        match tail(&filled(typed), 8).iter().filter(empty).count() {
            1 => "",
            _ => "input-not-empty",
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
                if !self.wake_owner(pane, head, is_head)?.0.is_empty()
                    || !self.wake_typed(&self.wake_capture(pane)?.1, text)
                {
                    break;
                }
                self.tm(&["send-keys", "-t", pane, "Enter"])?;
                return Ok(("wake-submitted", ""));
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
            if let Some(entry) = self
                .typed
                .get(dest)
                .filter(|e| !dry && (e.count > 0 || e.flagged))
            {
                self.record(event.with(&obj! { "status" => "wake-cleared" }))?;
                if entry.flagged && markable(self)? {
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
        let entry = self.typed.entry(dest.into()).or_insert_with(|| Typed {
            first: now,
            ..Typed::default()
        });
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
        let data = config()?;
        let policy = need(&data, "mcp.tmux.workspace.head")?;
        let (_, vars) = argv::head_brief_args("", policy, &["context".into()])?;
        let base = vars.into_iter().find(|var| var.0 == "MIOS_HEAD_RELAY_ID");
        let base = base.ok_or("no head relay identity")?.1;
        for row in &panes {
            let Some((key, team, head)) = self.recipient(row, &panes, state, &base, dry)? else {
                continue;
            };
            if !flag(agent(state, &key), "paused") {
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
                if !lost.is_empty() {
                    let mut panes: Vec<&str> = lost.iter().map(|row| row.1.as_str()).collect();
                    panes.sort_unstable();
                    text += &self.report.replace("{panes}", &panes.join(","));
                }
                let mut tags: Vec<String> = lost.into_iter().map(|row| row.0).collect();
                tags.sort_unstable();
                ids.extend(tags.iter().cloned());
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
        let Some(thread) = chat(slot.pid, &slot.cwd)? else {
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
            || is_head && queue_busy(&thread, None)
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
                if let Ok(rows) = registry_state(&slot.cwd) {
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
        if chat(slot.pid, &slot.cwd)?.as_ref() != Some(&thread)
            || !self.can_notify(&look(self)?, is_head, urgent, elapsed)
        {
            return Ok(());
        }
        let Some(exe) = installed_client(slot.pid, &slot.kind)? else {
            return Ok(());
        };
        if is_head && queue_busy(&thread, None) {
            return Ok(());
        }
        self.record(event.clone().with(&obj! { "status" => "attempt" }))?;
        self.last.insert(dest.into(), now);
        let mut cmd = Command::new(exe);
        cmd.args(["queue", "--thread", &thread, "--message", &message])
            .current_dir(&slot.cwd);
        let sent = capture(cmd, None, Duration::from_secs(10))?.code == 0;
        let status = if sent { "queued" } else { "failed" };
        self.record(event.with(&obj! { "status" => status }))?;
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
            let e = strict_json(&line?)?;
            let (status, at) = (e.s("status"), e.int("at").unwrap_or_default());
            // An answered tool prompt has no recipient.
            let Some(to) = e.get("recipient").and_then(Json::as_str) else {
                continue;
            };
            let first = || Typed {
                first: at,
                ..Typed::default()
            };
            match status {
                "wake-attempt" => {
                    self.last.insert(format!("wake:{to}"), at);
                }
                "wake-submitted" | "wake-unverified" if e.s("method") == "type" => {
                    let entry = self.typed.entry(to.into()).or_insert_with(first);
                    (entry.count, entry.at) = (entry.count + 1, at);
                }
                "undeliverable" => {
                    self.typed.entry(to.into()).or_insert_with(first).flagged = true;
                }
                "wake-cleared" => {
                    self.typed.remove(to);
                }
                "queued" => {
                    let ids = e.list("receipts").iter().filter_map(Json::as_str);
                    self.seen.extend(ids.map(str::to_owned));
                    self.last.insert(to.into(), at);
                    if flag(&e, "health") {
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
            let served = fs::metadata(socket).is_ok_and(|node| node.file_type().is_socket());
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
fn registry_state(cwd: &str) -> Res<Json> {
    fleet::fleet_registry_state(&fleet::fleet_registry(&obj! { "head_worktree" => cwd })?)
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

/// Backpressure only: whether the client still holds queued items for this chat, or with
/// `stale_before` whether its newest one is that old. Unknown formats keep time-based throttling.
fn queue_busy(thread: &str, stale_before: Option<i64>) -> bool {
    let home = env("CODEX_HOME").map_or_else(|| home().join(".codex"), PathBuf::from);
    queued_in(&home, thread, stale_before).unwrap_or(false)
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
        let Ok(stamps) = Queue::open(&path).and_then(|q| q.stamps(thread, stale_before.is_some()))
        else {
            continue;
        };
        return Ok(match stale_before {
            None => !stamps.is_empty(),
            Some(limit) => {
                let plain = stamps
                    .iter()
                    .all(|s| matches!(s, Json::Int(_) | Json::Null));
                let newest = stamps.iter().filter_map(|s| match s {
                    Json::Int(stamp) => Some(*stamp),
                    _ => None,
                });
                newest
                    .max()
                    .is_some_and(|at| plain && 0 < at && at <= limit * 1000)
            }
        });
    }
    Ok(false)
}

/// A read-only look at the client's queue database; it takes no lock and writes nothing. A page
/// caught mid-write reads as an unknown format.
struct Queue {
    file: File,
    page: usize,
    usable: usize,
    /// Pages whose newest committed copy is still in the write-ahead log.
    log: Option<(File, HashMap<u32, u64>)>,
}
fn be32(bytes: &[u8], at: usize) -> Res<u32> {
    let word = bytes.get(at..at + 4).ok_or(UNKNOWN)?;
    Ok(word.iter().fold(0, |sum, b| sum << 8 | u32::from(*b)))
}
fn be16(bytes: &[u8], at: usize) -> Res<usize> {
    let word = bytes.get(at..at + 2).ok_or(UNKNOWN)?;
    Ok(usize::from(word[0]) << 8 | usize::from(word[1]))
}
fn varint(bytes: &[u8], at: &mut usize) -> Res<u64> {
    let mut value = 0;
    for turn in 0..9 {
        let byte = *bytes.get(*at).ok_or(UNKNOWN)?;
        *at += 1;
        if turn == 8 {
            return Ok(value << 8 | u64::from(byte));
        }
        value = value << 7 | u64::from(byte & 127);
        if byte < 128 {
            break;
        }
    }
    Ok(value)
}
const UNKNOWN: &str = "unknown queue format";
/// Bounds for a damaged file; a real queue is far smaller.
const QUEUE_PAGES: usize = 1 << 16;
const QUEUE_RECORD: usize = 1 << 26;
/// The value in column WANTED of a record; bytes read as an empty list, a column added later as null.
fn column(record: &[u8], wanted: usize) -> Res<Json> {
    let mut at = 0;
    let header = varint(record, &mut at)? as usize;
    let (mut body, mut index) = (header, 0);
    while at < header {
        let kind = varint(record, &mut at)?;
        let size = match kind {
            0 | 8 | 9 => 0,
            1..=4 => kind as usize,
            5 => 6,
            6 | 7 => 8,
            _ => usize::try_from((kind - 12.min(kind)) / 2).unwrap_or(usize::MAX),
        };
        let end = body.checked_add(size).ok_or(UNKNOWN)?;
        if index == wanted {
            let bytes = record.get(body..end).ok_or(UNKNOWN)?;
            let whole = || {
                let sign = if bytes[0] > 127 { -1 } else { 0 };
                bytes.iter().fold(sign, |sum, b| sum << 8 | i64::from(*b))
            };
            return Ok(match kind {
                0 => Json::Null,
                1..=6 => Json::Int(whole()),
                7 => Json::Float(f64::from_bits(whole() as u64)),
                8 | 9 => Json::Int(kind as i64 - 8),
                _ if kind % 2 == 1 => Json::Str(text(bytes)),
                _ => arr![],
            });
        }
        (body, index) = (end, index + 1);
    }
    Ok(Json::Null)
}
/// The position of NAME among the columns a CREATE TABLE statement declares.
fn column_index(sql: &str, name: &str) -> Option<usize> {
    let comment = Regex::new(r"(?s)--[^\n]*|/\*.*?\*/").ok()?;
    let bare = comment.replace_all(sql, " ");
    let (mut depth, mut quoted) = (0, false);
    let body = bare.split_once('(')?.1;
    let mut parts = body.split(|c| {
        match c {
            '\'' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            _ => {}
        }
        c == ',' && !quoted && depth == 0
    });
    parts.position(|part| {
        let first = part.split_whitespace().next().unwrap_or_default();
        first
            .trim_matches(['"', '`', '[', ']'])
            .eq_ignore_ascii_case(name)
    })
}
impl Queue {
    fn open(path: &Path) -> Res<Queue> {
        let file = File::open(path)?;
        let mut head = [0; 100];
        file.read_exact_at(&mut head, 0)?;
        let page = match be16(&head, 16)? {
            1 => 65536,
            size => size,
        };
        if !head.starts_with(b"SQLite format 3\0")
            || !page.is_power_of_two()
            || page < 512
            || be32(&head, 56)? > 1
        {
            return fail(UNKNOWN);
        }
        let beside = |end: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(end);
            File::open(name).ok()
        };
        let mut magic = [0; 8];
        let mut log = None;
        if head[19] == 2 {
            log = beside("-wal").map(|wal| {
                let pages = committed(&wal, page as u64).unwrap_or_default();
                (wal, pages)
            });
        } else if beside("-journal").is_some_and(|j| j.read_exact_at(&mut magic, 0).is_ok())
            && magic == [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]
        {
            return fail("a queue write is in progress");
        }
        Ok(Queue {
            file,
            page,
            usable: page - usize::from(head[20]),
            log,
        })
    }
    fn page(&self, number: u32) -> Res<Vec<u8>> {
        let mut bytes = vec![0; self.page];
        match self
            .log
            .as_ref()
            .and_then(|(w, pages)| Some((w, pages.get(&number)?)))
        {
            Some((wal, at)) => wal.read_exact_at(&mut bytes, *at)?,
            None => {
                let before = number.checked_sub(1).ok_or(UNKNOWN)?;
                self.file
                    .read_exact_at(&mut bytes, u64::from(before) * self.page as u64)?;
            }
        }
        Ok(bytes)
    }
    /// Calls `each` with every record of the table whose tree starts at ROOT.
    fn records(&self, root: u32, mut each: impl FnMut(&[u8]) -> Res<()>) -> Res<()> {
        let (mut open, mut read) = (vec![root], 0);
        while let Some(number) = open.pop() {
            read += 1;
            if read > QUEUE_PAGES {
                return fail(UNKNOWN);
            }
            let page = self.page(number)?;
            let top = if number == 1 { 100 } else { 0 };
            let cells = be16(&page, top + 3)?;
            let leaf = match page[top] {
                13 => true,
                5 => false,
                _ => return fail(UNKNOWN),
            };
            for cell in 0..cells {
                let mut at = be16(&page, top + if leaf { 8 } else { 12 } + 2 * cell)?;
                if leaf {
                    let size = varint(&page, &mut at)? as usize;
                    varint(&page, &mut at)?;
                    each(&self.payload(&page, at, size)?)?;
                } else {
                    open.push(be32(&page, at)?);
                }
            }
            if !leaf {
                open.push(be32(&page, top + 8)?);
            }
        }
        Ok(())
    }
    fn payload(&self, page: &[u8], at: usize, size: usize) -> Res<Vec<u8>> {
        if size > QUEUE_RECORD {
            return fail(UNKNOWN);
        }
        let most = self.usable - 35;
        let mut local = size;
        if size > most {
            let least = (self.usable - 12) * 32 / 255 - 23;
            local = least + (size - least) % (self.usable - 4);
            if local > most {
                local = least;
            }
        }
        let mut bytes = page.get(at..at + local).ok_or(UNKNOWN)?.to_vec();
        let mut next = if size > local {
            be32(page, at + local)?
        } else {
            0
        };
        while bytes.len() < size {
            let more = self.page(next)?;
            let take = (size - bytes.len()).min(self.usable - 4);
            bytes.extend_from_slice(&more[4..4 + take]);
            next = be32(&more, 0)?;
        }
        Ok(bytes)
    }
    /// `updated_at_ms` of each item queued for THREAD; null when it is not asked for.
    fn stamps(&self, thread: &str, stamped: bool) -> Res<Vec<Json>> {
        let mut table = None;
        self.records(1, |row| {
            if column(row, 0)?.as_str() == Some("table")
                && column(row, 1)?.as_str() == Some("queued_items")
            {
                table = Some((column(row, 3)?, column(row, 4)?));
            }
            Ok(())
        })?;
        let Some((Json::Int(root), Json::Str(sql))) = table else {
            return fail(UNKNOWN);
        };
        let owner = column_index(&sql, "thread_id").ok_or(UNKNOWN)?;
        let stamp = column_index(&sql, "updated_at_ms");
        if stamped && stamp.is_none() {
            return fail(UNKNOWN);
        }
        let mut found = Vec::new();
        self.records(u32::try_from(root).map_err(|_| UNKNOWN)?, |row| {
            if column(row, owner)?.as_str() == Some(thread) {
                found.push(match stamp {
                    Some(at) => column(row, at)?,
                    None => Json::Null,
                });
            }
            Ok(())
        })?;
        Ok(found)
    }
}
/// Where the log holds each page's newest committed copy.
fn committed(wal: &File, page: u64) -> Res<HashMap<u32, u64>> {
    let (mut head, mut frame) = ([0; 32], [0; 24]);
    let (mut pages, mut open) = (HashMap::new(), Vec::new());
    wal.read_exact_at(&mut head, 0)?;
    if be32(&head, 0)? & !1 != 0x377f_0682 || u64::from(be32(&head, 8)?) != page {
        return fail(UNKNOWN);
    }
    let mut at = 32;
    // Frames left from before the last reset carry another salt.
    let size = wal.metadata()?.len();
    while at + 24 + page <= size {
        wal.read_exact_at(&mut frame, at)?;
        if frame[8..16] != head[16..24] {
            break;
        }
        open.push((be32(&frame, 0)?, at + 24));
        if be32(&frame, 4)? != 0 {
            pages.extend(open.drain(..));
        }
        at += 24 + page;
    }
    Ok(pages)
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
    let state_home =
        env("XDG_STATE_HOME").map_or_else(|| home().join(".local/state"), PathBuf::from);
    let done = config().and_then(|data| Service::new(&data, &state_home));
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

    const DATA: &str = r##"{"keybindings": {"socket_name": "s"}, "mcp": {"agents": {"state_directory": "relay"}, "tmux": {"workspace": {
        "feed": {"idle_prompt": ["^\\s*[│|]\\s*[>❯›]\\s*[│|]?\\s*$", "^\\s*[>❯›]\\s*$"]},
        "dispatch": {"poll_s": 5, "head_interval_s": 30, "worker_interval_s": 10, "busy_interval_s": 120,
            "health_interval_s": 300, "evidence_s": 300, "deliverable_s": 900, "wake_retry_s": 120, "wake_attempts": 2,
            "idle_exit_s": 600, "wake_text": "Read your inbox.", "undeliverable_text": " Undeliverable: {panes}.",
            "wake": {"stub": "type", "codex": "queue"},
            "busy_markers": ["Esc to interrupt", "would you like", "do you want to", "compacting context"]}}}}}"##;
    fn service() -> (tempfile::TempDir, Service) {
        // Outside $TMPDIR, whose path can be too long for a socket.
        let dir = tempfile::Builder::new()
            .prefix("wsd")
            .tempdir_in("/tmp")
            .unwrap();
        fs::create_dir(dir.path().join("relay")).unwrap();
        let service = Service::new(&strict_json(DATA).unwrap(), dir.path()).unwrap();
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
            },
            activity: "waiting",
            ..Worker::default()
        }
    }

    const RELAY: &str = r##"[{"agents": {"h": {}, "w": {}, "x": {}, "y": {}, "z": {}}, "messages": [{"from": "h", "to": "w", "created": 10, "status": "received", "message_id": "m10"}, {"from": "w", "to": "h", "created": 20, "status": "received", "message_id": "m20"}, {"from": "h", "to": "x", "created": 1000, "status": "received", "message_id": "m1000"}, {"from": "x", "to": "h", "created": 1004, "status": "received", "message_id": "m1004"}, {"from": "x", "to": "h", "created": 1003, "status": "queued", "message_id": "m1003"}, {"from": "h", "to": "y", "created": 30, "status": "queued", "message_id": "m30", "message": "/goal t4 [Ship it] now"}, {"from": "y", "to": "h", "created": 40, "status": "received", "message_id": "startup-1"}, {"from": "h", "to": "z", "created": 990, "status": "received", "message_id": "m990"}]}, [[{"id": "t5"}, {"id": "t6"}, {"id": "t7"}, {"id": "gone"}], {"t1": {"id": "t1", "number": 1, "status": "done", "owner": "w", "verification_evidence": "ok"}, "t2": {"id": "t2", "number": 2, "status": "pending", "owner": "x"}, "t3": {"id": "t3", "number": 3, "status": "done", "owner": "x"}, "t4": {"id": "t4", "number": 4, "status": "pending", "owner": "y", "title": "Task title"}, "t5": {"id": "t5", "number": 5, "status": "pending", "owner": null, "priority": "P1", "size": "S", "title": "private"}, "t6": {"id": "t6", "number": 6, "status": "pending", "owner": "x"}, "t7": {"id": "t7", "number": "n", "status": "pending"}}]]"##;
    const SNAPSHOT: &str = r##"{"head": "h", "sampled": 1200, "expires": 1500, "waiting": [{"pane": "%3", "worker_id": "w", "launch_id": "L1", "from_task_id": "t1", "report_id": "m20", "acknowledged": true, "waiting_since": 20, "checkout": "current"}, {"pane": "%10", "worker_id": "x", "launch_id": "L2", "from_task_id": "t3", "report_id": "m1004", "acknowledged": true, "waiting_since": 1003, "checkout": null}], "completed": [["w", "t1", "L1"]], "checks": [["%3", "refill-review"], ["%3", "15m-verify-delivery"], ["%10", "refill-review"], ["%2", "15m-receipt-pending"], ["%2", "15m-no-report"]], "claims": {"x": {"pane": "%10", "launch": "t2", "claims": [{"id": "t6", "number": 6, "status": "pending", "eligible": true}]}}, "candidates": [{"id": "t5", "number": 5, "priority": "P1", "size": "S", "workstream": null}, {"id": "t7", "number": "n", "priority": null, "size": null, "workstream": null}]}"##;
    const HINT: &str = r##"["rotation:e65f7064ccc9de6786130a251d531628d93a090caa46d78403e6b436a6bcea6f", " Roadmap shortlist 5. Recheck --worker-next, review and release before --worker-refill and MCP /goal."]"##;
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
        let wake = "invalid [mcp.tmux.workspace.dispatch] wake policy";
        let feed = "invalid [mcp.tmux.workspace.feed].idle_prompt or dispatch.busy_markers";
        #[rustfmt::skip]
        let policies = [
            (r#""poll_s": 5"#, r#""poll_s": 0"#, interval),
            (r#""deliverable_s": 900"#, r#""deliverable_s": 300"#, interval),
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
        assert_eq!(recovery_prompt(&team, &ready, 2, 3, &rotation), "MiOS MCP: 2 mail, 3 checks. Review %3 now. Verify output and claims before release. Refill eligible slots alongside blocker work. Blocked %10. Run /usr/libexec/mios/mios-mcp-server --worker-recovery. Send eligible batches via mios_agent_plan. Review outputs, refill cheapest roadmap tasks, coordinate disjoint ownership. Only reply with new resolutions. Verify edits. Honor pauses and current scope.");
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

        let sql = "create table q(a text default ',(', /* b, */ [B] int, -- c,\n c int)";
        assert_eq!(column_index(sql, "b"), Some(1));
        assert_eq!(column_index(sql, "c"), Some(2));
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
    }

    /// A private tmux server with the head in %0; dropping it ends the server.
    struct Desk {
        dir: tempfile::TempDir,
        service: Service,
    }
    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = self.service.tm(&["kill-server"]);
        }
    }
    const STUB: &str = r#"stty -echo -icanon; b=$2
d() { printf '\033[2J\033[H%s\r\n> ' "$1"; if [ "$3" = ghost ] && [ -z "$b" ]; then printf '\033[2mold text\033[0m'; else printf %s "$b"; fi; }
d "$@"; while IFS= read -rN1 c; do case $c in $'\n') echo "$b" >> "$4"; b=;; *) b+=$c;; esac; d "$@"; done"#;
    impl Desk {
        fn new() -> Desk {
            let (dir, mut service) = service();
            // `tmux -L` joins the name to its own directory, so this one leads to ours.
            let name = dir.path().file_name().unwrap().to_str().unwrap();
            service.socket = format!("../{name}/s");
            fs::write(dir.path().join("stub"), STUB).unwrap();
            let desk = Desk { dir, service };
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
            worker(id, pane, "stub", "task")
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
            let head = worker("h", "%0", "stub", "head").slot;
            self.service.serve("h", team, &head, &state, now, false);
        }
        fn rows(&self, id: &str) -> Vec<String> {
            let text = fs::read_to_string(self.service.journal()).unwrap_or_default();
            let rows = text.lines().map(|line| strict_json(line).unwrap());
            rows.filter(|row| row.s("recipient") == id)
                .map(|row| {
                    format!("{} {}", row.s("status"), row.s("reason"))
                        .trim()
                        .into()
                })
                .collect()
        }
    }

    fn only_an_idle_empty_pane_of_this_head_is_typed_into() {
        let mut desk = Desk::new();
        // Client; status line, typed text, mode; why it is skipped, if it is.
        let cases = [
            ("idle", ["ready", "", ""], ""),
            ("ghost", ["ready", "", "ghost"], ""),
            ("busy", ["esc to interrupt", "", ""], "busy"),
            ("draft", ["ready", "operator text", ""], "input-not-empty"),
            ("foreign", ["ready", "", ""], "not-owned"),
            ("scroll", ["ready", "", ""], "mode"),
        ];
        let mut team = Vec::new();
        for (at, (id, shape, _)) in cases.into_iter().enumerate() {
            team.push(desk.client(id, &format!("%{}", at + 1), shape));
        }
        desk.tag("%5", &[("@mios-workspace-worker", "%99")]);
        desk.service.tm(&["copy-mode", "-t", "%6"]).unwrap();
        let mail = cases.map(|(id, ..)| ("h", id));
        let (skipped, woken) = cases
            .into_iter()
            .partition::<Vec<_>, _>(|case| !case.2.is_empty());
        desk.serve(&team, &mail, 1000);
        for (id, ..) in woken {
            assert_eq!(desk.log(id, 1), ["Read your inbox."], "{id}");
            assert_eq!(desk.rows(id), ["wake-attempt", "wake-submitted"], "{id}");
        }
        // A skipped pane is journalled once per reason, not on every pass.
        desk.serve(&team, &mail, 1005);
        for (id, _, reason) in skipped {
            assert_eq!(desk.rows(id), [format!("wake-skipped {reason}")], "{id}");
            assert!(!desk.dir.path().join(id).exists(), "{id}");
        }
        let mode = fs::metadata(desk.service.journal()).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    fn unanswered_wakes_stop_and_the_head_is_told_once_even_after_a_restart() {
        let mut desk = Desk::new();
        let team = [desk.client("deaf", "%1", ["ready", "", ""])];
        let mail = [("h", "deaf")];
        let mark = |desk: &Desk| {
            let ask = "show-options -pqv -t %1 @mios-workspace-undeliverable";
            let ask: Vec<_> = ask.split(' ').collect();
            desk.service.tm(&ask).unwrap().trim().to_owned()
        };
        for now in [1000, 1050, 1120, 1240] {
            desk.serve(&team, &mail, now);
        }
        assert_eq!(desk.log("deaf", 2), ["Read your inbox."; 2]);
        let wake = ["wake-attempt", "wake-submitted"];
        let told = [&wake[..], &wake, &["undeliverable unanswered"]].concat();
        assert_eq!(desk.rows("deaf"), told);
        assert_eq!(mark(&desk), "unanswered");
        assert!(desk.service.head_alive());

        // The journal alone says what a new process must not repeat.
        (desk.service.typed, desk.service.last) = Default::default();
        desk.service
            .record(obj! { "at" => 1, "pane" => "%1", "status" => "routine-tool" })
            .unwrap();
        desk.service.replay().unwrap();
        desk.serve(&team, &mail, 1400);
        assert_eq!(desk.log("head", 1), ["Read your inbox. Undeliverable: %1."]);
        desk.serve(&team, &mail, 1600);
        assert_eq!(
            (desk.log("head", 1).len(), desk.log("deaf", 2).len()),
            (1, 2)
        );
        desk.serve(&team, &[], 1605);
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

    fn a_self_started_service_keeps_every_message_in_its_private_log() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("mios.toml");
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        fs::write(&toml, "[mcp.agents]\nstate_directory = \"a/relay\"\n").unwrap();
        let state = dir.path().join("a/relay");
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&state)
            .unwrap();
        fs::write(state.join("workspace-delivery.jsonl"), "{\"at\"").unwrap();
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", LIVE])
            .env("MIOS_WSD_CHILD", "1")
            .env("XDG_STATE_HOME", dir.path())
            .env("MIOS_VENDOR_TOML", vendor)
            .env("MIOS_HOST_TOML", dir.path().join("absent"))
            .env("MIOS_USER_TOML", &toml)
            .output()
            .unwrap();
        let log = state.join("workspace-delivery.log");
        let said = fs::read_to_string(&log).unwrap();
        assert!(done.status.success(), "{said}{}", text(&done.stderr));
        assert!(said.contains(&format!("{NAME}: delivery journal unreadable: ")));
        assert!(!text(&done.stderr).contains("journal"));
        assert_eq!(fs::metadata(&log).unwrap().mode() & 0o777, 0o600);
    }

    const LIVE: &str = "front::wsd::tests::a_live_service_wakes_names_and_logs";
    /// Starts itself again, by name and with MIOS_WSD_CHILD, as the service with its own environment.
    #[test]
    fn a_live_service_wakes_names_and_logs() {
        if env("MIOS_WSD_CHILD").is_some() {
            assert_eq!(main(&[NAME.into(), "--self-exit".into()]), 1);
            return;
        }
        only_an_idle_empty_pane_of_this_head_is_typed_into();
        unanswered_wakes_stop_and_the_head_is_told_once_even_after_a_restart();
        captions_follow_the_assignment_and_only_in_bound_panes();
        a_self_started_service_keeps_every_message_in_its_private_log();
    }
}
