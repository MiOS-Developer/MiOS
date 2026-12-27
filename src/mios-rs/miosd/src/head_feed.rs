// AI-hint: `miosd head-feed serve|once|show`: keeps the MiOS AI workspace head fed. Every [mcp.tmux.workspace.dispatch].poll_s it reads the head pane and the agent panes on the workspace tmux server; when the head has sat idle at an empty prompt for head_interval_s it types ONE short nudge naming the agent count against target, unread relay mail for the head, stalled agent panes (no output for evidence_s) and the next open tasks from the head's tasks.jsonl. It never types over text in the prompt, types a nudge only when it differs from the last one that head got, and at most once per busy_interval_s. Workspace panes with no agent in them are not counted. Settings: [mcp.tmux.workspace.feed] + [mcp.tmux.workspace.dispatch].
// AI-related: usr/share/mios/mios.toml [mcp.tmux.workspace.feed], usr/lib/systemd/user/mios-head-feed.service, usr/libexec/mios/mios-mcp-server (@mios-agent-role / @mios-workspace-worker pane options), usr/share/mios/ai/head-orchestrator.md
//
// Why: a head that finishes its turn sits idle with work queued, because nothing else in MiOS sends it the
// dispatch cadence the SSOT defines. The nudge's wording is [mcp.tmux.workspace.feed.text].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use clap::Subcommand;
use regex::Regex;
use sha2::{Digest, Sha256};
use toml::Value;

#[derive(Subcommand, Debug, Clone)]
pub enum HeadFeedCommand {
    /// Watch the workspace head and nudge it when it idles
    Serve,
    /// Look once and print what would be sent (nothing is typed)
    Once,
    /// Print the settings in force
    Show,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub enabled: bool,
    pub socket_name: String,
    pub poll: Duration,
    pub head_idle: Duration,
    /// Least time between two nudges; an unchanged nudge is never typed again.
    pub spacing: Duration,
    pub stall: Duration,
    pub target_agents: u32,
    pub tasks_file: String,
    pub max_tasks: usize,
    pub idle_prompt: Vec<Regex>,
    pub global_goal: String,
    /// Relay identity of this node's head: `[mcp.tmux.workspace.head].relay_id_prefix` + short host.
    pub head_relay_id: String,
    /// `[mcp.agents].state_directory`, relative to the caller's state home.
    pub relay_state_dir: String,
    /// `[mcp.tmux.workspace.feed.text]`: every word of the nudge.
    pub text: NudgeText,
}

/// The nudge's wording, from `[mcp.tmux.workspace.feed.text]`. Placeholders:
/// `{goal}` `{agents}` `{target}` `{unread}` `{stalled}` `{tasks}`.
#[derive(Clone, Debug, PartialEq)]
pub struct NudgeText {
    pub header: String,
    pub target: String,
    pub unread: String,
    pub stalled: String,
    pub tasks: String,
    pub task_item: String,
    pub closing: String,
}

impl NudgeText {
    fn from_table(t: &toml::Table, sect: &str) -> Result<Self, String> {
        let get = |k: &str| -> Result<String, String> {
            t.get(k)
                .and_then(Value::as_str)
                .filter(|s| s.len() <= 600)
                .map(str::to_owned)
                .ok_or(format!(
                    "[{sect}].{k} must be a string of at most 600 characters"
                ))
        };
        Ok(Self {
            header: get("header")?,
            target: get("target")?,
            unread: get("unread")?,
            stalled: get("stalled")?,
            tasks: get("tasks")?,
            task_item: get("task_item")?,
            closing: get("closing")?,
        })
    }
}

