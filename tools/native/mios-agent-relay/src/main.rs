// AI-hint: Transactional caller-owned agent mailboxes with leases, idempotent sends and recipient receipts.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/share/mios/mios.toml [mcp.agents]
// AI-functions: main, dispatch
mod agent_control;
#[cfg(target_os = "linux")]
mod hold;
mod status_segment;
mod supervision;
mod wake_subscriber;
mod workspace_hook;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn display_text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(160)
        .collect()
}

fn pending_counts(messages: &[Value]) -> std::collections::HashMap<&str, usize> {
    let mut counts = std::collections::HashMap::new();
    for m in messages {
        if m["status"].as_str() == Some("queued") {
            if let Some(recipient) = m["to"].as_str() {
                *counts.entry(recipient).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn observation(state: &Value, request: &Value, now: u64) -> Result<Value, String> {
    let max_rows = request["observation"]["max_rows"]
        .as_u64()
        .filter(|v| (1..=256).contains(v))
        .ok_or("invalid observation max_rows")? as usize;
    let messages = state["messages"]
        .as_array()
        .ok_or("invalid relay messages")?;
    let queued_by_recipient = pending_counts(messages);
    let mut agents: Vec<Value> = state["agents"]
        .as_object()
        .ok_or("invalid relay agents")?
        .iter()
        .map(|(id, a)| {
            json!({
                "agent_id":display_text(&json!(id)), "kind":display_text(&a["kind"]),
                "label":display_text(&a["label"]), "expires":a["expires"].as_u64().unwrap_or(0),
                "online":a["expires"].as_u64().unwrap_or(0)>now,
                "pending":queued_by_recipient.get(id.as_str()).copied().unwrap_or(0),
                "parent_agent_id":display_text(&a["parent_agent_id"]),
                "session_name":display_text(&a["session_name"]),
                "node":display_text(&a["node"]),
                "runtime_pid":a["runtime_pid"].as_u64(),
                "runtime_start":a["runtime_start"].as_u64()
            })
        })
        .collect();
    agents.sort_by(|a, b| {
        (b["online"].as_bool().unwrap_or(false))
            .cmp(&a["online"].as_bool().unwrap_or(false))
            .then_with(|| a["agent_id"].as_str().cmp(&b["agent_id"].as_str()))
    });
    let receipts: Vec<Value> = messages
        .iter()
        .rev()
        .take(max_rows)
        .map(|m| {
            json!({
                "message_id":display_text(&m["message_id"]), "from":display_text(&m["from"]),
                "to":display_text(&m["to"]), "status":display_text(&m["status"]),
                "created":m["created"].as_u64(), "received":m["received"].as_u64()
            })
        })
        .collect();
    Ok(json!({"schema":"mios.agents.observation.v1", "ts":now,
        "agent_total":agents.len(),"online_total":agents.iter().filter(|a|a["online"]==true).count(),
        "message_total":messages.len(), "agents":agents, "messages":receipts,
        "panes":[], "sessions":[], "subagents":[], "sources":[], "errors":[]}))
}

fn owned_path(path: &Path) -> bool {
    mios_service_core::socket::owned_path(path)
}

fn socket_candidates(root: &Path, human: &str, depth: usize) -> Vec<PathBuf> {
    mios_service_core::socket::socket_candidates(root, human, depth)
}

fn pane_metadata(socket: &Path, budget: u64) -> Result<Vec<Value>, String> {
    let mut child = Command::new("tmux").args(["-S"]).arg(socket)
        .args(["list-panes", "-a", "-F", "#{session_id}\t#{window_index}\t#{pane_id}\t#{pane_pid}\t#{pane_current_command}\t#{pane_dead}\t#{@mios-agent-kind}\t#{session_name}\t#{@mios-workspace-anchor-for}\t#{@mios-workspace-observer-for}\t#{@mios-workspace-slot}\t#{@mios-workspace-head}\t#{@mcp_slot}\t#{@mios-workspace-worker}"])
        .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("missing tmux stdout")?;
    // Drain while waiting: a large session inventory otherwise fills the pipe
    // and makes a healthy tmux client look like a timeout.
    let reader = std::thread::spawn(move || {
        let mut output = String::new();
        stdout
            .take(budget + 1)
            .read_to_string(&mut output)
            .map(|_| output)
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if start.elapsed() > Duration::from_millis(500) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err("tmux metadata probe timed out".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = reader
        .join()
        .map_err(|_| "tmux metadata reader failed")?
        .map_err(|error| error.to_string())?;
    if output.len() as u64 > budget {
        return Err("tmux metadata exceeds the configured observation byte budget".into());
    }
    if !status.success() {
        return Err("tmux socket unavailable".into());
    }
    Ok(parse_pane_metadata(socket, &output))
}

fn parse_pane_metadata(socket: &Path, output: &str) -> Vec<Value> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() != 12 && fields.len() != 14 {
                return None;
            }
            let slot = if !fields[10].is_empty() { fields[10] } else { fields.get(12).copied().unwrap_or("") };
            let parent = if !fields[8].is_empty() { fields[8] } else if !fields[9].is_empty() { fields[9] }
                else if let Some(worker) = fields.get(13).filter(|v| !v.is_empty()) { worker }
                else if fields[2]!=fields[11] { fields[11] } else { "" };
            let role = if !fields[8].is_empty() { "Anchor".to_string() }
                else if !fields[9].is_empty() { "Observer".to_string() }
                else if fields[2] == fields[11] { "Head".to_string() }
                else if !slot.is_empty() { format!("W{slot}") }
                else { "Shell".to_string() };
            Some(
                json!({"socket":display_text(&json!(socket.to_string_lossy())),
            "session":display_text(&json!(fields[0])), "session_name":display_text(&json!(fields[7])), "window":display_text(&json!(fields[1])),
            "pane":display_text(&json!(fields[2])), "pid":fields[3].parse::<u32>().ok(),
            "command":display_text(&json!(fields[4])), "dead":fields[5]=="1", "agent_kind":display_text(&json!(fields[6])), "role":role,
            "parent_pane":display_text(&json!(parent)),
            "slot":display_text(&json!(slot))}),
            )
        })
        .collect()
}

/// Registry size the observer accepts and every send keeps within. Clients
/// started before [mcp.agents].max_state_bytes keep the previous fixed limit.
const LEGACY_MAX_STATE_BYTES: u64 = 2 * 1024 * 1024;

fn state_budget(cfg: &Value) -> u64 {
    cfg["max_state_bytes"]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or(LEGACY_MAX_STATE_BYTES)
}

/// Bytes `save_json_file` writes for `state`.
fn saved_size(state: &Value) -> u64 {
    serde_json::to_vec_pretty(state).map_or(u64::MAX, |v| v.len() as u64 + 1)
}

/// Fit the saved registry within `budget` by dropping the oldest received
/// receipts. Queued mail is never dropped: false means only queued mail is left
/// over budget, and the caller must refuse the send that grew it.
fn fit_state_budget(state: &mut Value, budget: u64) -> bool {
    loop {
        let size = saved_size(state);
        if size <= budget {
            return true;
        }
        let messages = state["messages"].as_array_mut().unwrap();
        let mut excess = size - budget;
        let mut removed = false;
        while excess > 0 {
            let Some(index) = messages.iter().position(|m| m["status"] == "received") else {
                break;
            };
            excess = excess.saturating_sub(saved_size(&messages[index]));
            messages.remove(index);
            removed = true;
        }
        if !removed {
            return false;
        }
    }
}

/// Caller-owned tmux servers can use arbitrary socket names and runtime roots.
/// Only sockets witnessed on a live tmux server's descriptors are probed.
#[cfg(target_os = "linux")]
fn process_inventory(request: &Value) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<Value>) {
    use std::{collections::HashSet, os::unix::fs::MetadataExt};
    let mut inodes = HashSet::new();
    let mut registries = Vec::new();
    let mut processes = Vec::new();
    let Ok(caller) = fs::metadata("/proc/self") else {
        return (vec![], registries, processes);
    };
    let Ok(entries) = fs::read_dir("/proc") else {
        return (vec![], registries, processes);
    };
    let kinds: Vec<&str> = request["observation"]["agent_kinds"]
        .as_array()
        .map(|rows| rows.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if !fs::metadata(&path).is_ok_and(|m| m.uid() == caller.uid()) {
            continue;
        }
        let comm = fs::read_to_string(path.join("comm")).unwrap_or_default();
        if comm.trim() == "tmux: server" {
            if let Ok(fds) = fs::read_dir(path.join("fd")) {
                for fd in fds.flatten() {
                    if let Ok(link) = fs::read_link(fd.path()) {
                        let text = link.to_string_lossy();
                        if let Some(inode) = text
                            .strip_prefix("socket:[")
                            .and_then(|s| s.strip_suffix(']'))
                        {
                            inodes.insert(inode.to_string());
                        }
                    }
                }
            }
        }
        let args = fs::read(path.join("cmdline")).unwrap_or_default();
        let names: Vec<String> = args
            .split(|b| *b == 0)
            .take(3)
            .filter_map(|v| {
                Path::new(std::str::from_utf8(v).ok()?)
                    .file_name()?
                    .to_str()
                    .map(str::to_owned)
            })
            .collect();
        let relay = names.iter().any(|n| n == "mios-mcp-server")
            && !names.iter().any(|n| n == "--agent-cli");
        let kind = names.iter().find(|n| kinds.contains(&n.as_str()));
        if relay {
            // Read only relay location keys; never expose command arguments or environment.
            let env = fs::read(path.join("environ")).unwrap_or_default();
            let get = |key: &str| {
                env.split(|b| *b == 0).find_map(|item| {
                    let (k, v) = std::str::from_utf8(item).ok()?.split_once('=')?;
                    (k == key).then(|| v.to_string())
                })
            };
            let directory = get("MIOS_AGENT_RELAY_STATE")
                .map(PathBuf::from)
                .or_else(|| {
                    let state = get("XDG_STATE_HOME")
                        .map(PathBuf::from)
                        .or_else(|| get("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
                    let relative = request["config"]["state_directory"].as_str()?;
                    let relative = Path::new(relative);
                    if relative.is_absolute()
                        || relative
                            .components()
                            .any(|p| p == std::path::Component::ParentDir)
                    {
                        return None;
                    }
                    Some(state.join(relative))
                });
            if let Some(directory) = directory.filter(|p| p.is_absolute()) {
                registries.push(directory);
            }
        }
        if relay || kind.is_some() {
            let stat = fs::read_to_string(path.join("stat")).unwrap_or_default();
            let fields: Vec<&str> = stat
                .rsplit_once(") ")
                .map(|(_, s)| s.split_whitespace().collect())
                .unwrap_or_default();
            processes.push(
                json!({"session_id":format!("process:{pid}:{}",fields.get(19).unwrap_or(&"?")),
                "kind":if relay { "mcp" } else { kind.unwrap().as_str() },
                "pid":pid,"parent_pid":fields.get(1).and_then(|v|v.parse::<u32>().ok()),
                "runtime_start":fields.get(19).and_then(|v|v.parse::<u64>().ok()),
                "session_name":if relay { "MiOS-MCP connection" } else { kind.unwrap().as_str() },
                "state":"Detected","evidence":"process"}),
            );
        }
    }
    let mut sockets = Vec::new();
    if let Ok(table) = fs::read_to_string("/proc/net/unix") {
        for line in table.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() >= 8 && fields[3] == "00010000" && inodes.contains(fields[6]) {
                let socket = PathBuf::from(fields[7]);
                if socket.is_absolute() && owned_path(&socket) {
                    sockets.push(socket);
                }
            }
        }
    }
    (sockets, registries, processes)
}

#[cfg(not(target_os = "linux"))]
fn process_inventory(_: &Value) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<Value>) {
    (vec![], vec![], vec![])
}

fn registry_observation(
    directory: &Path,
    request: &Value,
    now: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let path = directory.join("state.json");
    let exists = path.exists();
    if directory.exists() && !owned_path(directory) {
        return Err("unsafe agent state directory".into());
    }
    let state: Value = if exists {
        if !owned_path(&path) {
            return Err("unsafe agent state file".into());
        }
        let budget = state_budget(&request["config"]);
        let size = fs::metadata(&path)?.len();
        if size > budget {
            return Err(format!("agent state exceeds observer limit ({size} > {budget} bytes, [mcp.agents].max_state_bytes)").into());
        }
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        json!({"agents":{},"messages":[]})
    };
    let mut result = observation(&state, request, now).map_err(std::io::Error::other)?;
    result["registry"] = json!(if exists { "present" } else { "missing" });
    Ok(result)
}

fn observe(directory: &Path, request: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mut result = registry_observation(directory, request, now)?;
    let human = string(&request["observation"], "human_socket")?;
    identifier(human)?;
    if human.contains(':') {
        return Err("invalid human socket name".into());
    }
    let roots = request["observation"]["socket_roots"]
        .as_array()
        .ok_or("missing socket roots")?;
    let (mut sockets, mut registries, mut sessions) = process_inventory(request);
    for root in roots.iter().filter_map(Value::as_str) {
        let root = Path::new(root);
        if root.is_absolute() {
            sockets.extend(socket_candidates(root, human, 0));
        }
    }
    sockets.sort();
    sockets.dedup();
    let mut panes = Vec::new();
    let mut errors = Vec::new();
    for socket in sockets {
        match pane_metadata(&socket, state_budget(&request["config"])) {
            Ok(rows) => panes.extend(rows),
            Err(error) => errors.push(
                json!({"socket":display_text(&json!(socket.to_string_lossy())),"error":error}),
            ),
        }
    }
    registries.push(directory.to_path_buf());
    registries.sort();
    registries.dedup();
    let mut agents = Vec::new();
    let mut messages = Vec::new();
    let mut sources = Vec::new();
    for registry in registries {
        let source = display_text(&json!(registry.to_string_lossy()));
        let snapshot = if registry == directory {
            Ok(result.clone())
        } else {
            registry_observation(&registry, request, now)
        };
        match snapshot {
            Ok(snapshot) => {
                for (key, rows) in [("agents", &mut agents), ("messages", &mut messages)] {
                    for mut row in snapshot[key].as_array().unwrap().iter().cloned() {
                        row["source"] = json!(source);
                        rows.push(row);
                    }
                }
                sources.push(json!({"source":source,"state":if snapshot["registry"]=="missing" {"missing"} else {"ready"},"kind":"relay"}));
            }
            Err(_) => {
                errors.push(json!({"source":source,"error":"caller-owned relay unavailable"}));
                sources.push(json!({"source":source,"state":"unavailable","kind":"relay"}));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut subagents = Vec::new();
    for pane in &panes {
        let id = format!(
            "{}:{}",
            pane["socket"].as_str().unwrap_or(""),
            pane["session"].as_str().unwrap_or("")
        );
        if seen.insert(id.clone()) {
            sessions.push(json!({"session_id":id,"session_name":pane["session_name"],"socket":pane["socket"],"kind":"tmux","state":"Detected","evidence":"tmux"}));
        }
        if pane["role"].as_str().is_some_and(|v| v.starts_with('W')) {
            let mut child = pane.clone();
            child["evidence"] = json!("tmux slot");
            subagents.push(child);
        }
    }
    for agent in &agents {
        if agent["parent_agent_id"]
            .as_str()
            .is_some_and(|v| !v.is_empty())
        {
            let mut child = agent.clone();
            child["evidence"] = json!("reported parent");
            subagents.push(child);
        }
    }
    result["agent_total"] = json!(agents.len());
    result["online_total"] = json!(agents.iter().filter(|a| a["online"] == true).count());
    result["agents"] = json!(agents);
    result["messages"] = json!(messages);
    result["panes"] = json!(panes);
    result["sessions"] = json!(sessions);
    result["subagents"] = json!(subagents);
    result["sources"] = json!(sources);
    result["errors"] = json!(errors);
    Ok(result)
}

fn render_observation(snapshot: &Value, request: &Value) -> Result<String, String> {
    let color = |name: &str| -> Result<String, String> {
        let hex = string(&request["observation"]["colors"], name)?;
        if hex.len() != 7
            || !hex.starts_with('#')
            || !hex[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("invalid observation color".into());
        }
        Ok(format!(
            "\x1b[38;2;{};{};{}m",
            u8::from_str_radix(&hex[1..3], 16).unwrap(),
            u8::from_str_radix(&hex[3..5], 16).unwrap(),
            u8::from_str_radix(&hex[5..7], 16).unwrap()
        ))
    };
    let size = Command::new("stty")
        .args(["-F", "/dev/tty", "size"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|p| p.status.success())
        .and_then(|p| String::from_utf8(p.stdout).ok())
        .and_then(|s| {
            let v: Vec<usize> = s
                .split_whitespace()
                .filter_map(|n| n.parse().ok())
                .collect();
            if v.len() == 2 {
                Some((v[0], v[1]))
            } else {
                None
            }
        });
    let width = size.map(|s| s.1).unwrap_or(80).clamp(20, 240);
    let height = size.map(|s| s.0).unwrap_or(24).clamp(3, 160);
    let lines = observation_lines(snapshot, request, width, height)?;
    Ok(format!(
        "\x1b[0m\x1b[H\x1b[2J{}{}\x1b[0m",
        color("fg")?,
        lines.join("\n")
    ))
}

fn short_identity(id: &Value, label: &Value, kind: &Value) -> String {
    let id = display_text(id);
    let label = display_text(label);
    let kind = display_text(kind);
    let name = if !label.is_empty() && label != id && label.chars().count() <= 18 {
        label
    } else if !kind.is_empty() {
        kind
    } else {
        id.split(':')
            .next()
            .unwrap_or("agent")
            .chars()
            .take(12)
            .collect()
    };
    format!("{} #{}", name, &digest(&id)[..4])
}

fn observation_lines(
    snapshot: &Value,
    request: &Value,
    width: usize,
    height: usize,
) -> Result<Vec<String>, String> {
    let agents = snapshot["agents"]
        .as_array()
        .ok_or("invalid observed agents")?;
    let messages = snapshot["messages"]
        .as_array()
        .ok_or("invalid observed messages")?;
    let panes = snapshot["panes"]
        .as_array()
        .ok_or("invalid observed panes")?;
    let mut groups = vec![
        (
            format!(
                "Relay: {} online / {}",
                agents.iter().filter(|a| a["online"] == true).count(),
                agents.len()
            ),
            agents
                .iter()
                .map(|a| {
                    format!(
                        "{} {} q:{}",
                        if a["online"] == true { "+" } else { "-" },
                        short_identity(&a["agent_id"], &a["label"], &a["kind"]),
                        a["pending"]
                    )
                })
                .collect::<Vec<_>>(),
        ),
        (
            "Receipts: read != done".into(),
            messages
                .iter()
                .map(|m| {
                    format!(
                        "{} {} > {}",
                        if m["status"] == "received" {
                            "read"
                        } else {
                            "queued"
                        },
                        display_text(&m["from"])
                            .split(':')
                            .next()
                            .unwrap_or("agent"),
                        display_text(&m["to"]).split(':').next().unwrap_or("agent")
                    )
                })
                .collect(),
        ),
        (
            format!("Panes: {} (not registrations)", panes.len()),
            panes
                .iter()
                .map(|p| {
                    format!(
                        "{} {} {}{}",
                        display_text(&p["role"]),
                        display_text(&p["pane"]),
                        if p["command"] == "sleep" {
                            "empty".into()
                        } else if p["role"] == "Head" && p["command"] == "python3" {
                            "chooser".into()
                        } else if p["agent_kind"].as_str().is_some_and(|s| !s.is_empty()) {
                            display_text(&p["agent_kind"])
                        } else {
                            display_text(&p["command"])
                        },
                        if p["dead"] == true { " exited" } else { "" }
                    )
                })
                .collect(),
        ),
    ];
    for (key, title) in [("sessions", "Sessions"), ("subagents", "Subagents")] {
        let rows = snapshot[key].as_array().cloned().unwrap_or_default();
        groups.push((
            format!("{title}: {}", rows.len()),
            rows.iter()
                .map(|row| {
                    format!(
                        "{} {} {}",
                        display_text(&row["session_name"]),
                        display_text(&row["agent_id"]),
                        display_text(&row["pane"])
                    )
                })
                .collect(),
        ));
    }
    let mut lines = vec![if snapshot["registry"] == "missing" {
        "MiOS Agents (no registry)".into()
    } else {
        "MiOS Agents".into()
    }];
    let refresh = request["observation"]["refresh_s"]
        .as_u64()
        .unwrap_or(2)
        .max(1);
    let tick = snapshot["ts"].as_u64().unwrap_or(0) / (refresh * 3);
    let mut page_tick = tick as usize;
    if height < 10 {
        let selected = tick as usize % groups.len();
        page_tick /= groups.len();
        groups = vec![groups.remove(selected)];
    } else {
        lines.push("Ctrl-b o: next | z: zoom".into());
    }
    let quota = height
        .saturating_sub(lines.len() + groups.len() + 1)
        .checked_div(groups.len())
        .unwrap_or(0)
        .max(1);
    for (title, rows) in groups {
        let pages = rows.len().div_ceil(quota).max(1);
        let index = page_tick % pages;
        lines.push(if pages > 1 {
            format!("{title} {}/{}", index + 1, pages)
        } else {
            title
        });
        lines.extend(rows.into_iter().skip(index * quota).take(quota));
    }
    for e in snapshot["errors"]
        .as_array()
        .ok_or("missing observation errors")?
    {
        lines.push(format!("ERROR {}", display_text(&e["error"])));
    }
    Ok(lines
        .into_iter()
        .take(height.saturating_sub(1).max(1))
        .map(|s| s.chars().take(width.saturating_sub(1).max(1)).collect())
        .collect())
}

fn identifier(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 160
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
    {
        return Err("invalid agent or message identifier".into());
    }
    Ok(())
}
fn string<'a>(request: &'a Value, field: &str) -> Result<&'a str, String> {
    request[field]
        .as_str()
        .ok_or_else(|| format!("missing {field}"))
}
fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

// Coordinator succession: lease, status and journal beside the relay registry;
// identities are relay registrations, numbers come from [mcp.agents.succession].

fn format_iso(secs: u64) -> String {
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    let days = secs / 86400;

    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m_month = if mp < 10 { mp + 3 } else { mp - 9 };
    let y_final = if m_month <= 2 { y + 1 } else { y };

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y_final, m_month, d, h, m, s
    )
}

/// ISO-8601 / RFC 3339 to Unix seconds. `Z`, `+HH:MM`, `-HHMM`, `+HH` and
/// fractional seconds are honoured; a missing offset is UTC, as probe.ps1
/// parses with AssumeUniversal.
fn parse_iso(s: &str) -> Option<u64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        if b[range.clone()].iter().all(u8::is_ascii_digit) {
            s[range].parse().ok()
        } else {
            None
        }
    };
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, min, sec) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let n = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        rest = &fraction[n..];
    }
    let offset = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let r = rest.as_bytes();
            let sign = match r[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (h, m): (&[u8], &[u8]) = match r.len() {
                3 => (&r[1..3], &b"00"[..]),
                5 => (&r[1..3], &r[3..5]),
                6 if r[3] == b':' => (&r[1..3], &r[4..6]),
                _ => return None,
            };
            if !h.iter().chain(m).all(u8::is_ascii_digit) {
                return None;
            }
            let h = i64::from(h[0] - b'0') * 10 + i64::from(h[1] - b'0');
            let m = i64::from(m[0] - b'0') * 10 + i64::from(m[1] - b'0');
            if h > 23 || m > 59 {
                return None;
            }
            sign * (h * 3600 + m * 60)
        }
    };
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + hour * 3600 + min * 60 + sec - offset).ok()
}

/// A Unix time as Claude Code records `resetsAt`: an integer, a float or a
/// numeric string. Zero or negative means "no reset time".
fn epoch_seconds(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|f| f.is_finite() && *f > 0.0)
                .map(|f| f as u64)
        })
        .or_else(|| {
            value
                .as_str()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|f| f.is_finite() && *f > 0.0)
                .map(|f| f as u64)
        })
        .filter(|t| *t > 0)
}

fn resolve_host_path(path_str: &str) -> PathBuf {
    #[cfg(unix)]
    {
        let trimmed = path_str.trim();
        if trimmed.len() >= 3
            && trimmed.as_bytes()[1] == b':'
            && (trimmed.as_bytes()[2] == b'\\' || trimmed.as_bytes()[2] == b'/')
        {
            let drive = (trimmed.as_bytes()[0] as char).to_ascii_lowercase();
            let rest = trimmed[3..].replace('\\', "/");
            return PathBuf::from(format!("/mnt/{drive}/{rest}"));
        }
    }
    PathBuf::from(path_str)
}

/// `[mcp.agents.succession]`: every number and name the coordinator lease uses.
struct Succession {
    lease_duration_s: u64,
    renew_interval_s: u64,
    probe_interval_s: u64,
    retry_probe_s: u64,
    min_outage_s: u64,
    tail_lines: usize,
    preferred_holder: String,
    successors: Vec<String>,
}

fn succession_config(request: &Value) -> Result<Succession, String> {
    let cfg = &request["config"]["succession"];
    let invalid = |key: &str| format!("invalid [mcp.agents.succession].{key}");
    let number = |key: &str| {
        cfg[key]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid(key))
    };
    let name = |value: &Value, key: &str| -> Result<String, String> {
        let id = value.as_str().ok_or_else(|| invalid(key))?;
        path_identity(id).map_err(|_| invalid(key))?;
        Ok(id.to_string())
    };
    let s = Succession {
        lease_duration_s: number("lease_duration_s")?,
        renew_interval_s: number("renew_interval_s")?,
        probe_interval_s: number("probe_interval_s")?,
        retry_probe_s: number("retry_probe_s")?,
        min_outage_s: number("min_outage_s")?,
        tail_lines: number("tail_lines")? as usize,
        preferred_holder: match cfg["preferred_holder"].as_str() {
            Some("") => String::new(),
            _ => name(&cfg["preferred_holder"], "preferred_holder")?,
        },
        successors: cfg["successors"]
            .as_array()
            .ok_or_else(|| invalid("successors"))?
            .iter()
            .map(|v| name(v, "successors"))
            .collect::<Result<_, _>>()?,
    };
    // client-go leader election: leaseDuration > renewDeadline > retryPeriod x 1.2.
    if s.lease_duration_s <= s.renew_interval_s
        || s.renew_interval_s.saturating_mul(5) <= s.probe_interval_s.saturating_mul(6)
    {
        return Err("[mcp.agents.succession] must keep lease_duration_s > renew_interval_s > 1.2 x probe_interval_s".into());
    }
    Ok(s)
}

/// An identity that names a file beneath the relay state directory: the relay
/// identifier alphabet, an alphanumeric first byte, and never `..`.
fn path_identity(value: &str) -> Result<(), String> {
    identifier(value)?;
    if !value.as_bytes()[0].is_ascii_alphanumeric() || value.contains("..") {
        return Err("invalid agent identity".into());
    }
    Ok(())
}

/// Resolve `name` beneath the state directory and confirm it stays there.
fn contained(directory: &Path, name: &str) -> Result<PathBuf, String> {
    let root = fs::canonicalize(directory).map_err(|e| e.to_string())?;
    let path = root.join(name);
    if path.parent() != Some(root.as_path()) || path.is_symlink() {
        return Err("path escapes the agent state directory".into());
    }
    Ok(path)
}

fn status_path(directory: &Path, agent_id: &str) -> Result<PathBuf, String> {
    path_identity(agent_id)?;
    contained(directory, &format!("{agent_id}.status.json"))
}

/// Read a JSON object written by this relay or by Windows PowerShell 5.1,
/// which prefixes UTF-8 with a byte-order mark.
fn read_json(path: &Path) -> Result<Option<Value>, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !value.is_object() {
        return Err(format!("{} is not a JSON object", path.display()));
    }
    Ok(Some(value))
}

/// The last `count` lines of a transcript, read backwards from its end: a
/// long session's head is never loaded or decoded.
fn read_tail(path: &Path, count: usize) -> Result<Vec<String>, String> {
    use std::io::{Seek, SeekFrom};
    const BLOCK: u64 = 64 * 1024;
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut start = file.metadata().map_err(|e| e.to_string())?.len();
    let mut buffer: Vec<u8> = Vec::new();
    let mut newlines = 0;
    while start > 0 && newlines <= count {
        let from = start.saturating_sub(BLOCK);
        let mut chunk = vec![0; (start - from) as usize];
        file.seek(SeekFrom::Start(from))
            .map_err(|e| e.to_string())?;
        file.read_exact(&mut chunk).map_err(|e| e.to_string())?;
        newlines += chunk.iter().filter(|b| **b == b'\n').count();
        chunk.extend_from_slice(&buffer);
        buffer = chunk;
        start = from;
    }
    let text = String::from_utf8_lossy(&buffer);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // a partial line at the block boundary
    }
    let skip = lines.len().saturating_sub(count);
    Ok(lines[skip..].iter().map(|l| l.to_string()).collect())
}

fn save_json_file(path: &Path, value: &Value) -> Result<(), String> {
    let dir = path.parent().ok_or("missing parent directory")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(temp.as_file_mut(), value).map_err(|e| e.to_string())?;
    writeln!(temp.as_file_mut()).map_err(|e| e.to_string())?;
    temp.as_file_mut().sync_all().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600));
    }
    temp.persist(path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Append one `agent.event` to the private journal. Callers pass only public
/// fields; a relay token is never among them.
fn journal(directory: &Path, event_type: &str, fields: Value, now: u64) -> Result<(), String> {
    let mut rec = json!({
        "object": "agent.event",
        "type": event_type,
        "created_at": format_iso(now),
    });
    if let Value::Object(map) = fields {
        for (k, v) in map {
            rec[k] = v;
        }
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(contained(directory, "journal.jsonl")?)
        .map_err(|e| e.to_string())?;
    writeln!(file, "{rec}").map_err(|e| e.to_string())
}

/// Lease identity is relay registration: the caller proves `agent_id` with the
/// token it registered. Only the token's digest is ever stored.
fn authenticate<'a>(state: &Value, request: &'a Value) -> Result<&'a str, String> {
    let id = string(request, "agent_id")?;
    path_identity(id)?;
    let token = string(request, "token")?;
    if token.len() < 32 || token.len() > 256 {
        return Err("invalid agent lease token".into());
    }
    let agent = &state["agents"][id];
    if agent["token_hash"].as_str() != Some(digest(token).as_str()) || agent["closed"] == true {
        return Err("refused: agent_id and token do not match a live relay registration".into());
    }
    Ok(id)
}

/// An optional caller string, bounded by `[mcp.agents].max_message_bytes`.
fn bounded<'a>(request: &'a Value, field: &str) -> Result<Option<&'a str>, String> {
    let max = request["config"]["max_message_bytes"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or("invalid [mcp.agents].max_message_bytes")?;
    match request.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() as u64 <= max => Ok(Some(s)),
        Some(_) => Err(format!("invalid or oversized {field}")),
    }
}

fn load_lease(directory: &Path, s: &Succession) -> Result<Value, String> {
    Ok(match read_json(&contained(directory, "lease.json")?)? {
        Some(lease) => lease,
        // A fresh install: the SSOT names the identities and nobody holds the
        // lease yet. The first eligible caller's acquire persists it.
        None => json!({
            "object": "agent.lease",
            "holder_identity": Value::Null,
            "state": "released",
            "handoff_to": Value::Null,
            "lease_duration_seconds": s.lease_duration_s,
            "acquire_time": Value::Null,
            "renew_time": Value::Null,
            "lease_transitions": 0,
            "preferred_holder": s.preferred_holder,
            "successors": s.successors,
        }),
    })
}

