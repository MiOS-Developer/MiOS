// AI-hint: Bounded cached operational HUD for tmux agent panes; reads local relay metadata only.
// AI-related: tools/native/mios-service-core/src/tmux_theme.rs, usr/share/mios/mios.toml [theme.tmux.presets.agent]
// AI-functions: main, collect, render
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Never pass relay bodies, labels, transcripts or credentials to tmux format evaluation.
fn text(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._-/+:*?".contains(*c))
        .take(64)
        .collect()
}

fn read(path: &Path, limit: u64) -> Option<Value> {
    if path.is_symlink() || !super::owned_path(path) {
        return None;
    }
    let f = File::open(path).ok()?;
    if !f.metadata().ok()?.is_file() || f.metadata().ok()?.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Output goes to an anonymous file: no pipe fill deadlock; timeout always reaps the child.
fn output(command: &mut Command, deadline: Instant) -> Option<String> {
    if Instant::now() >= deadline {
        return None;
    }
    let mut out = tempfile::tempfile().ok()?;
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(out.try_clone().ok()?)
        .spawn()
        .ok()?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                out.seek(SeekFrom::Start(0)).ok()?;
                let mut s = String::new();
                out.take(65536).read_to_string(&mut s).ok()?;
                return Some(s.trim_end().into());
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[derive(Clone)]
struct Settings {
    target: String,
    socket: String,
    directory: PathBuf,
    interval: u64,
    budget: u64,
    limit: u64,
    compact: bool,
}

impl Settings {
    fn parse(args: &[String]) -> Option<Self> {
        let target = args.get(2)?.clone();
        if target.is_empty()
            || target.starts_with('-')
            || target.len() > 160
            || !target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" %$._-".contains(&b))
        {
            return None;
        }
        let arg = |name: &str| args.windows(2).find(|p| p[0] == name).map(|p| p[1].clone());
        let socket = arg("--socket").or_else(|| {
            std::env::var("TMUX")
                .ok()?
                .rsplitn(3, ',')
                .nth(2)
                .map(str::to_owned)
        })?;
        if !Path::new(&socket).is_absolute() || !super::owned_path(Path::new(&socket)) {
            return None;
        }
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))?;
        // Standalone invocation uses the layered SSOT. Generated theme commands pass these values,
        // so the normal refresh path does not parse TOML.
        let doc = if arg("--state-directory").is_none()
            || arg("--interval").is_none()
            || arg("--budget-ms").is_none()
            || arg("--max-bytes").is_none()
        {
            Some(mios_resolver::resolve_merged(None, false).ok()?)
        } else {
            None
        };
        let val = |flag: &str, path: &[&str]| -> Option<String> {
            arg(flag).or_else(|| {
                let mut d = doc.as_ref()?;
                for key in path {
                    d = d.get(*key)?;
                }
                d.as_str()
                    .map(str::to_owned)
                    .or_else(|| d.as_integer().map(|n| n.to_string()))
            })
        };
        let directory = val("--state-directory", &["mcp", "agents", "state_directory"])?;
        if Path::new(&directory).is_absolute()
            || Path::new(&directory)
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return None;
        }
        let interval = val("--interval", &["theme", "tmux", "status_interval_s"])?
            .parse()
            .ok()?;
        let budget = val(
            "--budget-ms",
            &["theme", "tmux", "presets", "agent", "budget_ms"],
        )?
        .parse()
        .ok()?;
        let limit = val("--max-bytes", &["mcp", "agents", "max_state_bytes"])?
            .parse()
            .ok()?;
        if interval == 0 || !(10..=1000).contains(&budget) || limit == 0 {
            return None;
        }
        Some(Self {
            target,
            socket,
            directory: base.join(directory),
            interval,
            budget,
            limit,
            compact: args.iter().any(|s| s == "--compact"),
        })
    }
}

