// AI-hint: Registers running Steam and gamescope games with GameMode, and renders each agent role's system prompt from mios.toml, the live verb list and the A2A peers.
// AI-related: usr/lib/systemd/user/mios-gamemode-watch.service, usr/lib/systemd/system/mios-aios-refresh.service, usr/libexec/mios/mios-gamemode, usr/lib/mios/agent-pipe/server.py
use crate::support::{self, Json, Outcome};
use std::{
    collections::BTreeSet,
    env, fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-gamemode-watch", gamemode_watch),
    ("mios-gen-role-system", gen_role_system),
];

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn log(message: &str) {
    let _ = writeln!(std::io::stderr(), "[mios-gamemode-watch] {message}");
}

/// A command that is missing or hangs is an Err, which ends the watcher so systemd restarts it.
fn command(argv: &[&str], seconds: u64) -> Outcome<support::Finished> {
    let program = argv.join(" ");
    let done = support::run(argv, None, Some(Duration::from_secs(seconds)))
        .map_err(|error| format!("{program}: {error}"))?;
    if done.timed_out {
        return Err(format!("{program}: timed out").into());
    }
    Ok(done)
}

fn gamemode(busctl: &str, method: &str, pid: i64) -> Outcome<bool> {
    let name = "com.feralinteractive.GameMode";
    let path = "/com/feralinteractive/GameMode";
    let pid = pid.to_string();
    let argv = [
        busctl, "--user", "call", name, path, name, method, "i", &pid,
    ];
    let done = command(&argv, 5)?;
    Ok(done.code == 0 && done.stdout.trim_ascii().ends_with(b" 0"))
}

fn hyprland_clients() -> Vec<u8> {
    if env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none_or(|value| value.is_empty()) {
        return Vec::new();
    }
    let argv = ["/usr/bin/hyprctl", "-j", "clients"];
    match support::run(&argv, None, Some(Duration::from_millis(1500))) {
        Ok(done) if done.code == 0 => done.stdout,
        _ => Vec::new(),
    }
}

fn steam_windows(clients: &[u8]) -> BTreeSet<i64> {
    let Ok(Json::List(clients)) = serde_json::from_slice(clients) else {
        return BTreeSet::new();
    };
    let game = |client: &Json| {
        ["class", "initialClass"]
            .iter()
            .find_map(|key| set(client, key))
            .and_then(Json::as_str)
            .and_then(|class| class.strip_prefix("steam_app_"))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    };
    clients
        .iter()
        .filter(|client| game(client))
        .filter_map(|client| match client.get("pid") {
            Some(Json::Int(pid)) if *pid > 1 => Some(*pid),
            _ => None,
        })
        .collect()
}

/// `uid`'s processes in a Steam app scope, and its gamescope processes.
fn game_processes(proc_root: &Path, uid: u32) -> BTreeSet<i64> {
    let game = |dir: &Path| -> std::io::Result<bool> {
        Ok(fs::metadata(dir)?.uid() == uid
            && (fs::read(dir.join("comm"))?.trim_ascii() == b"gamescope"
                || String::from_utf8_lossy(&fs::read(dir.join("cgroup"))?)
                    .contains("app-steam-app")))
    };
    fs::read_dir(proc_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((entry.file_name().to_str()?.parse().ok()?, entry.path())))
        .filter(|(_, dir)| game(dir).unwrap_or(false))
        .map(|(pid, _)| pid)
        .collect()
}

#[derive(Default)]
struct Games {
    registered: Option<i64>,
    seen: BTreeSet<i64>,
}

impl Games {
    fn update(&mut self, current: &BTreeSet<i64>, busctl: &str, starter: &str) -> Outcome<()> {
        if let Some(pid) = self.registered.filter(|pid| !current.contains(pid)) {
            gamemode(busctl, "UnregisterGame", pid)?;
            self.registered = None;
            log(&format!("unregistered exited game pid {pid}"));
        }
        let Some(&first) = current.first() else {
            self.seen.clear();
            return Ok(());
        };
        if self.registered.is_none() && gamemode(busctl, "RegisterGame", first)? {
            self.registered = Some(first);
            log(&format!("registered game pid {first}"));
        }
        if !current.is_subset(&self.seen) {
            self.seen.extend(current);
            command(&[starter, "start"], 30)?;
        }
        Ok(())
    }

