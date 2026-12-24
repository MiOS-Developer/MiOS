// AI-hint: Nested agent runs in a private slot, the head's workspace slots, and the per-client terminal sessions.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::{
    bridge::Bridge,
    common::*,
    desk, ext, headctx, install,
    panes::{Desktop, Slot},
    trust,
};
use crate::{arr, obj};
use mios_runtime::support::Json;
use regex::Regex;
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, OnceLock},
    time::{Duration, Instant},
};

const NO_SESSION: &str = "HTTP terminal tools require session: call mios_tmux_session_open first";
const UNKNOWN_SESSION: &str = "unknown or expired MiOS terminal session";
const SELF_PATH: &str = "/usr/libexec/mios/mios-mcp-server";
const IDENT: &str = r"[a-zA-Z0-9][a-zA-Z0-9_.:-]{0,63}";
const TASK_KEY: &str = r"[A-Za-z0-9][A-Za-z0-9_.-]{0,47}";

struct Session {
    bridge: Arc<Bridge>,
    used: Instant,
    active: usize,
}

#[derive(Default)]
struct Table {
    rows: BTreeMap<String, Session>,
    /// A thread is closing idle sessions; it ends with the last row.
    reaping: bool,
}

/// Python's _TerminalSessions. `http` calls need a session capability.
/// Tokens are opaque capabilities, expire after idle time, and are bounded by the SSOT.
pub struct Sessions {
    pub default: Arc<Bridge>,
    table: Mutex<Table>,
    changed: Condvar,
    max: usize,
    idle_s: u64,
}
/// The bridge one call uses; a session with a call in progress neither expires nor closes.
struct Lease<'a> {
    bridge: Arc<Bridge>,
    held: Option<(&'a Sessions, String)>,
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Some((sessions, token)) = &self.held {
            if let Some(row) = lock(&sessions.table).rows.get_mut(token) {
                row.active -= 1;
                row.used = Instant::now();
            }
        }
    }
}
impl Sessions {
    pub fn new(config: Json) -> Res<Arc<Sessions>> {
        let default = Bridge::new(config.clone(), true)?;
        let bound = |field: &str| match config.int(field) {
            Some(value) if value > 0 => Ok(value as u64),
            _ => fail(format!("[mcp.tmux].{field} must be a positive integer")),
        };
        Ok(Arc::new(Sessions {
            default,
            max: bound("max_sessions")? as usize,
            idle_s: bound("session_idle_s")?,
            table: Mutex::default(),
            changed: Condvar::new(),
        }))
    }
    pub fn enabled(&self) -> bool {
        self.default.config.get("enabled").is_some_and(Json::truthy)
    }
    pub fn open(self: &Arc<Self>) -> Res<Json> {
        if !self.enabled() {
            return fail("MiOS terminal interface is disabled in SSOT");
        }
        let token = token_hex(32)?;
        let bridge = {
            let mut table = lock(&self.table);
            if table.rows.len() >= self.max {
                return fail("MiOS terminal session limit reached; close an existing session");
            }
            let bridge = Bridge::new(self.default.config.clone(), false)?;
            if !table.reaping {
                let all = self.clone();
                std::thread::Builder::new().spawn(move || all.expire())?;
                table.reaping = true;
            }
            table.rows.insert(
                token.clone(),
                Session {
                    bridge: bridge.clone(),
                    used: Instant::now(),
                    active: 1,
                },
            );
            bridge
        };
        let lease = Lease {
            bridge,
            held: Some((self, token.clone())),
        };
        if let Err(error) = lease.bridge.start() {
            lock(&self.table).rows.remove(&token);
            self.changed.notify_all();
            lease.bridge.close();
            return Err(error);
        }
        Ok(obj! { "session" => token, "idleTimeoutSeconds" => self.idle_s })
    }
    /// Closes sessions as they fall idle.
    fn expire(&self) {
        let idle = Duration::from_secs(self.idle_s);
        let left = |row: &Session| match row.active {
            0 => idle.saturating_sub(row.used.elapsed()),
            _ => idle,
        };
        let mut table = lock(&self.table);
        while let Some(wait) = table.rows.values().map(left).min() {
            if !wait.is_zero() {
                let woken = self.changed.wait_timeout(table, wait);
                table = woken.unwrap_or_else(|held| held.into_inner()).0;
                continue;
            }
            let rows = std::mem::take(&mut table.rows);
            let (due, kept) = rows.into_iter().partition(|(_, row)| left(row).is_zero());
            table.rows = kept;
            drop(table);
            close_all(due);
            table = lock(&self.table);
        }
        table.reaping = false;
    }
    pub fn retire(&self, token: &str) -> Res<()> {
        let mut table = lock(&self.table);
        match table.rows.get(token) {
            None => return fail(UNKNOWN_SESSION),
            Some(row) if row.active > 0 => {
                return fail("MiOS terminal session is busy; cancel the active command first")
            }
            Some(_) => {}
        }
        let row = table.rows.remove(token);
        drop(table);
        self.changed.notify_all();
        if let Some(row) = row {
            row.bridge.close();
        }
        Ok(())
    }
    /// Takes `session` out of ARGS. Only a call that `works` in the session keeps it from expiring.
    fn lease(&self, args: &mut Json, http: bool, works: bool) -> Res<Lease<'_>> {
        let token = match args.take("session") {
            None | Some(Json::Null) if http => return fail(NO_SESSION),
            None | Some(Json::Null) => {
                return Ok(Lease {
                    bridge: self.default.clone(),
                    held: None,
                })
            }
            Some(token) => token,
        };
        let mut table = lock(&self.table);
        let found = token.as_str();
        let found = found.and_then(|key| Some((key, table.rows.get_mut(key)?)));
        let Some((key, row)) = found else {
            return fail(UNKNOWN_SESSION);
        };
        row.active += usize::from(works);
        Ok(Lease {
            bridge: row.bridge.clone(),
            held: works.then(|| (self, key.to_owned())),
        })
    }
    pub fn call(&self, name: &str, args: &Json, http: bool) -> Res<Json> {
        let mut args = args.clone();
        let lease = self.lease(&mut args, http, true)?;
        lease.bridge.call(name, &args)
    }
    pub fn nested_workflow(&self, args: &Json, http: bool) -> Res<Json> {
        let mut args = args.clone();
        let lease = self.lease(&mut args, http, true)?;
        nested_workflow(&lease.bridge, &args)
    }
    pub fn workspace_slots(&self, args: &Json, http: bool) -> Res<Json> {
        let mut args = args.clone();
        if args.rows().iter().any(|(key, _)| key != "session") {
            return fail("mios_workspace_slots accepts only optional session");
        }
        workspace_slots(&self.lease(&mut args, http, false)?.bridge)
    }
    pub fn release_workspace_slot(&self, args: &Json, http: bool) -> Res<Json> {
        let mut args = args.clone();
        let slot = args.take("slot").filter(|slot| *slot != Json::Null);
        let (Some(slot), false) = (slot, args.rows().iter().any(|(key, _)| key != "session"))
        else {
            return fail("mios_workspace_release_slot requires slot (integer or 'all')");
        };
        release_workspace_slot(&self.lease(&mut args, http, false)?.bridge, &slot)
    }
    pub fn close(&self) {
        let rows = std::mem::take(&mut lock(&self.table).rows);
        self.changed.notify_all();
        self.default.close();
        close_all(rows);
    }
}
/// Closes every bridge at once: each may wait for its helper server to end.
fn close_all(rows: BTreeMap<String, Session>) {
    std::thread::scope(|scope| {
        for row in rows.values() {
            let started = std::thread::Builder::new().spawn_scoped(scope, || row.bridge.close());
            if started.is_err() {
                row.bridge.close();
            }
        }
    });
}