/// Identities a persisted lease names. Registration cleanup must not free
/// them for another token to claim.
fn lease_identities(directory: &Path) -> Result<Vec<String>, String> {
    let Some(lease) = read_json(&contained(directory, "lease.json")?)? else {
        return Ok(Vec::new());
    };
    let mut ids: Vec<String> = ["holder_identity", "preferred_holder", "handoff_to"]
        .iter()
        .filter_map(|k| lease[*k].as_str().map(str::to_owned))
        .collect();
    ids.extend(
        lease["successors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    Ok(ids)
}

fn require_holder(lease: &Value, caller: &str) -> Result<(), String> {
    match lease["holder_identity"].as_str() {
        Some(holder) if holder == caller => Ok(()),
        Some(holder) => Err(format!("refused: {holder} holds the lease, not {caller}")),
        None => Err("refused: nobody holds the lease".into()),
    }
}

/// The caller's own status with `updated_at`, `state` and `note` applied and
/// validated, not yet written. Lease changes refresh it so the probe always
/// has activity evidence.
fn status_update(
    directory: &Path,
    agent_id: &str,
    request: &Value,
    t: &str,
) -> Result<(PathBuf, Value), String> {
    let path = status_path(directory, agent_id)?;
    let mut st = read_json(&path)?
        .unwrap_or_else(|| json!({"object": "agent.status", "agent_id": agent_id}));
    st["updated_at"] = json!(t);
    if let Some(v) = request.get("state") {
        let v = v.as_str().ok_or("invalid state")?;
        identifier(v)?;
        st["state"] = json!(v);
    }
    if let Some(v) = bounded(request, "note")? {
        st["note"] = json!(v);
    }
    Ok((path, st))
}

fn handle_lease(
    directory: &Path,
    state: &Value,
    request: &Value,
    now: u64,
) -> Result<Value, String> {
    let s = succession_config(request)?;
    let subaction = request["subaction"].as_str().unwrap_or("get");
    let mut lease = load_lease(directory, &s)?;
    if subaction == "get" {
        return Ok(lease);
    }
    let caller = authenticate(state, request)?;
    if state["agents"][caller]["external_client"] == true {
        return Err(
            "external clients may register, but cannot hold a workspace coordinator lease".into(),
        );
    }
    let note = bounded(request, "note")?;
    let t = format_iso(now);
    let path = contained(directory, "lease.json")?;
    match subaction {
        "acquire" => {
            // The relay probes; a caller's own verdict is never read.
            let probe = evaluate_probe(directory, &lease, caller, &s, now)?;
            if probe["take_over"] != true {
                return Err(format!(
                    "refused: the relay's probe says {} ({})",
                    probe["verdict"].as_str().unwrap_or("unknown"),
                    probe["reason"].as_str().unwrap_or("")
                ));
            }
            // A fresh lease has no previous holder.
            let prev: Option<String> = lease["holder_identity"].as_str().map(str::to_owned);
            let transitions = lease["lease_transitions"].as_u64().unwrap_or(0) + 1;
            // The previous holder becomes the first successor.
            let successors: Vec<Value> = prev
                .iter()
                .map(String::as_str)
                .chain(
                    lease["successors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|x| Some(*x) != prev.as_deref() && *x != caller),
                )
                .map(|x| json!(x))
                .collect();
            lease["object"] = json!("agent.lease");
            lease["holder_identity"] = json!(caller);
            lease["state"] = json!("held");
            lease["acquire_time"] = json!(t);
            lease["renew_time"] = json!(t);
            lease["lease_transitions"] = json!(transitions);
            lease["handoff_to"] = Value::Null;
            lease["successors"] = json!(successors);
            let (status_file, st) = status_update(directory, caller, request, &t)?;
            save_json_file(&path, &lease)?;
            save_json_file(&status_file, &st)?;
            journal(
                directory,
                "lease.acquired",
                json!({"agent_id": caller, "previous_holder": prev, "verdict": probe["verdict"], "note": note}),
                now,
            )?;
            Ok(json!({
                "ok": true, "acquired": caller, "from": prev, "verdict": probe["verdict"],
                "transitions": transitions, "next_renew_s": s.renew_interval_s, "lease": lease
            }))
        }
        "renew" => {
            require_holder(&lease, caller)?;
            lease["renew_time"] = json!(t);
            lease["state"] = json!("held");
            let (status_file, st) = status_update(directory, caller, request, &t)?;
            save_json_file(&path, &lease)?;
            save_json_file(&status_file, &st)?;
            journal(
                directory,
                "lease.renewed",
                json!({"agent_id": caller, "state": st.get("state"), "note": note}),
                now,
            )?;
            Ok(
                json!({"ok": true, "renewed": t, "next_renew_s": s.renew_interval_s, "lease": lease}),
            )
        }
        "release" => {
            require_holder(&lease, caller)?;
            let to = bounded(request, "handoff_to")?;
            if let Some(target) = to {
                path_identity(target)?;
                let listed = lease["successors"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(target)));
                if !listed && lease["preferred_holder"].as_str() != Some(target) {
                    return Err(format!(
                        "refused: {target} is neither a successor nor the preferred holder"
                    ));
                }
            }
            lease["state"] = json!("released");
            lease["handoff_to"] = json!(to);
            lease["renew_time"] = json!(t);
            save_json_file(&path, &lease)?;
            journal(
                directory,
                "lease.released",
                json!({"agent_id": caller, "handoff_to": to, "note": note}),
                now,
            )?;
            Ok(json!({"ok": true, "released_to": to, "lease": lease}))
        }
        _ => Err(format!("unknown lease action: {subaction}")),
    }
}

fn handle_status(
    directory: &Path,
    state: &Value,
    request: &Value,
    now: u64,
) -> Result<Value, String> {
    const FIELDS: &[&str] = &[
        "state",
        "note",
        "transcript",
        "activity_dirs",
        "usage",
        "role",
        "kind",
        "harness",
        "handoff",
    ];
    let agent_id = string(request, "agent_id")?;
    let path = status_path(directory, agent_id)?;
    let publish = match request["subaction"].as_str() {
        Some("publish") => true,
        Some("get") => false,
        None => FIELDS.iter().any(|f| request.get(*f).is_some()),
        Some(other) => return Err(format!("unknown status action: {other}")),
    };
    if !publish {
        return Ok(read_json(&path)?.unwrap_or_else(
            || json!({"object": "agent.status", "agent_id": agent_id, "state": "unknown"}),
        ));
    }
    // Status steers the probe (transcript, state), so only its owner writes it.
    authenticate(state, request)?;
    let t = format_iso(now);
    let (path, mut st) = status_update(directory, agent_id, request, &t)?;
    for key in ["role", "kind", "harness"] {
        if let Some(v) = request[key].as_str() {
            identifier(v)?;
            st[key] = json!(v);
        }
    }
    if let Some(v) = bounded(request, "handoff")? {
        st["handoff"] = json!(v);
    }
    let absolute = |v: &Value| -> Result<String, String> {
        let p = v.as_str().ok_or("activity paths must be strings")?;
        let resolved = resolve_host_path(p);
        if p.contains('\0') || (!resolved.is_absolute() && !resolved.has_root()) {
            return Err("activity paths must be absolute".into());
        }
        Ok(p.to_string())
    };
    if let Some(v) = request.get("transcript") {
        bounded(request, "transcript")?;
        st["transcript"] = json!(absolute(v)?);
    }
    if let Some(v) = request.get("activity_dirs") {
        let dirs = v.as_array().ok_or("activity_dirs must be an array")?;
        st["activity_dirs"] = json!(dirs.iter().map(absolute).collect::<Result<Vec<_>, _>>()?);
    }
    if let Some(v) = request.get("usage") {
        st["usage"] = json!(v.as_object().ok_or("usage must be an object")?);
    }
    save_json_file(&path, &st)?;
    Ok(st)
}

fn handle_probe(directory: &Path, request: &Value, now: u64) -> Result<Value, String> {
    let s = succession_config(request)?;
    let me = string(request, "agent_id")?;
    path_identity(me)?;
    let lease = load_lease(directory, &s)?;
    evaluate_probe(directory, &lease, me, &s, now)
}

/// The ADR-0029 verdict for `me`, from the lease and the holder's own
/// evidence. Read-only; the holder is read only from the lease.
fn evaluate_probe(
    directory: &Path,
    lease: &Value,
    me: &str,
    s: &Succession,
    now: u64,
) -> Result<Value, String> {
    let holder = match &lease["holder_identity"] {
        Value::Null => None,
        Value::String(h) if path_identity(h).is_ok() => Some(h.as_str()),
        _ => return Err("invalid lease holder_identity".into()),
    };
    let duration = lease["lease_duration_seconds"]
        .as_u64()
        .unwrap_or(s.lease_duration_s) as i64;
    let released = lease["state"] == "released";
    let listed = lease["successors"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(me)));
    // A listed successor takes over; the preferred holder takes a released
    // lease back, never by seizure.
    let open_policy = s.preferred_holder.is_empty() && s.successors.is_empty();
    let registered = if open_policy {
        let state = read_json(&contained(directory, "state.json")?)?.unwrap_or_else(|| json!({}));
        state["agents"]
            .get(me)
            .is_some_and(|agent| agent["closed"] != true)
    } else {
        false
    };
    let may_take = listed
        || (released && lease["preferred_holder"].as_str() == Some(me))
        || (open_policy && registered);
    let emit = |verdict: &str, take_over: bool, reason: String, next: u64, extra: Value| {
        let mut o = json!({
            "object": "agent.probe", "probed_at": format_iso(now), "me": me, "holder": holder,
            "verdict": verdict, "take_over": take_over, "reason": reason, "next_probe_s": next
        });
        if let Value::Object(map) = extra {
            for (k, v) in map {
                o[k] = v;
            }
        }
        Ok(o)
    };

    if holder == Some(me) {
        return emit(
            "held_by_me",
            false,
            "you already hold the coordinator lease".into(),
            s.probe_interval_s,
            json!({}),
        );
    }
    if released {
        let to = lease["handoff_to"].as_str().filter(|t| !t.is_empty());
        let ok = may_take && to.is_none_or(|t| t == me);
        let reason = format!(
            "holder released the lease{}",
            to.map(|t| format!(" to {t}")).unwrap_or_default()
        );
        return emit("released", ok, reason, s.retry_probe_s, json!({}));
    }
    let holder = holder.ok_or("invalid lease: held without a holder_identity")?;

    let status_file = status_path(directory, holder)?;
    let status = read_json(&status_file)?;
    let transcript = status
        .as_ref()
        .and_then(|st| st["transcript"].as_str())
        .map(resolve_host_path);

    // Newest activity across the transcript, the activity directories and the status file.
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(t) = transcript.as_ref().filter(|t| t.exists()) {
        paths.push(t.clone());
    }
    for dir in status
        .as_ref()
        .and_then(|st| st["activity_dirs"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(resolve_host_path)
    {
        if let Ok(entries) = fs::read_dir(dir) {
            paths.extend(entries.flatten().map(|e| e.path()).filter(|p| {
                p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("jsonl")
            }));
        }
    }
    if status_file.exists() {
        paths.push(status_file);
    }
    let newest = paths
        .iter()
        .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
        .filter_map(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .max();
    let idle: Option<i64> = newest.map(|t| now as i64 - t as i64);

    // Exhaustion: the holder's latest own assistant entry is an API error.
    let mut blocked: Option<(Value, Option<u64>)> = None;
    if let Some(t) = transcript.as_ref().filter(|t| t.is_file()) {
        for line in read_tail(t, s.tail_lines)?.iter().rev() {
            let Ok(e) = serde_json::from_str::<Value>(line.trim().trim_start_matches('\u{feff}'))
            else {
                continue;
            };
            // Sidechain entries are subagent turns, not the holder's own.
            if e["type"] != "assistant" || e["isSidechain"] == true {
                continue;
            }
            if e["isApiErrorMessage"] == true {
                let q = &e["quotaLimits"];
                let resets = epoch_seconds(&q["resetsAt"]);
                let text = e["message"]["content"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|item| item["type"] == "text"))
                    .map(|item| item["text"].clone())
                    .unwrap_or(Value::Null);
                blocked = Some((
                    json!({
                        "error": e["error"], "api_error": e["apiError"], "http_status": e["apiErrorStatus"],
                        "limit_type": q["rateLimitType"], "overage": q["overageDisabledReason"],
                        "resets_at": resets.map(format_iso), "at": e["timestamp"], "text": text
                    }),
                    resets,
                ));
            }
            break; // only the latest assistant entry decides
        }
    }
    if let Some((b, resets)) = blocked {
        let wait = resets.map(|r| r as i64 - now as i64);
        if let Some(wait) = wait.filter(|w| *w > 0 && *w as u64 <= s.min_outage_s) {
            return emit(
                "exhausted_briefly",
                false,
                format!("holder is rate-limited but resets in {wait} s; keep working as a worker"),
                wait as u64 + s.retry_probe_s,
                json!({"blocked": b, "idle_s": idle}),
            );
        }
        let reason = format!(
            "holder's latest turn is an API error ({}; {})",
            b["api_error"].as_str().unwrap_or(""),
            b["limit_type"].as_str().unwrap_or("")
        );
        return emit(
            "exhausted",
            may_take,
            reason,
            s.probe_interval_s,
            json!({"blocked": b, "idle_s": idle}),
        );
    }

    // Silence: no activity and no renewal for longer than the lease's own duration.
    let lease_age = lease["renew_time"]
        .as_str()
        .and_then(parse_iso)
        .map(|r| now as i64 - r as i64);
    let show = |v: Option<i64>| v.map(|n| n.to_string()).unwrap_or_default();
    if let Some(idle_s) = idle {
        if idle_s > duration && lease_age.is_none_or(|a| a > duration) {
            return emit(
                "silent",
                may_take,
                format!(
                    "no holder activity for {idle_s} s and the lease is {} s old (limit {duration} s)",
                    show(lease_age)
                ),
                s.probe_interval_s,
                json!({"idle_s": idle_s, "lease_age_s": lease_age}),
            );
        }
    }

    let holder_state = status.as_ref().and_then(|st| st["state"].as_str());
    let verdict = if holder_state == Some("waiting") {
        "waiting"
    } else {
        "alive"
    };
    emit(
        verdict,
        false,
        format!(
            "holder is active (idle {} s, lease age {} s)",
            show(idle),
            show(lease_age)
        ),
        s.probe_interval_s,
        json!({
            "idle_s": idle, "lease_age_s": lease_age, "holder_state": holder_state,
            "holder_note": status.as_ref().map(|st| st["note"].clone()).unwrap_or(Value::Null)
        }),
    )
}

fn dispatch(state: &mut Value, request: &Value, now: u64) -> Result<Value, String> {
    dispatch_relay(state, request, now, &[])
}

// A compacted head can request a fresh lease only through the original live
// stdio MCP process. Never accept a PID from the request as proof of origin.
#[cfg(target_os = "linux")]
fn same_head_runtime(prior: &Value, request: &Value) -> bool {
    let Some(pid) = prior["runtime_pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
    else {
        return false;
    };
    let Some(start) = prior["runtime_start"].as_u64() else {
        return false;
    };
    let Some(id) = request["agent_id"].as_str() else {
        return false;
    };
    let Some(generation) = request["workspace_id"].as_str() else {
        return false;
    };
    if prior["closed"] == true
        || request["role"] != "head"
        || prior["kind"] != request["kind"]
        || !id.starts_with("head-")
        || generation.len() < 8
        || !generation.is_ascii()
        || !id.ends_with(&format!("-{}", &generation[..8]))
        || request["runtime_pid"].as_str() != Some(pid.to_string().as_str())
        || request["runtime_start"].as_str() != Some(start.to_string().as_str())
        || prior.get("parent_agent_id").is_some()
        || request.get("parent_agent_id").is_some()
        || workspace_process_start(pid).ok() != Some(start)
    {
        return false;
    }
    let Ok(record) = fs::read_to_string("/proc/self/stat") else {
        return false;
    };
    let parent = record
        .rsplit_once(") ")
        .and_then(|(_, fields)| fields.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u32>().ok());
    if parent != Some(pid) {
        return false;
    }
    let Ok(cmd) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let Ok(env) = fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    // The server's file is the first word when it runs as a program, the second under an interpreter.
    cmd.split(|b| *b == 0)
        .take(2)
        .any(|word| word == b"/usr/libexec/mios/mios-mcp-server")
        && env.split(|b| *b == 0).any(|v| v == b"MIOS_AGENT_ROLE=head")
        && workspace_process_start(pid).ok() == Some(start)
}

/// A lease whose recorded MCP runtime process no longer exists can be taken
/// over by a new registration of the same identifier: a lane's next turn
/// starts a fresh MCP server and must be able to read the replies queued for
/// it. A live process (even one whose start time does not match, i.e. a
/// reused or forged pid) keeps the lease.
#[cfg(target_os = "linux")]
fn prior_runtime_exited(prior: &Value) -> bool {
    let Some(pid) = prior["runtime_pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
    else {
        return false;
    };
    if prior["runtime_start"].as_u64().is_none() || pid == 0 {
        return false;
    }
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(record) => {
            record
                .rsplit_once(") ")
                .and_then(|(_, f)| f.split_whitespace().next())
                == Some("Z")
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn prior_runtime_exited(_: &Value) -> bool {
    false
}

#[cfg(not(target_os = "linux"))]
fn same_head_runtime(_: &Value, _: &Value) -> bool {
    false
}

/// The relay's mailbox actions. `held` names identities a persisted
/// coordinator lease references; registration cleanup never retires them.
fn dispatch_relay(
    state: &mut Value,
    request: &Value,
    now: u64,
    held: &[String],
) -> Result<Value, String> {
    let action = string(request, "action")?;

    let cfg = &request["config"];
    let limit = |key: &str| {
        cfg[key]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("invalid [mcp.agents].{key}"))
    };
    let ttl = limit("lease_s")?;
    let max_agents = limit("max_agents")?;
    let max_pending = limit("max_pending")?;
    let max_bytes = limit("max_message_bytes")?;
    let max_receipts = limit("max_receipts")?;
    // Existing stdio clients may retain the previous SSOT schema until their
    // connection restarts. Preserve its conservative send policy while still
    // allowing the original token to resume an already queued inbox.
    let retention = if cfg.get("mailbox_retention_s").is_some() {
        limit("mailbox_retention_s")?
    } else {
        ttl
    };
    let queue_offline = match cfg.get("queue_offline") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or("invalid [mcp.agents].queue_offline")?,
    };

    if action == "list" {
        let queued_by_recipient = pending_counts(state["messages"].as_array().unwrap());
        let agents:Vec<Value>=state["agents"].as_object().unwrap().iter().map(|(id,a)|json!({
            "agent_id":id,"kind":a["kind"],"label":a["label"],"online":a["expires"].as_u64().unwrap_or(0)>now,
            "pending":queued_by_recipient.get(id.as_str()).copied().unwrap_or(0)
        })).collect();
        return Ok(json!({"agents":agents}));
    }
    let id = string(request, "agent_id")?;
    identifier(id)?;
    let token = string(request, "token")?;
    if token.len() < 32 || token.len() > 256 {
        return Err("invalid agent lease token".into());
    }
    if action == "register" {
        let kind = string(request, "kind")?;
        identifier(kind)?;
        let external = cfg["external_registration_kinds"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|value| value.as_str() == Some(kind)));
        if external != (request["external_client"] == true)
            || (external
                && (request["role"] != "worker"
                    || !id.starts_with(&format!("{kind}-"))
                    || id.len() <= kind.len() + 1
                    || request.get("runtime_pid").is_some()
                    || request.get("runtime_start").is_some()
                    || request["workspace_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    || request["parent_agent_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())))
        {
            return Err(
                "external registration requires a namespaced worker identity and local admission"
                    .into(),
            );
        }
        // Keep live registrations, fresh unread mail, and every identity the
        // coordinator lease names. Expired registrations with only mail older
        // than mailbox_retention_s may be reclaimed on a new registration.
        let protected: std::collections::HashSet<String> = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| {
                m["status"] == "queued"
                    && m["created"].as_u64().unwrap_or(0).saturating_add(retention) > now
            })
            .flat_map(|m| [m["from"].as_str(), m["to"].as_str()])
            .flatten()
            .map(str::to_owned)
            .chain(held.iter().cloned())
            .collect();
        let retired: Vec<String> = state["agents"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(other, a)| {
                other.as_str() != id
                    && !protected.contains(other.as_str())
                    && a["expires"].as_u64().unwrap_or(0) <= now
            })
            .map(|(other, _)| other.clone())
            .collect();
        for other in &retired {
            state["agents"].as_object_mut().unwrap().remove(other);
        }
        state["messages"].as_array_mut().unwrap().retain(|m| {
            !retired
                .iter()
                .any(|other| m["from"] == *other || m["to"] == *other)
        });
        if !fit_state_budget(state, state_budget(cfg)) {
            return Err("relay_registry_full: retained relay state exceeds max_state_bytes".into());
        }
        let agents = state["agents"].as_object_mut().unwrap();
        if let Some(prior) = agents.get(id) {
            if (prior["external_client"] == true) != external || (external && prior["kind"] != kind)
            {
                return Err(
                    "external registration cannot change an existing identity's class".into(),
                );
            }
            if prior["token_hash"] != digest(token)
                && !same_head_runtime(prior, request)
                && !prior_runtime_exited(prior)
            {
                return Err("agent identifier already registered by another lease".into());
            }
        } else if agents.len() as u64 >= max_agents {
            return Err("agent registry is full".into());
        }
        let label = request["label"].as_str().unwrap_or(id);
        if label.len() > max_bytes as usize {
            return Err("agent label is too long".into());
        }
        let mut metadata = agents.get(id).cloned().unwrap_or_else(|| json!({}));
        for key in ["parent_agent_id", "session_name", "node"] {
            if let Some(value) = request[key].as_str() {
                if value.len() > 160 {
                    return Err("agent metadata is too long".into());
                }
                if key == "parent_agent_id" && !value.is_empty() {
                    identifier(value)?;
                    if value == id {
                        return Err("agent cannot be its own parent".into());
                    }
                }
                metadata[key] = json!(value);
            }
        }
        for key in ["runtime_pid", "runtime_start"] {
            if let Some(value) = request[key].as_str().and_then(|v| v.parse::<u64>().ok()) {
                metadata[key] = json!(value);
            }
        }
        if external {
            metadata["external_client"] = json!(true);
        }
        metadata["kind"] = json!(kind);
        metadata["label"] = json!(label);
        metadata["token_hash"] = json!(digest(token));
        metadata["expires"] = json!(now + ttl);
        metadata.as_object_mut().unwrap().remove("closed");
        agents.insert(id.into(), metadata);
        if !fit_state_budget(state, state_budget(cfg)) {
            return Err("relay_registry_full: retained relay state exceeds max_state_bytes".into());
        }
        return Ok(if external {
            json!({"agent_id":id,"expires":now+ttl,"external_client":true})
        } else {
            json!({"agent_id":id,"expires":now+ttl})
        });
    }
    let agent = &state["agents"][id];
    if agent["token_hash"].as_str() != Some(digest(token).as_str()) {
        return Err("unknown agent or invalid lease".into());
    }
    if agent["closed"] == true {
        return Err("agent session closed; register again with its original token".into());
    }
    state["agents"][id]["expires"] = json!(now + ttl);
    match action {
        "unregister" => {
            state["agents"][id]["expires"] = json!(now);
            state["agents"][id]["closed"] = json!(true);
            Ok(json!({"agent_id":id,"closed":true}))
        }
        "send" => {
            let to = string(request, "to")?;
            identifier(to)?;
            let body = string(request, "message")?;
            if body.is_empty() || body.len() as u64 > max_bytes {
                return Err("empty or oversized agent message".into());
            }
            let message_id = string(request, "message_id")?;
            identifier(message_id)?;
            let recipient_online = state["agents"][to]["expires"].as_u64().unwrap_or(0) > now;
            let recipient_registered =
                state["agents"][to].is_object() && state["agents"][to]["closed"] != true;
            let messages = state["messages"].as_array_mut().unwrap();
            if let Some(prior) = messages.iter().find(|m| m["message_id"] == message_id) {
                if prior["from"] != id || prior["to"] != to || prior["message"] != body {
                    return Err("message identifier reused with different content".into());
                }
                return Ok(
                    json!({"message_id":message_id,"to":to,"status":prior["status"],"duplicate":true}),
                );
            }
            if !recipient_registered || (!recipient_online && !queue_offline) {
                return Err("recipient is not registered or is offline".into());
            }
            if messages.iter().filter(|m| m["status"] == "queued").count() as u64 >= max_pending {
                return Err("agent message queue is full".into());
            }
            messages.push(json!({"message_id":message_id,"from":id,"to":to,"message":body,"created":now,"status":"queued"}));
            while messages
                .iter()
                .filter(|m| m["status"] == "received")
                .count() as u64
                > max_receipts
            {
                if let Some(index) = messages.iter().position(|m| m["status"] == "received") {
                    messages.remove(index);
                }
            }
            if !fit_state_budget(state, state_budget(cfg)) {
                state["messages"].as_array_mut().unwrap().pop();
                return Err(
                    "agent relay state is full of queued mail; recipients must drain it".into(),
                );
            }
            Ok(
                json!({"message_id":message_id,"to":to,"status":"queued","recipient_online":recipient_online}),
            )
        }
        "receive" => {
            let messages: Vec<&Value> = state["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["to"] == id && m["status"] == "queued")
                .collect();
            Ok(json!({"agent_id":id,"messages":messages}))
        }
        "ack" => {
            let message_id = string(request, "message_id")?;
            let row = state["messages"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|m| m["to"] == id && m["message_id"] == message_id)
                .ok_or("message does not belong to this recipient")?;
            row["status"] = json!("received");
            row["received"] = json!(now);
            Ok(json!({"message_id":message_id,"status":"received"}))
        }
        _ => Err("unknown agent relay action".into()),
    }
}
fn run(directory: &Path, request: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    if request["action"] == "observe" {
        return observe(directory, request);
    }
    if directory.is_symlink() {
        return Err("agent state directory is a symlink".into());
    }
    fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if fs::metadata(directory)?.uid() != fs::metadata("/proc/self")?.uid() {
            return Err("agent state belongs to another user".into());
        }
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    let lock_path = directory.join("lock");
    if lock_path.is_symlink() {
        return Err("agent lock is a symlink".into());
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock()?;
    let path = directory.join("state.json");
    if path.is_symlink() {
        return Err("agent state is a symlink".into());
    }
    let mut state: Value = if path.exists() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        json!({"agents":{},"messages":[]})
    };
    if !state["agents"].is_object() || !state["messages"].is_array() {
        return Err("invalid agent relay state".into());
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    // Succession files resolve beneath this registry's own locked directory;
    // a request never chooses where they live.
    let action = request["action"].as_str().unwrap_or("");
    let result = match action {
        "control" => agent_control::call(directory, &mut state, request, now),
        "control_publish" => agent_control::publish(&mut state, request, now),
        "control_catalog" => Ok(agent_control::catalog(&request["config"]["remote"])),
        "lease" => handle_lease(directory, &state, request, now),
        "status" => handle_status(directory, &state, request, now),
        "probe" => handle_probe(directory, request, now),
        "register" => lease_identities(directory)
            .and_then(|held| dispatch_relay(&mut state, request, now, &held)),
        _ => dispatch(&mut state, request, now),
    }
    .map_err(std::io::Error::other)?;
    if !matches!(
        action,
        "list" | "lease" | "status" | "probe" | "control_catalog"
    ) {
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        // Avoid a syscall per JSON fragment under the exclusive mailbox lock.
        // Preserve lease renewal, fsync and atomic publication for every receive.
        {
            let mut writer = std::io::BufWriter::new(temporary.as_file_mut());
            serde_json::to_writer(&mut writer, &state)?;
            writer.flush()?;
        }
        temporary.as_file_mut().sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o600))?;
        }
        temporary.persist(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(result)
}
/// tmux 3.7 floating panes are not part of a tiled layout: a layout preset would merge or move them.
/// Workspace code never lays out a window that holds one (MiOS-Tmux opens floats elsewhere in managed
/// windows; this is the defensive half). Older tmux has no pane_floating_flag and reports no floats.
fn ordered_slot_exists(rows: &str, head: &str, slot: usize) -> bool {
    rows.lines().any(|line| {
        let mut fields = line.split(['\t', '|']);
        let _ = fields.next();
        fields.next() == Some(head)
            && fields.next().and_then(|value| value.parse::<usize>().ok()) == Some(slot)
    })
}

fn has_floating_pane(
    tmux: &dyn Fn(&[&str]) -> Result<String, String>,
    window: &str,
) -> Result<bool, String> {
    Ok(
        tmux(&["list-panes", "-t", window, "-F", "#{pane_floating_flag}"])?
            .lines()
            .any(|l| l.trim() == "1"),
    )
}

/// `select-layout` unless the window holds a floating pane (logged, then skipped).
fn select_layout_tiled_only(
    tmux: &dyn Fn(&[&str]) -> Result<String, String>,
    window: &str,
    layout: &str,
) -> Result<(), String> {
    if has_floating_pane(tmux, window)? {
        // Silent: hooks run this under run-shell -b, which would show any output in the pane.
        return Ok(());
    }
    tmux(&["select-layout", "-t", window, layout]).map(|_| ())
}

// The workspace owns blank reservations explicitly. MCP may claim those panes;
// it must never infer ownership from an idle shell in the operator's window.
fn workspace_tmux(socket: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new("tmux")
        .env("LC_ALL", "C.UTF-8")
        .env("LANG", "C.UTF-8")
        .args(["-u", "-S", socket])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "tmux {}: {}",
            args.first().unwrap_or(&"command"),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end_matches('\n')
        .to_string())
}

fn workspace_escape_format(value: &str) -> String {
    value.replace('#', "##")
}

/// The window-resized hook for a managed workspace: this binary's native single-flight hook (never an interpreter),
/// so the workspace's own pane reshaping cannot re-trigger itself into a process flood.
fn workspace_resize_hook(witness: &str, head: &str, socket: &str) -> Result<String, String> {
    let quote = |v: &str| format!("'{}'", v.replace('\'', "'\\''"));
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_str().ok_or("relay path is not UTF-8")?;
    let command = format!(
        "env TMUX={} TMUX_PANE={} {} --workspace-hook resize {} {}",
        quote(witness),
        quote(head),
        quote(exe),
        quote(head),
        quote(socket)
    );
    // Guarded inside tmux: a resize our own pass already laid out (the usual case) starts no process at all.
    Ok(format!(
        "if-shell -F {} {{ run-shell -b {} }}",
        quote(&workspace_hook::spawn_guard()),
        quote(&command)
    ))
}

fn workspace_lock(path: &Path, name: &str) -> Result<fs::File, String> {
    mios_service_core::process::workspace_lock(path, name).map_err(|e| e.to_string())
}

fn workspace_number(config: &Value, name: &str, lower: u64, upper: u64) -> Result<usize, String> {
    let val = config.get(name).or_else(|| {
        if name == "desktop_head_percent" {
            config.get("head_percent")
        } else if name == "head_percent" {
            config.get("desktop_head_percent")
        } else {
            None
        }
    });
    val.and_then(|v| v.as_u64())
        .filter(|n| (lower..=upper).contains(n))
        .map(|n| n as usize)
        .ok_or_else(|| format!("invalid [terminal.desktop.layout.workspace].{name}"))
}

#[derive(Clone, Copy, Debug)]
struct WorkspaceRect {
    w: usize,
    h: usize,
    x: usize,
    y: usize,
}
impl WorkspaceRect {
    fn prefix(self) -> String {
        format!("{}x{},{},{}", self.w, self.h, self.x, self.y)
    }
    fn leaf(self, pane: &str) -> Result<String, String> {
        let id = pane
            .strip_prefix('%')
            .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .ok_or("invalid workspace pane ID")?;
        Ok(format!("{},{id}", self.prefix()))
    }
    fn branch(self, horizontal: bool, children: &[String]) -> String {
        let (open, close) = if horizontal { ('{', '}') } else { ('[', ']') };
        format!("{}{open}{}{close}", self.prefix(), children.join(","))
    }
}

fn workspace_borders(config: &Value, compact: bool) -> Result<Vec<(&'static str, String)>, String> {
    let prefix = if compact { "compact" } else { "desktop" };
    let mut result = Vec::new();
    for (suffix, option, allowed) in [
        (
            "border_lines",
            "pane-border-lines",
            &[
                "single", "double", "heavy", "simple", "number", "spaces", "none",
            ][..],
        ),
        (
            "border_status",
            "pane-border-status",
            &["off", "top", "bottom"][..],
        ),
        ("border_format", "pane-border-format", &[][..]),
    ] {
        let key = format!("{prefix}_{suffix}");
        // Connections started before this projection retain their cached policy.
        let Some(value) = config.get(&key) else {
            continue;
        };
        let value = value
            .as_str()
            .ok_or_else(|| format!("workspace.{key} must be a string"))?;
        if value.contains(['\n', '\r', '\0']) || (!allowed.is_empty() && !allowed.contains(&value))
        {
            return Err(format!("invalid workspace.{key}"));
        }
        result.push((option, value.to_string()));
    }
    Ok(result)
}

/// Rows the tmux status line takes from the terminal (`status` = off | on | 2..5).
fn workspace_status_rows(status: &str) -> usize {
    match status.trim() {
        "on" => 1,
        n => n
            .parse::<usize>()
            .ok()
            .filter(|n| (2..=5).contains(n))
            .unwrap_or(0),
    }
}

/// `h` is the terminal height in rows (window rows plus status rows).
fn workspace_compact(config: &Value, w: usize, h: usize) -> Result<bool, String> {
    // Cell capacity is independent of the client transport and aspect ratio.
    // Use the portrait ratio only to classify a viewport that is already compact.
    Ok(
        w < workspace_number(config, "desktop_min_columns", 20, 1000)?
            || h < workspace_number(config, "desktop_min_rows", 12, 200)?,
    )
}

fn workspace_golden(config: &Value, available: usize, longer: bool) -> Result<usize, String> {
    // Established MCP clients may still carry the pre-phi policy. The exact
    // mathematical value keeps those connections compatible until they reload.
    let ratio = match config.get("golden_ratio") {
        None => (1.0 + 5.0_f64.sqrt()) / 2.0,
        Some(value) => value
            .as_f64()
            .filter(|n| n.is_finite() && *n > 1.0 && *n < 2.0)
            .ok_or("invalid [terminal.desktop.layout.workspace].golden_ratio")?,
    };
    let long = ((available as f64) / ratio).round() as usize;
    Ok(if longer { long } else { available - long })
}

// Tmux-OS layout policy ([terminal.desktop.layout.workspace.layout]). Every key is optional:
// an absent share derives from golden_ratio and the defaults reproduce the
// established geometry (chat over metrics at left; monitor heading a clockwise
// golden spiral of workers at right).
const WORKSPACE_DIRECTIONS: [&str; 4] = ["right", "down", "left", "up"];

#[derive(Clone, Debug)]
struct WorkspacePolicy {
    column: Option<f64>,
    chat: Option<f64>,
    monitor: Option<f64>,
    // Floor (cells along the split axis) that keeps a slim monitor readable.
    monitor_min: usize,
    chat_first: bool,
    start: usize,
    clockwise: bool,
    depth: Option<usize>,
    grid: bool,
}

impl WorkspacePolicy {
    fn cells(
        &self,
        config: &Value,
        share: Option<f64>,
        available: usize,
        major: bool,
    ) -> Result<usize, String> {
        match share {
            None => workspace_golden(config, available, major),
            Some(share) => Ok(((available as f64) * share).round() as usize),
        }
    }
    fn turn(&self, direction: usize) -> usize {
        if self.clockwise {
            (direction + 1) % 4
        } else {
            (direction + 3) % 4
        }
    }
}

fn workspace_policy(config: &Value) -> Result<WorkspacePolicy, String> {
    let empty = json!({});
    let layout = match config.get("layout") {
        None | Some(Value::Null) => &empty,
        Some(value) if value.is_object() => value,
        Some(_) => return Err("[terminal.desktop.layout.workspace.layout] must be a table".into()),
    };
    let invalid = |key: &str| format!("invalid [terminal.desktop.layout.workspace.layout].{key}");
    let share = |key: &str| -> Result<Option<f64>, String> {
        layout
            .get(key)
            .map(|v| {
                v.as_f64()
                    .filter(|n| n.is_finite() && (0.1..=0.9).contains(n))
                    .ok_or_else(|| invalid(key))
            })
            .transpose()
    };
    let word = |key: &str, default: &'static str| -> Result<String, String> {
        layout.get(key).map_or(Ok(default.to_string()), |v| {
            v.as_str().map(str::to_string).ok_or_else(|| invalid(key))
        })
    };
    let chat_first = match layout.get("left_roles") {
        None => true,
        Some(roles) => {
            let roles: Vec<&str> = roles
                .as_array()
                .ok_or_else(|| invalid("left_roles"))?
                .iter()
                .map(|v| v.as_str().unwrap_or(""))
                .collect();
            match roles.as_slice() {
                ["chat", "metrics"] => true,
                ["metrics", "chat"] => false,
                _ => return Err(invalid("left_roles")),
            }
        }
    };
    let start = word("spiral_start", "down")?;
    let start = WORKSPACE_DIRECTIONS
        .iter()
        .position(|d| *d == start)
        .ok_or_else(|| invalid("spiral_start"))?;
    let clockwise = match word("spiral_turn", "clockwise")?.as_str() {
        "clockwise" => true,
        "counterclockwise" => false,
        _ => return Err(invalid("spiral_turn")),
    };
    let grid = match word("worker_layout", "spiral")?.as_str() {
        "spiral" => false,
        "grid" => true,
        _ => return Err(invalid("worker_layout")),
    };
    let depth = layout
        .get("spiral_depth")
        .map(|v| {
            v.as_u64()
                .filter(|n| (1..=8).contains(n))
                .map(|n| n as usize)
                .ok_or_else(|| invalid("spiral_depth"))
        })
        .transpose()?;
    let monitor_min = layout.get("monitor_min_rows").map_or(Ok(3), |v| {
        v.as_u64()
            .filter(|n| (3..=40).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| invalid("monitor_min_rows"))
    })?;
    share("spiral_share")?; // Shared SpiralPolicy owns the resolved share.
    Ok(WorkspacePolicy {
        column: share("column_share")?,
        chat: share("chat_share")?,
        monitor: share("monitor_share")?,
        monitor_min,
        chat_first,
        start,
        clockwise,
        depth,
        grid,
    })
}

// Split `rect` across `direction` (0 right, 1 down, 2 left, 3 up: where the
// remainder goes). The first cell receives `extent` cells along the split axis.
fn workspace_carve(
    rect: WorkspaceRect,
    direction: usize,
    extent: usize,
) -> (WorkspaceRect, WorkspaceRect) {
    let horizontal = direction.is_multiple_of(2);
    let size = if horizontal { rect.w } else { rect.h };
    let rest = size - extent - 1;
    match (horizontal, direction >= 2) {
        (true, false) => (
            WorkspaceRect { w: extent, ..rect },
            WorkspaceRect {
                w: rest,
                x: rect.x + extent + 1,
                ..rect
            },
        ),
        (false, false) => (
            WorkspaceRect { h: extent, ..rect },
            WorkspaceRect {
                h: rest,
                y: rect.y + extent + 1,
                ..rect
            },
        ),
        (true, true) => (
            WorkspaceRect {
                w: extent,
                x: rect.x + rest + 1,
                ..rect
            },
            WorkspaceRect { w: rest, ..rect },
        ),
        (false, true) => (
            WorkspaceRect {
                h: extent,
                y: rect.y + rest + 1,
                ..rect
            },
            WorkspaceRect { h: rest, ..rect },
        ),
    }
}

// The monitor heads the right region as the spiral's first cell; the remainder
// is the rectangle the worker spiral subdivides.
fn workspace_monitor_split(
    config: &Value,
    policy: &WorkspacePolicy,
    right: WorkspaceRect,
) -> Result<(WorkspaceRect, WorkspaceRect), String> {
    let horizontal = policy.start.is_multiple_of(2);
    let size = if horizontal { right.w } else { right.h };
    if size < 8 {
        return Err("workspace monitor region is too small".into());
    }
    let rest_minimum = if horizontal {
        workspace_number(config, "worker_min_columns", 3, 100)?
    } else {
        workspace_number(config, "minimum_head_rows", 3, 40)?.min(size - 4)
    };
    let upper = size.saturating_sub(rest_minimum + 1).max(3);
    // A slim monitor (monitor_share well below 1/phi) keeps at least
    // monitor_min_rows; the worker spiral's own minimum still wins.
    let floor = if horizontal { 3 } else { policy.monitor_min };
    let extent = policy
        .cells(config, policy.monitor, size - 1, true)?
        .clamp(floor.min(upper), upper)
        .min(size - 2);
    Ok(workspace_carve(right, policy.start, extent))
}

// Choose a readable grid for the worker region while preserving the SSOT
// head, monitor and metrics rectangles. The capacity planner calls this same
// function, so an undersized tile becomes overflow, not a crushed pane.
fn workspace_worker_grid(
    area: WorkspaceRect,
    panes: &[String],
    min_width: usize,
    min_height: usize,
) -> Result<String, String> {
    let n = panes.len();
    let mut best: Option<(usize, String)> = None;
    for rows in 1..=n {
        let mut offset = 0;
        let mut row_cells = Vec::new();
        let mut score = 0;
        let h = area.h.saturating_sub(rows - 1);
        for row in 0..rows {
            let cols = n / rows + usize::from(row < n % rows);
            let w = area.w.saturating_sub(cols - 1);
            let r = WorkspaceRect {
                h: h * (offset + cols) / n - h * offset / n,
                y: area.y + h * offset / n + row,
                ..area
            };
            if r.h < min_height || w / cols < min_width {
                break;
            }
            let mut cells = Vec::new();
            for col in 0..cols {
                let width = w * (col + 1) / cols - w * col / cols;
                let rect = WorkspaceRect {
                    x: area.x + w * col / cols + col,
                    w: width,
                    ..r
                };
                let ideal = r.h * 3;
                score = score.max(width.abs_diff(ideal) * 100 / width.max(ideal));
                cells.push(rect.leaf(&panes[offset + col])?);
            }
            row_cells.push(if cols == 1 {
                cells.remove(0)
            } else {
                r.branch(true, &cells)
            });
            offset += cols;
        }
        if offset == n && best.as_ref().is_none_or(|(old, _)| score < *old) {
            best = Some((
                score,
                if rows == 1 {
                    row_cells.remove(0)
                } else {
                    area.branch(false, &row_cells)
                },
            ));
        }
    }
    best.map(|(_, layout)| layout)
        .ok_or_else(|| "worker tiles do not fit at readable size".into())
}

#[cfg(test)]
#[test]
fn balanced_worker_grid_refuses_cramped_tiles() {
    let area = WorkspaceRect {
        w: 118,
        h: 37,
        x: 74,
        y: 13,
    };
    let panes = ["%1", "%2", "%3", "%4"].map(str::to_string);
    let grid = workspace_worker_grid(area, &panes, 36, 12).unwrap();
    assert_eq!(workspace_layout_order(&grid).len(), 4);
    assert!(
        grid.contains("58x18,74,13,1") && grid.contains("59x18,133,32,4"),
        "{grid}"
    );
    assert!(workspace_worker_grid(
        WorkspaceRect {
            w: 64,
            h: 25,
            ..area
        },
        &panes,
        36,
        12
    )
    .is_err());
}

// Carve the spiral cell while the remainder rotates (clockwise by default:
// right/down/left/up). Every split starts from its current rectangle; no old
// origin is accumulated.
fn workspace_nested(
    rect: WorkspaceRect,
    panes: &[String],
    direction: usize,
    config: &Value,
) -> Result<String, String> {
    if panes.is_empty() {
        return Err("workspace has no worker cells".into());
    }
    match config.get("worker_layout") {
        None => {}
        Some(value) if value.as_str() == Some("spiral") => {}
        Some(value) if value.as_str() == Some("balanced") => {
            let min_width = workspace_number(config, "worker_min_columns", 3, 100)?;
            let min_height = workspace_number(config, "worker_min_rows", 3, 80)?;
            // Prefer configured tile sizes. Reclaim a border row at density
            // boundaries, then scale both axes by the same fraction. The
            // terminal dimensions, not an arbitrary worker count, bound zoom.
            for step in (1..=min_height).rev() {
                let width = (min_width * step / min_height).max(3);
                if let Ok(grid) = workspace_worker_grid(rect, panes, width, step.max(3)) {
                    return Ok(grid);
                }
            }
            return Err("worker grid exceeds terminal dimensions".into());
        }
        Some(_) => return Err("invalid [terminal.desktop.layout.workspace].worker_layout".into()),
    }
    if panes.len() == 1 {
        return rect.leaf(&panes[0]);
    }
    let policy = workspace_policy(config)?;
    let minimum_columns = workspace_number(config, "worker_min_columns", 3, 100)?;
    // Existing JSON clients may explicitly send layout:null for defaults.
    // TOML has no null; preserve that contract before using the shared policy.
    let mut split_config = std::borrow::Cow::Borrowed(config);
    if config.get("layout") == Some(&Value::Null) {
        split_config
            .to_mut()
            .as_object_mut()
            .ok_or("workspace config must be a table")?
            .remove("layout");
    }
    let document =
        toml::Value::try_from(split_config.as_ref()).map_err(|error| error.to_string())?;
    let spiral = mios_resolver::popup::SpiralPolicy::from_workspace(&document)?;
    let area = mios_resolver::popup::CellRect {
        x: u32::try_from(rect.x).map_err(|_| "workspace coordinates overflow")?,
        y: u32::try_from(rect.y).map_err(|_| "workspace coordinates overflow")?,
        width: u32::try_from(rect.w).map_err(|_| "workspace width overflow")?,
        height: u32::try_from(rect.h).map_err(|_| "workspace height overflow")?,
    };
    let step = spiral.split(area, (direction % 4) as u8, (minimum_columns as u32, 2), 1)?;
    let convert = |r: mios_resolver::popup::CellRect| WorkspaceRect {
        w: r.width as usize,
        h: r.height as usize,
        x: r.x as usize,
        y: r.y as usize,
    };
    let direction = usize::from(step.direction);
    let (cell, rest) = (convert(step.cell), convert(step.remainder));
    let cell = cell.leaf(&panes[0])?;
    let rest = workspace_nested(rest, &panes[1..], policy.turn(direction), config)?;
    Ok(rect.branch(
        direction.is_multiple_of(2),
        &if direction >= 2 {
            [rest, cell]
        } else {
            [cell, rest]
        },
    ))
}

// Slot order is already canonical. Split only the region below the monitor,
// keeping existing pane IDs and sharing indivisible cells left/top first.
fn workspace_grid(
    rect: WorkspaceRect,
    panes: &[String],
    min_columns: usize,
) -> Result<String, String> {
    if panes.is_empty() || min_columns == 0 {
        return Err("workspace grid has no worker cells".into());
    }
    let count = panes.len();
    let fit = rect.w.saturating_add(1) / (min_columns + 1);
    let preferred = count.isqrt().max(2).min(count);
    let cols = (preferred.min(fit)..=fit)
        .filter(|&n| n > 0 && n <= count)
        .find(|&n| {
            let rows = count.div_ceil(n);
            rect.h.saturating_add(1) / rows >= 3
        })
        .ok_or("workspace grid does not fit")?;
    let rows = count.div_ceil(cols);
    let usable_h = rect.h - (rows - 1);
    let mut y = rect.y;
    let mut next = 0;
    let mut row_layouts = Vec::with_capacity(rows);
    for r in 0..rows {
        let n = count / rows + usize::from(r < count % rows);
        let h = usable_h / rows + usize::from(r < usable_h % rows);
        let usable_w = rect.w - (n - 1);
        let mut x = rect.x;
        let mut cells = Vec::with_capacity(n);
        for c in 0..n {
            let w = usable_w / n + usize::from(c < usable_w % n);
            cells.push(WorkspaceRect { x, y, w, h }.leaf(&panes[next])?);
            x += w + 1;
            next += 1;
        }
        let row = WorkspaceRect { y, h, ..rect };
        row_layouts.push(if n == 1 {
            cells.remove(0)
        } else {
            row.branch(true, &cells)
        });
        y += h + 1;
    }
    Ok(if rows == 1 {
        row_layouts.remove(0)
    } else {
        rect.branch(false, &row_layouts)
    })
}

fn workspace_worker_region(
    rect: WorkspaceRect,
    panes: &[String],
    config: &Value,
    policy: &WorkspacePolicy,
) -> Result<String, String> {
    if policy.grid {
        let fixed = workspace_grid(
            rect,
            panes,
            workspace_number(config, "worker_min_columns", 3, 100)?,
        );
        if fixed.is_err() && config["worker_layout"] == "balanced" {
            return workspace_nested(rect, panes, policy.turn(policy.start), config);
        }
        fixed
    } else {
        workspace_nested(rect, panes, policy.turn(policy.start), config)
    }
}

fn workspace_left_width(config: &Value, w: usize) -> Result<usize, String> {
    let policy = workspace_policy(config)?;
    Ok(policy
        .cells(config, policy.column, w.saturating_sub(1), false)?
        .clamp(3, w.saturating_sub(4).max(3)))
}

fn workspace_layout_optional_usize(
    config: &Value,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, String> {
    let Some(raw) = config.get("layout").and_then(|l| l.get(key)) else {
        return Ok(default);
    };
    if raw.is_null() {
        return Ok(default);
    }
    let val = raw
        .as_u64()
        .map(|n| n as usize)
        .filter(|n| (*n >= min) && (*n <= max))
        .ok_or_else(|| format!("invalid workspace layout.{key}"))?;
    Ok(val)
}

/// Derive the best readable grid `(cols, rows, visible_count)` that fits `count`
/// worker tiles inside `(w, h)` without violating `(min_cols, min_rows)`.
fn workspace_grid_dimensions(
    w: usize,
    h: usize,
    count: usize,
    min_cols: usize,
    min_rows: usize,
) -> Option<(usize, usize, usize)> {
    if count == 0 || w < min_cols || h < min_rows {
        return None;
    }
    let max_cols = (w + 1) / (min_cols + 1);
    let max_rows = (h + 1) / (min_rows + 1);
    if max_cols == 0 || max_rows == 0 {
        return None;
    }
    // Prefer six rows of six workers when the minimum tile sizes fit.
    if count == 36 && max_cols >= 6 && max_rows >= 6 {
        return Some((6, 6, 36));
    }
    let visible = count.min(max_cols * max_rows);
    let mut best: Option<(usize, usize, usize, usize)> = None;
    for cols in 1..=max_cols.min(visible) {
        let rows = visible.div_ceil(cols);
        if rows > max_rows {
            continue;
        }
        let tile_w = (w + 1 - cols) / cols;
        let tile_h = (h + 1 - rows) / rows;
        if tile_w < min_cols || tile_h < min_rows {
            continue;
        }
        let score = tile_w.min(tile_h * 2) * 1000 + tile_w * tile_h;
        let replace = match best {
            None => true,
            Some((best_score, _, _, _)) => score > best_score,
        };
        if replace {
            best = Some((score, cols, rows, visible));
        }
    }
    best.map(|(_, cols, rows, visible)| (cols, rows, visible))
}

fn workspace_split_extents(total: usize, parts: usize) -> Vec<usize> {
    let usable = total - (parts - 1);
    let base = usable / parts;
    let rem = usable % parts;
    (0..parts).map(|i| base + usize::from(i < rem)).collect()
}

/// Build a valid tmux layout string for a `cols x rows` worker grid inside `rect`.
fn workspace_grid_layout(
    rect: WorkspaceRect,
    panes: &[String],
    cols: usize,
    rows: usize,
) -> Result<String, String> {
    if panes.is_empty() || cols == 0 || rows == 0 {
        return Err("expanded Agents grid requires at least one worker".into());
    }
    if panes.len() == 1 {
        return rect.leaf(&panes[0]);
    }
    let actual_rows = panes.len().div_ceil(cols).min(rows);
    let row_heights = workspace_split_extents(rect.h, actual_rows);
    let mut y = rect.y;
    let mut row_nodes = Vec::with_capacity(actual_rows);
    let mut offset = 0usize;
    for (r_idx, &rh) in row_heights.iter().enumerate() {
        let remaining_rows = actual_rows - r_idx;
        let remaining_panes = panes.len() - offset;
        let row_cols = remaining_panes.div_ceil(remaining_rows).min(cols);
        let slice = &panes[offset..offset + row_cols];
        offset += row_cols;
        let row_rect = WorkspaceRect {
            w: rect.w,
            h: rh,
            x: rect.x,
            y,
        };
        if slice.len() == 1 {
            row_nodes.push(row_rect.leaf(&slice[0])?);
        } else {
            let col_widths = workspace_split_extents(rect.w, slice.len());
            let mut x = rect.x;
            let mut leaves = Vec::with_capacity(slice.len());
            for (pane, &cw) in slice.iter().zip(&col_widths) {
                leaves.push(WorkspaceRect { w: cw, h: rh, x, y }.leaf(pane)?);
                x += cw + 1;
            }
            row_nodes.push(row_rect.branch(true, &leaves));
        }
        y += rh + 1;
    }
    if row_nodes.len() == 1 {
        Ok(row_nodes.remove(0))
    } else {
        Ok(rect.branch(false, &row_nodes))
    }
}

/// Plan the expanded Agents view (`view == "workers"`) inside the same MiOS AI window.
/// Returns `(cols, rows, visible_workers, include_head, head_width)`.
fn workspace_expanded_plan(
    config: &Value,
    w: usize,
    h: usize,
    workers_len: usize,
) -> Result<(usize, usize, usize, bool, usize), String> {
    if workers_len == 0 {
        return Ok((0, 0, 0, true, w));
    }
    let min_cols = workspace_layout_optional_usize(config, "all_workers_min_columns", 20, 8, 120)?;
    let min_rows = workspace_layout_optional_usize(config, "all_workers_min_rows", 8, 3, 60)?;
    let head_cols =
        workspace_layout_optional_usize(config, "all_workers_head_columns", 34, 12, 120)?;

    // Prefer keeping the head pane visible in a slim left strip if ALL workers fit at readable dimensions.
    if w > head_cols + 1 + min_cols {
        let right_w = w - head_cols - 1;
        if let Some((cols, rows, vis)) =
            workspace_grid_dimensions(right_w, h, workers_len, min_cols, min_rows)
        {
            if vis == workers_len {
                return Ok((cols, rows, vis, true, head_cols));
            }
        }
    }
    // Next try full-window Agents grid (all readable tiles in the same window; head parked reversibly).
    if let Some((cols, rows, vis)) =
        workspace_grid_dimensions(w, h, workers_len, min_cols, min_rows)
    {
        return Ok((cols, rows, vis, false, 0));
    }
    // Extreme narrow fallback: show at least 1 worker (or head) using worker_min_columns.
    let fallback_cols = workspace_number(config, "worker_min_columns", 3, 100)?;
    if let Some((cols, rows, vis)) = workspace_grid_dimensions(w, h, workers_len, fallback_cols, 3)
    {
        return Ok((cols, rows, vis, false, 0));
    }
    Ok((1, 1, 1.min(workers_len), false, 0))
}

fn workspace_auto_grid_fits(
    config: &Value,
    w: usize,
    h: usize,
    count: usize,
) -> Result<bool, String> {
    if count == 0 || h < workspace_number(config, "desktop_min_rows", 12, 200)? {
        return Ok(false);
    }
    let (_, _, visible, include_head, _) = workspace_expanded_plan(config, w, h, count)?;
    Ok(include_head && visible == count)
}

fn workspace_checksum(layout: &str) -> String {
    let checksum = layout.bytes().fold(0_u16, |sum, byte| {
        sum.rotate_right(1).wrapping_add(byte as u16)
    });
    format!("{checksum:04x},{layout}")
}

#[allow(clippy::too_many_arguments)]
fn workspace_expanded_layout(
    w: usize,
    h: usize,
    head: &str,
    workers: &[String],
    cols: usize,
    rows: usize,
    include_head: bool,
    head_w: usize,
) -> Result<String, String> {
    let rect = WorkspaceRect { w, h, x: 0, y: 0 };
    if workers.is_empty() {
        return Ok(workspace_checksum(&rect.leaf(head)?));
    }
    let body = if include_head {
        let left = WorkspaceRect {
            w: head_w,
            h,
            x: 0,
            y: 0,
        };
        let right = WorkspaceRect {
            w: w - head_w - 1,
            h,
            x: head_w + 1,
            y: 0,
        };
        let grid = workspace_grid_layout(right, workers, cols, rows)?;
        rect.branch(true, &[left.leaf(head)?, grid])
    } else {
        workspace_grid_layout(rect, workers, cols, rows)?
    };
    Ok(workspace_checksum(&body))
}

fn workspace_worker_capacity(
    config: &Value,
    w: usize,
    h: usize,
    workers: &[String],
    compact: bool,
) -> Result<usize, String> {
    let policy = workspace_policy(config)?;
    if compact {
        return Ok(0);
    }
    let left = workspace_left_width(config, w)?;
    let right = WorkspaceRect {
        w: w - left - 1,
        h,
        x: left + 1,
        y: 0,
    };
    let Ok((_, rect)) = workspace_monitor_split(config, &policy, right) else {
        return Ok(0);
    };
    // Spiral depth limits recursion only. Preserve adaptive density on small canvases.
    let limit = if config["worker_layout"] == "balanced" {
        workers.len().min(((rect.w + 1) / 4) * ((rect.h + 1) / 4))
    } else if policy.grid {
        workers.len()
    } else {
        policy.depth.unwrap_or(workers.len()).min(workers.len())
    };
    // [mcp.tmux.workspace].visible_workers: one Agents page never shows more workers than this; the rest page.
    let limit = config["visible_workers"]
        .as_u64()
        .map_or(limit, |cap| limit.min(cap as usize));
    for count in (1..=limit).rev() {
        if workspace_worker_region(rect, &workers[..count], config, &policy).is_ok() {
            return Ok(count);
        }
    }
    Ok(0)
}

// Keep a focused overflow worker inside the same viewport used to calculate
// the tiled layout. Shift the last page back to avoid leaving empty cells.
fn workspace_visible_workers<'a>(
    workers: &'a [String],
    capacity: usize,
    active: &str,
) -> &'a [String] {
    let count = capacity.min(workers.len());
    if count == 0 {
        return &workers[..0];
    }
    let selected = workers.iter().position(|pane| pane == active).unwrap_or(0);
    let start = ((selected / count) * count).min(workers.len() - count);
    &workers[start..start + count]
}

#[cfg(test)]
#[test]
fn workspace_overflow_focus_owns_a_visible_tile() {
    let workers: Vec<_> = (1..=12).map(|id| format!("%{id}")).collect();
    let visible = |capacity, focus| workspace_visible_workers(&workers, capacity, focus);
    assert_eq!(visible(4, "%0"), &workers[..4]);
    assert_eq!(visible(4, "%5"), &workers[4..8]);
    assert_eq!(visible(4, "%12"), &workers[8..]);
    assert_eq!(visible(5, "%12"), &workers[7..]);
    assert_eq!(visible(80, "%12"), &workers[..]);
    assert!(visible(0, "%12").is_empty());
    assert!(workspace_visible_workers(&[], 4, "%12").is_empty());
}

fn workspace_layout(
    config: &Value,
    w: usize,
    h: usize,
    head: &str,
    workers: &[String],
    observer: Option<&str>,
    resource: Option<&str>,
) -> Result<String, String> {
    let rect = WorkspaceRect { w, h, x: 0, y: 0 };
    if w < 12 || h < 8 {
        return Err("workspace terminal is too small".into());
    }
    let layout = if let Some(observer) = observer {
        let compact = resource.is_none();
        let minimum = workspace_number(config, "minimum_head_rows", 3, 40)?.min(h - 4);
        let policy = workspace_policy(config)?;
        // Compact/portrait stacks the monitor (observer) above the head agent.
        // A configured monitor_share slims it there too (floored at
        // monitor_min_rows) so the agent pane grows; absent, the golden split stays.
        let top = match policy.monitor {
            None => workspace_golden(config, h - 1, true)?,
            Some(_) => policy
                .cells(config, policy.monitor, h - 1, true)?
                .max(policy.monitor_min),
        }
        .clamp(3, h - minimum - 1);
        let show_workers = !workers.is_empty() && !compact;
        let left = if compact {
            w
        } else {
            workspace_left_width(config, w)?
        };
        let column = WorkspaceRect { w: left, ..rect };
        if let Some(resource) = resource {
            let resource_minimum = workspace_number(config, "resource_min_rows", 3, 40)?;
            let chat_rows = policy
                .cells(config, policy.chat, h - 1, true)?
                .clamp(minimum, h.saturating_sub(resource_minimum + 1).max(minimum));
            let metrics_rows = h - chat_rows - 1;
            let (upper, lower) = if policy.chat_first {
                ((head, chat_rows), (resource, metrics_rows))
            } else {
                ((resource, metrics_rows), (head, chat_rows))
            };
            let left_layout = column.branch(
                false,
                &[
                    WorkspaceRect {
                        h: upper.1,
                        ..column
                    }
                    .leaf(upper.0)?,
                    WorkspaceRect {
                        h: lower.1,
                        y: upper.1 + 1,
                        ..column
                    }
                    .leaf(lower.0)?,
                ],
            );
            let right = WorkspaceRect {
                w: w - left - 1,
                x: left + 1,
                ..rect
            };
            let right_layout = if show_workers {
                let (monitor, spiral) = workspace_monitor_split(config, &policy, right)?;
                let monitor = monitor.leaf(observer)?;
                let spiral = workspace_worker_region(spiral, workers, config, &policy)?;
                right.branch(
                    policy.start.is_multiple_of(2),
                    &if policy.start >= 2 {
                        [spiral, monitor]
                    } else {
                        [monitor, spiral]
                    },
                )
            } else {
                right.leaf(observer)?
            };
            rect.branch(true, &[left_layout, right_layout])
        } else {
            // Compact layouts always place Agents above chat, including a
            // landscape SSH viewport whose cell budget is too small for btop.
            let stack = column.branch(
                false,
                &[
                    WorkspaceRect { h: top, ..column }.leaf(observer)?,
                    WorkspaceRect {
                        h: h - top - 1,
                        y: top + 1,
                        ..column
                    }
                    .leaf(head)?,
                ],
            );
            if show_workers {
                rect.branch(
                    true,
                    &[
                        stack,
                        workspace_nested(
                            WorkspaceRect {
                                w: w - left - 1,
                                x: left + 1,
                                ..rect
                            },
                            workers,
                            1,
                            config,
                        )?,
                    ],
                )
            } else {
                stack
            }
        }
    } else if workers.is_empty() {
        rect.leaf(head)?
    } else {
        let left = workspace_golden(config, w - 1, false)?.clamp(3, w - 4);
        rect.branch(
            true,
            &[
                WorkspaceRect { w: left, ..rect }.leaf(head)?,
                workspace_nested(
                    WorkspaceRect {
                        w: w - left - 1,
                        x: left + 1,
                        ..rect
                    },
                    workers,
                    1,
                    config,
                )?,
            ],
        )
    };
    let checksum = layout.bytes().fold(0_u16, |sum, byte| {
        sum.rotate_right(1).wrapping_add(byte as u16)
    });
    Ok(format!("{checksum:04x},{layout}"))
}

// tmux versions differ in whether custom-layout leaf IDs are honored. Recover
// the planner's spatial order to reconcile by ID without restarting processes.
fn workspace_layout_order(layout: &str) -> Vec<String> {
    let tokens: Vec<&str> = layout
        .split([',', '{', '}', '[', ']'])
        .filter(|v| !v.is_empty())
        .collect();
    let mut cells: Vec<(usize, usize, String)> = tokens
        .windows(4)
        .filter_map(|row| {
            if !row[0].contains('x') {
                return None;
            }
            Some((
                row[2].parse().ok()?,
                row[1].parse().ok()?,
                format!("%{}", row[3].parse::<usize>().ok()?),
            ))
        })
        .collect();
    cells.sort();
    cells.into_iter().map(|(_, _, pane)| pane).collect()
}

// A server's inherited SSH environment does not identify the active viewer.
// Inspect only the most recently active client's process ancestry, never its
// environment or command arguments. Unknown platforms use the real cell budget.
fn workspace_select_viewer_pid(clients: &str, session: &str, w: usize) -> Option<u32> {
    let parsed: Vec<(bool, u64, u32)> = clients
        .lines()
        .filter_map(|line| {
            let row: Vec<&str> = line.split(['\t', '|']).collect();
            if row.len() != 4 || row[2] != session {
                return None;
            }
            let cw = row[3].parse::<usize>().ok()?;
            Some((
                cw == w,
                row[1].parse::<u64>().ok()?,
                row[0].parse::<u32>().ok()?,
            ))
        })
        .collect();
    let has_width_match = parsed.iter().any(|(m, _, _)| *m);
    parsed
        .into_iter()
        .filter(|(m, _, _)| !has_width_match || *m)
        .map(|(_, act, pid)| (act, pid))
        .max()
        .map(|(_, pid)| pid)
}

fn workspace_pid_is_remote_in(proc_root: &Path, start_pid: u32) -> bool {
    let mut pid = start_pid;
    for _ in 0..24 {
        let path = proc_root.join(pid.to_string());
        let Ok(name) = fs::read_to_string(path.join("comm")) else {
            break;
        };
        if matches!(name.trim(), "sshd" | "sshd-session") {
            return true;
        }
        let Ok(stat) = fs::read_to_string(path.join("stat")) else {
            break;
        };
        let Some((_, tail)) = stat.rsplit_once(')') else {
            break;
        };
        let Some(parent) = tail
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse::<u32>().ok())
        else {
            break;
        };
        if parent == 0 || parent == pid {
            break;
        }
        pid = parent;
    }
    false
}