    fn release(&mut self, busctl: &str) -> Outcome<()> {
        if let Some(pid) = self.registered.take() {
            gamemode(busctl, "UnregisterGame", pid)?;
            log(&format!("cleanup unregistered pid {pid}"));
        }
        Ok(())
    }
}

fn gamemode_watch(_: &[String]) -> i32 {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
    let asked = env_or("MIOS_GAMEMODE_WATCH_INTERVAL_S", "2");
    let seconds = asked.trim().parse().unwrap_or(f64::NAN);
    let Ok(interval) = Duration::try_from_secs_f64(seconds) else {
        log(&format!(
            "MIOS_GAMEMODE_WATCH_INTERVAL_S is not a number of seconds: {asked:?}"
        ));
        return 1;
    };
    let interval = interval.as_millis().min(i32::MAX as u128) as i32;
    let starter = env_or("MIOS_GAMEMODE_CMD", "/usr/libexec/mios/mios-gamemode");
    let busctl = "/usr/bin/busctl";
    log(&format!(
        "watching for Steam/gamescope games every {seconds}s"
    ));
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let mut games = Games::default();
    let mut result = Ok(());
    while result.is_ok() && !STOP.load(Ordering::Relaxed) {
        let mut current = steam_windows(&hyprland_clients());
        current.extend(game_processes(Path::new("/proc"), uid));
        result = games.update(&current, busctl, &starter);
        if result.is_ok() && !STOP.load(Ordering::Relaxed) {
            // Unlike std's sleep, poll returns as soon as a signal arrives.
            // SAFETY: no descriptors are passed, so the null pointer is never read.
            unsafe { libc::poll(std::ptr::null_mut(), 0, interval) };
        }
    }
    match result.and(games.release(busctl)) {
        Ok(()) => 0,
        Err(error) => {
            log(&error.to_string());
            1
        }
    }
}

const USAGE: &str = "usage: mios-gen-role-system [-h] [--out OUT] [--print ONLY] [--dry-run]";
const HELP: &str = "
options:
  -h, --help    show this help message and exit
  --out OUT
  --print ONLY  print one role's SYSTEM to stdout, write nothing
  --dry-run";

/// `value[key]` unless it is absent or empty in Python's sense.
fn set<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
    value.get(key).filter(|found| match found {
        Json::Null | Json::Bool(false) | Json::Int(0) => false,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
        _ => true,
    })
}

fn text(value: &Json) -> String {
    let plain = value.as_str().map(str::to_owned);
    plain.unwrap_or_else(|| value.dumps(false, false))
}

fn joined<'a>(values: impl Iterator<Item = &'a Json>) -> String {
    values.map(text).collect::<Vec<_>>().join(", ")
}

/// How many named verbs the running agent-pipe serves; 0 when it does not answer.
fn live_verbs() -> usize {
    let base = env_or("MIOS_AGENT_PIPE", "http://127.0.0.1:8700");
    let url = format!("{}/v1/verbs", base.trim_end_matches('/'));
    support::http("GET", &url, &[], None, Duration::from_secs(6))
        .ok()
        .filter(|reply| (200..300).contains(&reply.status))
        .and_then(|reply| serde_json::from_slice(&reply.body).ok())
        .map_or(0, |catalog| named_verbs(&catalog))
}

fn named_verbs(catalog: &Json) -> usize {
    let named = |verb: &&Json| {
        set(verb, "name")
            .or_else(|| set(verb.get("function")?, "name"))
            .is_some()
    };
    match ["verbs", "tools", "data"]
        .iter()
        .find_map(|key| set(catalog, key))
    {
        Some(Json::List(verbs)) => verbs.iter().filter(named).count(),
        _ => 0,
    }
}

fn a2a_peers() -> Vec<Json> {
    let path = env_or("MIOS_A2A_PEERS", "/etc/mios/ai/v1/a2a-peers.json");
    let known = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Json>(&bytes).ok());
    match known.as_ref().and_then(|known| known.get("peers")) {
        Some(Json::List(peers)) => peers.clone(),
        _ => Vec::new(),
    }
}