/// Python's `strip_ansi`.
fn strip_ansi(text: &str) -> String {
    static ANSI: OnceLock<Option<Regex>> = OnceLock::new();
    ANSI.get_or_init(|| {
        Regex::new(r"\x1b(?:[@-Z\\-_]|\[[0-?]*[ -/]*[@-~]|\].*?(?:\x1b\\|\x07))").ok()
    })
    .as_ref()
    .map_or_else(|| text.into(), |re| re.replace_all(text, "").into_owned())
}
fn text_of(value: &Json) -> String {
    value
        .as_str()
        .map_or_else(|| value.dumps(false, true), str::to_owned)
}
fn is_version(task: &str) -> bool {
    ["--version", "-v", "version"].contains(&task)
}

/// A checked nested run: its shell command is `before`, the worker environment, `after`, then the agent.
pub(super) struct Plan {
    agent: String,
    native: bool,
    task_key: String,
    parent: Option<String>,
    worker: Option<String>,
    worktree: Option<String>,
    before: String,
    after: String,
    /// The agent's own arguments, already quoted.
    words: String,
}

pub(super) fn plan(args: &Json, cli: &Json) -> Res<Plan> {
    let given = |key: &str| args.get(key).filter(|value| value.truthy());
    let (Some(agent), Some(task)) = (given("agent"), given("task")) else {
        return fail("nested_workflow requires agent and task");
    };
    let agent = text_of(agent);
    let Some(tool) = cli.list("tools").iter().find(|row| row.s("name") == agent) else {
        let names = cli.list("tools").iter();
        let mut names: Vec<_> = names.map(|row| format!("'{}'", row.s("name"))).collect();
        names.sort_unstable();
        return fail(format!(
            "Agent '{agent}' is not in the SSOT CLI catalog: [{}]",
            names.join(", ")
        ));
    };
    let Some(task) = task.as_str() else {
        return fail("nested_workflow task must be a string");
    };
    let cloud = tool.s("kind") == "cloud";
    let branch = match given("branch") {
        Some(Json::Str(name)) => name.as_str(),
        Some(_) => return fail("nested_workflow branch must be a string"),
        None => "",
    };
    let rule = Some(tool.s("branch_rule")).filter(|rule| !rule.is_empty());
    let rule = rule.or_else(|| Some(cli.s("branch_rule")).filter(|rule| cloud && !rule.is_empty()));
    if let Some(rule) = rule {
        let whole = || Regex::new(&format!(r"\A(?:{rule})\z")).map_err(|error| error.to_string());
        if branch.is_empty() || !whole()?.is_match(branch) {
            let got = if branch.is_empty() { "none" } else { branch };
            return fail(format!(
                "Cloud agent '{agent}' requires an isolated branch matching '{rule}'; got '{got}'"
            ));
        }
    }
    let worktree = match args.get("worktree") {
        None | Some(Json::Null) => None,
        Some(raw) => Some(checked_worktree(raw, &agent, is_version(task) || cloud)?),
    };
    let identifier = |key: &str| match args.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(id)) if matches(IDENT, id) => Ok(Some(id.clone())),
        Some(_) => fail(format!("{key} must be a valid agent identifier")),
    };
    let (parent, worker) = (
        identifier("parent_agent_id")?,
        identifier("worker_agent_id")?,
    );

    // The pane title is display metadata, never raw task or prompt text.
    let mut key = Some(args.s("task_id")).filter(|id| matches(TASK_KEY, id));
    let mut title = match args.get("display_title") {
        None | Some(Json::Null) => String::new(),
        Some(Json::Str(text)) if matches(r"[A-Za-z0-9][A-Za-z0-9 ._:/()+-]{0,95}", text) => {
            text.clone()
        }
        Some(_) => return fail("display_title must be a short printable task title"),
    };
    let named = worker.as_deref().and_then(|id| {
        let head = format!(
            r"(?i)\Amios-w[0-9]+-{}-({TASK_KEY})\z",
            regex::escape(&agent)
        );
        Some(Regex::new(&head).ok()?.captures(id)?.get(1)?.as_str())
    });
    if let Some(named) = named {
        let own = *key.get_or_insert(named);
        if own != named && title.is_empty() {
            title = named.replace('-', " ");
        }
    }
    if key.is_none() && !title.is_empty() {
        return fail("display_title requires a stable task_id or a task-associated worker ID");
    }
    let key = key.unwrap_or_default();

    let trap = if key.is_empty() {
        r#"trap 'for _mios_opt in @mios-agent-kind @mios-agent-role @mios-agent-state @mios-workspace-task-id @mios-workspace-task-tag @mios-workspace-task-title; do tmux set-option -pqu -t "$TMUX_PANE" "$_mios_opt" || :; done' EXIT; "#
    } else {
        r#"trap 'rc=$?; tmux set-option -pq -t "$TMUX_PANE" @mios-agent-state waiting || :; exit "$rc"' EXIT; "#
    };
    // Publish only the catalog kind while the child runs; preserve its exit.
    let mut before = format!(
        r##"( case "$TMUX_PANE" in %*) ;; *) exit 69;; esac; [ "$(tmux display-message -p -t "$TMUX_PANE" '#{{pane_id}}')" = "$TMUX_PANE" ] || exit 69; {trap}"##
    );
    for (option, value) in [
        ("@mios-agent-kind", agent.as_str()),
        ("@mios-agent-role", "worker"),
        ("@mios-agent-state", "running"),
        ("@mios-workspace-task-id", key),
        ("@mios-workspace-task-tag", &task_tag(key)),
        ("@mios-workspace-task-title", &title),
    ] {
        if !value.is_empty() {
            let value = sh_quote(value);
            before += &format!(r#"tmux set-option -p -t "$TMUX_PANE" {option} {value} && "#);
        }
    }
    if let Some(path) = &worktree {
        before += &format!("cd {} && ", sh_quote(path));
    }
    let after = if branch.is_empty() {
        String::new()
    } else {
        let branch = sh_quote(branch);
        format!("if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then git checkout {branch} 2>/dev/null || git checkout -b {branch}; fi && export GIT_BRANCH={branch} MIOS_BRANCH={branch} && ")
    };
    Ok(Plan {
        words: agent_words(tool, task, args)?,
        native: tool.s("kind") == "native",
        task_key: key.into(),
        agent,
        parent,
        worker,
        worktree,
        before,
        after,
    })
}
fn checked_worktree(raw: &Json, agent: &str, unattended: bool) -> Res<String> {
    let path = raw.as_str().unwrap_or_default();
    if !unattended {
        return trust::verify_deploy_folder(path)
            .and_then(|real| trust::verify_deploy_folder_trust(agent, &real).map(|()| real))
            .map_err(|error| Fail::Other(format!("folder_trust_unverified: {error}")));
    }
    if !path.starts_with('/') || path.contains('\0') {
        return fail("worktree must be an absolute path");
    }
    match std::fs::canonicalize(path) {
        Ok(real) if real.is_dir() => Ok(real.to_string_lossy().into_owned()),
        _ => fail(format!("worktree directory does not exist: {path}")),
    }
}
/// At most twelve characters of a task key, keeping its number.
fn task_tag(key: &str) -> String {
    if key.len() <= 12 {
        return key.into();
    }
    let parts: Vec<&str> = key.split(['.', '_', '-']).collect();
    let number = parts
        .windows(2)
        .find(|pair| !pair[1].is_empty() && pair[1].bytes().all(|byte| byte.is_ascii_digit()));
    number.map_or_else(
        || key.chars().take(12).collect(),
        |pair| {
            let digits = &pair[1][pair[1].len().saturating_sub(5)..];
            let word: String = pair[0].chars().take(11 - digits.len()).collect();
            format!("{word}-{digits}")
        },
    )
}
fn agent_words(tool: &Json, task: &str, args: &Json) -> Res<String> {
    let quoted = sh_quote(task);
    if is_version(task) {
        return Ok(task.into());
    }
    let Some(template) = tool.get("launch_template").and_then(Json::as_str) else {
        return Ok(quoted);
    };
    trust::assert_safe_command_template(template)?;
    let slot = ["{task}", "{query}", "{desc}", "{prompt}"]
        .into_iter()
        .find(|slot| template.contains(slot));
    let mut words = slot.map_or_else(
        || format!("{template} {quoted}"),
        |slot| template.replace(slot, &quoted),
    );
    for (key, default) in [
        ("env_id", "${CODEX_ENV_ID:-default}"),
        ("repo", "${MIOS_REPO:-.}"),
        ("base", "${MIOS_BASE_BRANCH:-main}"),
        ("session", "${SESSION_ID:-default}"),
        ("task_id", "${TASK_ID:-default}"),
        ("id", "${TASK_ID:-default}"),
    ] {
        let given = args.get(if key == "session" {
            "agent_session"
        } else {
            key
        });
        let value = given.map_or_else(|| default.into(), |value| sh_quote(&text_of(value)));
        words = words.replace(&format!("{{{key}}}"), &value);
    }
    let program = template.split_whitespace().next().unwrap_or_default();
    Ok(words
        .strip_prefix(program)
        .map_or(words.as_str(), str::trim_start)
        .into())
}
/// The words that start an agent: the native dispatcher, or this program when it is not the installed one.
fn launcher() -> Res<String> {
    let dispatcher = which("mios").map(|path| path.to_string_lossy().into_owned());
    let mocked = dispatcher
        .as_ref()
        .is_some_and(|path| path != "/usr/bin/mios");
    let (interpreter, path) = server_command();
    if env("MIOS_MCP_SELF_DISPATCH").as_deref() == Some("1") || (path != SELF_PATH && !mocked) {
        return Ok(sh_join(&[&interpreter, &path, "--launch-agent"]));
    }
    // The dispatcher refreshes the private caller's MCP configuration.
    // No auth or profile files or leases are copied into this worker's HOME.
    match dispatcher {
        Some(path) => Ok(format!("{} agent", sh_quote(&path))),
        None => fail("native MiOS agent dispatcher is missing"),
    }
}
/// `NAME=PATH` for an explicit native program, checked before a slot is touched.
fn native_override(agent: &str) -> Res<Option<String>> {
    let words: Vec<_> = agent.split('-').filter(|word| !word.is_empty()).collect();
    let key = format!("MIOS_AGENT_NATIVE_BIN_{}", words.join("_").to_uppercase());
    let Some(raw) = std::env::var_os(&key) else {
        return Ok(None);
    };
    let path = install::validate_native_executable(&raw.to_string_lossy(), &key, agent)?;
    Ok(Some(format!("{key}={}", sh_quote(&path))))
}
impl Plan {
    pub(super) fn command(&self, slot: i64, launcher: &str, native: Option<&str>) -> String {
        let mark = desk::AGENT_LAUNCH_PANE_ENV;
        let mut words = format!(
            r#"MIOS_AGENT_ROLE=worker MIOS_WORKSPACE_SLOT={slot} MIOS_WORKSPACE_PANE="$TMUX_PANE" {mark}="$TMUX_PANE""#
        );
        if let Some(native) = native {
            words += &format!(" {native}");
        }
        for (key, value) in [
            ("MIOS_PARENT_AGENT_ID", &self.parent),
            ("MIOS_WORKER_AGENT_ID", &self.worker),
        ] {
            if let Some(value) = value {
                words += &format!(" {key}={}", sh_quote(value));
            }
        }
        let (before, after) = (&self.before, &self.after);
        let agent = format!("{} {}", sh_quote(&self.agent), self.words);
        format!("{before}export {words} && {after}{launcher} {agent} )")
    }
    /// The answer for RESULT, the CallToolResult of the run.
    fn report(&self, slot: i64, result: &Json, translate: bool) -> Json {
        let data = Bridge::payload(result);
        let code = data.int("exitCode");
        let timed_out = data.get("timedOut").is_some_and(Json::truthy);
        let output = strip_ansi(data.s("output"));
        let done = code == Some(0) && !timed_out && !result.is_true("isError");
        let mut answer = obj! {
            "agent" => self.agent,
            "slot" => slot,
            "visible" => false,
            "paneId" => Json::Null,
            "windowId" => Json::Null,
            "owner" => Json::Null,
            "worktree" => self.worktree,
            "parentAgentId" => self.parent,
            "workerAgentId" => self.worker,
            "exitCode" => code,
            "timedOut" => timed_out,
            "duration_s" => 0.0,
            "receiptVerified" => code.is_some(),
            "status" => if done { "completed" } else { "failed" },
            "output" => output,
            "communication" => obj! {
                "status" => "not_requested", "message_id" => Json::Null,
                "acknowledged" => false, "replyReceived" => false
            },
        };
        if !done {
            let shown = result.list("content").first();
            let shown = shown.map_or("empty result", |block| block.s("text"));
            answer.put(
                "error",
                match code {
                    _ if timed_out => "nested workflow timed out".to_owned(),
                    Some(code) => format!("agent process exited with code {code}"),
                    None => format!(
                        "nested workflow returned no verified process exit receipt: {shown}"
                    ),
                },
            );
        }
        // Where Python's splitlines breaks a line.
        let breaks = |c: char| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
        let frames: Vec<Json> = output
            .split(breaks)
            .map(str::trim)
            .filter(|line| translate && line.starts_with('{') && line.ends_with('}'))
            .filter_map(|line| strict_json(line).ok())
            .collect();
        if !frames.is_empty() {
            match ext::translate(&obj! { "source" => "auto", "frames" => frames }) {
                Ok(told) => answer.put("translation", told),
                Err(note) => answer.put("translation_note", note),
            }
        }
        answer
    }
}