fn workspace_remote_viewer(socket: &str, session: &str, w: usize) -> Result<bool, String> {
    let clients = workspace_tmux(
        socket,
        &[
            "list-clients",
            "-F",
            "#{client_pid}|#{client_activity}|#{client_session}|#{client_width}",
        ],
    )?;
    let Some(pid) = workspace_select_viewer_pid(&clients, session, w) else {
        return Ok(false);
    };
    Ok(workspace_pid_is_remote_in(Path::new("/proc"), pid))
}

/// The observer can be parked by the native grid. Its pane tag is the role
/// witness: unlike a worker it need not have a CLI or an agent-role option.
fn launch_observer(
    socket: &str,
    server: &str,
    session: &str,
    window: &str,
    head: &str,
    observer: &str,
) -> bool {
    if observer == head
        || !observer
            .strip_prefix('%')
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let Ok(rows) = workspace_tmux(socket, &[
        "list-panes", "-a", "-F",
        "#{@mios-workspace-observer-for}|#{pane_id}|#{pane_dead}|#{pid}|#{pane_pid}|#{window_id}|#{session_name}|#{session_id}|#{@mios-agent-role}|#{@mios-workspace-worker}|#{@mios-mcp-owner}",
    ]) else {
        return false;
    };
    let mut tagged = rows
        .lines()
        .filter(|row| row.split('|').next() == Some(head));
    let Some(row) = tagged.next() else {
        return false;
    };
    let fields: Vec<_> = row.split('|').collect();
    let [_, pane, "0", pid, process, win, owner, storage_id, "" | "observer" | "monitor", "", ""] =
        fields.as_slice()
    else {
        return false;
    };
    if tagged.next().is_some()
        || *pane != observer
        || *pid != server
        || !process
            .parse()
            .ok()
            .is_some_and(|p| workspace_process_start(p).is_ok())
    {
        return false;
    }
    // Query the options at their owning scopes; a similarly named window
    // option must never substitute for the storage session's owner.
    let owned = |args: &[&str]| workspace_tmux(socket, args).ok().as_deref() == Some(head);
    if !owned(&[
        "show-options",
        "-pv",
        "-t",
        observer,
        "@mios-workspace-observer-for",
    ]) {
        return false;
    }
    if *win == window {
        return *owner == session;
    }
    let storage = format!("mios-workspace-{}", head.trim_start_matches('%'));
    *owner == storage
        && owned(&[
            "show-options",
            "-v",
            "-t",
            storage_id,
            "@mios-workspace-storage-for",
        ])
}

fn workspace_process_start(pid: u32) -> Result<u64, String> {
    let path = PathBuf::from(format!("/proc/{pid}"));
    if !owned_path(&path) {
        return Err("worker process belongs to another user".into());
    }
    let record = fs::read_to_string(path.join("stat")).map_err(|_| "worker process exited")?;
    let (_, fields) = record
        .rsplit_once(") ")
        .ok_or("invalid worker process identity")?;
    let fields: Vec<_> = fields.split_whitespace().collect();
    if fields.first() == Some(&"Z") {
        return Err("worker process exited".into());
    }
    fields
        .get(19)
        .ok_or("missing worker process start")?
        .parse()
        .map_err(|_| "invalid worker process start".into())
}

/// Place only a newly created, explicitly owned MCP float. A global upstream
/// slot identifies its owner; its stable layout cell belongs to this window.
/// 1 when the pane holds a desktop role (panel, chat, metrics) or is its
/// window's workspace head; such a pane is never placed as a worker. The canvas
/// is witnessed separately. MCP ownership and workspace membership are not
/// roles: the shipped tmux config's composite @mios-managed-pane also counts
/// @mios-mcp-owner, so every owned worker read 1 there and was refused.
const WORKER_DESKTOP_ROLE: &str = "#{||:#{@mios-desktop-panel},#{||:#{@mios-desktop-chat},#{||:#{@mios-desktop-metrics},#{==:#{@mios-workspace-head},#{pane_id}}}}}";

fn workspace_desktop_place(
    request: &Value,
    tmux: &dyn Fn(&[&str]) -> Result<String, String>,
) -> Result<Value, String> {
    workspace_desktop_place_in(Path::new("/"), request, tmux)
}