fn state(value: &str) -> &str {
    match value {
        "running" | "queued" | "waiting" | "blocked" | "parked" | "error" | "done" => value,
        "waiting sign-in" | "waiting-sign-in" | "waiting-signin" | "waiting-auth" => {
            "waiting sign-in"
        }
        "waiting-resume" => "blocked",
        _ => "unknown",
    }
}

fn age(timestamp: Option<u64>, now: u64) -> String {
    timestamp
        .filter(|t| *t <= now)
        .map(|t| format!("{}s", now - t))
        .unwrap_or_else(|| "?".into())
}

/// Fixed allowlist: arbitrary status notes and message contents never reach this function.
fn render(
    id: &str,
    agent: &Value,
    status: &Value,
    meta: &[&str],
    messages: &[Value],
    branch: &str,
    now: u64,
) -> Value {
    let get = |i| meta.get(i).copied().unwrap_or("");
    let state_value = if get(4).is_empty() {
        status["state"].as_str().unwrap_or("")
    } else {
        get(4)
    };
    let activity = state(state_value);
    let unread = messages
        .iter()
        .filter(|m| m["to"] == id && m["status"] == "queued")
        .count();
    let last = messages
        .iter()
        .filter(|m| m["to"] == id || m["from"] == id)
        .filter_map(|m| m["created"].as_u64())
        .max();
    let registered = agent.is_object();
    let online = agent["expires"].as_u64().unwrap_or(0) > now;
    let node = agent["node"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(get(3));
    let kind = agent["kind"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(get(2));
    let since = get(5)
        .parse::<u64>()
        .ok()
        .or_else(|| status.get("started_at").and_then(super::epoch_seconds));
    let permission = match get(6) {
        "read-only" | "workspace-write" | "full-access" | "sandboxed" | "restricted" => get(6),
        _ => "unknown",
    };
    let result = |v: &str| match v {
        "pass" | "fail" | "running" | "skipped" => v.to_owned(),
        _ => "unknown".into(),
    };
    let compact = format!("{} {} unread:{}", text(id), activity, unread);
    let wide = format!("{}@{} {} {} elapsed:{} relay:local reg:{} presence:{} unread:{} msg:{} permission:{} branch:{} test:{} build:{}",
        text(id), text(node), text(kind), activity, age(since, now), if registered {"yes"} else {"no"},
        if online {"online"} else {"offline"}, unread, age(last, now), permission, text(branch), result(get(7)), result(get(8)));
    json!({"wide":wide, "compact":compact})
}

fn collect(cfg: &Settings, now: u64, deadline: Instant) -> Option<Value> {
    // The relay is a transactional local file service. Missing/invalid state means unavailable.
    let state = read(&cfg.directory.join("state.json"), cfg.limit)?;
    let agents = state["agents"].as_object()?;
    let messages = state["messages"].as_array()?;
    let fmt = "#{session_name}|#{@mios-agent-id}|#{@mios-agent-kind}|#{@mios-agent-node}|#{@mios-agent-state}|#{@mios-agent-started-at}|#{@mios-agent-permission}|#{@mios-agent-test}|#{@mios-agent-build}|#{pane_current_path}";
    let row = output(
        Command::new("tmux").args([
            "-S",
            &cfg.socket,
            "display-message",
            "-p",
            "-t",
            &cfg.target,
            fmt,
        ]),
        deadline,
    )?;
    let meta: Vec<&str> = row.splitn(10, '|').collect();
    if meta.len() != 10 {
        return None;
    }
    let candidates: Vec<_> = agents
        .iter()
        .filter(|(_, a)| a["session_name"] == meta[0])
        .collect();
    // Never attribute another participant's mailbox to a pane with an ambiguous session.
    let id = if !meta[1].is_empty() {
        meta[1]
    } else if agents.contains_key(meta[0]) {
        meta[0]
    } else if candidates.len() == 1 {
        candidates[0].0.as_str()
    } else {
        &cfg.target
    };
    let agent = agents.get(id).unwrap_or(&Value::Null);
    let status = if super::identifier(id).is_ok() {
        read(&cfg.directory.join(format!("{id}.status.json")), cfg.limit)
    } else {
        None
    };
    let branch = output(
        Command::new("git")
            .args([
                "-C",
                meta[9],
                "status",
                "--porcelain=2",
                "--branch",
                "--untracked-files=normal",
            ])
            .env("GIT_OPTIONAL_LOCKS", "0"),
        deadline,
    )
    .map(|s| {
        let branch = s
            .lines()
            .find_map(|l| l.strip_prefix("# branch.head "))
            .unwrap_or("?");
        format!(
            "{}{}",
            text(branch),
            if s.lines().any(|l| !l.starts_with('#')) {
                "*"
            } else {
                ""
            }
        )
    })
    .unwrap_or_else(|| "?".into());
    Some(render(
        id,
        agent,
        status.as_ref().unwrap_or(&Value::Null),
        &meta,
        messages,
        &branch,
        now,
    ))
}

fn cached(cfg: &Settings, deadline: Instant) -> Option<Value> {
    if cfg.directory.is_symlink()
        || !super::owned_path(&cfg.directory)
        || !cfg.directory.join("state.json").is_file()
    {
        return None;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let key = format!(
        "{:x}",
        Sha256::digest(format!("{}\0{}", cfg.socket, cfg.target).as_bytes())
    );
    let cache = cfg.directory.join(format!("hud-{key}.json"));
    let fresh = || {
        read(&cache, 4096).filter(|v| {
            v["ts"]
                .as_u64()
                .is_some_and(|t| t <= now && now - t < cfg.interval)
        })
    };
    if let Some(v) = fresh() {
        return Some(v);
    }
    let lock_path = cfg.directory.join(format!("hud-{key}.lock"));
    if lock_path.is_symlink() {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    opts.mode(0o600);
    let lock = opts.open(lock_path).ok()?;
    lock.try_lock().ok()?;
    if let Some(v) = fresh() {
        return Some(v);
    }
    let mut result = collect(cfg, now, deadline)?;
    result["ts"] = json!(now);
    super::save_json_file(&cache, &result).ok()?;
    Some(result)
}

pub fn main(args: &[String]) {
    // Include layered config reads and socket/filesystem validation in the hard outer bound.
    let args = args.to_vec();
    let timeout = args
        .windows(2)
        .find(|a| a[0] == "--budget-ms")
        .and_then(|a| a[1].parse::<u64>().ok())
        .filter(|n| (10..=1000).contains(n))
        .unwrap_or(1000);
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let line = Settings::parse(&args).and_then(|cfg| {
            let deadline =
                started + Duration::from_millis(timeout.min(cfg.budget).saturating_sub(10));
            let value = cached(&cfg, deadline)?;
            value[if cfg.compact { "compact" } else { "wide" }]
                .as_str()
                .map(str::to_owned)
        });
        let _ = tx.send(line);
    });
    if let Ok(Some(line)) = rx.recv_timeout(Duration::from_millis(timeout)) {
        println!("{line}");
    }
    // A stalled filesystem cannot keep tmux's refresh process alive.
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hud_fields_are_allowlisted_and_compact_has_only_three_fields() {
        let a = json!({"node":"x570", "kind":"cli", "expires":200, "token_hash":"SECRET", "label":"SECRET"});
        let st = json!({"state":"blocked","note":"SECRET","started_at":50});
        let msgs = vec![json!({"to":"lane-12", "status":"queued","created":80,"message":"SECRET"})];
        let meta = [
            "s",
            "lane-12",
            "cli",
            "x570",
            "",
            "",
            "workspace-write",
            "pass",
            "running",
            "/",
        ];
        let v = render("lane-12", &a, &st, &meta, &msgs, "main*", 100);
        assert_eq!(v["compact"], "lane-12 blocked unread:1");
        let wide = v["wide"].as_str().unwrap();
        for field in [
            "lane-12@x570",
            "elapsed:50s",
            "relay:local",
            "reg:yes",
            "msg:20s",
            "permission:workspace-write",
            "branch:main*",
            "test:pass",
            "build:running",
        ] {
            assert!(wide.contains(field), "{wide}");
        }
        assert!(!wide.contains("SECRET"));
    }
    #[test]
    fn supervisor_waits_render_without_implying_completion() {
        for (raw, expected) in [
            ("waiting-auth", "waiting sign-in"),
            ("waiting-resume", "blocked"),
            ("waiting-sign-in", "waiting sign-in"),
            ("waiting-signin", "waiting sign-in"),
            ("waiting sign-in", "waiting sign-in"),
            ("stopped", "unknown"),
            ("exited", "unknown"),
        ] {
            let agent = json!({"kind":"cli", "node":"x570", "expires":200});
            for pane_state in [false, true] {
                let status = json!({"state":if pane_state { "running" } else { raw }});
                let mut meta = [""; 10];
                meta[4] = if pane_state { raw } else { "" };
                let hud = render("lane-12", &agent, &status, &meta, &[], "main", 100);
                assert_eq!(hud["compact"], format!("lane-12 {expected} unread:0"));
                assert!(hud["wide"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("cli {expected} elapsed:")));
            }
        }
    }
    #[test]
    fn text_cannot_inject_tmux_styles_or_commands() {
        assert_eq!(
            text("lane#[fg=red]\n#(touch /tmp/x)"),
            "lanefgredtouch /tmp/x"
        );
        assert_eq!(state("signing-in secret"), "unknown");
        assert_eq!(age(Some(200), 100), "?");
    }
    #[test]
    fn cache_reuses_both_widths_and_missing_relay_overrides_fresh_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Settings {
            target: "%1".into(),
            socket: "/unused".into(),
            directory: dir.path().into(),
            interval: 10,
            budget: 80,
            limit: 2048,
            compact: false,
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let key = format!(
            "{:x}",
            Sha256::digest(format!("{}\0{}", cfg.socket, cfg.target).as_bytes())
        );
        let cache = dir.path().join(format!("hud-{key}.json"));
        let value = json!({"ts":now, "wide":"lane-12 running relay:local", "compact":"lane-12 running unread:0"});
        super::super::save_json_file(
            &dir.path().join("state.json"),
            &json!({"agents":{},"messages":[]}),
        )
        .unwrap();
        super::super::save_json_file(&cache, &value).unwrap();
        assert_eq!(
            cached(&cfg, Instant::now() + Duration::from_millis(cfg.budget)),
            Some(value.clone()),
            "a fresh cache never contacts the nonexistent socket"
        );
        let mut compact = cfg.clone();
        compact.compact = true;
        assert_eq!(
            cached(
                &compact,
                Instant::now() + Duration::from_millis(compact.budget)
            ),
            Some(value)
        );
        fs::remove_file(dir.path().join("state.json")).unwrap();
        assert!(
            cached(&cfg, Instant::now() + Duration::from_millis(cfg.budget)).is_none(),
            "relay removal suppresses even a fresh cache"
        );
    }
    #[test]
    fn missing_relay_yields_empty_and_subprocess_timeout_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Settings {
            target: "%1".into(),
            socket: "/unused".into(),
            directory: dir.path().into(),
            interval: 2,
            budget: 80,
            limit: 2048,
            compact: false,
        };
        assert!(cached(&cfg, Instant::now() + Duration::from_millis(cfg.budget)).is_none());
        let start = Instant::now();
        assert!(output(
            Command::new("sleep").arg("2"),
            start + Duration::from_millis(40)
        )
        .is_none());
        assert!(start.elapsed() < Duration::from_millis(500));
    }
}