fn nested_workflow(bridge: &Arc<Bridge>, args: &Json) -> Res<Json> {
    let started = Instant::now();
    let plan = plan(args, &agent_cli_config()?)?;
    let requested = match args.get("slot") {
        None | Some(Json::Null) => None,
        Some(Json::Int(slot)) => Some(*slot),
        Some(_) => {
            let max = bridge.config.int("max_slots").unwrap_or_default();
            return fail(format!("tmux slot must be an integer in 1..{max}"));
        }
    };
    bridge.start()?;
    let launcher = launcher()?;
    let native = match plan.native {
        true => native_override(&plan.agent)?,
        false => None,
    };
    let timeout = args
        .get("timeoutSeconds")
        .or(bridge.config.get("timeout_s"));
    let (slot, result, pane) = bridge.with_nested_slot(requested, |slot| {
        let command = plan.command(slot, &launcher, native.as_deref());
        let run = obj! { "command" => command, "slot" => slot, "timeoutSeconds" => timeout };
        let result = bridge
            .call_held("mios_tmux_execute_command", &run)
            .unwrap_or_else(|error| error_result(&error.to_string()));
        let desktop = bridge.desktop();
        let held = desktop.and_then(|desktop| lock(&desktop.slots).get(&slot).cloned());
        if let (Some(desktop), Some(held)) = (desktop, &held) {
            set_task_state(
                desktop,
                held,
                &plan.task_key,
                task_state(&Bridge::payload(&result)),
            );
        }
        Ok((slot, result, held.map(|held| held.pane)))
    })?;
    let translate = args.get("translate_output").is_none_or(Json::truthy);
    let mut answer = plan.report(slot, &result, translate);
    answer.put(
        "duration_s",
        (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
    );
    if let Some(desktop) = bridge.desktop() {
        answer.put("visible", true);
        answer.put("paneId", pane);
        answer.put("windowId", desktop.ui.get("window"));
        answer.put("owner", &desktop.owner_id);
    }
    Ok(answer)
}
fn error_result(text: &str) -> Json {
    obj! { "content" => arr![obj! { "type" => "text", "text" => text }], "isError" => true }
}
fn task_state(reply: &Json) -> &'static str {
    if reply.get("timedOut").is_some_and(Json::truthy) {
        return "blocked";
    }
    match reply.int("exitCode") {
        Some(0) => "done",
        Some(_) => "error",
        None => "waiting",
    }
}
/// All witnesses are checked atomically in the native tmux resolver.
/// A changed pane, PID, owner or task is never relabelled by a late receipt.
fn set_task_state(desktop: &Desktop, held: &Slot, task: &str, state: &str) {
    let (pane, pid, owner) = (&held.pane, &held.pid, &desktop.owner_id);
    if !is_pane(pane)
        || !matches(r"[0-9]+", pid)
        || !matches(r"[A-Fa-f0-9]{16,64}", owner)
        || !matches(TASK_KEY, task)
    {
        return;
    }
    let mut guard = format!("#{{==:#{{pane_id}},{pane}}}");
    for (name, value) in [
        ("pane_pid", pid.as_str()),
        ("@mios-mcp-owner", owner),
        ("@mios-workspace-task-id", task),
    ] {
        guard = format!("#{{&&:{guard},#{{==:#{{{name}}},{value}}}}}");
    }
    let set = format!("set-option -p -t {pane} @mios-agent-state {state}");
    // Chrome is observational; never turn a rendering failure into a failed task.
    let _ = tmux(
        desktop.ui.s("socket"),
        &["if-shell", "-F", "-t", pane, &guard, &set],
    );
}