/// Placement against the layered SSOT rooted at `policy_root`: the host root in
/// production, a test's own tree so the host's installed state cannot decide it.
fn workspace_desktop_place_in(
    policy_root: &Path,
    request: &Value,
    tmux: &dyn Fn(&[&str]) -> Result<String, String>,
) -> Result<Value, String> {
    let head = string(request, "head")?;
    let pane = string(request, "pane")?;
    let numeric_id = |id: &str, prefix: char| {
        id.strip_prefix(prefix)
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    };
    if !numeric_id(head, '%') || !numeric_id(pane, '%') || pane == head {
        return Err("invalid new worker pane".into());
    }
    let owner = string(request, "owner")?;
    identifier(owner)?;
    let slot = request["slot"]
        .as_u64()
        .filter(|n| (1..=64).contains(n))
        .ok_or("invalid worker slot")?;
    let pid = request["expected_pid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or("missing worker PID")?;
    let start = request["expected_start"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or("missing worker process start")?;
    let context_format = "#{session_name}|#{session_id}|#{window_id}|#{@mios-desktop-enabled}|#{@mios-desktop-workarea-pane}";
    let context_snapshot = tmux(&["display-message", "-p", "-t", head, context_format])?;
    let context: Vec<_> = context_snapshot.split('|').collect();
    if context.len() != 5
        || context[0] != string(request, "session")?
        || !numeric_id(context[1], '$')
        || !numeric_id(context[2], '@')
        || context[3] != "1"
    {
        return Err("worker placement requires its witnessed desktop window".into());
    }
    // The bridge already serializes allocation, but native callers also need a
    // per-window transaction rather than racing for the same free layout cell.
    let _placement_lock = request["socket"]
        .as_str()
        .map(|socket| {
            workspace_lock(
                Path::new(socket),
                &format!("mios-desktop-place-{}.lock", digest(context[2])),
            )
        })
        .transpose()?;
    let witness_format = format!(
        "#{{session_id}}|#{{window_id}}|#{{pane_id}}|#{{pane_pid}}|#{{pane_tty}}|#{{pane_floating_flag}}|#{{@mios-mcp-owner}}|#{{@mcp_slot}}|#{{@mcp_owner}}|#{{@mcp_pane}}|{WORKER_DESKTOP_ROLE}|#{{@mios-desktop-canvas}}"
    );
    let before = tmux(&["display-message", "-p", "-t", pane, &witness_format])?;
    let fields: Vec<_> = before.split('|').collect();
    let tty_ok = |tty: &str| {
        tty.strip_prefix("/dev/pts/")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    if fields.len() != 12
        || fields[0] != context[1]
        || fields[1] != context[2]
        || fields[2] != pane
        || fields[3] != pid.to_string()
        || !tty_ok(fields[4])
        || fields[5] != "1"
        || fields[6] != owner
        || fields[7] != slot.to_string()
        || fields[8] != "agent"
        || fields[9] != pane
        || fields[10] != "0"
        || fields[11] == "1"
        || workspace_process_start(pid)? != start
    {
        return Err("new worker owner, window, or process identity changed".into());
    }
    const RECEIPT: &str = "@mios-mcp-placement-receipt";
    if !tmux(&["show-options", "-pqv", "-t", pane, RECEIPT])?.is_empty() {
        return Err("worker already has a placement receipt".into());
    }
    if context[4].is_empty() {
        return Ok(json!({"managed":true,"placed":false,"reason":"compact"}));
    }
    let canvas_pane = context[4];
    if !numeric_id(canvas_pane, '%') {
        return Err("invalid desktop work area pane".into());
    }
    let canvas_format = "#{window_id}|#{@mios-desktop-canvas}|#{pane_floating_flag}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}";
    let canvas_snapshot = tmux(&["display-message", "-p", "-t", canvas_pane, canvas_format])?;
    let canvas: Vec<_> = canvas_snapshot.split('|').collect();
    if canvas.len() != 7 || canvas[0] != context[2] || canvas[1] != "1" || canvas[2] != "0" {
        return Err("desktop work area identity changed".into());
    }
    let cell = |value: &str| {
        value
            .parse::<u32>()
            .ok()
            .filter(|n| *n <= 4096)
            .ok_or("invalid desktop work area".to_owned())
    };
    let bounds = mios_resolver::popup::CellRect {
        x: cell(canvas[3])?,
        y: cell(canvas[4])?,
        width: cell(canvas[5])?,
        height: cell(canvas[6])?,
    };
    let doc = mios_resolver::resolve_merged(Some(policy_root), false)
        .map_err(|_| "desktop placement policy unavailable")?;
    let at = |name: &str| {
        name.split('.')
            .try_fold(&doc, |value, name| value.get(name))
    };
    if at("keybindings.tmux.desktop.enabled").and_then(toml::Value::as_bool) != Some(true) {
        return Err("desktop placement is disabled by policy".into());
    }
    let setting = |name: &str| -> Result<u32, String> {
        at(name)
            .and_then(toml::Value::as_integer)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (2..=4096).contains(n))
            .ok_or_else(|| format!("invalid {name}"))
    };
    let minimum = (
        setting("keybindings.tmux.desktop.min_columns")?,
        setting("keybindings.tmux.desktop.min_rows")?,
    );
    let config =
        at("terminal.desktop.layout.workspace").ok_or("desktop workspace layout is missing")?;
    let spiral = mios_resolver::popup::SpiralPolicy::from_workspace(config)?;
    // A live receipt, not a global slot or an idle-looking pane, occupies a cell.
    let rows = tmux(&[
        "list-panes",
        "-t",
        context[2],
        "-F",
        "#{pane_id}\t#{pane_pid}\t#{pane_tty}\t#{pane_floating_flag}\t#{@mios-mcp-owner}\t#{@mcp_slot}\t#{@mios-mcp-placement-receipt}",
    ])?;
    let mut occupied = std::collections::BTreeSet::new();
    for row in rows.lines() {
        let parts: Vec<_> = row.split('\t').collect();
        if parts.len() != 7
            || parts[0] == pane
            || parts[3] != "1"
            || !tty_ok(parts[2])
            || parts[6].len() > 4096
        {
            continue;
        }
        let Ok(receipt) = serde_json::from_str::<Value>(parts[6]) else {
            continue;
        };
        let (Some(worker_pid), Some(worker_start), Some(placement_cell)) = (
            receipt["pid"].as_u64().and_then(|n| u32::try_from(n).ok()),
            receipt["start"].as_u64(),
            receipt["placement_cell"]
                .as_u64()
                .filter(|n| (1..=64).contains(n)),
        ) else {
            continue;
        };
        if receipt["schema"] == 1
            && receipt["window"] == context[2]
            && receipt["session"] == context[1]
            && receipt["pane"] == parts[0]
            && receipt["tty"] == parts[2]
            && receipt["owner"] == parts[4]
            && identifier(parts[4]).is_ok()
            && receipt["upstream_slot"]
                .as_u64()
                .is_some_and(|slot| parts[5] == slot.to_string())
            && parts[1] == worker_pid.to_string()
            && workspace_process_start(worker_pid).ok() == Some(worker_start)
        {
            occupied.insert(placement_cell);
        }
    }
    let placement_cell = (1..=64_u64)
        .find(|cell| !occupied.contains(cell))
        .ok_or("desktop has no free worker cells")?;
    let mut area = bounds;
    let mut direction = spiral.start();
    for index in 0..placement_cell {
        match spiral.split(area, direction, (minimum.0 + 2, minimum.1 + 2), 0) {
            Ok(step) if index + 1 == placement_cell => {
                area = step.cell;
                break;
            }
            Ok(step) => {
                area = step.remainder;
                direction = spiral.turn(step.direction);
            }
            Err(_)
                if index + 1 == placement_cell
                    && area.width >= minimum.0 + 2
                    && area.height >= minimum.1 + 2 =>
            {
                break;
            }
            Err(_) => return Ok(json!({"managed":true,"placed":false,"reason":"compact"})),
        }
    }
    let available = (area.width - 2, area.height - 2);
    let popup = mios_resolver::popup::PopupPolicy::from_value(&doc)?;
    let (width, height) = popup.size(
        mios_resolver::popup::SurfaceKind::Window,
        available.0 as u16,
        available.1 as u16,
    );
    let width = u32::from(width).max(minimum.0).min(available.0);
    let height = u32::from(height).max(minimum.1).min(available.1);
    let x = area.x + 1 + (available.0 - width) / 2;
    let y = area.y + 1 + (available.1 - height) / 2;
    if tmux(&["display-message", "-p", "-t", pane, &witness_format])? != before
        || workspace_process_start(pid)? != start
        || tmux(&["display-message", "-p", "-t", head, context_format])? != context_snapshot
        || tmux(&["display-message", "-p", "-t", canvas_pane, canvas_format])? != canvas_snapshot
    {
        return Err("worker or desktop work area changed before placement".into());
    }
    // All values embedded below have numeric IDs/coordinates or validated
    // owner/PTY grammar. Session names are checked above, never format source.
    let eq = |format: &str, value: &str| format!("#{{==:{format},{value}}}");
    let pane_guard =
        |id: &str, predicate: &str| format!("#{{P:#{{?#{{==:#{{pane_id}},{id}}},{predicate},}}}}");
    let safe_context =
        "#{session_id}|#{window_id}|#{@mios-desktop-enabled}|#{@mios-desktop-workarea-pane}";
    let head_guard = pane_guard(head, &eq(safe_context, &context[1..].join("|")));
    let canvas_guard = pane_guard(canvas_pane, &eq(canvas_format, &canvas_snapshot));
    let guard = format!(
        "#{{&&:{},#{{&&:{},#{{&&:{head_guard},{canvas_guard}}}}}}}",
        eq(&witness_format, &before),
        eq("#{@mios-mcp-placement-receipt}", "")
    );
    let receipt = json!({"schema":1,"pane":pane,"pid":pid,"start":start,"tty":fields[4],"owner":owner,"upstream_slot":slot,"placement_cell":placement_cell,"window":context[2],"session":context[1]});
    let receipt_text = receipt.to_string();
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let apply = format!(
        "float-pane -d -t {pane} -x {width} -y {height} -X {x} -Y {y} ; set-option -p -t {pane} {RECEIPT} {} ; display-message -p mios-worker-placement-applied",
        quote(&receipt_text)
    );
    if tmux(&[
        "if-shell",
        "-F",
        "-t",
        pane,
        &guard,
        &apply,
        "display-message -p mios-worker-placement-refused",
    ])? != "mios-worker-placement-applied"
    {
        return Err("worker or desktop work area changed at placement".into());
    }
    if tmux(&["display-message", "-p", "-t", pane, &witness_format])? != before
        || workspace_process_start(pid)? != start
        || tmux(&["display-message", "-p", "-t", head, context_format])? != context_snapshot
        || tmux(&["display-message", "-p", "-t", canvas_pane, canvas_format])? != canvas_snapshot
    {
        return Err("worker or desktop work area changed during placement".into());
    }
    let actual = tmux(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}",
    ])?;
    if actual != format!("{x}|{y}|{width}|{height}")
        || tmux(&["show-options", "-pqv", "-t", pane, RECEIPT])? != receipt_text
    {
        return Err("worker placement was not applied".into());
    }
    Ok(
        json!({"managed":true,"placed":true,"pane":pane,"placement_cell":placement_cell,"x":x,"y":y,"width":width,"height":height}),
    )
}

