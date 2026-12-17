// AI-hint: `miosd head-feed serve|once|show`: keeps the MiOS AI workspace head fed. Every [mcp.tmux.workspace.dispatch].poll_s it reads the head pane and the agent panes on the workspace tmux server; when the head has sat idle at an empty prompt for head_interval_s it types ONE short nudge naming the agent count against target, stalled agent panes (no output for evidence_s) and the next open tasks from the head's tasks.jsonl. It never types over text in the prompt and never repeats the same nudge within busy_interval_s. Settings: [mcp.tmux.workspace.feed] + [mcp.tmux.workspace.dispatch].
// AI-related: usr/share/mios/mios.toml [mcp.tmux.workspace.feed], usr/lib/systemd/user/mios-head-feed.service, usr/libexec/mios/mios-mcp-server (@mios-agent-role / @mios-workspace-worker pane options), usr/share/mios/ai/head-orchestrator.md
//
// X570, Dec 17: the Claude head finished its turn with lanes done and 1,774 pending tasks and then sat idle, because
// nothing in MiOS sent the dispatch cadence the SSOT defines. The operator saw "idle agents, no agents".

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
    pub repeat: Duration,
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
        let socket_name = f
            .get("socket_name")
            .and_then(Value::as_str)
            .filter(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
            .ok_or(format!("[{fs}].socket_name must be a plain tmux -L name"))?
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
            .unwrap_or("head-");
        let relay_state_dir = doc
            .get("mcp")
            .and_then(|m| m.get("agents"))
            .and_then(|a| a.get("state_directory"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.starts_with('/') && !s.contains(".."))
            .unwrap_or("mios/agent-relay")
            .to_owned();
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
            repeat: secs(d, "busy_interval_s", ds)?,
            stall: secs(d, "evidence_s", ds)?,
            target_agents: target as u32,
            tasks_file,
            max_tasks: max_tasks as usize,
            idle_prompt,
            global_goal,
            head_relay_id: format!("{prefix}{host}"),
            relay_state_dir,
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
    pub worker: bool,
    pub path: String,
    pub task: String,
}

/// One row of `tmux list-panes -a -F <PANE_FORMAT>` (tab separated).
pub const PANE_FORMAT: &str =
    "#{pane_id}\t#{@mios-agent-role}\t#{@mios-workspace-worker}\t#{pane_current_path}\t#{@mios-workspace-task-id}\t#{pane_dead}";

pub fn parse_panes(out: &str) -> Vec<Pane> {
    out.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            if c.len() < 6 || c[5] == "1" || !c[0].starts_with('%') {
                return None;
            }
            Some(Pane {
                id: c[0].to_owned(),
                role: c[1].to_owned(),
                worker: !c[2].is_empty() || c[1] == "worker",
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
    let mcp_root = std::env::var_os("MIOS_MCP_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/mios/mcp"));
    let mut dirs = vec![
        state_home.join(&cfg.relay_state_dir),
        mcp_root.join(&cfg.relay_state_dir),
    ];
    if let Some(o) = std::env::var_os("MIOS_AGENT_RELAY_STATE") {
        dirs.insert(0, PathBuf::from(o));
    }
    dirs.iter()
        .find_map(|d| std::fs::read_to_string(d.join("state.json")).ok())
        .map(|s| unread_for(&s, &cfg.head_relay_id))
        .unwrap_or(0)
}

pub fn nudge_text(
    goal: &str,
    agents: usize,
    target: u32,
    unread: usize,
    stalled: &[String],
    tasks: &[OpenTask],
) -> String {
    let mut s = format!("[miosd head-feed] Global goal: {goal} -- {agents} agent pane(s) live");
    if target > 0 {
        s.push_str(&format!(", target {target}"));
    }
    s.push('.');
    if unread > 0 {
        s.push_str(&format!(" {unread} unread MiOS-MCP relay message(s) from agents: read your relay inbox first and answer each one (finished lanes commit and push their own branch, then you open the PR)."));
    }
    if !stalled.is_empty() {
        s.push_str(&format!(" No output for a while: {}.", stalled.join(", ")));
    }
    if !tasks.is_empty() {
        let list: Vec<String> = tasks
            .iter()
            .map(|t| format!("{} [{}] {}", t.id, t.priority, t.title))
            .collect();
        s.push_str(&format!(" Next open tasks: {}.", list.join("; ")));
    }
    s.push_str(" Review finished or stalled agents, keep every agent visible in the Agents pane, and assign work toward the global goal up to target via MiOS-MCP; every agent you start carries the global goal.");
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
        "feeding the head on tmux -L {} (idle {} s, repeat {} s, stall {} s)",
        cfg.socket_name,
        cfg.head_idle.as_secs(),
        cfg.repeat.as_secs(),
        cfg.stall.as_secs()
    ));
    let mut act = Activity::default();
    let mut last: Option<(String, Instant)> = None;
    loop {
        let now = Instant::now();
        match look(&cfg, &mut act, now) {
            Ok(Look {
                head: Some(h),
                head_ready: true,
                text,
            }) => {
                let fresh = !text.is_empty()
                    && last.as_ref().is_none_or(|(t, at)| {
                        now.saturating_duration_since(*at)
                            >= if *t == text {
                                cfg.repeat
                            } else {
                                cfg.head_idle
                            }
                    });
                if fresh {
                    match send(&cfg, &h.id, &text) {
                        Ok(()) => {
                            log(&format!("nudged {}: {text}", h.id));
                            last = Some((text, now));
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
                    "repeat_s": cfg.repeat.as_secs(), "stall_s": cfg.stall.as_secs(),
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

    fn vendor() -> Value {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        toml::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn vendor_settings_load_and_bad_ones_are_refused() {
        let mut doc = vendor();
        let c = Config::from_ssot(&doc).unwrap();
        assert!(c.enabled);
        assert_eq!(c.socket_name, "mios-human");
        assert!(!c.global_goal.is_empty());
        let feed = doc["mcp"]["tmux"]["workspace"]["feed"]
            .as_table_mut()
            .unwrap();
        feed.insert("tasks_file".into(), Value::String("/etc/passwd".into()));
        assert!(Config::from_ssot(&doc).is_err());
    }

    #[test]
    fn panes_parse_head_and_workers_and_skip_dead() {
        let out = "%1\thead\t\t/home/u/MiOS\t\t0\n%5\t\t1\t/w\tT-281\t0\n%6\tworker\t\t/w2\t\t0\n%7\t\t1\t/w3\t\t1\nbad\n";
        let p = parse_panes(out);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].role, "head");
        assert!(p[1].worker && p[2].worker && !p[0].worker);
        assert_eq!(p[1].task, "T-281");
    }

    #[test]
    fn prompt_empty_only_when_the_input_line_is_blank() {
        let pats = Config::from_ssot(&vendor()).unwrap().idle_prompt;
        let idle = "Done. All lanes reviewed.\n\n╭────────────╮\n│ >          │\n╰────────────╯\n  ? for shortcuts\n";
        let typed = "Done.\n\n╭────────────╮\n│ > prune the four │\n╰────────────╯\n";
        let busy = "✻ Thinking… (esc to interrupt)\n";
        assert!(prompt_is_empty(idle, &pats));
        assert!(!prompt_is_empty(typed, &pats));
        assert!(!prompt_is_empty(busy, &pats));
    }

    #[test]
    fn open_tasks_rank_priority_then_in_progress() {
        let jsonl = r#"{"id":"a","title":"done","status":"completed","priority":"P0"}
{"id":"b","title":"later","status":"pending","priority":"P2"}
{"id":"c","title":"urgent","status":"pending","priority":"P0"}
{"id":"d","title":"doing","status":"in_progress","priority":"P0"}
not json"#;
        let t = open_tasks(jsonl, 2);
        assert_eq!(
            t.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["d", "c"]
        );
    }

    #[test]
    fn nudge_is_one_line() {
        let t = vec![OpenTask {
            id: "x".into(),
            title: "two\nlines".into(),
            priority: "P1".into(),
        }];
        let s = nudge_text("Finish MiOS", 3, 50, 2, &["%5 (T-281)".into()], &t);
        assert!(s.contains("2 unread MiOS-MCP relay message(s)"));
        let quiet = nudge_text("Finish MiOS", 3, 50, 0, &[], &t);
        assert!(!quiet.contains("unread"));
        assert!(s.contains("Global goal: Finish MiOS"));
        assert!(!s.contains('\n'));
        assert!(s.contains("3 agent pane(s) live, target 50"));
        assert!(s.contains("%5 (T-281)"));
    }

    #[test]
    fn unread_counts_only_queued_mail_to_the_head() {
        let st = r#"{"messages":[
            {"to":"head-b550","status":"queued"},
            {"to":"head-b550","status":"queued"},
            {"to":"head-b550","status":"received"},
            {"to":"lane-03-b550","status":"queued"}]}"#;
        assert_eq!(unread_for(st, "head-b550"), 2);
        assert_eq!(unread_for(st, "head-x570"), 0);
        assert_eq!(unread_for("not json", "head-b550"), 0);
    }

    #[test]
    fn activity_measures_quiet_time() {
        let mut a = Activity::default();
        let t0 = Instant::now();
        assert_eq!(a.quiet_for("%1", "x", t0), Duration::ZERO);
        assert_eq!(
            a.quiet_for("%1", "x", t0 + Duration::from_secs(5)),
            Duration::from_secs(5)
        );
        assert_eq!(
            a.quiet_for("%1", "y", t0 + Duration::from_secs(6)),
            Duration::ZERO
        );
    }
}