/// Read-only snapshot of owned worker slots and passive empty Agents reservations.
fn workspace_slots(bridge: &Bridge) -> Res<Json> {
    let desktop = bridge.wants_desktop;
    let mut ui = bridge.visible();
    if ui.is_none() && desktop {
        ui = desk::human_tmux_context(None, None).ok().flatten();
    }
    let Some(ui) = ui else {
        return Ok(obj! {
            "visible" => false, "headPane" => Json::Null, "windowId" => Json::Null,
            "owner" => Json::Null, "slots" => arr![], "reservedEmptySlots" => arr![],
        });
    };
    // Compact views park fleet workers in one-pane windows. Read one
    // topology snapshot so a resize cannot count a pane in both locations.
    let format = "#{pane_id}|#{@mios-mcp-owner}|#{@mios-workspace-worker}|#{@mios-workspace-slot}|#{@mios-workspace-reserved}|#{@mios-agent-kind}|#{pane_dead}|#{pane_pid}|#{pane_width}x#{pane_height}|#{@mios-worker-launch-id}|#{window_id}|#{session_name}|#{@mios-workspace-storage-for}|#{window_panes}";
    let listed = tmux(ui.s("socket"), &["list-panes", "-a", "-F", format])?;
    let (live, reserved) = pane_rows(&listed, &ui, desktop);
    let mut slots = Vec::new();
    if desktop
        && live
            .rows()
            .iter()
            .any(|(_, info)| !info.s("launch").is_empty())
    {
        slots = fleet_slots(&ui, &live)?;
    }
    if let Some(own) = bridge.desktop() {
        let held = lock(&own.slots).clone();
        for (slot, held) in held {
            let Some(info) = live.get(&held.pane) else {
                continue;
            };
            if info.s("owner") == own.owner_id
                && info.s("pid") == held.pid
                && info.s("workerHead") == ui.s("pane")
                && info.s("slot") == slot.to_string()
                && info.is_true("isAlive")
                && info.s("launch").is_empty()
            {
                slots.push(obj! {
                    "slot" => slot,
                    "paneId" => held.pane,
                    "pid" => held.pid,
                    "size" => info.get("size"),
                    "dynamic" => held.dynamic,
                    "isAlive" => true,
                    "busy" => bridge.busy(slot),
                    "agentKind" => info.get("agentKind"),
                });
            }
        }
    }
    Ok(obj! {
        "visible" => true, "headPane" => ui.get("pane"), "windowId" => ui.get("window"),
        "owner" => bridge.desktop().map(|own| &own.owner_id), "slots" => slots, "reservedEmptySlots" => reserved,
    })
}
/// The panes that belong to this head's workspace by pane ID, and its waiting empty cells.
fn pane_rows(listed: &str, ui: &Json, desktop: bool) -> (Json, Vec<Json>) {
    let (mut live, mut reserved) = (obj! {}, Vec::new());
    let head = ui.s("pane");
    let storage = format!("mios-workspace-{}", head.trim_start_matches('%'));
    for line in listed.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        let [pane, owner, worker_head, slot, waiting, kind, dead, pid, size, launch, window, session, storage_for, count] =
            parts[..]
        else {
            continue;
        };
        let parked = window != ui.s("window");
        let ours = if parked {
            desktop
                && !launch.is_empty()
                && worker_head == head
                && storage_for == head
                && session == storage
                && count == "1"
                && matches("@[0-9]+", window)
        } else {
            session == ui.s("session")
        };
        if !ours {
            continue;
        }
        let kind = Some(kind).filter(|kind| !kind.is_empty());
        live.put(
            pane,
            obj! {
                "owner" => owner, "workerHead" => worker_head, "slot" => slot, "launch" => launch,
                "reservedPid" => waiting, "agentKind" => kind, "isAlive" => dead == "0",
                "pid" => pid, "size" => size, "parked" => parked,
            },
        );
        if !parked
            && worker_head == head
            && !waiting.is_empty()
            && owner.is_empty()
            && kind.is_none()
        {
            let number = Some(slot).filter(|slot| matches("[0-9]+", slot));
            let number = number.and_then(|slot| slot.parse::<i64>().ok());
            reserved
                .push(obj! { "slot" => number, "paneId" => pane, "size" => size, "empty" => true });
        }
    }
    (live, reserved)
}
fn fleet_slots(ui: &Json, live: &Json) -> Res<Vec<Json>> {
    let ctx = desk::workspace_call("launch-context", Some(ui), obj! {})?;
    if !ctx.get("managed").is_some_and(Json::truthy)
        || ctx.s("head") != ui.s("pane")
        || ctx.s("window") != ui.s("window")
    {
        return Ok(Vec::new());
    }
    let ledger = headctx::ledger(None)?;
    let mut slots = Vec::new();
    for (pane, info) in live.rows() {
        let (launch, generation) = (info.s("launch"), ctx.s("generation"));
        if let Some(slot) = headctx::native_slot(&ledger, ui, pane, info, launch, generation)? {
            slots.push(slot.with(&obj! { "parked" => info.get("parked") }));
        }
    }
    Ok(slots)
}
/// Releases idle worker slots this head owns and restores the clean layout.
fn release_workspace_slot(bridge: &Bridge, slot: &Json) -> Res<Json> {
    let Some(desktop) = bridge.desktop() else {
        return fail("workspace slot release requires a visible managed workspace");
    };
    let mut only = None;
    let owned = || lock(&desktop.slots).keys().copied().collect::<Vec<i64>>();
    if slot.as_str() == Some("all") {
        let busy: Vec<_> = owned().into_iter().filter(|n| bridge.busy(*n)).collect();
        if !busy.is_empty() {
            return fail(format!("cannot release all slots while busy: {busy:?}"));
        }
    } else {
        let max = bridge.config.int("max_slots").unwrap_or_default();
        let number = match slot {
            Json::Int(number) if (1..=max).contains(number) => *number,
            _ => return fail(format!("slot must be an integer in 1..{max} or 'all'")),
        };
        if bridge.busy(number) {
            return fail(format!(
                "workspace slot {number} is busy; wait for completion before releasing"
            ));
        }
        if !owned().contains(&number) {
            return fail(format!("workspace slot {number} is not owned by this head"));
        }
        only = Some(number);
    }
    bridge.retire(only)?;
    Ok(obj! { "released" => true, "slot" => slot, "remainingSlots" => owned() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const START: &str = r##"( case "$TMUX_PANE" in %*) ;; *) exit 69;; esac; [ "$(tmux display-message -p -t "$TMUX_PANE" '#{pane_id}')" = "$TMUX_PANE" ] || exit 69; trap "##;
    const CLEAR: &str = r#"'for _mios_opt in @mios-agent-kind @mios-agent-role @mios-agent-state @mios-workspace-task-id @mios-workspace-task-tag @mios-workspace-task-title; do tmux set-option -pqu -t "$TMUX_PANE" "$_mios_opt" || :; done' EXIT; "#;
    const WAIT: &str = r#"'rc=$?; tmux set-option -pq -t "$TMUX_PANE" @mios-agent-state waiting || :; exit "$rc"' EXIT; "#;

    fn cli() -> Json {
        obj! { "branch_rule" => "^cloud/[a-z0-9]+$", "tools" => arr![
            obj! { "name" => "local", "kind" => "npm", "launch_template" => "local -p {task} -o json" },
            obj! { "name" => "far", "kind" => "cloud",
                "launch_template" => "far go --env {env_id} {task} -b {base} -R {repo} {session} {task_id} {id}" },
            obj! { "name" => "plain", "kind" => "npm" },
            obj! { "name" => "tail", "kind" => "npm", "launch_template" => "tail run" },
        ] }
    }
    fn args(text: &str) -> Json {
        strict_json(text).unwrap()
    }

    /// Commands and refusals are the texts Python's nested_workflow gave for these calls.
    #[test]
    fn plans_reports_and_pane_rows() {
        let cli = cli();
        let set = r#"tmux set-option -p -t "$TMUX_PANE" "#;
        let env = r#"export MIOS_AGENT_ROLE=worker MIOS_WORKSPACE_SLOT=3 MIOS_WORKSPACE_PANE="$TMUX_PANE" MIOS_AGENT_LAUNCH_PANE="$TMUX_PANE""#;
        for (agent, trap, call, rest) in [
            ("local", WAIT, r#"{"agent":"local","task":"say 'hi' {repo}","task_id":"task_4021-long-name","display_title":"Fix it","parent_agent_id":"h:1","worker_agent_id":"w1"}"#,
                format!(r#"{set}@mios-workspace-task-id task_4021-long-name && {set}@mios-workspace-task-tag task-4021 && {set}@mios-workspace-task-title 'Fix it' && {env} MIOS_PARENT_AGENT_ID=h:1 MIOS_WORKER_AGENT_ID=w1 && /opt/mios agent local -p 'say '"'"'hi'"'"' ${{MIOS_REPO:-.}}' -o json )"#)),
            ("far", CLEAR, r#"{"agent":"far","task":"go","branch":"cloud/a1","repo":"o/r; x","env_id":"e"}"#,
                format!("{env} && if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then git checkout cloud/a1 2>/dev/null || git checkout -b cloud/a1; fi && export GIT_BRANCH=cloud/a1 MIOS_BRANCH=cloud/a1 && /opt/mios agent far go --env e go -b ${{MIOS_BASE_BRANCH:-main}} -R 'o/r; x' ${{SESSION_ID:-default}} ${{TASK_ID:-default}} ${{TASK_ID:-default}} )")),
            ("tail", WAIT, r#"{"agent":"tail","task":"do","worker_agent_id":"mios-w3-tail-fix-it","task_id":"t-1"}"#,
                format!("{set}@mios-workspace-task-id t-1 && {set}@mios-workspace-task-tag t-1 && {set}@mios-workspace-task-title 'fix it' && {env} MIOS_WORKER_AGENT_ID=mios-w3-tail-fix-it && /opt/mios agent tail run do )")),
            ("plain", CLEAR, r#"{"agent":"plain","task":"--version","worktree":"/usr"}"#,
                format!("cd /usr && {env} && /opt/mios agent plain --version )")),
        ] {
            let command = plan(&args(call), &cli).unwrap().command(3, "/opt/mios agent", None);
            let tags = format!("{set}@mios-agent-kind {agent} && {set}@mios-agent-role worker && {set}@mios-agent-state running && ");
            assert_eq!(command, format!("{START}{trap}{tags}{rest}"), "{call}");
        }
        for (task, tag) in [
            ("abcdefghijklm.1234567", "abcdef-34567"),
            ("abcdefghijklmnop", "abcdefghijkl"),
        ] {
            assert_eq!(task_tag(task), tag, "{task}");
        }

        let none = obj! { "tools" => arr![] };
        // Without a branch the rule is quoted, not compiled.
        let odd = obj! { "tools" => arr![obj! { "name" => "a", "branch_rule" => "(" }] };
        let refusal =
            |cli: &Json, call: &str| plan(&args(call), cli).err().expect(call).to_string();
        for (cli, call, text) in [
            (&cli, r#"{"agent":"plain"}"#, "nested_workflow requires agent and task"),
            (&cli, r#"{"agent":"none","task":"x"}"#, "Agent 'none' is not in the SSOT CLI catalog: ['far', 'local', 'plain', 'tail']"),
            (&cli, r#"{"agent":"far","task":"x"}"#, "Cloud agent 'far' requires an isolated branch matching '^cloud/[a-z0-9]+$'; got 'none'"),
            (&cli, r#"{"agent":"far","task":"x","branch":"cloud/a\n"}"#, "Cloud agent 'far' requires an isolated branch matching '^cloud/[a-z0-9]+$'; got 'cloud/a\n'"),
            (&cli, r#"{"agent":"plain","task":"x","worktree":"/nope"}"#, "folder_trust_unverified: folder_trust_not_canonical"),
            (&cli, r#"{"agent":"plain","task":"-v","worktree":"/nope"}"#, "worktree directory does not exist: /nope"),
            (&cli, r#"{"agent":"plain","task":"-v","worktree":"rel"}"#, "worktree must be an absolute path"),
            (&cli, r#"{"agent":"plain","task":"x","parent_agent_id":""}"#, "parent_agent_id must be a valid agent identifier"),
            (&cli, r#"{"agent":"plain","task":"x","worker_agent_id":7}"#, "worker_agent_id must be a valid agent identifier"),
            (&cli, r#"{"agent":"plain","task":"x","display_title":"T\n"}"#, "display_title must be a short printable task title"),
            (&cli, r#"{"agent":"plain","task":"x","display_title":"T"}"#, "display_title requires a stable task_id or a task-associated worker ID"),
            (&none, r#"{"agent":"a","task":"x"}"#, "Agent 'a' is not in the SSOT CLI catalog: []"),
            (&odd, r#"{"agent":"a","task":"x"}"#, "Cloud agent 'a' requires an isolated branch matching '('; got 'none'"),
        ] {
            assert_eq!(refusal(cli, call), text, "{call}");
        }
        assert!(refusal(&odd, r#"{"agent":"a","task":"x","branch":"b"}"#).contains("unclosed"));

        // The shipped catalogue: a cloud row starts by its own name, not by its template's program.
        let cli = vendor("agent_cli");
        for (call, words) in [
            (
                r#"{"agent":"claude","task":"run unit tests"}"#,
                "claude -p 'run unit tests' )",
            ),
            (
                r#"{"agent":"codex","task":"run build"}"#,
                "codex exec 'run build' )",
            ),
            (
                r#"{"agent":"gemini","task":"summarize logs"}"#,
                "gemini -p 'summarize logs' -o json --approval-mode default )",
            ),
            (
                r#"{"agent":"agy","task":"audit gates"}"#,
                "agy -p 'audit gates' --output-format json )",
            ),
            (
                r#"{"agent":"claude","task":"--version"}"#,
                "claude --version )",
            ),
            (r#"{"agent":"codex","task":"-v"}"#, "codex -v )"),
            (
                r#"{"agent":"claude-cloud","task":"analyze repo","branch":"cloud/analysis"}"#,
                "claude-cloud --cloud 'analyze repo' )",
            ),
            (
                r#"{"agent":"codex-cloud","task":"fix bug","branch":"cloud/bugfix","env_id":"prod-env"}"#,
                "codex-cloud cloud exec --env prod-env 'fix bug' )",
            ),
            (
                r#"{"agent":"codex-cloud","task":"do task","branch":"cloud/purpose-123"}"#,
                "codex-cloud cloud exec --env ${CODEX_ENV_ID:-default} 'do task' )",
            ),
            (
                r#"{"agent":"jules","task":"refactor module","branch":"cloud/refactor","repo":"org/repo"}"#,
                "jules remote new --repo org/repo --session 'refactor module' )",
            ),
            (
                r#"{"agent":"jules","task":"refactor","branch":"cloud/safe","repo":"evil/repo; rm -rf /"}"#,
                "jules remote new --repo 'evil/repo; rm -rf /' --session refactor )",
            ),
            (
                r#"{"agent":"gh-agent-task","task":"deploy check","branch":"cloud/deploy","base":"main","repo":"org/repo"}"#,
                "gh-agent-task agent-task create 'deploy check' -b main -R org/repo )",
            ),
        ] {
            let given = args(call);
            let command = plan(&given, &cli)
                .unwrap()
                .command(1, "/usr/bin/mios agent", None);
            assert!(
                command.ends_with(&format!(" && /usr/bin/mios agent {words}")),
                "{command}"
            );
            let branch = given.s("branch");
            let named = format!("export GIT_BRANCH={branch} MIOS_BRANCH={branch} ");
            assert_eq!(command.contains(&named), !branch.is_empty(), "{command}");
        }
        for (call, text) in [
            (
                r#"{"agent":"nonexistent-bot","task":"do work"}"#,
                "not in the SSOT CLI catalog",
            ),
            (
                r#"{"agent":"codex-cloud","task":"do task","branch":"main"}"#,
                "requires an isolated branch matching",
            ),
            (
                r#"{"agent":"claude-cloud","task":"do task","branch":"feat/my-feature"}"#,
                "requires an isolated branch matching",
            ),
            (
                r#"{"agent":"codex-cloud","task":"do task","branch":"cloud/"}"#,
                "requires an isolated branch matching",
            ),
            (
                r#"{"agent":"codex-cloud","task":"do task"}"#,
                "requires an isolated branch matching",
            ),
        ] {
            assert!(refusal(&cli, call).contains(text), "{call}");
        }

        let plan = plan(&args(r#"{"agent":"claude","task":"x"}"#), &cli).unwrap();
        for (data, status, key, text) in [
            (
                r#"{"exitCode":0,"output":"\u001b[31mred\u001b[0m\u001b]0;t\u0007"}"#,
                "completed",
                "output",
                "red0;t\x07",
            ),
            (
                r#"{"exitCode":7}"#,
                "failed",
                "error",
                "agent process exited with code 7",
            ),
            (
                r#"{"exitCode":0,"timedOut":true}"#,
                "failed",
                "error",
                "nested workflow timed out",
            ),
            (
                r#"{"exitCode":"0","output":5}"#,
                "failed",
                "error",
                r#"nested workflow returned no verified process exit receipt: {"exitCode": "0", "output": 5}"#,
            ),
            (
                r#"{"status":"delivered","exitCode":"0","output":"DEVLOOP-PLANTED-FAKE-RECEIPT"}"#,
                "failed",
                "error",
                r#"nested workflow returned no verified process exit receipt: {"status": "delivered", "exitCode": "0", "output": "DEVLOOP-PLANTED-FAKE-RECEIPT"}"#,
            ),
        ] {
            let block = obj! { "type" => "text", "text" => args(data).dumps(false, true) };
            let mut wire = obj! { "content" => arr![block] };
            let answer = plan.report(3, &wire, false);
            wire.put("structuredContent", args(data));
            assert_eq!(plan.report(3, &wire, false), answer, "{data}");
            assert_eq!(
                (answer.s("status"), answer.s(key)),
                (status, text),
                "{data}"
            );
            assert_eq!(answer.has("error"), key == "error", "{data}");
            // Only a real exit code is a receipt, and no output is an acknowledgement.
            let real = !data.contains(r#":"0""#);
            assert_eq!(answer.is_true("receiptVerified"), real, "{data}");
            assert_eq!(answer.int("exitCode").is_some(), real, "{data}");
            assert_eq!(answer.get("exitCode") == Some(&Json::Null), !real, "{data}");
            let talk = answer.get("communication").unwrap();
            assert_eq!(talk.get("acknowledged"), Some(&Json::Bool(false)));
        }
        let broken = plan.report(3, &error_result("slot is gone"), true);
        assert_eq!(broken.get("exitCode"), Some(&Json::Null));
        assert!(broken.s("error").ends_with("receipt: slot is gone"));
        for (reply, state) in [
            (r#"{"timedOut":true,"exitCode":0}"#, "blocked"),
            (r#"{"exitCode":true}"#, "waiting"),
        ] {
            assert_eq!(task_state(&args(reply)), state, "{reply}");
        }

        // Only this head's panes and storage count.
        let ui = obj! { "pane" => "%1", "window" => "@1", "session" => "main" };
        let parked = "%8|abc|%1|3||codex|0|123|80x20|abc|@4|mios-workspace-1|%1|1";
        let (live, _) = pane_rows(parked, &ui, true);
        assert!(live.get("%8").unwrap().is_true("parked"));
        for (from, to, desktop) in [
            ("|%1|1", "|%1|2", true),
            ("workspace-1", "workspace-2", true),
            ("|%1|1", "|%9|1", true),
            ("|%1|3", "|%9|3", true),
            ("", "", false),
        ] {
            let (live, _) = pane_rows(&parked.replace(from, to), &ui, desktop);
            assert_eq!(live, obj! {}, "{from} -> {to}, desktop {desktop}");
        }
        let empty = "%3||%1|2|77||0|77|80x24||@1|main||2\n%4||%1|2|77||0|77|80x24||@1|other||2";
        let (live, reserved) = pane_rows(empty, &ui, true);
        assert_eq!(live.rows().len(), 1);
        let row = obj! { "slot" => 2, "paneId" => "%3", "size" => "80x24", "empty" => true };
        assert_eq!(reserved, [row]);
    }

    /// Only an owned, clean folder that the caller's CLI trusts gets a plan, and a refused run starts
    /// no terminal. HOME belongs to the process, so this runs again in a child of its own.
    #[test]
    fn a_worktree_needs_the_trust_of_its_cli() {
        if let Some(repo) = env("NESTED_TEST_REPO") {
            let cli = vendor("agent_cli");
            // The caller's own branch never stands in for the one that is missing.
            let call = obj! { "agent" => "codex-cloud", "task" => "do task" };
            let why = plan(&call, &cli).err().unwrap().to_string();
            assert!(why.ends_with("; got 'none'"), "{why}");
            let config = vendor("mcp.tmux").with(&obj! { "binary" => "/nonexistent/tmux-mcp" });
            let bridge = Bridge::new(config, false).unwrap();
            let link = format!("{repo}-link");
            std::os::unix::fs::symlink(&repo, &link).unwrap();
            let dirt = format!("{repo}/dirty.txt");
            for (agent, folder, dirty, trusted) in [
                ("codex", &repo, false, true),
                ("opencode", &repo, false, true),
                ("agy", &repo, false, false),
                ("vibe", &repo, false, false),
                ("opencode", &link, false, false),
                ("opencode", &repo, true, false),
                ("codex", &repo, true, false),
            ] {
                if dirty {
                    std::fs::write(&dirt, "x").unwrap();
                }
                let call = obj! { "agent" => agent, "task" => "run", "worktree" => folder.clone() };
                let row = format!("{agent} {folder} dirty={dirty}");
                let ran = nested_workflow(&bridge, &call).unwrap_err().to_string();
                let stopped = match trusted {
                    true => "tmux-mcp unavailable: ",
                    false => "folder_trust_unverified: ",
                };
                assert!(ran.starts_with(stopped), "{row}: {ran}");
                match plan(&call, &cli) {
                    Ok(plan) => {
                        let command = plan.command(1, "/usr/bin/mios agent", None);
                        let enters = command.contains(&format!("cd {folder} && "));
                        assert!(trusted && enters, "{row}: {command}");
                    }
                    Err(error) => {
                        let told = error.to_string().starts_with("folder_trust_unverified: ");
                        assert!(!trusted && told, "{row}: {error}");
                    }
                }
            }
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(root.path()).unwrap();
        let (home, repo) = (base.join("home"), base.join("repo"));
        let mut made = Command::new("sh");
        made.args(["-c", r#"set -e; umask 022; mkdir "$2"; git init -q -b cloud/fallback "$2"
git -C "$2" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m base
umask 077; mkdir -p "$1/.codex"; printf '[projects."%s"]\ntrust_level = "trusted"\n' "$2" > "$1/.codex/config.toml""#, "sh"]);
        assert!(made.arg(&home).arg(&repo).status().unwrap().success());
        let own = "front::nested::tests::a_worktree_needs_the_trust_of_its_cli";
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", own])
            .current_dir(&repo)
            .envs([("HOME", &home), ("NESTED_TEST_REPO", &repo)])
            .env_remove("MIOS_TMUX_MCP_BINARY")
            .env("MIOS_VENDOR_TOML", VENDOR_TOML)
            .envs(
                [
                    "VENDOR_TOML_D",
                    "HOST_TOML",
                    "HOST_TOML_D",
                    "USER_TOML",
                    "USER_TOML_D",
                ]
                .map(|name| (format!("MIOS_{name}"), "/nonexistent")),
            )
            .output()
            .unwrap();
        let told = text(&done.stdout);
        assert!(done.status.success() && told.contains("1 passed"), "{told}");
    }

    #[test]
    fn task_marks_and_sessions_live() {
        // A late receipt marks only its own task, in its own pane.
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("s").display().to_string();
        let run = |words: &[&str]| tmux(&socket, words).unwrap();
        let start = "-f /dev/null new-session -d -P -F";
        let mut start: Vec<_> = start.split(' ').collect();
        start.extend(["#{pane_id} #{pane_pid}", "sleep 60"]);
        let made = run(&start);
        let (pane, pid) = made.split_once(' ').unwrap();
        let (owner, other) = ("0a".repeat(16), "0b".repeat(16));
        let desktop = Desktop {
            ui: obj! { "socket" => socket },
            owner_id: owner.clone(),
            config: obj! {},
            env: Vec::new(),
            slots: Mutex::default(),
        };
        let mut held = Slot {
            pane: pane.into(),
            pid: pid.into(),
            start: None,
            tty: String::new(),
            upstream: 1,
            dynamic: true,
            workspace_ui: Json::Null,
        };
        let mark = |name: &str, value: &str| run(&["set-option", "-p", "-t", pane, name, value]);
        mark("@mios-workspace-task-id", "t-1");
        let rows = [
            ("another task", &owner, pid, "t-2", "done", ""),
            ("no task", &owner, pid, "", "done", ""),
            ("its own task", &owner, pid, "t-1", "error", "error"),
            ("a reused pane", &owner, "1", "t-1", "done", "error"),
            ("a foreign pane", &other, pid, "t-1", "done", "error"),
        ];
        let seen = rows.map(|(_, owner, pid, task, state, _)| {
            mark("@mios-mcp-owner", owner);
            held.pid = pid.into();
            set_task_state(&desktop, &held, task, state);
            run(&["display-message", "-p", "-t", pane, "#{@mios-agent-state}"])
        });
        run(&["kill-server"]);
        for ((row, .., expected), seen) in rows.into_iter().zip(seen) {
            assert_eq!(seen, expected, "{row}");
        }

        // Sessions are bounded capabilities that expire.
        let config = obj! { "enabled" => false, "max_sessions" => 1, "session_idle_s" => 1 };
        let bad = Sessions::new(config.clone().with(&obj! { "session_idle_s" => 0 }));
        let sessions = Sessions::new(config.clone()).unwrap();
        let (none, wrong) = (obj! {}, obj! { "session" => "x" });
        let (one, all) = (obj! { "slot" => 1 }, obj! { "slot" => "all" });
        for (answer, text) in [
            (
                bad.map(|_| Json::Null),
                "[mcp.tmux].session_idle_s must be a positive integer",
            ),
            (
                sessions.open(),
                "MiOS terminal interface is disabled in SSOT",
            ),
            (sessions.workspace_slots(&none, true), NO_SESSION),
            (sessions.call("t", &wrong, false), UNKNOWN_SESSION),
            (
                sessions.release_workspace_slot(&none, false),
                "mios_workspace_release_slot requires slot (integer or 'all')",
            ),
            (
                sessions.workspace_slots(&one, false),
                "mios_workspace_slots accepts only optional session",
            ),
            (
                sessions.release_workspace_slot(&all, false),
                "workspace slot release requires a visible managed workspace",
            ),
        ] {
            assert_eq!(answer.expect_err(text).to_string(), text);
        }

        // A row put in by hand: expiry and leases need no terminal.
        let row = Session {
            bridge: Bridge::new(config, false).unwrap(),
            used: Instant::now(),
            active: 0,
        };
        lock(&sessions.table).rows.insert("t".into(), row);
        let lease = sessions
            .lease(&mut obj! { "session" => "t" }, true, true)
            .unwrap();
        let retired = || sessions.retire("t").unwrap_err().to_string();
        assert!(retired().contains("is busy"));
        let all = sessions.clone();
        let reaper = std::thread::spawn(move || all.expire());
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(lock(&sessions.table).rows.len(), 1);
        drop(lease);
        let freed = Instant::now();
        reaper.join().unwrap();
        assert!(freed.elapsed() > Duration::from_millis(900));
        assert_eq!(retired(), UNKNOWN_SESSION);
    }
}