fn workspace(request: &Value) -> Result<Value, String> {
    let config = &request["workspace"];
    if config["enabled"] != true {
        return Err("native AI workspaces are disabled in SSOT".into());
    }
    let count = workspace_number(config, "worker_panes", 1, 8)?;
    // Validate every layout policy before creating any terminal process.
    workspace_compact(config, 180, 48)?;
    let sample: Vec<String> = (1..=count.min(4)).map(|i| format!("%{i}")).collect();
    workspace_layout(config, 180, 48, "%0", &sample, Some("%99"), Some("%98"))?;
    workspace_layout(config, 80, 48, "%0", &sample, Some("%99"), None)?;
    workspace_worker_capacity(config, 180, 48, &sample, false)?;
    let socket = string(request, "socket")?;
    let path = Path::new(socket);
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let human_socket = request["human_socket"].as_str().unwrap_or("");
    let is_tmux_env = std::env::var("TMUX")
        .ok()
        .and_then(|t| t.split(',').next().map(|s| s.to_string()))
        .as_deref()
        == Some(socket);
    let is_valid_name = file_name == human_socket
        || file_name == "default"
        || file_name.starts_with("tmux-")
        || file_name.starts_with("mios-")
        || is_tmux_env;

    if !path.is_absolute()
        || path.canonicalize().ok().as_deref() != Some(path)
        || path.as_os_str().len() >= 104
        || !owned_path(path)
        || !owned_path(path.parent().ok_or("missing socket parent")?)
        || !is_valid_name
    {
        return Err("unsafe native workspace socket".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        if !fs::symlink_metadata(path)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_socket()
        {
            return Err("workspace path is not a socket".into());
        }
        if fs::symlink_metadata(path.parent().unwrap())
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o077
            != 0
        {
            return Err("workspace socket parent is not private".into());
        }
    }
    let tmux = |args: &[&str]| workspace_tmux(socket, args);
    let action = string(request, "action")?;
    if action == "desktop-place" {
        return workspace_desktop_place(request, &tmux);
    }
    let mut head = request["head"].as_str().unwrap_or("").to_string();
    if action == "ensure" {
        if std::env::var("TMUX_PANE").ok().as_deref() != Some(head.as_str()) {
            return Err("workspace startup requires its witnessed human pane".into());
        }
        let window = tmux(&["display-message", "-p", "-t", &head, "#{window_id}"])?;
        let _startup = workspace_lock(
            path,
            &format!("mios-workspace-ensure-{}.lock", digest(&window)),
        )?;
        let managed = tmux(&[
            "display-message",
            "-p",
            "-t",
            &window,
            "#{@mios-workspace-head}",
        ])?;
        if !managed.is_empty() {
            let mut resize = request.clone();
            resize["action"] = json!("resize");
            resize["head"] = json!(managed);
            return workspace(&resize);
        }
        if !tmux(&["display-message", "-p", "-t", &head, "#{@mios-mcp-owner}"])?.is_empty() {
            return Ok(json!({"managed":false,"layout":"automation"}));
        }
        // Bare Tmux-OS sessions (and the float shells MiOS-Tmux keeps per session) never become workspaces.
        if tmux(&["display-message", "-p", "-t", &head, "#{@mios-bare}"])? == "1" {
            return Ok(json!({"managed":false,"layout":"bare"}));
        }
        let rows = tmux(&[
            "list-panes",
            "-t",
            &window,
            "-F",
            "#{pane_id}|#{pane_floating_flag}|#{@mios-mcp-owner}",
        ])?;
        let mut workers = Vec::new();
        let mut owner = String::new();
        for row in rows.lines() {
            let mut fields = row.splitn(3, '|');
            let (Some(pane), Some(floating), Some(candidate)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err("invalid startup pane record".into());
            };
            // Only tiled panes count: a floating pane is the operator's overlay, not a workspace member.
            if pane == head || floating == "1" {
                continue;
            }
            if candidate.is_empty() || (!owner.is_empty() && owner != candidate) {
                return Ok(json!({"managed":false,"layout":"operator_modified"}));
            }
            owner = candidate.to_string();
            workers.push(json!({"pane":pane}));
        }
        if owner.is_empty() {
            owner = format!("mios-workspace-{}", head.trim_start_matches('%'));
        }
        let mut created: Vec<String> = Vec::new();
        let setup = (|| -> Result<Value, String> {
            for command in [
                string(request, "observer_command")?,
                string(config, "resource_command")?,
            ] {
                let pane = tmux(&[
                    "split-window",
                    "-d",
                    "-P",
                    "-F",
                    "#{pane_id}",
                    "-t",
                    &head,
                    command,
                ])?;
                created.push(pane.clone());
                tmux(&["set-option", "-p", "-t", &pane, "@mios-mcp-owner", &owner])?;
                select_layout_tiled_only(&tmux, &window, "tiled")?;
            }
            let mut adopt = request.clone();
            adopt["action"] = json!("adopt");
            adopt["owner"] = json!(owner);
            adopt["observer"] = json!(created[0]);
            adopt["resource"] = json!(created[1]);
            adopt["workers"] = json!(workers);
            workspace(&adopt)
        })();
        if setup.is_err() {
            for pane in created {
                let _ = tmux(&["kill-pane", "-t", &pane]);
            }
        }
        return setup;
    }
    if action == "adopt" {
        // Adoption is explicit and witnessed; it never claims a peer/human pane.
        if std::env::var("TMUX_PANE").ok().as_deref() != Some(head.as_str()) {
            return Err("workspace adoption requires its original human head".into());
        }
        let observer = string(request, "observer")?;
        let resource = string(request, "resource")?;
        let owner = string(request, "owner")?;
        let workers = request["workers"]
            .as_array()
            .ok_or("missing adoption workers")?;
        let window = tmux(&["display-message", "-p", "-t", &head, "#{window_id}"])?;
        if tmux(&["display-message", "-p", "-t", &head, "#{session_name}"])?
            != string(request, "session")?
        {
            return Err("workspace adoption session changed".into());
        }
        let existing = tmux(&[
            "display-message",
            "-p",
            "-t",
            &window,
            "#{@mios-workspace-head}",
        ])?;
        if !existing.is_empty() && existing != head {
            return Err("window belongs to another workspace".into());
        }
        let mut expected = vec![head.clone(), observer.to_string(), resource.to_string()];
        for worker in workers {
            expected.push(string(worker, "pane")?.to_string());
        }
        let original_len = expected.len();
        expected.sort();
        expected.dedup();
        let mut present: Vec<String> = tmux(&["list-panes", "-t", &window, "-F", "#{pane_id}"])?
            .lines()
            .map(str::to_string)
            .collect();
        present.sort();
        if expected.len() != original_len || present != expected {
            return Err("workspace adoption contains unowned or duplicate panes".into());
        }
        for pane in expected.iter().filter(|p| **p != head) {
            if tmux(&["display-message", "-p", "-t", pane, "#{@mios-mcp-owner}"])? != owner {
                return Err("workspace adoption ownership changed".into());
            }
        }
        tmux(&[
            "set-option",
            "-w",
            "-t",
            &window,
            "@mios-workspace-head",
            &head,
        ])?;
        tmux(&[
            "set-option",
            "-w",
            "-t",
            &window,
            "@mios-workspace-view",
            "auto",
        ])?;
        tmux(&["set-option", "-w", "-t", &window, "window-size", "latest"])?;
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &head,
            "@mios-workspace-head",
            &head,
        ])?;
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &head,
            "@mios-workspace-window",
            &window,
        ])?;
        for (name, pane) in [("observer", observer), ("resource", resource)] {
            tmux(&[
                "set-option",
                "-w",
                "-t",
                &window,
                &format!("@mios-workspace-{name}"),
                pane,
            ])?;
            tmux(&[
                "set-option",
                "-p",
                "-t",
                pane,
                &format!("@mios-workspace-{name}-for"),
                &head,
            ])?;
        }
        tmux(&[
            "set-option",
            "-w",
            "-t",
            &window,
            "@mios-workspace-observer-command",
            string(request, "observer_command")?,
        ])?;
        for (index, worker) in workers.iter().enumerate() {
            let pane = string(worker, "pane")?;
            tmux(&[
                "set-option",
                "-p",
                "-t",
                pane,
                "@mios-workspace-worker",
                &head,
            ])?;
            tmux(&[
                "set-option",
                "-p",
                "-t",
                pane,
                "@mios-workspace-slot",
                &(index + 1).to_string(),
            ])?;
        }
        let witness = tmux(&[
            "display-message",
            "-p",
            "-t",
            &head,
            "#{socket_path},#{pid},#{session_id}",
        ])?;
        tmux(&[
            "set-hook",
            "-w",
            "-t",
            &window,
            "window-resized[100]",
            &workspace_resize_hook(&witness, &head, socket)?,
        ])?;
        let mut resize = request.clone();
        resize["action"] = json!("resize");
        return workspace(&resize);
    }
    if action == "open" {
        let session = string(request, "session")?;
        let _opening = workspace_lock(
            path,
            &format!("mios-workspace-open-{}.lock", digest(session)),
        )?;
        // Re-enter the existing human workspace; opening a terminal must not
        // start another head or duplicate its worker reservations.
        let panes = tmux(&["list-panes", "-a", "-F",
            "#{pane_id}|#{session_name}|#{@mios-workspace-head}|#{@mios-workspace-window}|#{pane_dead}"]).unwrap_or_default();
        for row in panes
            .lines()
            .map(|line| line.split(['\t', '|']).collect::<Vec<_>>())
        {
            if row.len() == 5
                && row[0] == row[2]
                && row[3].starts_with('@')
                && row[4] == "0"
                && tmux(&["display-message", "-p", "-t", row[3], "#{session_name}"])
                    .is_ok_and(|name| name == session)
            {
                let mut resize = request.clone();
                resize["head"] = json!(row[0]);
                resize["action"] = json!("resize");
                let mut result = workspace(&resize)?;
                if result["managed"] == true {
                    // A selector host can be bare without making this explicit workspace bare.
                    tmux(&["set-option", "-w", "-t", row[3], "@mios-bare", "0"])?;
                    if let Some(requested_view) = request["view"].as_str() {
                        if matches!(requested_view, "compact" | "workers" | "all-workers") {
                            resize["action"] = json!("view");
                            resize["view"] = json!(requested_view);
                            result = workspace(&resize)?;
                        }
                    }
                    let active = result["active"].as_str().unwrap_or(row[0]);
                    let worker_count = result["workers"].as_array().map(|w| w.len()).unwrap_or(0);
                    tmux(&["select-window", "-t", row[3]])?;
                    tmux(&["select-pane", "-t", active])?;
                    return Ok(json!({"head":row[0],"worker_panes":worker_count,"reused":true}));
                }
            }
        }
        let target = format!("={session}:");
        let session_target = format!("={session}");
        let directory = request["directory"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        if !Path::new(&directory).is_absolute() || !Path::new(&directory).is_dir() {
            return Err("workspace directory must be an existing absolute path".into());
        }
        let escaped_directory = workspace_escape_format(&directory);
        let latch = string(request, "latch")?;
        identifier(latch)?;
        let command = format!(
            "tmux -S '{}' wait-for '{}'; exec {}",
            socket.replace('\'', "'\\''"),
            latch,
            string(request, "command")?
        );
        let session_exists = tmux(&["has-session", "-t", &session_target]).is_ok();
        head = if !session_exists {
            tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                session,
                "-n",
                string(config, "window_name")?,
                "-c",
                &escaped_directory,
                &command,
            ])?
        } else {
            tmux(&[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &target,
                "-n",
                string(config, "window_name")?,
                "-c",
                &escaped_directory,
                &command,
            ])?
        };
        let mut created_observer = None;
        let storage = format!("mios-workspace-{}", head.trim_start_matches('%'));
        let created = (|| -> Result<(), String> {
            tmux(&[
                "set-option",
                "-w",
                "-t",
                &head,
                "@mios-workspace-head",
                &head,
            ])?;
            let window = tmux(&["display-message", "-p", "-t", &head, "#{window_id}"])?;
            // Override only the managed window, never the selector session itself.
            tmux(&["set-option", "-w", "-t", &window, "@mios-bare", "0"])?;
            for (key, value) in [
                ("@mios-workspace-head", &head),
                ("@mios-workspace-window", &window),
            ] {
                tmux(&["set-option", "-p", "-t", &head, key, value])?;
            }
            if let Some(view) = request["view"].as_str() {
                let normalized = match view {
                    "auto" => "auto",
                    "compact" => "compact",
                    "workers" | "all-workers" => "workers",
                    _ => return Err("invalid workspace view".into()),
                };
                tmux(&[
                    "set-option",
                    "-w",
                    "-t",
                    &head,
                    "@mios-workspace-view",
                    normalized,
                ])?;
            }
            tmux(&["set-option", "-w", "-t", &head, "window-size", "latest"])?;
            // Park managed panes outside the operator's window/tab list. Pane
            // IDs and processes survive moves between this session and the view.
            let anchor = tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                &storage,
                "-n",
                string(config, "workers_window_name")?,
                "-c",
                &escaped_directory,
                "exec /usr/bin/sleep infinity",
            ])?;
            tmux(&[
                "set-option",
                "-t",
                &storage,
                "@mios-workspace-storage-for",
                &head,
            ])?;
            tmux(&[
                "set-option",
                "-w",
                "-t",
                &head,
                "@mios-workspace-anchor",
                &anchor,
            ])?;
            tmux(&[
                "set-option",
                "-p",
                "-t",
                &anchor,
                "@mios-workspace-anchor-for",
                &head,
            ])?;
            let observer = tmux(&[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &format!("={storage}:"),
                "-n",
                "MiOS AI Agents",
                "-c",
                &escaped_directory,
                string(request, "observer_command")?,
            ])?;
            created_observer = Some(observer.clone());
            tmux(&[
                "set-option",
                "-w",
                "-t",
                &head,
                "@mios-workspace-observer",
                &observer,
            ])?;
            tmux(&[
                "set-option",
                "-p",
                "-t",
                &observer,
                "@mios-workspace-observer-for",
                &head,
            ])?;
            tmux(&[
                "set-option",
                "-w",
                "-t",
                &head,
                "@mios-workspace-observer-command",
                string(request, "observer_command")?,
            ])?;
            // A resize hook runs in the server's environment, which may still
            // identify another pane. Bind it to the verified head and daemon.
            let witness = tmux(&[
                "display-message",
                "-p",
                "-t",
                &head,
                "#{socket_path},#{pid},#{session_id}",
            ])?;
            let hook = workspace_resize_hook(&witness, &head, socket)?;
            tmux(&["set-hook", "-w", "-t", &head, "window-resized[100]", &hook])?;
            Ok(())
        })();
        let mut resize = request.clone();
        resize["head"] = json!(head);
        resize["action"] = json!("resize");
        let ready = created
            .and_then(|()| workspace(&resize))
            .and_then(|receipt| tmux(&["wait-for", "-S", latch]).map(|_| receipt));
        let ready = match ready {
            Ok(receipt) => receipt,
            Err(error) => {
                if let Some(observer) = created_observer {
                    let _ = tmux(&["kill-pane", "-t", &observer]);
                }
                let _ = tmux(&["kill-window", "-t", &head]);
                let _ = tmux(&["kill-session", "-t", &storage]);
                return Err(error);
            }
        };
        tmux(&["select-window", "-t", &head])?;
        tmux(&["select-pane", "-t", &head])?;
        let workers = ready["workers"].as_array().map_or(0, Vec::len);
        return Ok(json!({"head":head,"worker_panes":workers}));
    }
    let mut window = match tmux(&[
        "display-message",
        "-p",
        "-t",
        &head,
        "#{@mios-workspace-window}",
    ]) {
        Ok(w) => w,
        Err(_) => return Ok(json!({"managed": false})),
    };
    if window.is_empty() {
        window = match tmux(&["display-message", "-p", "-t", &head, "#{window_id}"]) {
            Ok(w) => w,
            Err(_) => return Ok(json!({"managed": false})),
        };
    }
    let context = match tmux(&[
        "display-message",
        "-p",
        "-t",
        &window,
        "#{session_name}|#{window_id}|#{@mios-workspace-head}|#{window_width}|#{window_height}|#{@mios-workspace-observer}|#{window_zoomed_flag}",
    ]) {
        Ok(c) => c,
        Err(_) => return Ok(json!({"managed": false})),
    };
    let fields: Vec<&str> = context.split(['\t', '|']).collect();
    if fields.len() != 7 || fields[0] != string(request, "session")? || fields[2] != head {
        return Ok(json!({"managed":false}));
    }
    let window = fields[1];
    tmux(&[
        "set-option",
        "-p",
        "-t",
        &head,
        "@mios-workspace-head",
        &head,
    ])?;
    tmux(&[
        "set-option",
        "-p",
        "-t",
        &head,
        "@mios-workspace-window",
        window,
    ])?;
    let _layout = workspace_lock(
        path,
        &format!("mios-workspace-{}.lock", head.trim_start_matches('%')),
    )?;
    let rows = tmux(&[
        "list-panes",
        "-a",
        "-F",
        "#{pane_id}|#{@mios-workspace-worker}|#{@mios-workspace-slot}|#{@mios-workspace-reserved}|#{pane_pid}|#{pane_current_command}|#{@mios-mcp-owner}",
    ])?;
    // One native interactive launch. The durable Python admission ledger is
    // written before this operation; any error after split is indeterminate.
    // Keep these panes outside connection-owned helper retirement.
    if matches!(action, "launch-context" | "launch-worker") {
        let meta = tmux(&["display-message", "-p", "-t", &head,
            "#{pid}|#{window_id}|#{pane_id}|#{pane_pid}|#{@mios-workspace-head}|#{@mios-agent-role}|#{pane_dead}"])?;
        let witness: Vec<_> = meta.split('|').collect();
        if witness.len() != 7
            || witness[2] != head
            || witness[4] != head
            || witness[5] != "head"
            || witness[6] != "0"
        {
            return Ok(json!({"managed":false,"blocker":"workspace_not_visible"}));
        }
        let server_pid: u32 = witness[0].parse().map_err(|_| "invalid server PID")?;
        let head_pid: u32 = witness[3].parse().map_err(|_| "invalid head PID")?;
        let generation = digest(&format!(
            "{socket}|{window}|{head}|{server_pid}|{}|{head_pid}|{}",
            workspace_process_start(server_pid)?,
            workspace_process_start(head_pid)?
        ));
        let visible = witness[1] == window && fields[6] != "1";
        if action == "launch-context" {
            return Ok(json!({"managed":true,"head":head,"window":window,
                "session":fields[0],"generation":generation,"visible":visible}));
        }
        if request["generation"].as_str() != Some(generation.as_str()) {
            return Ok(json!({"managed":false,"blocker":"stale_generation"}));
        }
        if !visible {
            return Ok(json!({"managed":false,"blocker":"workspace_not_visible"}));
        }
        let max_slots = request["max_slots"]
            .as_u64()
            .filter(|n| (1..=64).contains(n))
            .ok_or("invalid launch slot budget")?;
        let occupied: std::collections::BTreeSet<u64> = rows
            .lines()
            .filter_map(|line| {
                let row: Vec<_> = line.split(['\t', '|']).collect();
                if row.len() == 7 && row[1] == head {
                    row[2].parse().ok()
                } else {
                    None
                }
            })
            .collect();
        let Some(slot) = (1..=max_slots).find(|n| !occupied.contains(n)) else {
            return Ok(json!({"managed":false,"blocker":"workspace_capacity"}));
        };
        let observer = fields[5];
        if !launch_observer(socket, witness[0], fields[0], window, &head, observer) {
            return Ok(json!({"managed":false,"blocker":"workspace_not_visible"}));
        }
        let launch_id = string(request, "launch_id")?;
        if launch_id.len() != 64
            || !launch_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("invalid launch identity".into());
        }
        let ledger = string(request, "ledger")?;
        let directory = string(request, "directory")?;
        let python = string(request, "adapter_python")?;
        let adapter = string(request, "adapter")?;
        for value in [ledger, directory, python, adapter] {
            if !Path::new(value).is_absolute() || value.contains('\n') || value.contains('\0') {
                return Err("invalid native launch path".into());
            }
        }
        let ledger_path = Path::new(ledger);
        if !owned_path(ledger_path)
            || !ledger_path.is_dir()
            || ledger_path.canonicalize().ok().as_deref() != Some(ledger_path)
            || !Path::new(directory).is_dir()
        {
            return Err("unverified worker launch directory".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::symlink_metadata(ledger_path)
                .map_err(|e| e.to_string())?
                .permissions()
                .mode()
                & 0o077
                != 0
            {
                return Err("worker ledger is not private".into());
            }
        }
        // tmux executes multiple shell-command arguments directly, without
        // sh -c. Only the fixed bootstrap executable and opaque receipt ID
        // enter argv; task text and credentials are not tmux command strings.
        let cwd = workspace_escape_format(directory);
        let pane = tmux(&[
            "split-window",
            "-d",
            "-v",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            observer,
            "-c",
            &cwd,
            python,
            adapter,
            "--worker-bootstrap",
            launch_id,
            ledger,
        ])?;
        if !pane.starts_with('%') || !pane[1..].chars().all(|c| c.is_ascii_digit()) {
            return Err("worker pane receipt is unverified".into());
        }
        let slot_text = slot.to_string();
        for (key, value) in [
            ("@mios-workspace-worker", head.as_str()),
            ("@mios-workspace-slot", slot_text.as_str()),
            ("@mios-workspace-dynamic", "1"),
            ("@mios-mcp-owner", launch_id),
            ("@mios-agent-role", "worker"),
            ("@mios-worker-launch-id", launch_id),
        ] {
            tmux(&["set-option", "-p", "-t", &pane, key, value])?;
        }
        // The child waits for these witnesses, then invokes the existing native
        // resize pass. Returning now does not wait for provider/model work.
        return Ok(json!({"managed":true,"pane":pane,"generation":generation,"slot":slot}));
    }
    if action == "claim" || action == "release" {
        let slot = request["slot"]
            .as_u64()
            .filter(|n| (1..=count as u64).contains(n));
        let Some(slot) = slot else {
            return Ok(json!({"managed":false}));
        };
        let row = rows
            .lines()
            .map(|s| s.split(['\t', '|']).collect::<Vec<_>>())
            .find(|r| r.len() == 7 && r[1] == head && r[2] == slot.to_string());
        let Some(row) = row else {
            return Ok(json!({"managed":false}));
        };
        let pane = row[0];
        let owner = string(request, "owner")?;
        identifier(owner)?;
        if action == "claim" {
            if !row[6].is_empty() {
                return Ok(json!({"managed":false}));
            }
            if row[3].is_empty() || row[3] != row[4] || row[5] != "sleep" {
                return Err("workspace reservation witness changed".into());
            }
            tmux(&["set-option", "-p", "-t", pane, "@mios-mcp-owner", owner])?;
            tmux(&[
                "respawn-pane",
                "-k",
                "-t",
                pane,
                string(request, "command")?,
            ])?;
            tmux(&["set-option", "-pu", "-t", pane, "@mios-workspace-reserved"])?;
        } else {
            if row[6] != owner || request["pane"].as_str() != Some(pane) {
                return Err("workspace release ownership changed".into());
            }
            tmux(&[
                "respawn-pane",
                "-k",
                "-t",
                pane,
                "exec /usr/bin/sleep infinity",
            ])?;
            let pid = tmux(&["display-message", "-p", "-t", pane, "#{pane_pid}"])?;
            for key in ["@mios-mcp-owner", "@mcp_pane", "@mcp_owner", "@mcp_slot"] {
                tmux(&["set-option", "-pu", "-t", pane, key])?;
            }
            tmux(&[
                "set-option",
                "-p",
                "-t",
                pane,
                "@mios-workspace-reserved",
                &pid,
            ])?;
        }
        return Ok(json!({"managed":true,"pane":pane}));
    }
    if !matches!(action, "resize" | "focus" | "view") {
        return Err("unknown workspace action".into());
    }
    // Re-entering an existing workspace upgrades its hook as well as its
    // geometry, including installations whose overlay scripts are mode 0644.
    {
        let witness = tmux(&[
            "display-message",
            "-p",
            "-t",
            &head,
            "#{socket_path},#{pid},#{session_id}",
        ])?;
        tmux(&[
            "set-hook",
            "-w",
            "-t",
            window,
            "window-resized[100]",
            &workspace_resize_hook(&witness, &head, socket)?,
        ])?;
    }
    if fields[6] == "1" {
        return Ok(json!({"managed":true,"zoomed":true}));
    }
    // A window-level `window-size largest|smallest` overrides the global
    // `latest` and pins the window to the wrong client (desktop vs phone).
    // Re-assert `latest`, then re-read the size so this pass lays out for the
    // client the operator is actually using (resize, rotation, client switch).
    tmux(&["set-option", "-w", "-t", window, "window-size", "latest"])?;
    let size = tmux(&[
        "display-message",
        "-p",
        "-t",
        window,
        "#{window_width}|#{window_height}|#{status}",
    ])?;
    let mut parts = size.split(['\t', '|']);
    let sw = parts.next().filter(|v| !v.is_empty()).unwrap_or(fields[3]);
    let sh = parts.next().filter(|v| !v.is_empty()).unwrap_or(fields[4]);
    let w = sw.parse::<usize>().map_err(|e| e.to_string())?;
    let h = sh.parse::<usize>().map_err(|e| e.to_string())?;
    // The desktop thresholds are terminal sizes ([mcp.tmux.workspace]
    // desktop_min_rows), but the window is the terminal minus the status
    // line(s): a full-screen 160x40 terminal gives a 160x39 window and fell
    // back to the compact layout. Classify on the terminal rows.
    let terminal_h = h + workspace_status_rows(parts.next().unwrap_or(""));
    // The observer pane can exit or be closed by the operator. Every later step
    // joins/breaks it, so a dead id made each window-resized hook fail with
    // "can't find pane". Rebuild it in this head's storage session.
    let mut observer_id = fields[5].to_string();
    let mut observer_alive = !observer_id.is_empty()
        && tmux(&["display-message", "-p", "-t", &observer_id, "#{pane_id}"])
            .map(|p| p == observer_id)
            .unwrap_or(false);
    // MiOS: exactly one observer per head. A failed liveness probe (tmux busy,
    // timeout) used to create another "MiOS AI Agents" window on every
    // client-resized hook while the old ones kept running, so resizing forked
    // unbounded observer TUIs (each polling git/agents) and pegged the CPU.
    // Reuse a live pane already tagged for this head -- preferring the one shown
    // in the head window, then the recorded one -- and close the duplicates.
    {
        let head_s: &str = &head;
        let window_id =
            tmux(&["display-message", "-p", "-t", window, "#{window_id}"]).unwrap_or_default();
        let tagged = tmux(&[
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}|#{@mios-workspace-observer-for}|#{pane_dead}|#{window_id}",
        ])
        .unwrap_or_default();
        let mut live: Vec<(String, String)> = tagged
            .lines()
            .filter_map(|line| {
                let f: Vec<&str> = line.split(['\t', '|']).collect();
                (f.len() == 4 && f[1] == head_s && f[2] == "0")
                    .then(|| (f[0].to_string(), f[3].to_string()))
            })
            .collect();
        if !live.is_empty() {
            live.sort_by_key(|(pane, win)| {
                if !window_id.is_empty() && *win == window_id {
                    0
                } else if *pane == observer_id {
                    1
                } else {
                    2
                }
            });
            let keep = live[0].0.clone();
            for (extra, _) in live.iter().skip(1) {
                let _ = tmux(&["kill-pane", "-t", extra]);
            }
            if keep != observer_id || !observer_alive {
                tmux(&[
                    "set-option",
                    "-w",
                    "-t",
                    window,
                    "@mios-workspace-observer",
                    &keep,
                ])?;
            }
            observer_id = keep;
            observer_alive = true;
        }
    }
    if !observer_alive {
        let command = tmux(&[
            "display-message",
            "-p",
            "-t",
            window,
            "#{@mios-workspace-observer-command}",
        ])
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(|| {
            request
                .get("observer_command")
                .and_then(|v| v.as_str())
                .filter(|c| !c.is_empty())
                .map(str::to_string)
        });
        let Some(command) = command else {
            return Ok(json!({"managed":true,"layout":"observer_missing"}));
        };
        let storage = format!("mios-workspace-{}", head.trim_start_matches('%'));
        observer_id = if tmux(&["has-session", "-t", &format!("={storage}")]).is_ok() {
            tmux(&[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &format!("={storage}:"),
                "-n",
                "MiOS AI Agents",
                &command,
            ])?
        } else {
            let pane = tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                &storage,
                "-n",
                "MiOS AI Agents",
                &command,
            ])?;
            tmux(&[
                "set-option",
                "-t",
                &storage,
                "@mios-workspace-storage-for",
                &head,
            ])?;
            pane
        };
        tmux(&[
            "set-option",
            "-w",
            "-t",
            window,
            "@mios-workspace-observer",
            &observer_id,
        ])?;
        tmux(&[
            "set-option",
            "-w",
            "-t",
            window,
            "@mios-workspace-observer-command",
            &command,
        ])?;
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &observer_id,
            "@mios-workspace-observer-for",
            &head,
        ])?;
    }
    let observer = observer_id.as_str();
    let mut workers = Vec::new();
    let mut ordered = Vec::new();
    let mut idle_reservations = std::collections::HashSet::new();
    for row in rows
        .lines()
        .map(|s| s.split(['\t', '|']).collect::<Vec<_>>())
    {
        if row.len() != 7 {
            return Err("invalid workspace metadata".into());
        }
        if row[1] == head && row[0] != head {
            if !row[3].is_empty() && row[3] == row[4] && row[5] == "sleep" && row[6].is_empty() {
                idle_reservations.insert(row[0].to_string());
            }
            ordered.push((
                row[2].parse::<usize>().unwrap_or(usize::MAX),
                row[0].to_string(),
            ));
        }
    }
    ordered.sort();
    workers.extend(ordered.into_iter().map(|r| r.1));
    let mut view = tmux(&[
        "display-message",
        "-p",
        "-t",
        window,
        "#{@mios-workspace-view}",
    ])?;
    if action == "view" {
        view = match string(request, "view")? {
            "toggle" if view == "compact" => "auto",
            "toggle" | "compact" => "compact",
            "auto" => "auto",
            "workers" | "all-workers" => "workers",
            "toggle-workers" if view == "workers" => "auto",
            "toggle-workers" => "workers",
            _ => return Err("invalid workspace view".into()),
        }
        .to_string();
        tmux(&[
            "set-option",
            "-w",
            "-t",
            window,
            "@mios-workspace-view",
            &view,
        ])?;
    }
    let mut active = tmux(&[
        "display-message",
        "-p",
        "-t",
        window,
        "#{@mios-workspace-active}",
    ])?;
    let mut members = vec![head.clone()];
    members.extend(workers.iter().cloned());
    if !members.contains(&active) {
        active = head.clone();
    }
    if action == "focus" {
        let target = string(request, "target")?;
        active = if target == "next" {
            members[(members.iter().position(|p| p == &active).unwrap_or(0) + 1) % members.len()]
                .clone()
        } else if members.iter().any(|p| p == target) {
            target.to_string()
        } else {
            return Err("pane is not a member of this workspace".into());
        };
    }
    let mut resource = tmux(&[
        "display-message",
        "-p",
        "-t",
        window,
        "#{@mios-workspace-resource}",
    ])?;
    if !resource.is_empty() {
        let alive = tmux(&["display-message", "-p", "-t", &resource, "#{pane_id}"])
            .map(|p| p == resource)
            .unwrap_or(false);
        if alive {
            match tmux(&[
                "display-message",
                "-p",
                "-t",
                &resource,
                "#{@mios-workspace-resource-for}",
            ]) {
                Ok(owner) if owner == head => {}
                Ok(_) => return Err("workspace resource ownership changed".into()),
                Err(_) => resource.clear(),
            }
        } else {
            resource.clear();
        }
    }
    // Refuse to move panes the operator added to the managed window.
    let topology = tmux(&[
        "list-panes",
        "-t",
        window,
        "-F",
        "#{pane_id}|#{pane_floating_flag}",
    ])?;
    let floats = topology.lines().any(|line| line.ends_with("|1"));
    if floats {
        // tmux 3.8 v1 custom layouts preserve the independent floating tree.
        // Never apply that assumption to an unrecognized or older backend.
        let version = tmux(&["display-message", "-p", "-t", window, "#{version}"])?;
        if !version.starts_with("3.8") {
            return Ok(json!({"managed":true,"layout":"floating"}));
        }
    }
    if topology.lines().any(|line| {
        let (pane, floating) = line.split_once('|').unwrap_or((line, ""));
        floating != "1"
            && pane != observer
            && pane != resource
            && !members.iter().any(|m| m == pane)
    }) {
        return Ok(json!({"managed":true,"layout":"operator_modified"}));
    }
    let mut anchor = tmux(&[
        "display-message",
        "-p",
        "-t",
        window,
        "#{@mios-workspace-anchor}",
    ])?;
    // A recorded anchor pane can be killed (operator closed it, storage session
    // reaped). Joining onto a dead anchor fails every resize with
    // "can't find pane"; forget it so it is rebuilt below.
    if !anchor.is_empty()
        && tmux(&["display-message", "-p", "-t", &anchor, "#{pane_id}"])
            .map(|p| p != anchor)
            .unwrap_or(true)
    {
        anchor.clear();
    }
    let storage = format!("mios-workspace-{}", head.trim_start_matches('%'));
    let storage_exists = tmux(&["has-session", "-t", &format!("={storage}")]).is_ok();
    if storage_exists {
        if tmux(&[
            "display-message",
            "-p",
            "-t",
            &storage,
            "#{@mios-workspace-storage-for}",
        ])? != head
        {
            return Err("workspace storage ownership changed".into());
        }
    } else if !anchor.is_empty() {
        // Upgrade an older workspace without reclaiming an operator pane.
        let stored = tmux(&[
            "list-panes",
            "-t",
            &anchor,
            "-F",
            "#{pane_id}|#{@mios-workspace-worker}|#{@mios-workspace-anchor-for}",
        ])?;
        if stored.lines().any(|line| {
            let row: Vec<&str> = line.split(['\t', '|']).collect();
            row.len() != 3 || (row[1] != head && row[2] != head)
        }) {
            return Err("workspace storage contains an operator pane".into());
        }
        let temporary = tmux(&[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            &storage,
            "exec /usr/bin/sleep infinity",
        ])?;
        tmux(&[
            "set-option",
            "-t",
            &storage,
            "@mios-workspace-storage-for",
            &head,
        ])?;
        let parked = tmux(&["display-message", "-p", "-t", &anchor, "#{window_id}"])?;
        tmux(&[
            "move-window",
            "-d",
            "-s",
            &parked,
            "-t",
            &format!("={storage}:"),
        ])?;
        tmux(&["kill-pane", "-t", &temporary])?;
    }
    let head_directory = tmux(&["display-message", "-p", "-t", &head, "#{pane_current_path}"])
        .ok()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty() && Path::new(d).is_dir());
    let escaped_head_directory = head_directory.as_deref().map(workspace_escape_format);
    let storage_target = format!("={storage}:");
    if anchor.is_empty() {
        anchor = if storage_exists {
            let mut cmd = vec![
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &storage_target,
                "-n",
                string(config, "workers_window_name")?,
            ];
            if let Some(dir) = escaped_head_directory.as_deref() {
                cmd.extend(["-c", dir]);
            }
            cmd.push("exec /usr/bin/sleep infinity");
            tmux(&cmd)?
        } else {
            let mut cmd = vec![
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                &storage,
                "-n",
                string(config, "workers_window_name")?,
            ];
            if let Some(dir) = escaped_head_directory.as_deref() {
                cmd.extend(["-c", dir]);
            }
            cmd.push("exec /usr/bin/sleep infinity");
            tmux(&cmd)?
        };
        tmux(&[
            "set-option",
            "-t",
            &storage,
            "@mios-workspace-storage-for",
            &head,
        ])?;
        tmux(&[
            "set-option",
            "-w",
            "-t",
            window,
            "@mios-workspace-anchor",
            &anchor,
        ])?;
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &anchor,
            "@mios-workspace-anchor-for",
            &head,
        ])?;
    }
    // Keep one stable attach target before any CLI starts a worker. The
    // reservation is an idle process, not an online agent or completed task.
    if config["empty_spawn_cell"] == true && !ordered_slot_exists(&rows, &head, 1) {
        let mut spawn_cmd = vec![
            "new-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &storage_target,
            "-n",
            "MiOS Agent Slot",
        ];
        if let Some(dir) = escaped_head_directory.as_deref() {
            spawn_cmd.extend(["-c", dir]);
        }
        spawn_cmd.push("exec /usr/bin/sleep infinity");
        let pane = tmux(&spawn_cmd)?;
        let witness = tmux(&[
            "display-message",
            "-p",
            "-t",
            &pane,
            "#{pane_pid}|#{pane_tty}",
        ])?;
        let (pid, _) = witness
            .split_once('|')
            .ok_or("invalid worker reservation witness")?;
        if pid.parse::<u32>().is_err() {
            return Err("invalid worker reservation process".into());
        }
        for (key, value) in [
            ("@mios-workspace-worker", head.as_str()),
            ("@mios-workspace-slot", "1"),
            ("@mios-workspace-reserved", pid),
        ] {
            tmux(&["set-option", "-p", "-t", &pane, key, value])?;
        }
        let label = config["empty_spawn_cell_label"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 80 && !s.chars().any(char::is_control))
            .unwrap_or("Agents");
        tmux(&["select-pane", "-t", &pane, "-T", label])?;
        idle_reservations.insert(pane.clone());
        workers.insert(0, pane.clone());
        members.push(pane);
    }
    // Do not allocate visible cells to idle reservations beside actual
    // workers. Keep their original identity in storage for the next claim.
    let real_worker_exists = workers.iter().any(|pane| !idle_reservations.contains(pane));
    let display_workers: Vec<String> = workers
        .iter()
        .filter(|pane| !real_worker_exists || !idle_reservations.contains(*pane))
        .cloned()
        .collect();
    if real_worker_exists && idle_reservations.contains(&active) {
        active = head.clone();
    }
    let forced_compact = view == "compact"
        || (view != "workers"
            && config["remote_compact"] == true
            && workspace_remote_viewer(socket, fields[0], w)?);
    let tight = workspace_compact(config, w, terminal_h)?
        || workspace_left_width(config, w)?
            < workspace_number(config, "resource_min_columns", 20, 200)?
        || h < workspace_number(config, "minimum_head_rows", 3, 40)?
            + workspace_number(config, "resource_min_rows", 3, 40)?
            + 1;
    // A client can fit the head and the full worker grid even when there
    // isn't room for metrics and the monitor. Keep the requested view auto
    // so the next larger client restores all four regions automatically.
    let auto_grid = matches!(view.as_str(), "" | "auto")
        && tight
        && !forced_compact
        && real_worker_exists
        && workspace_auto_grid_fits(config, w, h, display_workers.len())?;
    let expanded_workers = auto_grid || (view == "workers" && !display_workers.is_empty());
    let compact = !expanded_workers && (forced_compact || tight);
    let borders = workspace_borders(config, compact)?;
    let portrait =
        compact && w * 100 < h * workspace_number(config, "portrait_ratio_percent", 50, 400)?;
    let (grid_cols, grid_rows, capacity, expanded_include_head, expanded_head_w) =
        if expanded_workers {
            workspace_expanded_plan(config, w, h, display_workers.len())?
        } else {
            (
                0,
                0,
                workspace_worker_capacity(config, w, h, &display_workers, compact)?,
                true,
                0,
            )
        };
    let shown_workers = workspace_visible_workers(&display_workers, capacity, &active);
    let visible_workers = shown_workers.len();
    if expanded_workers && !expanded_include_head && !shown_workers.contains(&active) {
        active = shown_workers
            .first()
            .ok_or("expanded workspace has no worker")?
            .clone();
    } else if !compact && active != head && !shown_workers.contains(&active) {
        active = head.clone();
    }
    let is_visible = |pane: &String| {
        if expanded_workers {
            (pane == &head && expanded_include_head) || shown_workers.contains(pane)
        } else if compact {
            pane == &active
        } else {
            pane == &head || shown_workers.contains(pane)
        }
    };
    let join_front = |pane: &String| -> Result<(), String> {
        // Land in the largest usable tiled rectangle before applying the
        // canonical layout. Repeatedly splitting the head can exhaust that
        // pane while other panes still have ample room.
        let panes = tmux(&[
            "list-panes",
            "-t",
            window,
            "-F",
            "#{pane_id}|#{pane_floating_flag}|#{pane_width}|#{pane_height}",
        ])?;
        let (target, split_axis, _) = panes
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('|');
                let id = fields.next()?;
                if fields.next()? == "1" {
                    return None;
                }
                let width: usize = fields.next()?.parse().ok()?;
                let height: usize = fields.next()?.parse().ok()?;
                if width >= height.saturating_mul(2) && width >= 7 {
                    Some((id, "-h", width.saturating_mul(height)))
                } else if height >= 7 {
                    Some((id, "-v", width.saturating_mul(height)))
                } else if width >= 7 {
                    Some((id, "-h", width.saturating_mul(height)))
                } else {
                    None
                }
            })
            .max_by_key(|(_, _, area)| *area)
            .ok_or("workspace no longer has a splittable tiled target")?;
        tmux(&["join-pane", "-d", split_axis, "-s", pane, "-t", target])?;
        select_layout_tiled_only(&tmux, window, "tiled")?;
        Ok(())
    };
    // Keep at least one destination pane before parking others.
    let mut kept = false;
    for pane in members.iter().filter(|p| is_visible(p)) {
        if tmux(&["display-message", "-p", "-t", pane, "#{window_id}"])? == window {
            kept = true;
            break;
        }
    }
    if !kept {
        if let Some(first) = members.iter().find(|p| is_visible(p)) {
            join_front(first)?;
        }
    }
    // Step 2: park observer (in expanded workers view) and resource (in compact
    // or expanded workers view) into storage BEFORE joining parked workers,
    // avoiding transient pane overcrowding inside `window`.
    let obs_loc = tmux(&["display-message", "-p", "-t", observer, "#{window_id}"])?;
    if expanded_workers && obs_loc == window {
        tmux(&[
            "break-pane",
            "-d",
            "-s",
            observer,
            "-t",
            &format!("={storage}:"),
            "-n",
            "MiOS AI Agents",
        ])?;
    }
    if !resource.is_empty() {
        let location = tmux(&["display-message", "-p", "-t", &resource, "#{window_id}"])?;
        if (compact || expanded_workers) && location == window {
            tmux(&[
                "break-pane",
                "-d",
                "-s",
                &resource,
                "-t",
                &format!("={storage}:"),
                "-n",
                "MiOS Processes",
            ])?;
        }
    }
    // Move outgoing panes first: at capacity there may be no legal
    // temporary split for the incoming page. Park each pane in its own
    // storage window so overflow is not bounded by the anchor's cell count.
    for pane in members.iter().filter(|pane| !is_visible(pane)) {
        let current_session = tmux(&["display-message", "-p", "-t", pane, "#{session_name}"])?;
        if current_session != storage {
            tmux(&[
                "break-pane",
                "-d",
                "-s",
                pane,
                "-t",
                &format!("={storage}:"),
                "-n",
                "MiOS Workspace Pane",
            ])?;
        }
    }
    for pane in members.iter().filter(|pane| is_visible(pane)) {
        if tmux(&["display-message", "-p", "-t", pane, "#{window_id}"])? != window {
            join_front(pane)?;
            select_layout_tiled_only(&tmux, window, "tiled")?;
        }
    }
    if !compact && !expanded_workers && resource.is_empty() {
        let storage_target = format!("={storage}:");
        let res_cmd = string(config, "resource_command")?;
        let mut res_args = vec![
            "new-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &storage_target,
            "-n",
            "MiOS Processes",
        ];
        let escaped_dir;
        if let Some(dir) = request["directory"]
            .as_str()
            .filter(|d| Path::new(d).is_absolute() && Path::new(d).is_dir())
        {
            escaped_dir = workspace_escape_format(dir);
            res_args.extend(["-c", &escaped_dir]);
        }
        res_args.push(res_cmd);
        resource = tmux(&res_args)?;
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &resource,
            "@mios-workspace-resource-for",
            &head,
        ])?;
        tmux(&[
            "set-option",
            "-w",
            "-t",
            window,
            "@mios-workspace-resource",
            &resource,
        ])?;
    }
    // Step 5: restore observer and resource into `window` when leaving expanded
    // workers view (or compact view).
    if !expanded_workers {
        let obs_loc = tmux(&["display-message", "-p", "-t", observer, "#{window_id}"])?;
        if obs_loc != window {
            tmux(&[
                "join-pane",
                "-d",
                "-s",
                observer,
                "-t",
                if compact { &active } else { &head },
            ])?;
            select_layout_tiled_only(&tmux, window, "tiled")?;
        }
    }
    if !compact && !expanded_workers && !resource.is_empty() {
        let location = tmux(&["display-message", "-p", "-t", &resource, "#{window_id}"])?;
        if location != window {
            tmux(&["join-pane", "-d", "-s", &resource, "-t", &head])?;
            select_layout_tiled_only(&tmux, window, "tiled")?;
        }
    }
    let layout = if expanded_workers {
        workspace_expanded_layout(
            w,
            h,
            &head,
            shown_workers,
            grid_cols,
            grid_rows,
            expanded_include_head,
            expanded_head_w,
        )?
    } else {
        workspace_layout(
            config,
            w,
            h,
            if compact { &active } else { &head },
            shown_workers,
            Some(observer),
            if compact { None } else { Some(&resource) },
        )?
    };
    for (key, value) in borders {
        tmux(&["set-option", "-w", "-t", window, key, &value])?;
    }
    tmux(&["select-layout", "-t", window, &layout])?;
    // Older tmux releases ignore pane IDs in a saved layout and assign cells
    // in index order. Reconcile by pane ID without restarting any process.
    let positioned = tmux(&[
        "list-panes",
        "-t",
        window,
        "-F",
        "#{pane_id}|#{pane_top}|#{pane_left}|#{pane_floating_flag}",
    ])?;
    let mut cells: Vec<(usize, usize, String)> = positioned
        .lines()
        .filter(|line| !line.ends_with("|1"))
        .map(|line| {
            let row: Vec<&str> = line.split(['\t', '|']).collect();
            Ok((
                row[1].parse::<usize>().map_err(|e| e.to_string())?,
                row[2].parse::<usize>().map_err(|e| e.to_string())?,
                row[0].to_string(),
            ))
        })
        .collect::<Result<_, String>>()?;
    cells.sort();
    let desired = workspace_layout_order(&layout);
    if cells.len() != desired.len() {
        return Err("tiled workspace membership changed during layout".into());
    }
    for (i, pane) in desired.iter().enumerate() {
        if cells[i].2 != *pane {
            let j = cells
                .iter()
                .position(|row| row.2 == *pane)
                .ok_or("workspace pane vanished during layout")?;
            tmux(&["swap-pane", "-d", "-s", pane, "-t", &cells[i].2])?;
            let displaced = cells[i].2.clone();
            cells[i].2 = pane.clone();
            cells[j].2 = displaced;
        }
    }
    let layout_name = if expanded_workers {
        if visible_workers == display_workers.len() {
            "workers_expanded"
        } else {
            "workers_scroll"
        }
    } else if portrait {
        "portrait"
    } else if compact {
        "compact"
    } else {
        "desktop"
    };
    tmux(&[
        "set-option",
        "-w",
        "-t",
        window,
        "@mios-workspace-layout",
        layout_name,
    ])?;
    tmux(&[
        "set-option",
        "-w",
        "-t",
        window,
        "@mios-workspace-active",
        &active,
    ])?;
    tmux(&[
        "set-option",
        "-w",
        "-t",
        window,
        "@mios-workspace-viewport",
        &format!("{w}x{h}"),
    ])?;
    if action == "focus" {
        tmux(&["select-window", "-t", window])?;
        tmux(&["select-pane", "-t", &active])?;
    }
    let reported_total = workers
        .iter()
        .filter(|pane| !idle_reservations.contains(*pane))
        .count();
    let reported_visible = shown_workers
        .iter()
        .filter(|pane| !idle_reservations.contains(*pane))
        .count();
    let parked_workers = reported_total.saturating_sub(reported_visible);
    let effective_view = if view.is_empty() {
        "auto"
    } else {
        view.as_str()
    };
    Ok(json!({
        "managed": true,
        "layout": layout_name,
        "view": effective_view,
        "head": head,
        "active": active,
        "workers": workers,
         "visible_workers": reported_visible,
        "parked_workers": parked_workers,
        "all_workers_visible": reported_total > 0 && reported_visible == reported_total,
        "include_head": expanded_include_head,
        "grid": if expanded_workers { json!({"cols": grid_cols, "rows": grid_rows}) } else { Value::Null },
        "observer": observer,
        "resource": resource,
    }))
}

// Read the actual PTY dimensions while waiting for a complete input line. A
// portrait resize must redraw the chooser without starting or stopping a CLI.
#[cfg(target_os = "linux")]
fn workspace_terminal(tty: &fs::File) -> std::io::Result<(usize, usize, bool)> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct Winsize {
        rows: u16,
        cols: u16,
        x: u16,
        y: u16,
    }
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    unsafe extern "C" {
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        fn poll(fds: *mut PollFd, count: std::ffi::c_ulong, timeout: i32) -> i32;
    }
    let mut size = Winsize {
        rows: 0,
        cols: 0,
        x: 0,
        y: 0,
    };
    // Linux TIOCGWINSZ; the storage lives for the complete ioctl call.
    if unsafe { ioctl(tty.as_raw_fd(), 0x5413, &mut size) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut fd = PollFd {
        fd: tty.as_raw_fd(),
        events: 1,
        revents: 0,
    };
    let ready = unsafe { poll(&mut fd, 1, 250) };
    if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
        return Err(std::io::Error::last_os_error());
    }
    Ok((
        usize::from(size.cols).max(1),
        usize::from(size.rows).max(1),
        ready > 0,
    ))
}
#[cfg(not(target_os = "linux"))]
fn workspace_terminal(_: &fs::File) -> std::io::Result<(usize, usize, bool)> {
    Err(std::io::Error::other(
        "native workspace chooser requires a Linux PTY",
    ))
}

fn wrap_display(text: &str, width: usize) -> Vec<String> {
    let limit = width.saturating_sub(1).max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > limit {
            lines.push(std::mem::take(&mut line));
        }
        for ch in word.chars() {
            if line.chars().count() == limit {
                lines.push(std::mem::take(&mut line));
            }
            line.push(ch);
        }
        if line.chars().count() < limit {
            line.push(' ');
        }
    }
    if !line.trim().is_empty() {
        lines.push(line.trim_end().into());
    }
    lines
        .into_iter()
        .map(|s| s.trim_end().to_string())
        .collect()
}

fn workspace_menu_screen(
    request: &Value,
    width: usize,
    height: usize,
    page: usize,
    status: &str,
) -> Result<(String, usize), String> {
    let cfg = &request["workspace"];
    let agents = request["agents"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("empty client catalog")?;
    let mut introduction = wrap_display(&display_text(&cfg["introduction"]), width);
    let selection = wrap_display(&display_text(&cfg["selection_hint"]), width);
    let navigation = if height >= 7 {
        wrap_display(
            &display_text(
                &cfg[if width < 140 {
                    "navigation_hint_compact"
                } else {
                    "navigation_hint"
                }],
            ),
            width,
        )
    } else {
        Vec::new()
    };
    // On very short displays reserve a choice and its prompt before extra prose.
    introduction.truncate(
        height
            .saturating_sub(selection.len() + navigation.len() + 3)
            .max(1),
    );
    let fixed = introduction.len()
        + selection.len()
        + navigation.len()
        + 1
        + usize::from(height >= 5)
        + usize::from(height >= 9);
    let rows = height.saturating_sub(fixed).max(1);
    let pages = agents.len().div_ceil(rows);
    let page = page % pages;
    let mut lines = Vec::new();
    if height >= 5 {
        lines.push(display_text(&cfg["window_name"]));
    }
    lines.extend(introduction);
    for (index, agent) in agents.iter().enumerate().skip(page * rows).take(rows) {
        let name = string(agent, "name")?;
        identifier(name)?;
        lines.push(format!(
            "{}. {}  {} / {}",
            index + 1,
            name,
            if agent["installed"] == true {
                "ready"
            } else {
                "missing"
            },
            if agent["mcp"] == true {
                "MCP"
            } else {
                "CLI only"
            }
        ));
    }
    if height >= 9 {
        lines.push(if status.is_empty() {
            format!("Clients: {} | page {}/{}", agents.len(), page + 1, pages)
        } else {
            status.to_string()
        });
    }
    lines.extend(selection);
    lines.extend(navigation);
    lines.push("Client> ".into());
    if height < 4 {
        lines = vec!["Client number/name (q to close)> ".into()];
    }
    // Leave the last column unused to prevent a terminal autowrap from scrolling
    // the introduction away. Small panes page the catalog, never truncate it.
    let limit = width.saturating_sub(1).max(1);
    let clipped: Vec<String> = lines
        .into_iter()
        .map(|line| {
            if line.chars().count() <= limit {
                line
            } else {
                let mut text: String = line.chars().take(limit.saturating_sub(3)).collect();
                text.push_str(&"..."[..limit.min(3)]);
                text
            }
        })
        .collect();
    Ok((clipped.join("\n"), pages))
}

fn workspace_menu(request: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    use std::io::{BufRead, BufReader};
    let agents = request["agents"]
        .as_array()
        .ok_or("missing client catalog")?;
    let mut input = BufReader::with_capacity(
        1,
        OpenOptions::new().read(true).write(true).open("/dev/tty")?,
    );
    let palette = &request["colors"];
    let color = |name: &str, background: bool| -> Result<String, Box<dyn std::error::Error>> {
        let hex = string(palette, name)?;
        if hex.len() != 7
            || !hex.starts_with('#')
            || !hex[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("invalid SSOT menu color".into());
        }
        Ok(format!(
            "\x1b[{};2;{};{};{}m",
            if background { 48 } else { 38 },
            u8::from_str_radix(&hex[1..3], 16)?,
            u8::from_str_radix(&hex[3..5], 16)?,
            u8::from_str_radix(&hex[5..7], 16)?
        ))
    };
    let (mut page, mut status, mut drawn) = (0_usize, String::new(), None);
    loop {
        let (width, height, ready) = workspace_terminal(input.get_ref())?;
        let (_, pages) = workspace_menu_screen(request, width, height, page, &status)?;
        if drawn != Some((width, height, page)) {
            let (screen, _) = workspace_menu_screen(request, width, height, page, &status)?;
            print!(
                "\x1b[0m{}{}\x1b[H\x1b[2J{screen}",
                color("bg", true)?,
                color("fg", false)?
            );
            std::io::stdout().flush()?;
            drawn = Some((width, height, page));
        }
        if !ready {
            continue;
        }
        let mut choice = String::new();
        if input.read_line(&mut choice)? == 0 || matches!(choice.trim(), "q" | "quit" | "exit") {
            return Ok(json!({"closed":true}));
        }
        drawn = None;
        if matches!(choice.trim(), "n" | "p") {
            page = if choice.trim() == "n" {
                (page + 1) % pages
            } else {
                (page + pages - 1) % pages
            };
            status.clear();
            continue;
        }
        let index = choice
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1));
        let selected = agents
            .iter()
            .enumerate()
            .find(|(i, a)| Some(*i) == index || a["name"].as_str() == Some(choice.trim()));
        let Some((_, agent)) = selected.filter(|(_, a)| a["installed"] == true) else {
            status = "Choose an installed client by number or name.".into();
            continue;
        };
        status.clear();
        let name = string(agent, "name")?;
        // Reopen /dev/tty for the CLI; JSON configuration stdin is already consumed.
        // The chooser picks the workspace head ([mcp.tmux.workspace.head]).
        let status = Command::new("/usr/bin/mios")
            .args(["agent", name])
            .env("MIOS_AGENT_ROLE", "head")
            .stdin(Stdio::from(
                OpenOptions::new().read(true).write(true).open("/dev/tty")?,
            ))
            .status()?;
        println!(
            "\x1b[0m\n{name} exited ({}). Press Enter to choose another client.",
            status.code().unwrap_or(1)
        );
        std::io::stdout().flush()?;
        choice.clear();
        input.read_line(&mut choice)?;
    }
}