fn render_role(name: &str, agent: &Json, peers: &[Json]) -> String {
    let role = set(agent, "role").map_or("general".into(), text);
    let system =
        set(agent, "system").map_or(String::new(), |system| format!(" {}", text(system).trim()));
    let tools = match set(agent, "tools") {
        Some(Json::List(tools)) => format!(
            "Tool focus: {}. The FULL live MiOS verb/skill/recipe catalog is callable on demand (tool_search).",
            joined(tools.iter())
        ),
        _ => "Tools: the full live MiOS verb/skill/recipe catalog is callable on demand (tool_search).".into(),
    };
    let ids: Vec<_> = peers
        .iter()
        .filter_map(|peer| set(peer, "id").or_else(|| set(peer, "url")))
        .collect();
    let fleet = if ids.is_empty() {
        "Fleet: no A2A peers registered on this node yet -- delegate across the LOCAL compute lanes; peers auto-register when added.".into()
    } else {
        format!(
            "Fleet: {} A2A peer node(s) available for delegation -> {}. Use a2a_delegate/handoff to spread sub-tasks across them.",
            ids.len(),
            joined(ids.iter().copied())
        )
    };
    format!(
        "# Role overlay (operate under the /MiOS.md system identity)\n\n\
         You are acting as the **{name}** ({role}) node of this MiOS host.{system}\n\n{tools}\n\n{fleet}"
    )
}

fn usage_error(message: &str) -> i32 {
    eprintln!("{USAGE}\nmios-gen-role-system: error: {message}");
    2
}

fn gen_role_system(args: &[String]) -> i32 {
    support::quiet_pipe();
    let mut out = env_or("MIOS_ROLE_SYSTEMS_DIR", "/etc/mios/ai/v1/role-systems");
    let mut only = String::new();
    let mut dry_run = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
        // Abbreviations are unambiguous: no two options share a first letter.
        let is = |option: &str| flag.len() > 2 && option.starts_with(flag);
        let slot = match inline {
            None if flag == "-h" || is("--help") => {
                println!("{USAGE}\n{HELP}");
                return 0;
            }
            None if is("--dry-run") => {
                dry_run = true;
                continue;
            }
            _ if is("--out") => &mut out,
            _ if is("--print") => &mut only,
            _ => return usage_error(&format!("unrecognized arguments: {arg}")),
        };
        let mut next = || rest.next().map(String::as_str);
        match inline.or_else(|| next().filter(|value| !value.starts_with('-'))) {
            Some(value) => *slot = value.into(),
            None => return usage_error(&format!("argument {flag}: expected one argument")),
        }
    }
    render_roles(&out, &only, dry_run).unwrap_or_else(|error| {
        eprintln!("mios-gen-role-system: {error}");
        1
    })
}