impl Config {
    pub fn from_ssot(doc: &Value) -> Result<Self, String> {
        let ws = doc
            .get("mcp")
            .and_then(|m| m.get("tmux"))
            .and_then(|t| t.get("workspace"))
            .ok_or("[mcp.tmux.workspace] is missing")?;
        let d = ws
            .get("dispatch")
            .and_then(Value::as_table)
            .ok_or("[mcp.tmux.workspace.dispatch] is missing")?;
        let f = ws
            .get("feed")
            .and_then(Value::as_table)
            .ok_or("[mcp.tmux.workspace.feed] is missing")?;
        let secs = |t: &toml::Table, k: &str, sect: &str| -> Result<Duration, String> {
            match t.get(k).and_then(Value::as_integer) {
                Some(v) if (1..=86_400).contains(&v) => Ok(Duration::from_secs(v as u64)),
                _ => Err(format!(
                    "[{sect}].{k} must be a whole number of seconds 1..=86400"
                )),
            }
        };
        let ds = "mcp.tmux.workspace.dispatch";
        let fs = "mcp.tmux.workspace.feed";
        let socket_name = doc
            .get("terminal")
            .and_then(|v| v.get("desktop"))
            .and_then(|v| v.get("namespace"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .ok_or("[terminal.desktop].namespace must be a plain tmux -L name")?
            .to_owned();
        let tasks_file = f
            .get("tasks_file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.starts_with('/') && !s.contains(".."))
            .ok_or(format!(
                "[{fs}].tasks_file must be a path relative to the head's directory"
            ))?
            .to_owned();
        let target = f
            .get("target_agents")
            .and_then(Value::as_integer)
            .unwrap_or(0);
        let max_tasks = f.get("max_tasks").and_then(Value::as_integer).unwrap_or(5);
        if !(0..=64).contains(&target) || !(1..=20).contains(&max_tasks) {
            return Err(format!(
                "[{fs}].target_agents must be 0..=64 and max_tasks 1..=20"
            ));
        }
        let idle_prompt = f
            .get("idle_prompt")
            .and_then(Value::as_array)
            .ok_or(format!("[{fs}].idle_prompt must list regexes"))?
            .iter()
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| format!("[{fs}].idle_prompt entries must be strings"))
                    .and_then(|s| Regex::new(s).map_err(|e| format!("[{fs}].idle_prompt: {e}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let global_goal = f
            .get("global_goal")
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty() && s.len() <= 600)
            .ok_or(format!("[{fs}].global_goal must be 1..=600 characters"))?;
        if idle_prompt.is_empty() {
            return Err(format!("[{fs}].idle_prompt must not be empty"));
        }
        let prefix = ws
            .get("head")
            .and_then(|h| h.get("relay_id_prefix"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("[mcp.tmux.workspace.head].relay_id_prefix is missing")?;
        let relay_state_dir = doc
            .get("mcp")
            .and_then(|m| m.get("agents"))
            .and_then(|a| a.get("state_directory"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.starts_with('/') && !s.contains(".."))
            .ok_or("[mcp.agents].state_directory must be a relative path")?
            .to_owned();
        let ts = "mcp.tmux.workspace.feed.text";
        let text = NudgeText::from_table(
            f.get("text")
                .and_then(Value::as_table)
                .ok_or(format!("[{ts}] is missing"))?,
            ts,
        )?;
        // Same normalization as mios-mcp-server's head launch (MIOS_HEAD_RELAY_ID).
        let raw = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let host: String = raw
            .trim()
            .split('.')
            .next()
            .unwrap_or("")
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let host = if host.is_empty() {
            "node".to_owned()
        } else {
            host
        };
        Ok(Self {
            enabled: f.get("enabled").and_then(Value::as_bool) == Some(true),
            socket_name,
            poll: secs(d, "poll_s", ds)?,
            head_idle: secs(d, "head_interval_s", ds)?,
            spacing: secs(d, "busy_interval_s", ds)?,
            stall: secs(d, "evidence_s", ds)?,
            target_agents: target as u32,
            tasks_file,
            max_tasks: max_tasks as usize,
            idle_prompt,
            global_goal,
            head_relay_id: format!("{prefix}{host}"),
            relay_state_dir,
            text,
        })
    }

    pub fn load() -> Result<Self, String> {
        let root = std::env::var_os("MIOS_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let doc = mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?;
        Self::from_ssot(&doc)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    pub id: String,
    pub role: String,
    /// An agent runs here. Empty workspace tiles carry the worker option but no agent kind.
    pub worker: bool,
    pub path: String,
    pub task: String,
}

/// One row of `tmux list-panes -a -F <PANE_FORMAT>` (tab separated).
pub const PANE_FORMAT: &str =
    "#{pane_id}\t#{@mios-agent-role}\t#{@mios-workspace-worker}\t#{pane_current_path}\t#{@mios-workspace-task-id}\t#{pane_dead}\t#{@mios-agent-kind}";

pub fn parse_panes(out: &str) -> Vec<Pane> {
    out.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            if c.len() < 7 || c[5] == "1" || !c[0].starts_with('%') {
                return None;
            }
            Some(Pane {
                id: c[0].to_owned(),
                role: c[1].to_owned(),
                worker: (!c[2].is_empty() || c[1] == "worker") && !c[6].is_empty(),
                path: c[3].to_owned(),
                task: c[4].to_owned(),
            })
        })
        .collect()
}

/// The prompt is idle and EMPTY: some line near the bottom matches an idle_prompt regex.
pub fn prompt_is_empty(screen: &str, patterns: &[Regex]) -> bool {
    let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    lines
        .iter()
        .rev()
        .take(8)
        .any(|l| patterns.iter().any(|p| p.is_match(l)))
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpenTask {
    pub id: String,
    pub title: String,
    pub priority: String,
}

/// Open tasks (in_progress first, then pending), by priority P0..P3, then file order.
pub fn open_tasks(jsonl: &str, max: usize) -> Vec<OpenTask> {
    let mut rows: Vec<(u8, u8, usize, OpenTask)> = jsonl
        .lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            let status = v.get("status")?.as_str()?;
            let rank = match status {
                "in_progress" => 0,
                "pending" => 1,
                _ => return None,
            };
            let priority = v
                .get("priority")
                .and_then(|p| p.as_str())
                .unwrap_or("P3")
                .to_owned();
            let p = priority.trim_start_matches('P').parse::<u8>().unwrap_or(9);
            let id = v.get("id")?.as_str()?.to_owned();
            let title: String = v.get("title")?.as_str()?.chars().take(80).collect();
            Some((
                rank,
                p,
                i,
                OpenTask {
                    id,
                    title,
                    priority,
                },
            ))
        })
        .collect();
    rows.sort_by_key(|r| (r.1, r.0, r.2));
    rows.into_iter().take(max).map(|r| r.3).collect()
}

/// Messages queued (not yet received) for `recipient` in a relay `state.json`.
pub fn unread_for(state_json: &str, recipient: &str) -> usize {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(state_json) else {
        return 0;
    };
    v.get("messages")
        .and_then(|m| m.as_array())
        .map(|m| {
            m.iter()
                .filter(|x| x["status"] == "queued" && x["to"] == recipient)
                .count()
        })
        .unwrap_or(0)
}

fn relay_unread(cfg: &Config) -> usize {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let state_home = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"));
    // Same order as mios-mcp-server: explicit state, the caller's state home,
    // then the MCP service state root when the service sets one.
    let mut dirs = vec![state_home.join(&cfg.relay_state_dir)];
    if let Some(root) = std::env::var_os("MIOS_MCP_STATE_DIR") {
        dirs.push(PathBuf::from(root).join(&cfg.relay_state_dir));
    }
    if let Some(o) = std::env::var_os("MIOS_AGENT_RELAY_STATE") {
        dirs.insert(0, PathBuf::from(o));
    }
    dirs.iter()
        .find_map(|d| std::fs::read_to_string(d.join("state.json")).ok())
        .map(|s| unread_for(&s, &cfg.head_relay_id))
        .unwrap_or(0)
}

pub fn nudge_text(
    text: &NudgeText,
    goal: &str,
    agents: usize,
    target: u32,
    unread: usize,
    stalled: &[String],
    tasks: &[OpenTask],
) -> String {
    let fill = |t: &str| {
        t.replace("{goal}", goal)
            .replace("{agents}", &agents.to_string())
            .replace("{target}", &target.to_string())
            .replace("{unread}", &unread.to_string())
    };
    let mut s = fill(&text.header);
    if target > 0 {
        s.push_str(&fill(&text.target));
    }
    if unread > 0 {
        s.push_str(&fill(&text.unread));
    }
    if !stalled.is_empty() {
        s.push_str(&fill(&text.stalled).replace("{stalled}", &stalled.join(", ")));
    }
    if !tasks.is_empty() {
        let list: Vec<String> = tasks
            .iter()
            .map(|t| {
                text.task_item
                    .replace("{id}", &t.id)
                    .replace("{priority}", &t.priority)
                    .replace("{title}", &t.title)
            })
            .collect();
        s.push_str(&fill(&text.tasks).replace("{tasks}", &list.join("; ")));
    }
    s.push_str(&fill(&text.closing));
    // One line: a newline would submit early.
    s.replace(['\n', '\r'], " ")
}

fn tmux(socket: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new("tmux")
        .arg("-L")
        .arg(socket)
        .args(args)
        .output()
        .map_err(|e| format!("tmux: {e}"))?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

fn log(msg: &str) {
    eprintln!("[miosd head-feed] {msg}");
}

/// Tracks when each pane's screen last changed.
#[derive(Default)]
pub struct Activity {
    seen: HashMap<String, ([u8; 32], Instant)>,
}

impl Activity {
    pub fn quiet_for(&mut self, pane: &str, screen: &str, now: Instant) -> Duration {
        let h = digest(screen);
        let e = self.seen.entry(pane.to_owned()).or_insert((h, now));
        if e.0 != h {
            *e = (h, now);
        }
        now.saturating_duration_since(e.1)
    }
}

/// The last nudge typed, and into which head pane.
struct Sent {
    pane: String,
    text: String,
    at: Instant,
}

/// Each nudge costs the head a turn: type it only when it says something new to this head.
fn should_send(
    last: Option<&Sent>,
    pane: &str,
    text: &str,
    now: Instant,
    spacing: Duration,
) -> bool {
    !text.is_empty()
        && last.is_none_or(|l| {
            l.pane != pane || (l.text != text && now.saturating_duration_since(l.at) >= spacing)
        })
}

struct Look {
    head: Option<Pane>,
    head_ready: bool,
    text: String,
}

fn look(cfg: &Config, act: &mut Activity, now: Instant) -> Result<Look, String> {
    let panes = parse_panes(&tmux(
        &cfg.socket_name,
        &["list-panes", "-a", "-F", PANE_FORMAT],
    )?);
    let head = panes.iter().find(|p| p.role == "head").cloned();
    let workers: Vec<&Pane> = panes.iter().filter(|p| p.worker).collect();
    let mut stalled = Vec::new();
    for w in &workers {
        let screen =
            tmux(&cfg.socket_name, &["capture-pane", "-p", "-t", &w.id]).unwrap_or_default();
        if act.quiet_for(&w.id, &screen, now) >= cfg.stall {
            stalled.push(if w.task.is_empty() {
                w.id.clone()
            } else {
                format!("{} ({})", w.id, w.task)
            });
        }
    }
    let Some(h) = head.clone() else {
        return Ok(Look {
            head: None,
            head_ready: false,
            text: String::new(),
        });
    };
    let screen = tmux(&cfg.socket_name, &["capture-pane", "-p", "-t", &h.id])?;
    let quiet = act.quiet_for(&h.id, &screen, now);
    let ready = quiet >= cfg.head_idle && prompt_is_empty(&screen, &cfg.idle_prompt);
    let tasks = std::fs::read_to_string(Path::new(&h.path).join(&cfg.tasks_file))
        .map(|t| open_tasks(&t, cfg.max_tasks))
        .unwrap_or_default();
    Ok(Look {
        head,
        head_ready: ready,
        text: nudge_text(
            &cfg.text,
            &cfg.global_goal,
            workers.len(),
            cfg.target_agents,
            relay_unread(cfg),
            &stalled,
            &tasks,
        ),
    })
}

fn send(cfg: &Config, pane: &str, text: &str) -> Result<(), String> {
    tmux(&cfg.socket_name, &["send-keys", "-t", pane, "-l", text])?;
    tmux(&cfg.socket_name, &["send-keys", "-t", pane, "Enter"])?;
    Ok(())
}

async fn serve(cfg: Config) -> Result<(), String> {
    if !cfg.enabled {
        log("[mcp.tmux.workspace.feed] enabled is not true: nothing to feed");
        return Ok(());
    }
    log(&format!(
        "feeding the head on tmux -L {} (idle {} s, at most one nudge per {} s, stall {} s)",
        cfg.socket_name,
        cfg.head_idle.as_secs(),
        cfg.spacing.as_secs(),
        cfg.stall.as_secs()
    ));
    let mut act = Activity::default();
    let mut last: Option<Sent> = None;
    loop {
        let now = Instant::now();
        match look(&cfg, &mut act, now) {
            Ok(Look {
                head: Some(h),
                head_ready: true,
                text,
            }) => {
                let fresh = should_send(last.as_ref(), &h.id, &text, now, cfg.spacing);
                if fresh {
                    match send(&cfg, &h.id, &text) {
                        Ok(()) => {
                            log(&format!("nudged {}: {text}", h.id));
                            last = Some(Sent {
                                pane: h.id,
                                text,
                                at: now,
                            });
                        }
                        Err(e) => log(&format!("send to {} failed: {e}", h.id)),
                    }
                }
            }
            Ok(_) => {}
            Err(e) => log(&e),
        }
        tokio::time::sleep(cfg.poll).await;
    }
}

pub async fn run(cmd: &HeadFeedCommand) -> Result<(), String> {
    let cfg = Config::load()?;
    match cmd {
        HeadFeedCommand::Show => {
            println!(
                "{}",
                serde_json::json!({"enabled": cfg.enabled, "socket_name": cfg.socket_name,
                    "poll_s": cfg.poll.as_secs(), "head_idle_s": cfg.head_idle.as_secs(),
                    "spacing_s": cfg.spacing.as_secs(), "stall_s": cfg.stall.as_secs(),
                    "target_agents": cfg.target_agents, "tasks_file": cfg.tasks_file})
            );
            Ok(())
        }
        HeadFeedCommand::Once => {
            let mut act = Activity::default();
            let l = look(&cfg, &mut act, Instant::now())?;
            println!(
                "{}",
                serde_json::json!({"head": l.head.map(|h| h.id), "prompt_empty_now": l.head_ready || false, "nudge": l.text})
            );
            Ok(())
        }
        HeadFeedCommand::Serve => serve(cfg).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every expected value below comes from the vendor SSOT (the fixture) or is
    // generated from it; the only literals are malformed inputs.
    fn vendor() -> Value {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        toml::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    fn cfg() -> Config {
        Config::from_ssot(&vendor()).unwrap()
    }

    fn feed(doc: &mut Value) -> &mut toml::Table {
        doc["mcp"]["tmux"]["workspace"]["feed"]
            .as_table_mut()
            .unwrap()
    }

    /// One tmux list-panes row in PANE_FORMAT field order.
    fn row(id: &str, role: &str, worker: bool, task: &str, dead: bool, kind: &str) -> String {
        let path = cfg().tasks_file;
        let fields = [
            id,
            role,
            if worker { "1" } else { "" },
            &path,
            task,
            if dead { "1" } else { "0" },
            kind,
        ];
        assert_eq!(fields.len(), PANE_FORMAT.split('\t').count());
        fields.join("\t")
    }

    fn pane(n: usize) -> String {
        format!("%{n}")
    }

    #[test]
    fn vendor_settings_load_and_bad_ones_are_refused() {
        let doc = vendor();
        let c = Config::from_ssot(&doc).unwrap();
        let f = &doc["mcp"]["tmux"]["workspace"]["feed"];
        assert_eq!(c.enabled, f["enabled"].as_bool().unwrap());
        assert_eq!(c.socket_name, doc["terminal"]["desktop"]["namespace"].as_str().unwrap());
        assert_eq!(
            c.target_agents as i64,
            f["target_agents"].as_integer().unwrap()
        );
        let prefix = doc["mcp"]["tmux"]["workspace"]["head"]["relay_id_prefix"]
            .as_str()
            .unwrap();
        assert!(c.head_relay_id.starts_with(prefix) && c.head_relay_id.len() > prefix.len());
        for key in ["tasks_file", "global_goal"] {
            let mut bad = vendor();
            feed(&mut bad).insert(key.into(), Value::String("/".repeat(700)));
            assert!(Config::from_ssot(&bad).is_err(), "{key}");
        }
        let mut no_text = vendor();
        feed(&mut no_text).remove("text");
        assert!(Config::from_ssot(&no_text).is_err());
    }

    #[test]
    fn panes_parse_head_and_workers_and_skip_dead() {
        let task = open_tasks(&task_lines(1), 1).remove(0).id;
        let out = [
            row(&pane(1), "head", false, "", false, "cli"),
            row(&pane(2), "", true, &task, false, "cli"),
            row(&pane(3), "worker", false, "", false, "cli"),
            row(&pane(4), "", true, "", true, "cli"),
            // An empty tile: reserved for a worker, no agent in it.
            row(&pane(5), "", true, "", false, ""),
            "malformed".into(),
        ]
        .join("\n");
        let p = parse_panes(&out);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0].role, "head");
        assert!(p[1].worker && p[2].worker && !p[0].worker && !p[3].worker);
        assert_eq!(p[1].task, task);
    }

    #[test]
    fn prompt_empty_only_when_the_input_line_is_blank() {
        let c = cfg();
        // Screens built from the SSOT's own prompt patterns: an empty box is idle,
        // the same box with the goal typed in it is not, nor is a busy turn.
        let empty = "╭──╮\n│ > │\n╰──╯";
        assert!(c.idle_prompt.iter().any(|p| p.is_match("│ > │")));
        let typed = format!("╭──╮\n│ > {} │\n╰──╯", c.global_goal);
        let busy = format!("{}\n(esc to interrupt)", c.global_goal);
        assert!(prompt_is_empty(empty, &c.idle_prompt));
        assert!(!prompt_is_empty(&typed, &c.idle_prompt));
        assert!(!prompt_is_empty(&busy, &c.idle_prompt));
    }

    /// `n` tasks.jsonl rows: priorities from P0 up, first one in progress, plus
    /// one completed row and one malformed line.
    fn task_lines(n: usize) -> String {
        let mut rows: Vec<String> = (0..n)
            .map(|i| {
                let status = if i == 0 { "in_progress" } else { "pending" };
                format!(
                    r#"{{"id":"task_{i}","title":"t{i}","status":"{status}","priority":"P{}"}}"#,
                    n - 1 - i
                )
            })
            .collect();
        rows.push(r#"{"id":"task_done","title":"d","status":"completed","priority":"P0"}"#.into());
        rows.push("not json".into());
        rows.join("\n")
    }

    #[test]
    fn open_tasks_rank_priority_then_in_progress() {
        let n = cfg().max_tasks + 2;
        let t = open_tasks(&task_lines(n), 2);
        // The highest priority (P0) is the last generated row; done rows never show.
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].priority, "P0");
        assert!(t.iter().all(|t| t.id != "task_done"));
    }

    #[test]
    fn nudge_follows_the_ssot_wording_on_one_line() {
        let c = cfg();
        let mut tasks = open_tasks(&task_lines(c.max_tasks), c.max_tasks);
        tasks[0].title = format!("{}\n{}", tasks[0].title, tasks[0].title);
        let stalled = vec![pane(2)];
        let agents = c.target_agents as usize / 2;
        let s = nudge_text(
            &c.text,
            &c.global_goal,
            agents,
            c.target_agents,
            3,
            &stalled,
            &tasks,
        );
        assert!(!s.contains('\n'));
        assert!(s.contains(&c.global_goal));
        assert!(s.contains(&pane(2)));
        assert!(s.contains(&tasks[1].id));
        let unread_line = c.text.unread.replace("{unread}", "3");
        assert!(s.contains(unread_line.trim()));
        let quiet = nudge_text(
            &c.text,
            &c.global_goal,
            agents,
            c.target_agents,
            0,
            &[],
            &[],
        );
        assert!(!quiet.contains(unread_line.trim()));
        assert!(quiet.ends_with(c.text.closing.trim_end()));
    }

    #[test]
    fn unread_counts_only_queued_mail_to_the_head() {
        let c = cfg();
        let head = c.head_relay_id.clone();
        let other = format!("{head}-other");
        let msg = |to: &str, status: &str| format!(r#"{{"to":"{to}","status":"{status}"}}"#);
        let st = format!(
            r#"{{"messages":[{},{},{},{}]}}"#,
            msg(&head, "queued"),
            msg(&head, "queued"),
            msg(&head, "received"),
            msg(&other, "queued")
        );
        assert_eq!(unread_for(&st, &head), 2);
        assert_eq!(unread_for(&st, &other), 1);
        assert_eq!(unread_for("not json", &head), 0);
    }

    #[test]
    fn a_nudge_is_typed_once_until_it_changes() {
        let c = cfg();
        let t0 = Instant::now();
        let (a, b) = (&c.global_goal, &c.text.closing);
        let send = |last: Option<&Sent>, p: usize, text: &str, after: Duration| {
            should_send(last, &pane(p), text, t0 + after, c.spacing)
        };
        assert!(send(None, 1, a, Duration::ZERO));
        assert!(!send(None, 1, "", Duration::ZERO));
        let last = Sent {
            pane: pane(1),
            text: a.clone(),
            at: t0,
        };
        assert!(!send(Some(&last), 1, a, c.spacing * 100));
        assert!(!send(Some(&last), 1, b, c.spacing - c.poll));
        assert!(send(Some(&last), 1, b, c.spacing));
        assert!(send(Some(&last), 2, a, Duration::ZERO));
    }

    #[test]
    fn activity_measures_quiet_time() {
        let c = cfg();
        let mut a = Activity::default();
        let t0 = Instant::now();
        let p = pane(1);
        assert_eq!(a.quiet_for(&p, &c.global_goal, t0), Duration::ZERO);
        assert_eq!(a.quiet_for(&p, &c.global_goal, t0 + c.poll), c.poll);
        let changed = format!("{}.", c.global_goal);
        assert_eq!(a.quiet_for(&p, &changed, t0 + c.poll * 2), Duration::ZERO);
    }
}