// Parse data only: never invoke a shell, create a registry, or acquire a lease.
fn agent_command(request: &Value) -> Result<Value, String> {
    let command = request["command"].as_str().ok_or("command must be text")?;
    let mut lexer = shlex::Shlex::new(command);
    let words: Vec<String> = lexer.by_ref().collect();
    if lexer.had_error || words.iter().any(|s| s.contains('\0')) {
        return Err("invalid command quoting or NUL".into());
    }
    let args: Vec<&str> = words.iter().map(String::as_str).collect();
    let id_ok = |id: &str| {
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    match args.as_slice() {
        ["/agent", "list"] => Ok(json!({"operation":"list"})),
        ["/agent", "status" | "stop", id] if id_ok(id) => {
            Ok(json!({"operation":args[1], "agent_id":id}))
        }
        ["/agent", "send", id, message @ ..] if id_ok(id) && !message.is_empty() => {
            let message = message.join(" ");
            if message.trim().is_empty() { return Err("send requires a message".into()); }
            Ok(json!({"operation":"send", "to":id,"message":message}))
        }
        ["/agent", "spawn", name, rest @ ..] => {
            let catalog = request["catalog"].as_array().ok_or("missing SSOT catalog")?;
            let row = catalog.iter().find(|row| row["name"].as_str() == Some(name))
                .ok_or("agent name is absent from the SSOT catalog")?;
            let expected = if row["kind"] == "cloud" { "cloud" } else { "local" };
            let mut backend = None;
            let mut task = None;
            let mut index = 0;
            while index < rest.len() {
                match rest[index] {
                    "--backend" if backend.is_none() && index + 1 < rest.len() => {
                        backend = Some(rest[index + 1]); index += 2;
                    }
                    "--task" if task.is_none() => {
                        index += 1;
                        let start = index;
                        while index < rest.len() && !rest[index].starts_with("--") { index += 1; }
                        if start == index { return Err("spawn requires nonempty --task text".into()); }
                        task = Some(rest[start..index].join(" "));
                    }
                    _ => return Err("unknown, repeated or missing spawn option".into()),
                }
            }
            let task = task.filter(|v| !v.trim().is_empty()).ok_or("spawn requires --task")?;
            let backend = backend.unwrap_or(expected);
            if !matches!(backend, "local" | "cloud") || backend != expected {
                return Err("backend does not match the SSOT catalog entry".into());
            }
            Ok(json!({"operation":"spawn","name":name,"task":task,"backend":backend}))
        }
        _ => Err("usage: /agent list | spawn <name> --task <text> [--backend local|cloud] | status <id> | send <id> <message> | stop <id>".into()),
    }
}

fn main() {
    let lossy = |word: std::ffi::OsString| word.to_string_lossy().into_owned();
    let args: Vec<String> = std::env::args_os().map(lossy).collect();
    #[cfg(target_os = "linux")]
    if let Some(status) = mios_agent_pipe::cli::dispatch(&args) {
        std::process::exit(status);
    }
    if let Some(code) = mios_agent_relay::front::dispatch(&args) {
        std::process::exit(code);
    }
    if args.get(1).is_some_and(|a| a == "--status-segment") {
        status_segment::main(&args);
        return;
    }
    #[cfg(target_os = "linux")]
    if args.len() >= 2 && matches!(args[1].as_str(), "--hold" | "--hold-version") {
        hold::main(&args);
    }
    if args.len() >= 3 && args[1] == "--supervise" {
        supervision::cli_main(&args);
    }
    if args.len() >= 2 && args[1] == "--wake-tick" {
        wake_subscriber::cli_main(&args);
    }
    if args.len() >= 3 && args[1] == "--workspace-hook" {
        workspace_hook::main(&args);
    }
    if args.len() >= 2
        && matches!(
            args[1].as_str(),
            "--workspace-focus" | "--workspace-view" | "--workspace-scroll" | "--workspace-monitor"
        )
    {
        workspace_hook::key_main(&args);
    }
    let result = (|| -> Result<Value, Box<dyn std::error::Error>> {
        if args.len() == 2 && args[1] == "--agent-command" {
            let mut raw = String::new();
            std::io::stdin()
                .take(2 * 1024 * 1024)
                .read_to_string(&mut raw)?;
            return agent_command(&serde_json::from_str(&raw)?)
                .map_err(|e| std::io::Error::other(e).into());
        }
        if args.len() == 2 && args[1] == "--workspace-menu" {
            let mut raw = String::new();
            std::io::stdin()
                .take(2 * 1024 * 1024)
                .read_to_string(&mut raw)?;
            return workspace_menu(&serde_json::from_str(&raw)?);
        }
        if args.len() == 2 && args[1] == "--workspace" {
            let mut raw = String::new();
            std::io::stdin()
                .take(2 * 1024 * 1024)
                .read_to_string(&mut raw)?;
            return workspace(&serde_json::from_str(&raw)?)
                .map_err(|e| std::io::Error::other(e).into());
        }
        if !(args.len() == 3
            || (args.len() == 4 && args[3] == "--observe")
            || (args.len() == 5 && args[3] == "--watch"))
            || args[1] != "--state"
        {
            return Err(
                "Usage: mios-agent-relay --state PATH [--observe | --watch SECONDS] < request.json"
                    .into(),
            );
        }
        let mut raw = String::new();
        std::io::stdin()
            .take(2 * 1024 * 1024)
            .read_to_string(&mut raw)?;
        let mut request: Value = serde_json::from_str(&raw)?;
        if args.len() > 3 {
            request["action"] = json!("observe");
        }
        if args.get(3).is_some_and(|v| v == "--watch") {
            let seconds = args[4].parse::<u64>()?;
            if !(1..=60).contains(&seconds) {
                return Err("watch refresh must be 1..60 seconds".into());
            }
            if std::io::stdout().is_terminal() {
                loop {
                    let snapshot = observe(Path::new(&args[2]), &request)?;
                    print!(
                        "{}",
                        render_observation(&snapshot, &request).map_err(std::io::Error::other)?
                    );
                    std::io::stdout().flush()?;
                    std::thread::sleep(Duration::from_secs(seconds));
                }
            }
        }
        run(Path::new(&args[2]), &request)
    })();
    match result {
        Ok(value) if args.get(1).is_some_and(|a| a == "--workspace-menu") => {
            let _ = value;
            println!("\x1b[0m");
        }
        Ok(value) => println!("{}", json!({"ok":true,"result":value})),
        Err(error) => {
            println!("{}", json!({"ok":false,"error":error.to_string()}));
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agent_commands_parse_data_without_shell_expansion() {
        let parse = |command: &str| {
            agent_command(&json!({"command":command,
            "catalog":[{"name":"worker","kind":"native"},{"name":"remote","kind":"cloud"}]}))
        };
        assert_eq!(parse("/agent list").unwrap(), json!({"operation":"list"}));
        assert_eq!(
            parse("/agent status lane-15-x570").unwrap()["agent_id"],
            "lane-15-x570"
        );
        assert_eq!(
            parse("/agent stop lane-15-x570").unwrap()["operation"],
            "stop"
        );
        assert_eq!(
            parse("/agent send lane-15-x570 '$(id); literal'").unwrap()["message"],
            "$(id); literal"
        );
        assert_eq!(
            parse("/agent spawn worker --task review the docs").unwrap()["task"],
            "review the docs"
        );
        assert_eq!(
            parse("/agent spawn remote --backend cloud --task 'review --flags'").unwrap()
                ["backend"],
            "cloud"
        );
        for invalid in [
            "/agent",
            "/agents list",
            "/agent list extra",
            "/agent status ../worker",
            "/agent send worker",
            "/agent send worker ''",
            "/agent spawn worker",
            "/agent spawn unknown --task test",
            "/agent spawn worker --task test --backend cloud",
            "/agent spawn remote --task test --backend local",
            "/agent spawn worker --task ''",
            "/agent spawn worker --task test --unknown option",
            "/agent spawn worker --task 'unterminated",
            "/agent spawn worker --task test --backend local --backend local",
        ] {
            assert!(
                parse(invalid).is_err(),
                "accepted invalid command: {invalid}"
            );
        }
    }
    #[test]
    fn chooser_keeps_intro_choices_and_hints_visible_at_portrait_sizes() {
        let request = json!({"workspace":{"window_name":"MiOS AI", "introduction":"Choose a head CLI.",
            "selection_hint":"Number/name; n/p pages; q closes.", "navigation_hint_compact":"Ctrl-b z: zoom", "navigation_hint":"Ctrl-b w: panes"},
            "agents":(1..=7).map(|i| json!({"name":format!("client{i}"),"installed":true,"mcp":true})).collect::<Vec<_>>()});
        for (w, h) in [(35, 19), (60, 16), (80, 8), (30, 6), (140, 40)] {
            let (screen, pages) = workspace_menu_screen(&request, w, h, 0, "").unwrap();
            assert!(screen.lines().count() <= h);
            assert!(screen.lines().all(|line| line.chars().count() < w));
            assert!(screen.contains("Choose a head CLI."));
            assert!(screen.contains("client1"));
            assert!(screen.contains("Client>"));
            let last = workspace_menu_screen(&request, w, h, pages - 1, "")
                .unwrap()
                .0;
            assert!(last.contains("client7"));
        }
        let mut invalid = request;
        invalid["agents"][0]["name"] = json!("DEVLOOP-PLANTED-CLIENT;false");
        assert!(workspace_menu_screen(&invalid, 80, 16, 0, "").is_err());
    }
    #[test]
    fn compact_observer_keeps_identities_and_receipts_readable() {
        let state = json!({"agents":{
            "codex:01a10766-1ae4-78b2-b94d-0b01e333022d:live-20261005":{"kind":"codex","label":"Codex head","expires":500},
            "agy:e5ae0f98-a15b-454a-b5b9-f9a8620bcf72":{"kind":"agy","label":"agy:e5ae0f98-a15b-454a-b5b9-f9a8620bcf72","expires":500}},
            "messages":[{"message_id":"DEVLOOP-LONG-RECEIPT-ID","from":"codex:head","to":"agy:worker","status":"received"}]});
        let mut snapshot = observation(&state, &observer_request(), 100).unwrap();
        snapshot["registry"] = json!("present");
        snapshot["panes"] = json!([{"pane":"%1","role":"Head","command":"python3"},{"pane":"%2","role":"W1","command":"sleep"}]);
        for (w, h) in [(35, 19), (44, 19), (46, 9), (24, 6)] {
            let lines = observation_lines(&snapshot, &observer_request(), w, h).unwrap();
            assert!(lines.len() < h);
            assert!(lines.iter().all(|s| s.chars().count() < w));
            let text = lines.join("\n");
            assert!(!text.contains("01a10766") && !text.contains("DEVLOOP-LONG"));
            if h >= 10 {
                assert!(text.contains("Codex head") && text.contains("agy #"));
                assert!(text.contains("read codex > agy") && text.contains("read != done"));
                assert!(text.contains("Head %1 chooser") && text.contains("W1 %2 empty"));
            }
        }
    }
    #[test]
    fn sends_keep_the_registry_within_the_observer_budget() {
        let mut state = json!({"agents":{},"messages":[]});
        dispatch(&mut state, &request("register", "head"), 1).unwrap();
        dispatch(&mut state, &request("register", "worker"), 1).unwrap();
        let budget = 4096;
        // Already over budget, as a long-lived registry gets: old receipts.
        for i in 0..64 {
            state["messages"].as_array_mut().unwrap().push(json!({"message_id":format!("old-{i}"),
                "from":"head","to":"worker","message":"r".repeat(200),"created":1,"status":"received"}));
        }
        assert!(saved_size(&state) > budget);
        let mut send = request("send", "head");
        send["config"]["max_receipts"] = json!(4096);
        send["config"]["max_pending"] = json!(64);
        send["config"]["max_state_bytes"] = json!(budget);
        send["to"] = json!("worker");
        send["message"] = json!("fresh");
        send["message_id"] = json!("new-1");
        assert_eq!(dispatch(&mut state, &send, 2).unwrap()["status"], "queued");
        assert!(saved_size(&state) <= budget);
        let messages = state["messages"].as_array().unwrap();
        assert_eq!(messages.last().unwrap()["message_id"], "new-1");
        let kept: Vec<&str> = messages
            .iter()
            .filter(|m| m["status"] == "received")
            .map(|m| m["message_id"].as_str().unwrap())
            .collect();
        assert!(
            !kept.contains(&"old-0"),
            "oldest receipts go first: {kept:?}"
        );
        assert!(kept.is_empty() || kept.last() == Some(&"old-63"));

        // Queued mail is never dropped: a send that cannot fit is refused intact.
        for i in 0..32 {
            state["messages"].as_array_mut().unwrap().push(json!({"message_id":format!("q-{i}"),
                "from":"head","to":"worker","message":"q".repeat(200),"created":3,"status":"queued"}));
        }
        send["message_id"] = json!("new-2");
        assert!(dispatch(&mut state, &send, 4)
            .unwrap_err()
            .contains("full of queued mail"));
        let messages = state["messages"].as_array().unwrap();
        assert!(messages
            .iter()
            .all(|m| m["message_id"] != "new-2" && m["status"] == "queued"));
        assert_eq!(
            messages
                .iter()
                .filter(|m| m["message_id"].as_str().unwrap().starts_with("q-"))
                .count(),
            32
        );
    }
    #[test]
    fn observer_limit_is_the_ssot_state_budget() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("registry");
        fs::create_dir(&dir).unwrap();
        let state = json!({"agents":{},"messages":[{"message_id":"m","from":"a","to":"b",
            "message":"s".repeat(5000),"created":1,"status":"received"}]});
        save_json_file(&dir.join("state.json"), &state).unwrap();
        let mut req = observer_request();
        req["config"] = json!({"max_state_bytes": 4096});
        let error = observe(&dir, &req).unwrap_err().to_string();
        assert!(error.contains("max_state_bytes"), "{error}");
        req["config"]["max_state_bytes"] = json!(8192);
        assert_eq!(observe(&dir, &req).unwrap()["registry"], "present");
        assert_eq!(state_budget(&json!({})), LEGACY_MAX_STATE_BYTES);
    }
    fn request(action: &str, id: &str) -> Value {
        json!({"action":action,"agent_id":id,"token":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","kind":"codex","config":{"lease_s":60,"mailbox_retention_s":120,"queue_offline":true,"max_agents":2,"max_pending":2,"max_message_bytes":256,"max_receipts":2}})
    }
    #[test]
    fn forged_head_runtime_cannot_rotate_mailbox() {
        let mut state = json!({"agents":{},"messages":[]});
        let mut r = request("register", "head-example-12345678");
        r["role"] = json!("head");
        r["workspace_id"] = json!("12345678");
        r["runtime_pid"] = json!(std::process::id().to_string());
        r["runtime_start"] = json!("1");
        dispatch(&mut state, &r, 10).unwrap();
        let before = state.clone();
        r["token"] = json!("b".repeat(64));
        assert!(dispatch(&mut state, &r, 12).is_err());
        assert_eq!(state, before);
    }
    #[test]
    fn lane_takes_over_its_id_once_the_prior_runtime_exited() {
        // pid_max itself is never a live pid: the previous turn's MCP server is gone.
        let pid_max: u64 = fs::read_to_string("/proc/sys/kernel/pid_max")
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let token = |c: char| json!(c.to_string().repeat(64));
        let lane = format!("agent:{}", std::process::id());
        let mut state = json!({"agents":{},"messages":[]});
        let mut r = request("register", &lane);
        r["runtime_pid"] = json!(pid_max.to_string());
        r["runtime_start"] = json!("1");
        dispatch(&mut state, &r, 10).unwrap();
        let mut next = request("register", &lane);
        next["token"] = token('c');
        next["runtime_pid"] = json!(std::process::id().to_string());
        next["runtime_start"] = json!("2");
        dispatch(&mut state, &next, 12).unwrap();
        // While that runtime is alive, another token is refused.
        let mut third = request("register", &lane);
        third["token"] = token('d');
        assert!(dispatch(&mut state, &third, 14).is_err());
        // No recorded runtime: never taken over.
        let bare_id = format!("{lane}-bare");
        let mut bare = json!({"agents":{},"messages":[]});
        dispatch(&mut bare, &request("register", &bare_id), 10).unwrap();
        let mut steal = request("register", &bare_id);
        steal["token"] = token('e');
        assert!(dispatch(&mut bare, &steal, 12).is_err());
    }
    fn observer_request() -> Value {
        json!({"action":"observe","observation":{"max_rows":32,"human_socket":"mios-human",
            "socket_roots":[],"colors":{"fg":"#E7DFD3"}}})
    }
    #[test]
    fn global_observation_keeps_every_registered_agent_beyond_receipt_window() {
        let agents: serde_json::Map<String, Value> = (0..96).map(|i| (
            format!("agent:{i:03}"), json!({"kind":"codex","label":format!("agent {i}"),"expires":if i==95 {500} else {0}})
        )).collect();
        let state = json!({"agents":agents,"messages":[]});
        let view = observation(&state, &observer_request(), 100).unwrap();
        assert_eq!(view["agents"].as_array().unwrap().len(), 96);
        assert_eq!(view["online_total"], 1);
        assert_eq!(view["agents"][0]["agent_id"], "agent:095");
    }

    #[test]
    fn global_pane_inventory_keeps_hidden_sessions_and_large_servers() {
        let text: String = (0..512)
            .map(|i| {
                format!("$1\t0\t%{i}\t123\tpython3\t0\tcodex\tmios-anchor\t%head\t\t1\t%head\n")
            })
            .collect();
        assert!(text.len() > 16384);
        let panes = parse_pane_metadata(Path::new("/private/tmux"), &text);
        assert_eq!(panes.len(), 512);
        assert_eq!(panes[511]["pane"], "%511");
        assert_eq!(panes[0]["role"], "Anchor");
        assert_eq!(panes[0]["parent_pane"], "%head");
    }

    #[cfg(unix)]
    #[test]
    fn global_socket_inventory_keeps_more_than_sixteen_servers() {
        use std::os::unix::net::UnixListener;
        let temp = tempfile::tempdir().unwrap();
        let mut listeners = Vec::new();
        for i in 0..40 {
            let dir = temp.path().join(format!("tmux-{i}"));
            fs::create_dir(&dir).unwrap();
            listeners.push(UnixListener::bind(dir.join("mcp-headless")).unwrap());
        }
        assert_eq!(socket_candidates(temp.path(), "mios-human", 0).len(), 40);
    }

    #[test]
    fn compact_global_inventory_eventually_visits_every_page() {
        let mut snapshot = json!({"registry":"present","agents":[],"panes":[],"messages":[],"sessions":[],"subagents":[],"errors":[]});
        for i in 0..15 {
            snapshot["sessions"]
                .as_array_mut()
                .unwrap()
                .push(json!({"session_name":format!("session-{i}")}));
        }
        let mut seen = std::collections::HashSet::new();
        for tick in 0..300 {
            snapshot["ts"] = json!(tick * 6);
            let text = observation_lines(&snapshot, &observer_request(), 60, 6)
                .unwrap()
                .join("\n");
            for i in 0..15 {
                if text.contains(&format!("session-{i}")) {
                    seen.insert(i);
                }
            }
        }
        assert_eq!(seen.len(), 15);
    }

    #[test]
    fn registered_subagent_ancestry_is_authenticated_and_preserved() {
        let mut state = json!({"agents":{},"messages":[]});
        let mut child = request("register", "child");
        child["parent_agent_id"] = json!("head");
        child["session_name"] = json!("worker one");
        dispatch(&mut state, &child, 1).unwrap();
        assert_eq!(
            observation(&state, &observer_request(), 2).unwrap()["agents"][0]["parent_agent_id"],
            "head"
        );
        dispatch(&mut state, &request("register", "child"), 3).unwrap();
        assert_eq!(state["agents"]["child"]["parent_agent_id"], "head");
        child["parent_agent_id"] = json!("child");
        assert!(dispatch(&mut state, &child, 4).is_err());
    }

    #[test]
    fn observation_is_sanitized_and_does_not_certify_delivery() {
        let state = json!({"agents":{"head":{"kind":"codex","label":"safe\u{001b}\n\u{202e}label",
            "token_hash":"DEVLOOP-PLANTED-LEASE","expires":50}},"messages":[
            {"message_id":"task","from":"head","to":"worker","status":"queued",
             "message":"DEVLOOP-PLANTED-BODY","created":10}]});
        let result = observation(&state, &observer_request(), 100).unwrap();
        assert_eq!(result["agents"][0]["online"], false);
        assert_eq!(result["agents"][0]["label"], "safelabel");
        assert_eq!(result["messages"][0]["status"], "queued");
        let text = serde_json::to_string(&result).unwrap();
        assert!(
            !text.contains("PLANTED-LEASE")
                && !text.contains("PLANTED-BODY")
                && !text.contains("token_hash")
        );
        let mut bad = observer_request();
        bad["observation"]["max_rows"] = json!(0);
        assert!(observation(&state, &bad, 100)
            .unwrap_err()
            .contains("max_rows"));
    }
    #[test]
    fn pending_counts_counts_queued_only_with_exact_parity() {
        let msgs = vec![
            json!({"to": "a", "status": "queued"}),
            json!({"to": "b", "status": "queued"}),
            json!({"to": "a", "status": "received"}),
            json!({"to": "a", "status": "queued"}),
            json!({"to": "foreign", "status": "received"}),
        ];
        let counts = pending_counts(&msgs);
        assert_eq!(counts.get("a"), Some(&2));
        assert_eq!(counts.get("b"), Some(&1));
        assert_eq!(counts.get("foreign"), None);
        assert_eq!(counts.get("missing"), None);
        assert!(pending_counts(&[]).is_empty());
    }

    #[test]
    fn observation_missing_registry_and_read_only_state() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registry");
        assert_eq!(
            observe(&path, &observer_request()).unwrap()["registry"],
            "missing"
        );
        assert!(!path.exists());
        run(&path, &request("register", "head")).unwrap();
        let before = fs::read(path.join("state.json")).unwrap();
        assert_eq!(
            observe(&path, &observer_request()).unwrap()["registry"],
            "present"
        );
        assert_eq!(before, fs::read(path.join("state.json")).unwrap());
        fs::write(path.join("state.json"), "DEVLOOP-PLANTED-MALFORMED").unwrap();
        assert!(observe(&path, &observer_request()).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn observation_rejects_symlinks_and_private_state_is_not_public() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registry");
        run(&path, &request("register", "head")).unwrap();
        assert_eq!(
            fs::metadata(path.join("state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let alias = temp.path().join("DEVLOOP-PLANTED-SYMLINK");
        symlink(&path, &alias).unwrap();
        assert!(observe(&alias, &observer_request())
            .unwrap_err()
            .to_string()
            .contains("unsafe"));
        assert!(socket_candidates(&alias, "mios-human", 0).is_empty());
    }
    #[cfg(unix)]
    #[test]
    fn socket_discovery_accepts_owned_socket_and_rejects_alias_or_regular_file() {
        use std::os::unix::{fs::symlink, net::UnixListener};
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("uid-1-test").join("tmux-1");
        fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("mcp-headless");
        let _listener = UnixListener::bind(&socket).unwrap();
        fs::write(dir.join("mios-human"), "DEVLOOP-PLANTED-NONSOCKET").unwrap();
        assert_eq!(
            socket_candidates(temp.path(), "mios-human", 0),
            vec![socket]
        );
        symlink(&dir, temp.path().join("uid-PLANTED-ALIAS")).unwrap();
        assert_eq!(socket_candidates(temp.path(), "mios-human", 0).len(), 1);
    }
    #[test]
    fn recipient_receipt_and_idempotent_send() {
        let mut state = json!({"agents":{},"messages":[]});
        dispatch(&mut state, &request("register", "head"), 1).unwrap();
        dispatch(&mut state, &request("register", "worker"), 1).unwrap();
        let mut send = request("send", "head");
        send["to"] = json!("worker");
        send["message"] = json!("bounded task");
        send["message_id"] = json!("task-1");
        assert_eq!(dispatch(&mut state, &send, 2).unwrap()["status"], "queued");
        assert_eq!(dispatch(&mut state, &send, 2).unwrap()["duplicate"], true);
        assert_eq!(
            dispatch(&mut state, &request("receive", "worker"), 3).unwrap()["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let mut ack = request("ack", "worker");
        ack["message_id"] = json!("task-1");
        assert_eq!(dispatch(&mut state, &ack, 4).unwrap()["status"], "received");
        assert_eq!(
            dispatch(&mut state, &send, 5).unwrap()["status"],
            "received"
        );
        dispatch(&mut state, &request("unregister", "worker"), 6).unwrap();
        assert_eq!(
            dispatch(&mut state, &send, 7).unwrap()["status"],
            "received"
        );
        send["message_id"] = json!("DEVLOOP-PLANTED-OFFLINE");
        assert!(dispatch(&mut state, &send, 7)
            .unwrap_err()
            .contains("offline"));
        assert!(dispatch(&mut state, &request("receive", "worker"), 100)
            .unwrap_err()
            .contains("closed"));
    }
    #[test]
    fn cached_schema_clients_can_resume_and_reply() {
        let mut state = json!({"agents":{},"messages":[]});
        let mut legacy = request("register", "worker");
        legacy["config"]
            .as_object_mut()
            .unwrap()
            .remove("queue_offline");
        legacy["config"]
            .as_object_mut()
            .unwrap()
            .remove("mailbox_retention_s");
        dispatch(&mut state, &legacy, 1).unwrap();
        dispatch(&mut state, &request("register", "head"), 1).unwrap();
        let mut send = request("send", "head");
        send["to"] = json!("worker");
        send["message"] = json!("resume task");
        send["message_id"] = json!("queued-for-legacy");
        dispatch(&mut state, &send, 100).unwrap();
        legacy["action"] = json!("receive");
        assert_eq!(
            dispatch(&mut state, &legacy, 101).unwrap()["messages"][0]["message_id"],
            "queued-for-legacy"
        );
        legacy["action"] = json!("send");
        legacy["to"] = json!("head");
        legacy["message"] = json!("reply");
        legacy["message_id"] = json!("legacy-reply");
        assert_eq!(
            dispatch(&mut state, &legacy, 102).unwrap()["status"],
            "queued"
        );
        legacy["message_id"] = json!("DEVLOOP-PLANTED-LEGACY-OFFLINE");
        assert!(dispatch(&mut state, &legacy, 200)
            .unwrap_err()
            .contains("offline"));
    }
    #[test]
    fn dormant_mailboxes_resume_without_identity_takeover() {
        let mut state = json!({"agents":{},"messages":[]});
        dispatch(&mut state, &request("register", "head"), 1).unwrap();
        dispatch(&mut state, &request("register", "worker"), 1).unwrap();
        let mut send = request("send", "head");
        send["to"] = json!("worker");
        send["message"] = json!("task while worker is busy");
        send["message_id"] = json!("offline-task");
        let mut deny_offline = send.clone();
        deny_offline["config"]["queue_offline"] = json!(false);
        assert!(dispatch(&mut state, &deny_offline, 100)
            .unwrap_err()
            .contains("offline"));
        assert!(state["messages"].as_array().unwrap().is_empty());
        let queued = dispatch(&mut state, &send, 100).unwrap();
        assert_eq!(queued["status"], "queued");
        assert_eq!(queued["recipient_online"], false);
        let mut third = request("register", "third");
        assert!(dispatch(&mut state, &third, 200)
            .unwrap_err()
            .contains("full"));
        third["config"]["max_agents"] = json!(3);
        dispatch(&mut state, &third, 200).unwrap();
        assert!(state["agents"]["worker"].is_object());
        let mut imposter = request("register", "worker");
        imposter["token"] = json!("DEVLOOP-PLANTED-IMPERSONATION-00000");
        assert!(dispatch(&mut state, &imposter, 201)
            .unwrap_err()
            .contains("another lease"));
        imposter["action"] = json!("receive");
        assert!(dispatch(&mut state, &imposter, 201)
            .unwrap_err()
            .contains("invalid lease"));
        let inbox = dispatch(&mut state, &request("receive", "worker"), 202).unwrap();
        assert_eq!(inbox["messages"][0]["message_id"], "offline-task");
        assert_eq!(inbox["messages"][0]["status"], "queued");
        let mut ack = request("ack", "worker");
        ack["message_id"] = json!("offline-task");
        assert_eq!(
            dispatch(&mut state, &ack, 203).unwrap()["status"],
            "received"
        );
        dispatch(&mut state, &third, 600).unwrap();
        assert!(!state["agents"]["worker"].is_object());
        assert!(!state["agents"]["head"].is_object());
        assert!(state["messages"].as_array().unwrap().is_empty());
    }

    #[test]
    fn registration_evicts_expired_stale_mail_but_preserves_fresh_unread_mail() {
        let mut state = json!({"agents":{},"messages":[]});
        dispatch(&mut state, &request("register", "head"), 1).unwrap();
        dispatch(&mut state, &request("register", "worker"), 1).unwrap();
        let mut send = request("send", "head");
        send["to"] = json!("worker");
        send["message"] = json!("unread");
        send["message_id"] = json!("retention-check");
        dispatch(&mut state, &send, 2).unwrap();
        let newcomer = request("register", "newcomer");
        assert!(dispatch(&mut state, &newcomer, 100)
            .unwrap_err()
            .contains("full"));
        assert!(state["agents"]["worker"].is_object());
        assert_eq!(state["messages"].as_array().unwrap().len(), 1);

        state["agents"]["worker"]["expires"] = json!(1);
        state["agents"]["head"]["expires"] = json!(1);
        let mut newcomer = newcomer;
        newcomer["config"]["max_state_bytes"] = json!(2048);
        assert_eq!(
            dispatch(&mut state, &newcomer, 300).unwrap()["agent_id"],
            "newcomer"
        );
        assert!(!state["agents"]["worker"].is_object());
        assert!(state["messages"].as_array().unwrap().is_empty());
        assert!(saved_size(&state) <= state_budget(&newcomer["config"]));
    }

    #[test]
    fn registration_refuses_to_exceed_state_budget_after_new_record() {
        let mut state = json!({"agents":{},"messages":[]});
        let first = request("register", "head");
        dispatch(&mut state, &first, 1).unwrap();
        let budget = saved_size(&state);
        let mut second = request("register", "worker");
        second["config"]["max_state_bytes"] = json!(budget);
        let error = dispatch(&mut state, &second, 2).unwrap_err();
        assert!(error.contains("relay_registry_full"), "{error}");
        assert!(saved_size(&state) > budget);
    }
    #[test]
    fn planted_misrouting_and_lease_impersonation_fail() {
        let mut state = json!({"agents":{},"messages":[]});
        dispatch(&mut state, &request("register", "head"), 1).unwrap();
        let mut stolen = request("register", "head");
        stolen["token"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert!(dispatch(&mut state, &stolen, 2)
            .unwrap_err()
            .contains("another lease"));
        let mut send = request("send", "head");
        send["to"] = json!("DEVLOOP-PLANTED-ABSENT");
        send["message"] = json!("negative");
        send["message_id"] = json!("task-1");
        assert!(dispatch(&mut state, &send, 2)
            .unwrap_err()
            .contains("offline"));
        assert!(state["messages"].as_array().unwrap().is_empty());
        stolen["action"] = json!("receive");
        assert!(dispatch(&mut state, &stolen, 2)
            .unwrap_err()
            .contains("invalid lease"));
    }
    #[test]
    fn simultaneous_sends_preserve_every_message() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registry");
        run(&path, &request("register", "head")).unwrap();
        run(&path, &request("register", "worker")).unwrap();
        let jobs: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let mut send = request("send", "head");
                    send["config"]["max_pending"] = json!(16);
                    send["to"] = json!("worker");
                    send["message"] = json!("hello");
                    send["message_id"] = json!(format!("task-{i}"));
                    run(&path, &send).unwrap();
                })
            })
            .collect();
        for job in jobs {
            job.join().unwrap();
        }
        assert_eq!(
            run(&path, &request("receive", "worker")).unwrap()["messages"]
                .as_array()
                .unwrap()
                .len(),
            8
        );
    }
}

// Lease, status and probe through `run`; each `planted_*` test plants one
// review defect and fails on the code before its fix.
#[cfg(test)]
mod succession {
    use super::*;

    fn config() -> Value {
        json!({"lease_s":60,"mailbox_retention_s":120,"queue_offline":true,"max_agents":8,
            "max_pending":8,"max_message_bytes":256,"max_receipts":8,
            "succession":{"lease_duration_s":5400,"renew_interval_s":1800,"probe_interval_s":600,
                "retry_probe_s":60,"min_outage_s":900,"tail_lines":80,
                "preferred_holder":"claude-code","successors":["antigravity"]}})
    }
    fn merge(target: &mut Value, extra: Value) {
        if let Value::Object(map) = extra {
            for (k, v) in map {
                target[k] = v;
            }
        }
    }
    fn call_with(dir: &Path, mut request: Value, config: Value) -> Result<Value, String> {
        request["config"] = config;
        run(dir, &request).map_err(|e| e.to_string())
    }
    fn call(dir: &Path, request: Value) -> Result<Value, String> {
        call_with(dir, request, config())
    }
    fn token(id: &str) -> String {
        format!("{id}-relay-token-{}", "0123456789abcdef".repeat(2))
    }
    fn register(dir: &Path, id: &str) -> String {
        let t = token(id);
        call(
            dir,
            json!({"action":"register","agent_id":id,"kind":"codex","token":t}),
        )
        .unwrap();
        t
    }
    fn lease(dir: &Path, sub: &str, id: &str, extra: Value) -> Result<Value, String> {
        let mut request = json!({"action":"lease","subaction":sub,"agent_id":id,"token":token(id)});
        merge(&mut request, extra);
        call(dir, request)
    }
    fn probe(dir: &Path, me: &str) -> Result<Value, String> {
        call(dir, json!({"action":"probe","agent_id":me}))
    }
    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }
    fn age(path: &Path, secs: u64) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }
    fn plant_lease(dir: &Path, holder: &str, state: &str, renewed_s_ago: u64, extra: Value) {
        let mut l = json!({"object":"agent.lease","holder_identity":holder,"state":state,
            "handoff_to":null,"lease_duration_seconds":5400,
            "acquire_time":format_iso(now() - 20000),"renew_time":format_iso(now() - renewed_s_ago),
            "lease_transitions":1,"preferred_holder":"claude-code","successors":["antigravity"]});
        merge(&mut l, extra);
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("lease.json"), l.to_string()).unwrap();
    }
    fn plant_status(dir: &Path, holder: &str, extra: Value, age_s: u64) -> PathBuf {
        let mut st = json!({"object":"agent.status","agent_id":holder,"state":"working"});
        merge(&mut st, extra);
        let path = dir.join(format!("{holder}.status.json"));
        fs::create_dir_all(dir).unwrap();
        fs::write(&path, st.to_string()).unwrap();
        age(&path, age_s);
        path
    }
    fn plant_transcript(dir: &Path, holder: &str, lines: &[Value]) -> PathBuf {
        let path = dir.join(format!("{holder}-transcript.jsonl"));
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&path, text).unwrap();
        plant_status(
            dir,
            holder,
            json!({"transcript": path.to_str().unwrap()}),
            0,
        );
        path
    }
    fn api_error(resets_at: Value) -> Value {
        json!({"type":"assistant","isApiErrorMessage":true,"apiError":"usage_limit_reached",
            "error":"rate_limit","apiErrorStatus":429,"quotaLimits":{"status":"rejected",
            "rateLimitType":"five_hour","resetsAt":resets_at,"overageDisabledReason":"out_of_credits"},
            "message":{"content":[{"type":"text","text":"You've hit your session limit"}]}})
    }
    fn reply() -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"text","text":"turn finished"}]}})
    }
    fn holder_of(dir: &Path) -> Value {
        serde_json::from_slice::<Value>(&fs::read(dir.join("lease.json")).unwrap()).unwrap()
            ["holder_identity"]
            .clone()
    }
    fn registry() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("registry");
        (temp, dir)
    }

    #[test]
    fn neutral_policy_requires_registration_authentication_and_a_released_lease() {
        let (_temporary, dir) = registry();
        register(&dir, "terminal:worker-1");
        register(&dir, "terminal:worker-2");
        let mut cfg = config();
        cfg["succession"]["preferred_holder"] = json!("");
        cfg["succession"]["successors"] = json!([]);
        let probe = |id: &str| {
            call_with(&dir, json!({"action":"probe","agent_id":id}), cfg.clone()).unwrap()
        };
        assert_eq!(probe("unregistered")["take_over"], false);
        assert_eq!(probe("terminal:worker-1")["take_over"], true);
        let mut request = json!({"action":"lease","subaction":"acquire","agent_id":"terminal:worker-1","token":"incorrect-token"});
        assert!(call_with(&dir, request.clone(), cfg.clone()).is_err());
        request["token"] = json!(token("terminal:worker-1"));
        call_with(&dir, request.clone(), cfg.clone()).unwrap();
        assert_eq!(probe("terminal:worker-2")["take_over"], false);
        request["subaction"] = json!("release");
        call_with(&dir, request, cfg.clone()).unwrap();
        let request = json!({"action":"lease","subaction":"acquire","agent_id":"terminal:worker-2","token":token("terminal:worker-2")});
        call_with(&dir, request, cfg).unwrap();
        assert_eq!(holder_of(&dir), "terminal:worker-2");
    }

    #[test]
    fn verdict_held_by_me_and_released_targeting() {
        let (_t, dir) = registry();
        plant_lease(
            &dir,
            "antigravity",
            "held",
            5,
            json!({"successors":["claude-code"]}),
        );
        let held = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (held["verdict"].as_str(), held["take_over"].as_bool()),
            (Some("held_by_me"), Some(false))
        );
        plant_lease(
            &dir,
            "claude-code",
            "released",
            5,
            json!({"handoff_to":"antigravity"}),
        );
        let mine = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (mine["verdict"].as_str(), mine["take_over"].as_bool()),
            (Some("released"), Some(true))
        );
        assert_eq!(mine["next_probe_s"], 60);
        assert_eq!(mine["reason"], "holder released the lease to antigravity");
        // Planted: released to another successor, or to anyone but I am not listed.
        plant_lease(
            &dir,
            "claude-code",
            "released",
            5,
            json!({"handoff_to":"codex","successors":["antigravity","codex"]}),
        );
        assert_eq!(probe(&dir, "antigravity").unwrap()["take_over"], false);
        plant_lease(
            &dir,
            "claude-code",
            "released",
            5,
            json!({"successors":["codex"]}),
        );
        assert_eq!(probe(&dir, "antigravity").unwrap()["take_over"], false);
    }

    #[test]
    fn verdict_exhausted_briefly_exhausted_and_recovered() {
        let (_t, dir) = registry();
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        plant_transcript(
            &dir,
            "claude-code",
            &[reply(), api_error(json!(now() + 3600))],
        );
        let long = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (long["verdict"].as_str(), long["take_over"].as_bool()),
            (Some("exhausted"), Some(true))
        );
        assert_eq!(long["blocked"]["api_error"], "usage_limit_reached");
        assert_eq!(long["blocked"]["limit_type"], "five_hour");
        plant_transcript(&dir, "claude-code", &[api_error(json!(now() + 300))]);
        let brief = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (brief["verdict"].as_str(), brief["take_over"].as_bool()),
            (Some("exhausted_briefly"), Some(false))
        );
        let next = brief["next_probe_s"].as_u64().unwrap();
        assert!((350..=360).contains(&next), "{brief}");
        // Planted: an error followed by a normal turn is not exhaustion.
        plant_transcript(
            &dir,
            "claude-code",
            &[api_error(json!(now() + 3600)), reply()],
        );
        assert_eq!(probe(&dir, "antigravity").unwrap()["verdict"], "alive");
    }

    #[test]
    fn sidechain_error_does_not_decide() {
        let (_t, dir) = registry();
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        let mut subagent = api_error(json!(now() + 3600));
        subagent["isSidechain"] = json!(true);
        plant_transcript(&dir, "claude-code", &[reply(), subagent]);
        let res = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (res["verdict"].as_str(), res["take_over"].as_bool()),
            (Some("alive"), Some(false)),
            "{res}"
        );
    }

    #[test]
    fn verdict_silent_waiting_and_alive() {
        let (_t, dir) = registry();
        plant_lease(&dir, "claude-code", "held", 6000, json!({}));
        let status = plant_status(&dir, "claude-code", json!({}), 6000);
        let silent = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (silent["verdict"].as_str(), silent["take_over"].as_bool()),
            (Some("silent"), Some(true)),
            "{silent}"
        );
        // Planted: a recent renewal alone keeps the holder.
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        assert_eq!(probe(&dir, "antigravity").unwrap()["verdict"], "alive");
        // Planted: recent activity alone keeps the holder.
        plant_lease(&dir, "claude-code", "held", 6000, json!({}));
        age(&status, 10);
        assert_eq!(probe(&dir, "antigravity").unwrap()["verdict"], "alive");
        plant_status(
            &dir,
            "claude-code",
            json!({"state":"waiting","note":"operator review"}),
            10,
        );
        let waiting = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (waiting["verdict"].as_str(), waiting["take_over"].as_bool()),
            (Some("waiting"), Some(false))
        );
        assert_eq!(waiting["holder_note"], "operator review");
    }

    #[test]
    fn planted_seizure_of_a_live_lease_is_refused() {
        let (_t, dir) = registry();
        register(&dir, "claude-code");
        register(&dir, "antigravity");
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        let status = plant_status(&dir, "claude-code", json!({}), 0);
        let seized = lease(&dir, "acquire", "antigravity", json!({"verdict":"silent"}));
        assert!(
            seized.as_ref().is_err_and(|e| e.contains("refused")),
            "{seized:?}"
        );
        assert_eq!(holder_of(&dir), "claude-code");
        // Once the relay itself observes silence, the same successor acquires.
        plant_lease(&dir, "claude-code", "held", 6000, json!({}));
        age(&status, 6000);
        let acquired = lease(&dir, "acquire", "antigravity", json!({})).unwrap();
        assert_eq!(
            (acquired["verdict"].as_str(), acquired["from"].as_str()),
            (Some("silent"), Some("claude-code"))
        );
        assert_eq!(acquired["lease"]["successors"], json!(["claude-code"]));
        assert_eq!(acquired["lease"]["lease_transitions"], 2);
        assert_eq!(holder_of(&dir), "antigravity");
        let again = lease(&dir, "acquire", "antigravity", json!({}));
        assert!(again.is_err_and(|e| e.contains("held_by_me")));
        let journal = fs::read_to_string(dir.join("journal.jsonl")).unwrap();
        assert!(
            journal.contains("\"lease.acquired\"") && journal.contains("\"verdict\":\"silent\"")
        );
    }

    #[test]
    fn planted_unauthenticated_lease_changes_are_refused() {
        let (_t, dir) = registry();
        let holder = register(&dir, "claude-code");
        let successor = register(&dir, "antigravity");
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        plant_status(&dir, "claude-code", json!({}), 0);
        for forged in [
            json!({"action":"lease","subaction":"release","holder":"claude-code"}),
            json!({"action":"lease","subaction":"release","agent_id":"claude-code"}),
            json!({"action":"lease","subaction":"release","agent_id":"claude-code","token":"DEVLOOP-PLANTED-FORGED-TOKEN-000000000000"}),
            json!({"action":"lease","subaction":"release","agent_id":"claude-code","token":successor}),
            json!({"action":"lease","subaction":"renew","agent_id":"claude-code"}),
            json!({"action":"status","subaction":"publish","agent_id":"claude-code","state":"working","transcript":"/DEVLOOP-PLANTED-TRANSCRIPT.jsonl"}),
        ] {
            let result = call(&dir, forged.clone());
            assert!(result.is_err(), "{forged} -> {result:?}");
        }
        assert_eq!(holder_of(&dir), "claude-code");
        let renewed = lease(&dir, "renew", "claude-code", json!({"note":"renewed"})).unwrap();
        assert_eq!(renewed["next_renew_s"], 1800);
        let released = lease(
            &dir,
            "release",
            "claude-code",
            json!({"handoff_to":"antigravity"}),
        )
        .unwrap();
        assert_eq!(released["lease"]["state"], "released");
        // Tokens never reach disk; only their digests do.
        for entry in fs::read_dir(&dir).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains(&holder) && !text.contains(&successor));
        }
    }

    #[test]
    fn planted_path_traversal_is_contained() {
        let (temp, dir) = registry();
        register(&dir, "claude-code");
        let escaped = temp.path().join("escaped.status.json");
        let forged = call(
            &dir,
            json!({"action":"status","subaction":"publish","agent_id":"../escaped",
            "token":token("claude-code"),"state":"working"}),
        );
        assert!(forged.is_err() && !escaped.exists(), "{forged:?}");
        fs::write(
            &escaped,
            json!({"state":"waiting","note":"DEVLOOP-PLANTED-ESCAPE"}).to_string(),
        )
        .unwrap();
        for id in ["../escaped", "..", ".hidden", "a/b", "a\\b"] {
            let read = call(
                &dir,
                json!({"action":"status","subaction":"get","agent_id":id}),
            );
            assert!(read.is_err(), "{id} -> {read:?}");
        }
        // The probe's holder -> status path.
        plant_lease(&dir, "../escaped", "held", 5, json!({}));
        let probed = probe(&dir, "antigravity");
        assert!(probed.is_err(), "{probed:?}");
    }

    #[test]
    fn planted_caller_named_holder_and_directory_are_ignored() {
        let (temp, dir) = registry();
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        plant_status(&dir, "claude-code", json!({}), 0);
        let named = call(
            &dir,
            json!({"action":"probe","agent_id":"antigravity","holder":"DEVLOOP-PLANTED-HOLDER"}),
        )
        .unwrap();
        assert_eq!(named["holder"], "claude-code");
        let other = temp.path().join("other");
        plant_lease(&other, "DEVLOOP-PLANTED-DIR", "released", 5, json!({}));
        let moved = call(
            &dir,
            json!({"action":"probe","agent_id":"antigravity","dir":other.to_str().unwrap()}),
        )
        .unwrap();
        assert_eq!(moved["holder"], "claude-code");
    }

    #[test]
    fn planted_succession_numbers_come_from_ssot() {
        let (_t, dir) = registry();
        let mut cfg = config();
        cfg["succession"]["lease_duration_s"] = json!(4321);
        cfg["succession"]["probe_interval_s"] = json!(700);
        cfg["succession"]["retry_probe_s"] = json!(45);
        cfg["succession"]["successors"] = json!(["antigravity", "codex"]);
        // A fresh install: the lease is derived from SSOT, and reading it writes nothing.
        let fresh = call_with(
            &dir,
            json!({"action":"lease","subaction":"get"}),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(
            (fresh["holder_identity"].clone(), fresh["state"].as_str()),
            (Value::Null, Some("released"))
        );
        assert_eq!(fresh["lease_duration_seconds"], 4321);
        assert_eq!(fresh["preferred_holder"], "claude-code");
        assert_eq!(fresh["successors"], json!(["antigravity", "codex"]));
        assert!(!dir.join("lease.json").exists());
        let open = call_with(
            &dir,
            json!({"action":"probe","agent_id":"antigravity"}),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(
            (
                open["verdict"].as_str(),
                open["take_over"].as_bool(),
                open["next_probe_s"].as_u64()
            ),
            (Some("released"), Some(true), Some(45))
        );
        let rogue = call_with(
            &dir,
            json!({"action":"probe","agent_id":"rogue"}),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(rogue["take_over"], false);
        let t = token("antigravity");
        call_with(
            &dir,
            json!({"action":"register","agent_id":"antigravity","kind":"codex","token":t}),
            cfg.clone(),
        )
        .unwrap();
        let first = call_with(
            &dir,
            json!({"action":"lease","subaction":"acquire","agent_id":"antigravity","token":t}),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(first["lease"]["successors"], json!(["codex"]));
        assert_eq!(first["from"], Value::Null);
        assert_eq!(holder_of(&dir), "antigravity");
        let alive = call_with(
            &dir,
            json!({"action":"probe","agent_id":"codex"}),
            cfg.clone(),
        )
        .unwrap();
        assert_eq!(
            (alive["verdict"].as_str(), alive["next_probe_s"].as_u64()),
            (Some("alive"), Some(700))
        );
        // Planted: no literal fallback for any key.
        for key in [
            "lease_duration_s",
            "renew_interval_s",
            "probe_interval_s",
            "retry_probe_s",
            "min_outage_s",
            "tail_lines",
            "preferred_holder",
            "successors",
        ] {
            let mut missing = cfg.clone();
            missing["succession"].as_object_mut().unwrap().remove(key);
            let result = call_with(&dir, json!({"action":"probe","agent_id":"codex"}), missing);
            assert!(
                result.as_ref().is_err_and(|e| e.contains(key)),
                "{key} -> {result:?}"
            );
        }
        // client-go: lease_duration_s > renew_interval_s > 1.2 x probe_interval_s.
        let mut tight = cfg.clone();
        tight["succession"]["renew_interval_s"] = json!(800);
        assert!(call_with(&dir, json!({"action":"probe","agent_id":"codex"}), tight).is_err());
    }

    #[test]
    fn planted_bom_prefixed_status_is_read() {
        let (_t, dir) = registry();
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        let status = json!({"object":"agent.status","agent_id":"claude-code","state":"waiting","note":"bom-note"});
        fs::write(
            dir.join("claude-code.status.json"),
            format!("\u{feff}{status}"),
        )
        .unwrap();
        let res = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (res["verdict"].as_str(), res["holder_note"].as_str()),
            (Some("waiting"), Some("bom-note")),
            "{res}"
        );
    }

    #[test]
    fn planted_utc_offsets_are_honoured() {
        let utc = Some(1_791_561_600);
        assert_eq!(parse_iso("2026-10-09T16:00:00Z"), utc);
        assert_eq!(parse_iso("2026-10-09T16:00:00"), utc);
        assert_eq!(parse_iso("2026-10-09T12:00:00-04:00"), utc);
        assert_eq!(parse_iso("2026-10-09T21:30:00+05:30"), utc);
        assert_eq!(parse_iso("2026-10-09T12:00:00-0400"), utc);
        assert_eq!(parse_iso("2026-10-09T16:00:00.250Z"), utc);
        for bad in [
            "2026-10-09T16:00:00+25:00",
            "2026-10-09T16:00:00 junk",
            "2026-13-09T16:00:00Z",
            "é026-10-09T16:00:00Z",
        ] {
            assert_eq!(parse_iso(bad), None, "{bad}");
        }
        // A renewal ten minutes ago, written with a -04:00 offset, is not four hours old.
        let (_t, dir) = registry();
        let local = format_iso(now() - 600 - 4 * 3600).replace('Z', "-04:00");
        plant_lease(&dir, "claude-code", "held", 0, json!({"renew_time": local}));
        plant_status(&dir, "claude-code", json!({}), 7200);
        let res = probe(&dir, "antigravity").unwrap();
        assert_eq!(res["verdict"], "alive", "{res}");
        assert!(
            (600..=660).contains(&res["lease_age_s"].as_i64().unwrap()),
            "{res}"
        );
    }

    #[test]
    fn planted_lease_duration_is_the_lease_own() {
        let (_t, dir) = registry();
        plant_lease(
            &dir,
            "claude-code",
            "held",
            10800,
            json!({"lease_duration_seconds": 100000}),
        );
        plant_status(&dir, "claude-code", json!({}), 10800);
        let res = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (res["verdict"].as_str(), res["take_over"].as_bool()),
            (Some("alive"), Some(false)),
            "{res}"
        );
    }

    #[test]
    fn planted_float_and_string_resets_at_are_times() {
        let (_t, dir) = registry();
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        for resets in [
            json!((now() + 300) as f64),
            json!(format!("{}", now() + 300)),
        ] {
            plant_transcript(&dir, "claude-code", &[api_error(resets.clone())]);
            let res = probe(&dir, "antigravity").unwrap();
            assert_eq!(
                (res["verdict"].as_str(), res["take_over"].as_bool()),
                (Some("exhausted_briefly"), Some(false)),
                "{resets} -> {res}"
            );
        }
    }

    #[test]
    fn planted_registry_lease_copy_is_not_a_second_source() {
        let (_t, dir) = registry();
        fs::create_dir_all(&dir).unwrap();
        let planted = json!({"agents":{},"messages":[],"coordinator_lease":{"object":"agent.lease",
            "holder_identity":"DEVLOOP-PLANTED-STATE","state":"held","successors":["antigravity"],
            "lease_duration_seconds":5400,"renew_time":format_iso(now())}});
        fs::write(dir.join("state.json"), planted.to_string()).unwrap();
        let got = call(&dir, json!({"action":"lease","subaction":"get"})).unwrap();
        assert_eq!(got["holder_identity"], Value::Null, "{got}");
        let res = probe(&dir, "antigravity").unwrap();
        assert_eq!(
            (res["holder"].clone(), res["verdict"].as_str()),
            (Value::Null, Some("released")),
            "{res}"
        );
    }

    #[test]
    fn planted_transcript_head_is_not_read() {
        let (_t, dir) = registry();
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        let path = dir.join("long-transcript.jsonl");
        let mut bytes = vec![0xff_u8; 256 * 1024];
        bytes.push(b'\n');
        for n in 0..200 {
            bytes.extend(format!("{}\n", json!({"type":"user","n":n})).as_bytes());
        }
        bytes.extend(format!("{}\n", api_error(json!(now() + 3600))).as_bytes());
        fs::write(&path, &bytes).unwrap();
        plant_status(
            &dir,
            "claude-code",
            json!({"transcript": path.to_str().unwrap()}),
            0,
        );
        assert_eq!(probe(&dir, "antigravity").unwrap()["verdict"], "exhausted");
        // An error older than the tail does not decide.
        let mut old = format!("{}\n", api_error(json!(now() + 3600)));
        for n in 0..100 {
            old.push_str(&format!("{}\n", json!({"type":"user","n":n})));
        }
        fs::write(&path, old).unwrap();
        assert_eq!(probe(&dir, "antigravity").unwrap()["verdict"], "alive");
    }

    #[test]
    fn planted_lease_identities_survive_registration_cleanup() {
        let (_t, dir) = registry();
        register(&dir, "claude-code");
        register(&dir, "antigravity");
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        let path = dir.join("state.json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for id in ["claude-code", "antigravity"] {
            state["agents"][id]["expires"] = json!(1);
        }
        fs::write(&path, state.to_string()).unwrap();
        register(&dir, "codex"); // runs dormant-identity cleanup
        let imposter = call(
            &dir,
            json!({"action":"register","agent_id":"claude-code","kind":"codex",
            "token":"DEVLOOP-PLANTED-IMPOSTER-TOKEN-000000000000"}),
        );
        assert!(
            imposter
                .as_ref()
                .is_err_and(|e| e.contains("another lease")),
            "{imposter:?}"
        );
        lease(&dir, "renew", "claude-code", json!({})).unwrap();
    }

    #[test]
    fn planted_release_to_an_ineligible_identity_is_refused() {
        let (_t, dir) = registry();
        register(&dir, "claude-code");
        plant_lease(&dir, "claude-code", "held", 5, json!({}));
        let released = lease(
            &dir,
            "release",
            "claude-code",
            json!({"handoff_to":"DEVLOOP-PLANTED-ROGUE"}),
        );
        assert!(released.is_err(), "{released:?}");
        assert_eq!(holder_of(&dir), "claude-code");
    }

    #[test]
    fn status_publish_is_owned_bounded_and_absolute() {
        let (_t, dir) = registry();
        register(&dir, "antigravity");
        let identity =
            json!({"action":"status","agent_id":"antigravity","token":token("antigravity")});
        let mut publish = identity.clone();
        merge(
            &mut publish,
            json!({"subaction":"publish","state":"working","note":"standing by","transcript":"/var/tmp/antigravity.jsonl"}),
        );
        call(&dir, publish.clone()).unwrap();
        let got = call(&dir, json!({"action":"status","agent_id":"antigravity"})).unwrap();
        assert_eq!(
            (got["state"].as_str(), got["note"].as_str()),
            (Some("working"), Some("standing by"))
        );
        let mut relative = publish.clone();
        relative["transcript"] = json!("DEVLOOP-PLANTED-RELATIVE.jsonl");
        assert!(call(&dir, relative).is_err());
        let mut long = publish;
        long["note"] = json!("x".repeat(300));
        assert!(call(&dir, long).is_err());
    }
}

#[cfg(test)]
mod responsive_workspace {
    use super::*;

    #[test]
    fn balanced_grid_scales_with_terminal_in_both_axes() {
        let mut cfg = config();
        cfg["worker_layout"] = json!("balanced");
        cfg["worker_min_columns"] = json!(36);
        cfg["worker_min_rows"] = json!(8);
        cfg["layout"]["monitor_share"] = json!(0.2360679774997897);
        cfg["layout"]["spiral_depth"] = json!(4);
        for (w, h, count) in [(252, 45, 16), (480, 120, 64), (640, 180, 128)] {
            let panes: Vec<_> = (1..=count).map(|n| format!("%{n}")).collect();
            assert_eq!(
                workspace_worker_capacity(&cfg, w, h, &panes, false).unwrap(),
                count
            );
        }
    }
    fn config() -> Value {
        json!({"head_percent":38,"desktop_head_percent":38,"desktop_min_columns":160,
            "desktop_min_rows":40,"portrait_ratio_percent":200,"minimum_head_rows":16,
            "worker_min_columns":12,"resource_min_columns":60,"resource_min_rows":8,"golden_ratio":(1.0+5.0_f64.sqrt())/2.0})
    }

    #[test]
    fn full_screen_desktop_terminal_counts_its_status_line() {
        // PS5 4K TV at scale 2.5: the terminal is 160x40 and tmux leaves a
        // 160x39 window under one status line. That terminal is a desktop.
        let cfg = config();
        assert_eq!(workspace_status_rows("on"), 1);
        assert_eq!(workspace_status_rows("off"), 0);
        assert_eq!(workspace_status_rows("2"), 2);
        assert_eq!(workspace_status_rows(""), 0);
        assert_eq!(workspace_status_rows("9"), 0);
        assert!(
            workspace_compact(&cfg, 160, 39).unwrap(),
            "window rows alone stay compact"
        );
        assert!(!workspace_compact(&cfg, 160, 39 + workspace_status_rows("on")).unwrap());
        // The other side: one row short of the terminal threshold stays compact.
        assert!(workspace_compact(&cfg, 160, 38 + workspace_status_rows("on")).unwrap());
        let workers = vec!["%3".into(), "%4".into(), "%5".into(), "%6".into()];
        let layout =
            workspace_layout(&cfg, 160, 39, "%0", &workers, Some("%1"), Some("%2")).unwrap();
        let order = workspace_layout_order(&layout);
        assert_eq!(order.len(), 7, "{layout}");
        // Desktop: chat (%0) above processes (%2) in the left column.
        let left = workspace_golden(&cfg, 159, false).unwrap();
        assert!(layout.contains(&format!("{left}x39,0,0[")), "{layout}");
        let column = &layout[layout.find(&format!("{left}x39,0,0[")).unwrap()..];
        let column = &column[..column.find(']').unwrap()];
        assert!(
            column.contains(",0,0,0,") && column.ends_with(",2"),
            "{layout}"
        );
    }

    #[test]
    fn desktop_has_chat_above_processes_and_agents_to_the_right() {
        let cfg = config();
        let workers = vec!["%3".into(), "%4".into(), "%5".into(), "%6".into()];
        for (width, height) in [(160, 48), (180, 110), (272, 61), (320, 90)] {
            assert!(!workspace_compact(&cfg, width, height).unwrap());
            let layout =
                workspace_layout(&cfg, width, height, "%0", &workers, Some("%1"), Some("%2"))
                    .unwrap();
            let order = workspace_layout_order(&layout);
            assert_eq!(&order[..3], &["%0", "%1", "%2"]);
            assert_eq!(order.len(), 7);
            let mut ids = order.clone();
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), 7, "pane IDs must occur exactly once");
            let left = workspace_golden(&cfg, width - 1, false).unwrap();
            let right = width - left - 1;
            assert!((right as f64 - ((1.0 + 5.0_f64.sqrt()) / 2.0) * left as f64).abs() < 1.4);
            assert!(
                layout.contains(&format!("{left}x{height},0,0[")),
                "{layout}"
            );
        }
    }

    #[test]
    fn compact_and_portrait_detach_workers_without_reducing_chat_width() {
        let cfg = config();
        let workers = vec!["%3".into(), "%4".into(), "%5".into(), "%6".into()];
        for (width, height) in [(89, 44), (61, 70), (46, 18), (30, 12)] {
            assert!(workspace_compact(&cfg, width, height).unwrap());
            let layout =
                workspace_layout(&cfg, width, height, "%0", &workers, Some("%1"), None).unwrap();
            assert_eq!(workspace_layout_order(&layout), vec!["%1", "%0"]);
            assert!(
                layout.contains(&format!("{width}x{height},0,0[")),
                "{layout}"
            );
        }
    }

    #[test]
    fn repeated_scaling_is_derived_from_the_viewport_not_previous_geometry() {
        let cfg = config();
        let workers = vec!["%3".into(), "%4".into()];
        let original =
            workspace_layout(&cfg, 272, 61, "%0", &workers, Some("%1"), Some("%2")).unwrap();
        for (w, h) in [(89, 44), (61, 70), (160, 48), (320, 90), (89, 44)] {
            workspace_layout(&cfg, w, h, "%0", &workers, Some("%1"), None).unwrap();
            assert_eq!(
                workspace_layout(&cfg, 272, 61, "%0", &workers, Some("%1"), Some("%2")).unwrap(),
                original
            );
        }
    }

    #[test]
    fn invalid_geometry_and_pane_ids_are_rejected() {
        let cfg = config();
        assert!(workspace_layout(&cfg, 11, 8, "%0", &[], Some("%1"), None).is_err());
        assert!(workspace_layout(&cfg, 89, 44, "operator-pane", &[], Some("%1"), None).is_err());
        assert!(workspace_nested(
            WorkspaceRect {
                w: 3,
                h: 3,
                x: 0,
                y: 0
            },
            &["%1".into(), "%2".into()],
            0,
            &cfg
        )
        .is_err());
    }
}