fn render_roles(out: &str, only: &str, dry_run: bool) -> Outcome<i32> {
    let agents = support::config()?
        .get("agents")
        .cloned()
        .map(toml::Value::try_into::<Json>)
        .transpose()?;
    let Some(Json::Dict(agents)) = agents.filter(|agents| *agents != Json::Dict(Vec::new())) else {
        return Err("no [agents.*] in mios.toml SSOT".into());
    };
    let peers = a2a_peers();
    let mut roles = agents
        .iter()
        .filter(|(_, agent)| matches!(agent, Json::Dict(_)));
    if !only.is_empty() {
        let Some((name, agent)) = roles.find(|(name, _)| name == only) else {
            let names: Vec<_> = agents.iter().map(|(name, _)| name.as_str()).collect();
            eprintln!("unknown role '{only}' (have: {})", names.join(", "));
            return Ok(2);
        };
        println!("{}", render_role(name, agent, &peers));
        return Ok(0);
    }
    let verbs = live_verbs();
    if !dry_run {
        // The second check refuses an empty path, which create_dir_all accepts.
        fs::create_dir_all(out)
            .and_then(|()| fs::metadata(out))
            .map_err(|error| format!("{out:?}: {error}"))?;
    }
    let mut rendered = 0;
    for (name, agent) in roles {
        let prompt = render_role(name, agent, &peers);
        let size = prompt.chars().count();
        if dry_run {
            println!("[dry-run] {name}: {size} chars");
        } else {
            let path = Path::new(out).join(format!("{name}.md"));
            fs::write(&path, prompt + "\n")
                .map_err(|error| format!("{}: {error}", path.display()))?;
            println!("rendered role: {name} ({size} chars) -> {out}/{name}.md");
        }
        rendered += 1;
    }
    println!(
        "mios-gen-role-system: {rendered} role(s) rendered (surface={verbs} verbs, fleet={} peers)",
        peers.len()
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    #[test]
    fn registers_one_game_and_starts_offload_for_each_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let stub = |name: &str, body: &str| {
            let path = dir.path().join(name);
            let calls = dir.path().join("calls");
            fs::write(
                &path,
                format!("#!/bin/sh\necho \"$*\" >> {calls:?}\n{body}\n"),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let (busctl, starter) = (stub("busctl", "echo 'i 0'"), stub("starter", "exit 7"));
        let mut games = Games::default();
        for pids in [&[20, 30][..], &[20, 30], &[30], &[30, 40], &[], &[40]] {
            let current = pids.iter().copied().collect();
            games.update(&current, &busctl, &starter).unwrap();
        }
        games.release(&busctl).unwrap();
        let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
        let call = "--user call com.feralinteractive.GameMode /com/feralinteractive/GameMode com.feralinteractive.GameMode ";
        assert_eq!(
            calls.replace(call, "").lines().collect::<Vec<_>>(),
            [
                "RegisterGame i 20",
                "start",
                "UnregisterGame i 20",
                "RegisterGame i 30",
                "start",
                "UnregisterGame i 30",
                "RegisterGame i 40",
                "start",
                "UnregisterGame i 40",
            ]
        );

        let refuses = stub("refuses", "echo 'i -1'");
        games.update(&[9].into(), &refuses, &starter).unwrap();
        assert_eq!(games.registered, None);
        assert!(games.update(&[9].into(), "/nonexistent", &starter).is_err());
    }

    #[test]
    fn finds_games_by_window_class_scope_and_command() {
        let clients = br#"[{"class":"steam_app_620","pid":7},{"class":"","initialClass":"steam_app_1","pid":8},
            {"class":"steam_app_x","pid":9},{"class":"kitty","initialClass":"steam_app_1","pid":10},{"class":"steam_app_2","pid":1}]"#;
        assert_eq!(steam_windows(clients), [7, 8].into());
        assert!(steam_windows(b"no clients").is_empty());

        let proc_root = tempfile::tempdir().unwrap();
        let shell = "0::/user.slice/app-kitty.scope\n";
        let steam = "0::/user.slice/app-steam-app620-1.scope\n";
        for (name, comm, cgroup) in [
            ("5", "gamescope\n", shell),
            ("6", "hl2\n", steam),
            ("7", "bash\n", shell),
            ("self", "gamescope\n", steam),
        ] {
            let dir = proc_root.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("comm"), comm).unwrap();
            fs::write(dir.join("cgroup"), cgroup).unwrap();
        }
        fs::create_dir(proc_root.path().join("8")).unwrap();
        let uid = fs::metadata(proc_root.path()).unwrap().uid();
        assert_eq!(game_processes(proc_root.path(), uid), [5, 6].into());
        assert!(game_processes(proc_root.path(), uid + 1).is_empty());
    }

    #[test]
    fn renders_a_role_as_the_agents_read_it() {
        let agent = json(r#"{"role":"","system":"  Do é things.\n ","tools":["a",5]}"#);
        let peers = [
            json(r#"{"id":"n1","url":"u"}"#),
            json(r#"{"url":"http://x"}"#),
            json("\"junk\""),
        ];
        assert_eq!(
            render_role("zed", &agent, &peers),
            "# Role overlay (operate under the /MiOS.md system identity)\n\n\
             You are acting as the **zed** (general) node of this MiOS host. Do é things.\n\n\
             Tool focus: a, 5. The FULL live MiOS verb/skill/recipe catalog is callable on demand (tool_search).\n\n\
             Fleet: 2 A2A peer node(s) available for delegation -> n1, http://x. Use a2a_delegate/handoff to spread sub-tasks across them."
        );
        let alone = render_role("alpha", &json(r#"{"role":"coding"}"#), &[]);
        assert_eq!(alone.chars().count(), 340);
    }

    #[test]
    fn counts_named_verbs_only() {
        let catalog =
            r#"{"verbs":[],"tools":[{"name":"a"},{"function":{"name":"b"}},{"x":1},"s"]}"#;
        assert_eq!(named_verbs(&json(catalog)), 2);
        assert_eq!(named_verbs(&json("[]")), 0);
    }

    #[test]
    fn refuses_bad_arguments() {
        for args in [
            &["--bogus"][..],
            &["--out"],
            &["--out", "--dry-run"],
            &["--dry-run=1"],
        ] {
            let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(gen_role_system(&args), 2);
        }
    }
}