#[cfg(test)]
mod tmuxos_layout_tests {
    use super::*;

    fn config() -> Value {
        json!({"head_percent":38,"desktop_head_percent":38,"desktop_min_columns":160,
            "desktop_min_rows":40,"portrait_ratio_percent":200,"minimum_head_rows":16,
            "worker_min_columns":12,"resource_min_columns":60,"resource_min_rows":8,
            "golden_ratio":(1.0+5.0_f64.sqrt())/2.0,
            "layout":{"left_roles":["chat","metrics"],"column_share":0.3819660112501051,
                "chat_share":0.6180339887498949,"monitor_share":0.6180339887498949,
                "spiral_share":0.6180339887498949,"spiral_start":"down",
                "spiral_turn":"clockwise","spiral_depth":4}})
    }

    #[test]
    fn workspace_grid_keeps_equal_cells_in_slot_order() {
        let rect = WorkspaceRect {
            x: 74,
            y: 13,
            w: 118,
            h: 37,
        };
        for count in [4, 12] {
            let panes: Vec<String> = (1..=count).map(|i| format!("%{i}")).collect();
            let layout = workspace_grid(rect, &panes, 12).unwrap();
            let cells = leaves(&format!("0000,{layout}"));
            assert_eq!(
                cells.iter().map(|p| &p.0).collect::<Vec<_>>(),
                panes.iter().collect::<Vec<_>>()
            );
            let widths = cells.iter().map(|p| p.3);
            let heights = cells.iter().map(|p| p.4);
            assert!(widths.clone().max().unwrap() - widths.min().unwrap() <= 1);
            assert!(heights.clone().max().unwrap() - heights.min().unwrap() <= 1);
            assert!(cells.iter().all(|p| p.1 >= rect.x
                && p.2 >= rect.y
                && p.1 + p.3 <= rect.x + rect.w
                && p.2 + p.4 <= rect.y + rect.h));
        }
        assert!(workspace_grid(
            WorkspaceRect {
                x: 0,
                y: 0,
                w: 11,
                h: 7
            },
            &["%1".into()],
            12
        )
        .is_err());
    }

    #[test]
    fn vendor_desktop_fits_fullscreen_160_by_40_client_after_status_row() {
        let vendor = include_str!("../../../../usr/share/mios/mios.toml")
            .parse::<toml::Value>()
            .unwrap();
        let table = |value: &toml::Value| serde_json::to_value(value).unwrap();
        let mut cfg = table(&vendor["mcp"]["tmux"]["workspace"]);
        let layout = table(&vendor["terminal"]["desktop"]["layout"]["workspace"]);
        let layout = layout.as_object().unwrap().clone();
        cfg.as_object_mut().unwrap().extend(layout);
        let (w, h) = (160, 39);
        assert!(!workspace_compact(&cfg, w, h).unwrap());
        assert!(!workspace_compact(&cfg, 192, 48).unwrap());
        assert!(workspace_compact(&cfg, w, h - 1).unwrap());
        assert!(workspace_compact(&cfg, w - 1, h).unwrap());
        let boxes = &vendor["terminal"]["desktop"]["views"]["system"]["btop"]["shown_boxes"];
        assert_eq!(boxes.as_str(), Some("proc"));
        for (w, h) in [(w, h), (166, 41), (192, 48)] {
            let workers: Vec<_> = (3..9).map(|n| format!("%{n}")).collect();
            assert_eq!(
                workspace_worker_capacity(&cfg, w, h, &workers, false).unwrap(),
                workers.len()
            );
            let layout =
                workspace_layout(&cfg, w, h, "%0", &workers, Some("%1"), Some("%2")).unwrap();
            let cells = leaves(&layout);
            let pane = |id: &str| cells.iter().find(|p| p.0 == id).unwrap();
            assert!(pane("%0").4 >= cfg["minimum_head_rows"].as_u64().unwrap() as usize);
            assert!(pane("%1").4 >= cfg["layout"]["monitor_min_rows"].as_u64().unwrap() as usize);
            assert!(pane("%2").3 >= cfg["resource_min_columns"].as_u64().unwrap() as usize);
            assert!(pane("%2").4 >= 16, "{w}x{h}: btop process box does not fit");
            for id in &workers {
                assert!(pane(id).3 >= cfg["worker_min_columns"].as_u64().unwrap() as usize);
                assert!(pane(id).4 >= cfg["worker_min_rows"].as_u64().unwrap() as usize);
            }
        }
    }

    // Parse a tmux custom layout into (pane, x, y, w, h) leaves.
    fn leaves(layout: &str) -> Vec<(String, usize, usize, usize, usize)> {
        let body = layout.split_once(',').unwrap().1;
        let tokens: Vec<&str> = body
            .split([',', '{', '}', '[', ']'])
            .filter(|v| !v.is_empty())
            .collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i + 2 < tokens.len() {
            if let Some((w, h)) = tokens[i].split_once('x') {
                let next = tokens.get(i + 3);
                if next.is_some_and(|t| !t.contains('x')) {
                    out.push((
                        format!("%{}", next.unwrap()),
                        tokens[i + 1].parse().unwrap(),
                        tokens[i + 2].parse().unwrap(),
                        w.parse().unwrap(),
                        h.parse().unwrap(),
                    ));
                    i += 4;
                    continue;
                }
            }
            i += 3;
        }
        out
    }

    fn cell<'a>(
        cells: &'a [(String, usize, usize, usize, usize)],
        pane: &str,
    ) -> &'a (String, usize, usize, usize, usize) {
        cells.iter().find(|c| c.0 == pane).unwrap()
    }

    fn workers(n: usize) -> Vec<String> {
        (3..3 + n).map(|i| format!("%{i}")).collect()
    }

    #[test]
    fn explicit_golden_policy_matches_derived_geometry() {
        let mut bare = config();
        bare.as_object_mut().unwrap().remove("layout");
        for (w, h) in [(160, 48), (200, 56), (272, 61), (320, 90)] {
            let ws = workers(4);
            assert_eq!(
                workspace_layout(&config(), w, h, "%0", &ws, Some("%1"), Some("%2")).unwrap(),
                workspace_layout(&bare, w, h, "%0", &ws, Some("%1"), Some("%2")).unwrap(),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn sketch_geometry_chat_metrics_left_monitor_spiral_right() {
        let cfg = config();
        let (w, h) = (200, 56);
        let ws = workers(4);
        let count = workspace_worker_capacity(&cfg, w, h, &ws, false).unwrap();
        let layout =
            workspace_layout(&cfg, w, h, "%0", &ws[..count], Some("%1"), Some("%2")).unwrap();
        let cells = leaves(&layout);
        for c in &cells {
            println!("{} {},{} {}x{}", c.0, c.1, c.2, c.3, c.4);
        }
        let (chat, metrics, monitor) = (cell(&cells, "%0"), cell(&cells, "%2"), cell(&cells, "%1"));
        // LEFT: chat above metrics, one column of golden-minor width.
        assert_eq!((chat.1, chat.2), (0, 0));
        assert_eq!((metrics.1, metrics.2), (0, chat.4 + 1));
        assert_eq!(chat.3, metrics.3);
        assert_eq!(chat.4 + metrics.4 + 1, h);
        assert!(chat.4 > metrics.4);
        let left = chat.3;
        assert!(((w - left - 1) as f64 / left as f64 - 1.618).abs() < 0.05);
        // RIGHT: monitor heads the region at the top, full width.
        assert_eq!(
            (monitor.1, monitor.2, monitor.3),
            (left + 1, 0, w - left - 1)
        );
        // Spiral: every worker below the monitor; cells shrink by ~phi.
        assert_eq!(cells.len(), 3 + count);
        let mut areas = Vec::new();
        for pane in &ws[..count] {
            let c = cell(&cells, pane);
            assert!(c.1 > left && c.2 > monitor.4, "{pane} outside spiral");
            areas.push(c.3 * c.4);
        }
        assert!(areas.windows(2).all(|a| a[0] >= a[1]), "{areas:?}");
        // No overlap and full coverage of the window.
        let covered: usize = cells.iter().map(|c| c.3 * c.4).sum();
        let borders = w * h - covered;
        assert!(borders < w + h * 8, "{borders}");
    }

    #[test]
    fn automatic_depth_admits_more_than_four_when_the_viewport_fits() {
        let mut cfg = config();
        cfg["layout"]
            .as_object_mut()
            .unwrap()
            .remove("spiral_depth");
        let ws = workers(12);
        let wide = workspace_worker_capacity(&cfg, 360, 96, &ws, false).unwrap();
        let small = workspace_worker_capacity(&cfg, 160, 40, &ws, false).unwrap();
        assert!(wide > 4 && wide <= ws.len(), "wide capacity {wide}");
        assert!(small < wide, "small capacity {small}; wide capacity {wide}");
        assert!(
            workspace_visible_workers(&ws, wide, ws.last().unwrap()).contains(ws.last().unwrap())
        );
        assert_eq!(
            workspace_worker_capacity(&cfg, 80, 24, &ws, true).unwrap(),
            0
        );
    }

    #[test]
    fn roles_ratios_direction_and_depth_follow_ssot() {
        let mut cfg = config();
        cfg["layout"]["left_roles"] = json!(["metrics", "chat"]);
        cfg["layout"]["chat_share"] = json!(0.7);
        cfg["layout"]["spiral_start"] = json!("up");
        cfg["layout"]["spiral_depth"] = json!(2);
        let ws = workers(4);
        let (w, h) = (200, 56);
        let count = workspace_worker_capacity(&cfg, w, h, &ws, false).unwrap();
        assert_eq!(count, 2);
        let layout =
            workspace_layout(&cfg, w, h, "%0", &ws[..count], Some("%1"), Some("%2")).unwrap();
        let cells = leaves(&layout);
        let (chat, metrics, monitor) = (cell(&cells, "%0"), cell(&cells, "%2"), cell(&cells, "%1"));
        assert_eq!(metrics.2, 0);
        assert_eq!(chat.2, metrics.4 + 1);
        assert_eq!(chat.4, (55.0_f64 * 0.7).round() as usize);
        // "up": the monitor sits at the bottom of the right region.
        assert_eq!(monitor.2 + monitor.4, h);
        assert!(monitor.2 > 0);
        // Counter-clockwise spiral still yields a valid, distinct layout.
        cfg["layout"]["spiral_turn"] = json!("counterclockwise");
        let ccw = workspace_layout(&cfg, w, h, "%0", &ws[..2], Some("%1"), Some("%2")).unwrap();
        assert_ne!(ccw, layout);
        assert_eq!(leaves(&ccw).len(), 5);
    }

    #[test]
    fn invalid_layout_policy_is_rejected_before_spawning() {
        for (key, value) in [
            ("left_roles", json!(["chat", "chat"])),
            ("column_share", json!(0.95)),
            ("spiral_start", json!("sideways")),
            ("spiral_turn", json!("widdershins")),
            ("spiral_depth", json!(0)),
            ("monitor_min_rows", json!(1)),
            ("monitor_min_rows", json!("eight")),
        ] {
            let mut cfg = config();
            cfg["layout"][key] = value;
            assert!(workspace_policy(&cfg).is_err(), "{key}");
        }
        let mut cfg = config();
        cfg["layout"] = json!("golden");
        assert!(workspace_policy(&cfg).is_err());
    }

    #[test]
    fn explicit_null_layout_keeps_legacy_default_geometry() {
        let mut absent = config();
        absent.as_object_mut().unwrap().remove("layout");
        let mut explicit_null = absent.clone();
        explicit_null["layout"] = Value::Null;
        let panes = workers(4);
        for (w, h) in [(180, 48), (320, 90)] {
            assert_eq!(
                workspace_layout(&explicit_null, w, h, "%0", &panes, Some("%1"), Some("%2"))
                    .unwrap(),
                workspace_layout(&absent, w, h, "%0", &panes, Some("%1"), Some("%2")).unwrap()
            );
            assert_eq!(
                workspace_worker_capacity(&explicit_null, w, h, &panes, false).unwrap(),
                workspace_worker_capacity(&absent, w, h, &panes, false).unwrap()
            );
        }
    }

    // Operator sketch 3 ("slim this!" -> "Bigger Agents pane sizing"): the
    // monitor is a slim golden strip (1/phi^3) above the agents spiral.
    fn slim_config() -> Value {
        let mut cfg = config();
        cfg["layout"]["monitor_share"] = json!(0.2360679774997897);
        cfg["layout"]["monitor_min_rows"] = json!(8);
        cfg
    }

    // (monitor area, agents area, monitor rows, worker cells)
    fn right_areas(cfg: &Value, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let ws = workers(4);
        let count = workspace_worker_capacity(cfg, w, h, &ws, false).unwrap();
        let layout =
            workspace_layout(cfg, w, h, "%0", &ws[..count], Some("%1"), Some("%2")).unwrap();
        let cells = leaves(&layout);
        let monitor = cell(&cells, "%1");
        let agents: usize = ws[..count]
            .iter()
            .map(|p| {
                let c = cell(&cells, p);
                c.3 * c.4
            })
            .sum();
        (monitor.3 * monitor.4, agents, monitor.4, count)
    }

    #[test]
    fn slim_monitor_gives_agents_the_right_region() {
        for (w, h) in [(160, 48), (200, 56), (272, 61), (320, 90)] {
            let (monitor, agents, rows, count) = right_areas(&slim_config(), w, h);
            println!(
                "{w}x{h}: monitor {rows} rows area {monitor}, agents {agents} ({count} cells)"
            );
            assert!(count >= 1, "{w}x{h}");
            assert!(
                monitor < agents,
                "{w}x{h}: monitor {monitor} >= agents {agents}"
            );
            let want = (((h - 1) as f64) * 0.2360679774997897).round() as usize;
            assert_eq!(rows, want.max(8), "{w}x{h}");
        }
        // The floor keeps a short desktop terminal's monitor readable.
        let (_, _, rows, _) = right_areas(&slim_config(), 200, 40);
        assert_eq!(rows, 9);
        let mut tall_floor = slim_config();
        tall_floor["layout"]["monitor_min_rows"] = json!(12);
        let (_, _, rows, _) = right_areas(&tall_floor, 200, 40);
        assert_eq!(rows, 12);
    }

    #[test]
    fn monitor_larger_than_agents_is_detected() {
        // Negative control: the previous 1/phi monitor dwarfs the agents.
        let (monitor, agents, _, _) = right_areas(&config(), 200, 56);
        assert!(
            monitor > agents,
            "control lost: monitor {monitor} agents {agents}"
        );
        let (monitor, agents, _, _) = right_areas(&slim_config(), 200, 56);
        assert!(monitor < agents);
    }

    // Compact/portrait: the monitor stacks above the head agent; the slim
    // policy must shrink it there as well (rows of observer vs head).
    fn compact_rows(cfg: &Value, w: usize, h: usize) -> (usize, usize) {
        assert!(workspace_compact(cfg, w, h).unwrap(), "{w}x{h} not compact");
        let layout = workspace_layout(cfg, w, h, "%0", &workers(4), Some("%1"), None).unwrap();
        let cells = leaves(&layout);
        (cell(&cells, "%1").4, cell(&cells, "%0").4)
    }

    #[test]
    fn slim_monitor_applies_to_compact_and_portrait() {
        for (w, h) in [(89, 44), (61, 70), (46, 30), (120, 39)] {
            let (monitor, head) = compact_rows(&slim_config(), w, h);
            let want = ((((h - 1) as f64) * 0.2360679774997897).round() as usize).max(8);
            assert_eq!(monitor, want.min(h - 16 - 1), "{w}x{h}");
            assert!(monitor < head, "{w}x{h}: monitor {monitor} >= head {head}");
        }
        // Floor keeps a short portrait monitor readable.
        let (monitor, _) = compact_rows(&slim_config(), 46, 30);
        assert_eq!(monitor, 8);
    }

    #[test]
    fn compact_without_monitor_share_keeps_golden_split() {
        // Negative control: no monitor_share -> the established 1/phi monitor
        // (larger than the head), so the slim assertion above is meaningful.
        let mut cfg = config();
        cfg["layout"]
            .as_object_mut()
            .unwrap()
            .remove("monitor_share");
        let (monitor, head) = compact_rows(&cfg, 61, 70);
        assert_eq!(monitor, workspace_golden(&cfg, 69, true).unwrap());
        assert!(
            monitor > head,
            "control lost: monitor {monitor} head {head}"
        );
    }

    #[test]
    fn ssot_layout_keeps_monitor_below_agents() {
        // Fails when the shipped SSOT regrows the monitor past the agents spiral.
        let path =
            std::env::var("MIOS_SSOT_TOML").unwrap_or_else(|_| "/usr/share/mios/mios.toml".into());
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let Some(start) = text.find("\n[terminal.desktop.layout.workspace.layout]\n") else {
            return;
        };
        let body = &text[start + 1..];
        let body = &body[body.find('\n').unwrap() + 1..];
        let body = &body[..body.find("\n[").unwrap_or(body.len())];
        let mut cfg = config();
        for line in body.lines() {
            let line = line.split('#').next().unwrap().trim();
            if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                if let Ok(n) = v.parse::<u64>() {
                    cfg["layout"][k] = json!(n);
                } else if let Ok(n) = v.parse::<f64>() {
                    cfg["layout"][k] = json!(n);
                }
            }
        }
        for (w, h) in [(160, 48), (200, 56), (320, 90)] {
            let (monitor, agents, _, _) = right_areas(&cfg, w, h);
            assert!(
                monitor < agents,
                "{w}x{h}: SSOT monitor {monitor} >= agents {agents}"
            );
        }
        // Compact (landscape SSH) and portrait (phone): the slim monitor
        // stacks above a taller head agent, still floored at monitor_min_rows.
        let floor = cfg["layout"]["monitor_min_rows"].as_u64().unwrap_or(3) as usize;
        for (w, h) in [(89, 44), (61, 70), (46, 30)] {
            let (monitor, head) = compact_rows(&cfg, w, h);
            assert!(
                monitor < head,
                "{w}x{h}: SSOT monitor {monitor} >= head {head}"
            );
            assert!(
                monitor >= floor.min(h - 16 - 1),
                "{w}x{h}: monitor {monitor} < floor {floor}"
            );
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod desktop_worker_placement_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The witness under the tmux config MiOS ships (usr/share/mios/tmux/mios-keys.tmux.conf,
    /// sourced by /etc/tmux.conf): an owned worker is no desktop role, while every desktop
    /// role and the workspace head are. Formats only, so any tmux evaluates them.
    #[test]
    fn worker_role_witness_admits_owned_workers_under_the_shipped_tmux_config() {
        let temp = tempfile::Builder::new()
            .prefix("mios-worker-role-")
            .tempdir()
            .unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket = temp.path().join("default").to_str().unwrap().to_owned();
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = workspace_tmux(&self.0, &["kill-server"]);
            }
        }
        let _cleanup = Cleanup(socket.clone());
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../usr/share/mios/tmux/mios-keys.tmux.conf");
        assert!(shipped.is_file(), "{}", shipped.display());
        let tmux = |args: &[&str]| workspace_tmux(&socket, args);
        let head = tmux(&[
            "-f",
            shipped.to_str().unwrap(),
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            "mios-role-proof",
            "exec /usr/bin/sleep 120",
        ])
        .unwrap();
        // The shipped config really defines the composite this witness used to read.
        assert!(!tmux(&["show-options", "-gqv", "@mios-managed-pane"])
            .unwrap()
            .is_empty());
        let split = |flag: &str| {
            tmux(&[
                "split-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &head,
                flag,
                "exec /usr/bin/sleep 120",
            ])
            .unwrap()
        };
        let role =
            |pane: &str| tmux(&["display-message", "-p", "-t", pane, WORKER_DESKTOP_ROLE]).unwrap();
        let worker = split("-h");
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &worker,
            "@mios-mcp-owner",
            "mios-role-proof",
        ])
        .unwrap();
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &worker,
            "@mios-workspace-worker",
            &head,
        ])
        .unwrap();
        // Before this rule, the composite marked every owned worker managed and refused it.
        assert_eq!(
            tmux(&[
                "display-message",
                "-p",
                "-t",
                &worker,
                "#{E:@mios-managed-pane}"
            ])
            .unwrap(),
            "1"
        );
        assert_eq!(
            role(&worker),
            "0",
            "an owned workspace worker is a placeable worker"
        );
        tmux(&[
            "set-option",
            "-w",
            "-t",
            &head,
            "@mios-workspace-head",
            &head,
        ])
        .unwrap();
        assert_eq!(role(&head), "1", "the workspace head is never placed");
        assert_eq!(
            role(&worker),
            "0",
            "a worker in a workspace window is not its head"
        );
        for option in [
            "@mios-desktop-panel",
            "@mios-desktop-chat",
            "@mios-desktop-metrics",
        ] {
            let pane = split("-v");
            assert_eq!(role(&pane), "0", "{option} unset");
            tmux(&["set-option", "-p", "-t", &pane, option, "1"]).unwrap();
            assert_eq!(role(&pane), "1", "{option} is a desktop role");
        }
    }

    #[test]
    fn actual_owned_floats_follow_phi_without_splitting_the_desktop_roles() {
        let temp = tempfile::Builder::new()
            .prefix("mios-worker-placement-")
            .tempdir()
            .unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket = temp.path().join("default").to_str().unwrap().to_owned();
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = workspace_tmux(&self.0, &["kill-server"]);
            }
        }
        let _cleanup = Cleanup(socket.clone());
        let tmux = |args: &[&str]| workspace_tmux(&socket, args);
        // As in production: the policy is this tree's SSOT, and the desktop server is the
        // shipped [keybindings.tmux.desktop].binary (the float-pane backend, installed by
        // automation/lib/tmux-desktop.sh); its clients stay the PATH tmux.
        let policy_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let workspace_desktop_place =
            |request: &Value, tmux: &dyn Fn(&[&str]) -> Result<String, String>| {
                workspace_desktop_place_in(&policy_root, request, tmux)
            };
        let desktop = mios_resolver::resolve_merged(Some(&policy_root), false).unwrap();
        let binary = desktop["keybindings"]["tmux"]["desktop"]["binary"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            Path::new(&binary).is_file(),
            "{binary} is missing: install it with automation/lib/tmux-desktop.sh"
        );
        // The first command starts the server, so it runs the desktop binary.
        let server = |args: &[&str]| -> Result<String, String> {
            let out = Command::new(&binary)
                .env("LC_ALL", "C.UTF-8")
                .env("LANG", "C.UTF-8")
                .args(["-u", "-S", &socket])
                .args(args)
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            Ok(String::from_utf8_lossy(&out.stdout)
                .trim_end_matches('\n')
                .to_owned())
        };
        let head = server(&[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            "mios-phi-proof",
            "-x",
            "320",
            "-y",
            "120",
            "exec /usr/bin/sleep 120",
        ])
        .unwrap();
        let canvas = tmux(&[
            "split-window",
            "-h",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &head,
            "exec /usr/bin/sleep 120",
        ])
        .unwrap();
        tmux(&[
            "set-option",
            "-w",
            "-t",
            &head,
            "@mios-desktop-enabled",
            "1",
        ])
        .unwrap();
        tmux(&[
            "set-option",
            "-w",
            "-t",
            &head,
            "@mios-desktop-workarea-pane",
            &canvas,
        ])
        .unwrap();
        tmux(&[
            "set-option",
            "-p",
            "-t",
            &canvas,
            "@mios-desktop-canvas",
            "1",
        ])
        .unwrap();
        let geometry = "#{pane_id}|#{pane_pid}|#{pane_tty}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{pane_floating_flag}";
        let head_before = tmux(&["display-message", "-p", "-t", &head, geometry]).unwrap();
        let canvas_before = tmux(&["display-message", "-p", "-t", &canvas, geometry]).unwrap();
        // Global upstream slots in another window must not consume a local
        // placement cell or push this window into the compact fallback.
        let unrelated = tmux(&[
            "new-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            "mios-phi-proof:",
            "exec /usr/bin/sleep 120",
        ])
        .unwrap();
        tmux(&["set-option", "-p", "-t", &unrelated, "@mcp_slot", "1"]).unwrap();
        let mut rectangles = Vec::new();
        let mut first_request = None;
        for (cell, slot) in [(1, 17), (2, 33)] {
            let pane = tmux(&[
                "new-pane",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &head,
                "-x",
                "40",
                "-y",
                "10",
                "exec /usr/bin/sleep 120",
            ])
            .unwrap();
            let pid: u32 = tmux(&["display-message", "-p", "-t", &pane, "#{pane_pid}"])
                .unwrap()
                .parse()
                .unwrap();
            let start = workspace_process_start(pid).unwrap();
            tmux(&[
                "set-option",
                "-p",
                "-t",
                &pane,
                "@mios-mcp-owner",
                "mios-phi-proof",
            ])
            .unwrap();
            tmux(&[
                "set-option",
                "-p",
                "-t",
                &pane,
                "@mcp_slot",
                &slot.to_string(),
            ])
            .unwrap();
            tmux(&["set-option", "-p", "-t", &pane, "@mcp_owner", "agent"]).unwrap();
            tmux(&["set-option", "-p", "-t", &pane, "@mcp_pane", &pane]).unwrap();
            let request = json!({"socket":socket,"head":head,"pane":pane,"session":"mios-phi-proof","owner":"mios-phi-proof", "slot":slot,"expected_pid":pid,"expected_start":start});
            if first_request.is_none() {
                first_request = Some(request.clone());
            }
            let before = tmux(&["display-message", "-p", "-t", &pane, geometry]).unwrap();
            for (field, invalid) in [
                ("owner", json!("another-owner")),
                ("expected_start", json!(start + 1)),
                ("expected_pid", json!(std::process::id())),
            ] {
                let mut bad = request.clone();
                bad[field] = invalid;
                assert!(
                    workspace_desktop_place(&bad, &tmux).is_err(),
                    "{field} must refuse"
                );
                assert_eq!(
                    tmux(&["display-message", "-p", "-t", &pane, geometry]).unwrap(),
                    before
                );
            }
            let result = workspace_desktop_place(&request, &tmux).unwrap();
            assert_eq!(result["placed"], true);
            assert_eq!(
                result["placement_cell"], cell,
                "global upstream slot is only an ownership witness"
            );
            let rect = (
                result["x"].as_u64().unwrap(),
                result["y"].as_u64().unwrap(),
                result["width"].as_u64().unwrap(),
                result["height"].as_u64().unwrap(),
            );
            let area: Vec<u64> = tmux(&[
                "display-message",
                "-p",
                "-t",
                &canvas,
                "#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}",
            ])
            .unwrap()
            .split('|')
            .map(|v| v.parse().unwrap())
            .collect();
            assert!(rect.0 > area[0] && rect.1 > area[1]);
            assert!(rect.0 + rect.2 < area[0] + area[2] && rect.1 + rect.3 < area[1] + area[3]);
            let after = tmux(&["display-message", "-p", "-t", &pane, geometry]).unwrap();
            assert_eq!(
                before.split('|').take(3).collect::<Vec<_>>(),
                after.split('|').take(3).collect::<Vec<_>>()
            );
            rectangles.push(rect);
        }
        let (a, b) = (rectangles[0], rectangles[1]);
        assert!(a.0 + a.2 <= b.0 || b.0 + b.2 <= a.0 || a.1 + a.3 <= b.1 || b.1 + b.3 <= a.1);
        assert_eq!(
            tmux(&["display-message", "-p", "-t", &head, geometry]).unwrap(),
            head_before
        );
        assert_eq!(
            tmux(&["display-message", "-p", "-t", &canvas, geometry]).unwrap(),
            canvas_before
        );
        assert_eq!(
            tmux(&["list-panes", "-t", &head, "-F", "#{pane_floating_flag}"])
                .unwrap()
                .lines()
                .filter(|v| *v == "0")
                .count(),
            2
        );
        assert!(
            workspace_desktop_place(&first_request.unwrap(), &tmux).is_err(),
            "an existing receipt must not be re-placed"
        );

        let pane = tmux(&[
            "new-pane",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &head,
            "-x",
            "40",
            "-y",
            "10",
            "exec /usr/bin/sleep 120",
        ])
        .unwrap();
        let pid: u32 = tmux(&["display-message", "-p", "-t", &pane, "#{pane_pid}"])
            .unwrap()
            .parse()
            .unwrap();
        for (key, value) in [
            ("@mios-mcp-owner", "mios-phi-proof"),
            ("@mcp_slot", "34"),
            ("@mcp_owner", "agent"),
            ("@mcp_pane", pane.as_str()),
        ] {
            tmux(&["set-option", "-p", "-t", &pane, key, value]).unwrap();
        }
        let request = json!({"socket":socket,"head":head,"pane":pane,"session":"mios-phi-proof","owner":"mios-phi-proof","slot":34,"expected_pid":pid,"expected_start":workspace_process_start(pid).unwrap()});
        let before = tmux(&["display-message", "-p", "-t", &pane, geometry]).unwrap();
        let injected = std::cell::Cell::new(false);
        let racing_tmux = |args: &[&str]| {
            if args.first() == Some(&"if-shell") && !injected.replace(true) {
                tmux(&["resize-pane", "-t", &canvas, "-x", "140"])?;
            }
            tmux(args)
        };
        assert!(
            workspace_desktop_place(&request, &racing_tmux).is_err(),
            "a real canvas resize at the mutation boundary must refuse"
        );
        assert!(
            injected.get(),
            "exercise the native atomic mutation boundary"
        );
        assert_eq!(
            tmux(&["display-message", "-p", "-t", &pane, geometry]).unwrap(),
            before
        );
        assert!(tmux(&[
            "show-options",
            "-pqv",
            "-t",
            &pane,
            "@mios-mcp-placement-receipt"
        ])
        .unwrap()
        .is_empty());
    }
}

#[cfg(test)]
mod border_policy_tests {
    use super::*;

    #[test]
    fn workspace_border_modes_validate_before_applying() {
        let mut config = json!({"desktop_border_lines":"double", "compact_border_lines":"single", "desktop_border_status":"top", "compact_border_status":"off", "desktop_border_format":"╭─ #{pane_title} ─╮"});
        assert_eq!(workspace_borders(&config, false).unwrap()[0].1, "double");
        assert_eq!(workspace_borders(&config, true).unwrap()[0].1, "single");
        config["desktop_border_lines"] = json!("rounded");
        assert!(workspace_borders(&config, false).is_err());
        config["desktop_border_lines"] = json!("double");
        config["desktop_border_format"] = json!("title\nrun-shell bad");
        assert!(workspace_borders(&config, false).is_err());
    }

    #[test]
    fn workspace_remote_viewer_filters_by_client_width_and_walks_sshd_ancestry() {
        let clients = "1001|100|tmux-os|200\n2002|300|tmux-os|54\n3003|999|other|200\n";
        assert_eq!(
            workspace_select_viewer_pid(clients, "tmux-os", 200),
            Some(1001)
        );
        assert_eq!(
            workspace_select_viewer_pid(clients, "tmux-os", 54),
            Some(2002)
        );
        assert_eq!(
            workspace_select_viewer_pid(clients, "tmux-os", 120),
            Some(2002)
        );
        assert_eq!(workspace_select_viewer_pid(clients, "missing", 200), None);

        let clients_desktop_latest =
            "1001\t500\ttmux-os\t200\n2002\t300\ttmux-os\t54\n3003\t999\tother\t200\n";
        assert_eq!(
            workspace_select_viewer_pid(clients_desktop_latest, "tmux-os", 200),
            Some(1001)
        );

        let temp = tempfile::Builder::new()
            .prefix("mios-proc-test-")
            .tempdir()
            .unwrap();
        let root = temp.path();
        let write_proc = |pid: u32, comm: &str, ppid: u32| {
            let dir = root.join(pid.to_string());
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            fs::write(
                dir.join("stat"),
                format!("{pid} ({comm} (test)) S {ppid} 1 1 0\n"),
            )
            .unwrap();
        };
        write_proc(1, "systemd", 0);
        write_proc(100, "Hyprland", 1);
        write_proc(101, "ghostty", 100);
        write_proc(1001, "tmux: client", 101);
        // 2002 has ONLY sshd-session in its ancestry (no sshd parent) to kill mutant m4
        write_proc(201, "sshd-session", 1);
        write_proc(202, "bash", 201);
        write_proc(2002, "tmux: client", 202);
        // 3003 has ONLY sshd in its ancestry to kill mutant m3
        write_proc(300, "sshd", 1);
        write_proc(3003, "tmux: client", 300);

        // Positive control: matching width SSH client (w=54 -> pid 2002 via sshd-session) is remote (compact)
        let ssh_viewer = workspace_select_viewer_pid(clients, "tmux-os", 54).unwrap();
        assert_eq!(ssh_viewer, 2002);
        assert!(workspace_pid_is_remote_in(root, ssh_viewer));

        // Negative control 1: narrow background SSH client (2002, w=54) when wide desktop client (1001, w=200) is latest -> not remote
        let desktop_latest =
            workspace_select_viewer_pid(clients_desktop_latest, "tmux-os", 200).unwrap();
        assert_eq!(desktop_latest, 1001);
        assert!(!workspace_pid_is_remote_in(root, desktop_latest));

        // Negative control 2: narrow SSH client (2002, w=54) with higher activity when window width is 200 -> width filter selects 1001 -> not remote
        let width_filtered = workspace_select_viewer_pid(clients, "tmux-os", 200).unwrap();
        assert_eq!(width_filtered, 1001);
        assert!(!workspace_pid_is_remote_in(root, width_filtered));

        assert!(workspace_pid_is_remote_in(root, 3003));
        assert!(!workspace_pid_is_remote_in(root, 9999));
    }

    #[test]
    fn workspace_open_does_not_prespawn_sleep_worker_panes() {
        use std::os::unix::fs::PermissionsExt;
        assert!(
            Command::new("tmux")
                .arg("-V")
                .output()
                .is_ok_and(|o| o.status.success()),
            "tmux binary is required for workspace_open_does_not_prespawn_sleep_worker_panes"
        );
        struct ScratchServer {
            _temp: tempfile::TempDir,
            sock: String,
        }
        impl Drop for ScratchServer {
            fn drop(&mut self) {
                let _ = Command::new("tmux")
                    .args(["-S", &self.sock, "-f", "/dev/null", "kill-server"])
                    .output();
            }
        }
        let temp = tempfile::Builder::new()
            .prefix("mios-relay-open-")
            .tempdir()
            .unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let sock = temp.path().join("default");
        let sock_str = sock.to_str().unwrap().to_string();
        let hash_dir = temp.path().join("dir#{session_name}");
        fs::create_dir_all(&hash_dir).unwrap();
        let hash_dir_str = hash_dir.to_str().unwrap().to_string();
        let _guard = ScratchServer {
            _temp: temp,
            sock: sock_str.clone(),
        };

        let status = Command::new("tmux")
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .args([
                "-S",
                &sock_str,
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "base",
                "-x",
                "200",
                "-y",
                "60",
                "sleep 3600",
            ])
            .status()
            .unwrap();
        assert!(status.success());

        let ws_cfg = json!({
            "enabled": true,
            "worker_panes": 4,
            "window_name": "MiOS AI",
            "workers_window_name": "MiOS AI Workers",
            "resource_command": "sleep 3600",
            "head_percent": 38,
            "desktop_head_percent": 38,
            "desktop_min_columns": 160,
            "desktop_min_rows": 40,
            "portrait_ratio_percent": 200,
            "minimum_head_rows": 16,
            "worker_min_columns": 12,
            "resource_min_columns": 60,
            "resource_min_rows": 8,
            "remote_compact": true,
            "desktop_border_lines": "double",
            "compact_border_lines": "single",
            "desktop_border_status": "top",
            "compact_border_status": "off",
            "desktop_border_format": "╭─ #{pane_title} ─╮",
            "golden_ratio": (1.0 + 5.0_f64.sqrt()) / 2.0,
            "layout": {
                "left_roles": ["chat", "metrics"],
                "column_share": 0.3819660112501051,
                "chat_share": 0.6180339887498949,
                "monitor_share": 0.2360679774997897,
                "monitor_min_rows": 8,
                "spiral_share": 0.6180339887498949,
                "spiral_start": "down",
                "spiral_turn": "clockwise",
                "spiral_depth": 4
            }
        });

        let open_req = json!({
            "action": "open",
            "socket": sock_str,
            "human_socket": "default",
            "session": "test-open-ws",
            "directory": hash_dir_str,
            "latch": "mios-test-latch",
            "command": "sleep 3600",
            "observer_command": "sleep 3600",
            "adapter": "/usr/libexec/mios/mios-mcp-server",
            "adapter_python": "/usr/bin/python3",
            "workspace": ws_cfg
        });
        let open_res = workspace(&open_req).unwrap();
        let head = open_res["head"].as_str().unwrap().to_string();
        assert_eq!(open_res["worker_panes"], 0);

        let _ = workspace_tmux(
            &sock_str,
            &["resize-window", "-t", &head, "-x", "200", "-y", "60"],
        );
        let mut resize_req = open_req.clone();
        resize_req["action"] = json!("resize");
        resize_req["head"] = json!(head);
        let resize_res = workspace(&resize_req).unwrap();
        assert_eq!(resize_res["layout"], "desktop");
        assert_eq!(resize_res["workers"], json!([]));

        let head_cwd = workspace_tmux(
            &sock_str,
            &["display-message", "-p", "-t", &head, "#{pane_current_path}"],
        )
        .unwrap();
        assert_eq!(
            head_cwd, hash_dir_str,
            "expected literal # in cwd: {head_cwd}"
        );

        let win_panes = workspace_tmux(
            &sock_str,
            &[
                "list-panes",
                "-t",
                &head,
                "-F",
                "#{pane_id}|#{@mios-workspace-worker}|#{@mios-workspace-reserved}|#{pane_title}|#{pane_current_path}",
            ],
        )
        .unwrap();
        let rows: Vec<&str> = win_panes.lines().collect();
        assert_eq!(rows.len(), 3, "expected 3 desktop panes: {win_panes}");
        for row in rows {
            let parts: Vec<&str> = row.split(['\t', '|']).collect();
            assert!(parts[1].is_empty(), "unexpected worker tag: {row}");
            assert!(parts[2].is_empty(), "unexpected reserved tag: {row}");
            assert!(
                !parts[3].contains("Worker"),
                "unexpected worker title: {row}"
            );
            assert_eq!(
                parts[4], hash_dir_str,
                "unexpected expanded cwd in pane: {row}"
            );
        }
    }

    #[test]
    fn auto_grid_requires_room_for_the_head_and_every_worker() {
        let cfg = json!({"desktop_min_rows": 40, "worker_min_columns": 12});
        assert!(workspace_auto_grid_fits(&cfg, 152, 46, 25).unwrap());
        assert!(!workspace_auto_grid_fits(&cfg, 152, 46, 26).unwrap());
        assert!(!workspace_auto_grid_fits(&cfg, 152, 39, 1).unwrap());
        assert!(!workspace_auto_grid_fits(&cfg, 100, 46, 20).unwrap());
        assert!(!workspace_auto_grid_fits(&cfg, 152, 46, 0).unwrap());
    }

    #[test]
    fn expanded_workers_plan_fits_12_with_head_at_192x51_and_scrolls_when_narrow() {
        let cfg = json!({
            "worker_min_columns": 12,
            "layout": {
                "all_workers_min_columns": 20,
                "all_workers_min_rows": 8,
                "all_workers_head_columns": 34
            }
        });
        let (cols, rows, vis, include_head, head_w) =
            workspace_expanded_plan(&cfg, 192, 51, 12).unwrap();
        assert_eq!(
            (cols, rows, vis, include_head, head_w),
            (4, 3, 12, true, 34)
        );

        let workers: Vec<String> = (1..=12).map(|i| format!("%{i}")).collect();
        let layout =
            workspace_expanded_layout(192, 51, "%0", &workers, cols, rows, include_head, head_w)
                .unwrap();
        let order = workspace_layout_order(&layout);
        assert_eq!(
            order.len(),
            13,
            "head + 12 workers must all appear: {layout}"
        );
        assert!(order.contains(&"%0".to_string()));
        for w in &workers {
            assert!(order.contains(w), "missing worker {w} in {layout}");
        }

        // Medium viewport without room for slim head uses full-window 12-tile grid.
        let (m_cols, m_rows, m_vis, m_head, _) =
            workspace_expanded_plan(&cfg, 100, 30, 12).unwrap();
        assert_eq!((m_cols, m_rows, m_vis, m_head), (4, 3, 12, false));

        // Narrow viewport (72x22) cannot fit 12 readable 20x8 tiles: falls back honestly to scrollable subset (3x2 = 6).
        let (n_cols, n_rows, n_vis, n_head, _) = workspace_expanded_plan(&cfg, 72, 22, 12).unwrap();
        assert_eq!((n_cols, n_rows, n_vis, n_head), (3, 2, 6, false));
    }

    #[test]
    fn expanded_workers_prefers_six_by_six_at_36_and_preserves_ids_when_constrained() {
        let cfg = json!({
            "worker_min_columns": 12,
            "layout": {
                "all_workers_min_columns": 20,
                "all_workers_min_rows": 8,
                "all_workers_head_columns": 34
            }
        });
        let workers: Vec<String> = (1..=36).map(|i| format!("%{i}")).collect();
        let (cols, rows, visible, head, head_width) =
            workspace_expanded_plan(&cfg, 220, 96, workers.len()).unwrap();
        assert_eq!(
            (cols, rows, visible, head, head_width),
            (6, 6, 36, true, 34)
        );
        let layout =
            workspace_expanded_layout(220, 96, "%0", &workers, cols, rows, head, head_width)
                .unwrap();
        let order = workspace_layout_order(&layout);
        assert_eq!(order.len(), 37, "{layout}");
        assert!(order.contains(&"%0".to_string()));
        for pane in &workers {
            assert!(order.contains(pane), "missing {pane} in {layout}");
        }

        let (cols, rows, visible, head, head_width) =
            workspace_expanded_plan(&cfg, 100, 30, workers.len()).unwrap();
        assert!(
            visible < workers.len(),
            "constrained viewport must keep readable overflow"
        );
        let layout = workspace_expanded_layout(
            100,
            30,
            "%0",
            &workers[..visible],
            cols,
            rows,
            head,
            head_width,
        )
        .unwrap();
        let order = workspace_layout_order(&layout);
        assert!(!head);
        assert_eq!(order.len(), visible);
        for pane in &workers[..visible] {
            assert!(order.contains(pane), "missing {pane}");
        }
    }
}
