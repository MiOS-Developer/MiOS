// AI-hint: Fires recurring rules from the system and user cron-rules TOML once a minute, asking a local model YES or NO first when a rule has a gate.
// AI-related: usr/libexec/mios/mios-cron-schedule, usr/lib/systemd/system/mios-cron-director.service
use crate::support::{http, standard_flags, Outcome};
use chrono::{DateTime, Datelike, Local, Timelike};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{ErrorKind, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-cron-director", main)];

const STATE_DIR: &str = "/var/lib/mios/cron-director";

struct Rule {
    name: String,
    cron: String,
    command: String,
    gate: String,
}

struct Gate {
    endpoint: String,
    model: String,
    timeout: f64,
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

/// Without a log the daemon ends in failure, so the service manager restarts it.
fn log(message: &str) {
    if writeln!(std::io::stdout(), "[mios-cron-director] {message}").is_err() {
        std::process::exit(1);
    }
}

/// One cron field: `*`, or a comma list of `*/N`, `a-b` and `N`. A malformed part matches nothing.
fn field_matches(field: &str, value: u32) -> bool {
    let value = i128::from(value);
    field == "*"
        || field.split(',').any(|part| {
            if let Some(step) = part.strip_prefix("*/") {
                step.parse().is_ok_and(|n: i128| n > 0 && value % n == 0)
            } else if let Some((low, high)) = part.split_once('-') {
                matches!((low.parse::<i128>(), high.parse::<i128>()),
                    (Ok(low), Ok(high)) if (low..=high).contains(&value))
            } else {
                part.parse() == Ok(value) && !part.starts_with('+')
            }
        })
}

/// `min hour dom mon dow`, all five required to match; dow 0 is Sunday and 7 never matches.
fn cron_matches(cron: &str, now: &DateTime<Local>) -> bool {
    let fields: Vec<_> = cron.split_whitespace().collect();
    let values = [
        now.minute(),
        now.hour(),
        now.day(),
        now.month(),
        now.weekday().num_days_from_sunday(),
    ];
    fields.len() == values.len() && fields.iter().zip(values).all(|(f, v)| field_matches(f, v))
}

fn load_rules(paths: &[PathBuf]) -> Vec<Rule> {
    let mut rules = Vec::new();
    for path in paths {
        let parsed = match fs::read_to_string(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => Err(e.to_string()),
            Ok(text) => text.parse::<toml::Table>().map_err(|e| {
                let place = e.to_string();
                format!(
                    "{}: {}",
                    place.lines().next().unwrap_or(""),
                    e.message().replace('\n', ", ")
                )
            }),
        };
        let data = match parsed {
            Ok(data) => data,
            Err(e) => {
                log(&format!("warn: cannot parse {}: {e}", path.display()));
                continue;
            }
        };
        let rows = data.get("rule").and_then(toml::Value::as_array);
        for row in rows.into_iter().flatten() {
            // A gate of any other type must stay a gate, or its rule would fire unasked.
            let text = |key| match row.get(key) {
                None | Some(toml::Value::Boolean(false) | toml::Value::Integer(0)) => String::new(),
                Some(toml::Value::String(text)) => text.trim().to_owned(),
                Some(other) => other.to_string(),
            };
            let rule = Rule {
                name: text("name"),
                cron: text("cron"),
                command: text("do"),
                gate: text("gate"),
            };
            if !(rule.name.is_empty() || rule.cron.is_empty() || rule.command.is_empty()) {
                rules.push(rule);
            }
        }
    }
    rules
}

fn save_state(path: &Path, state: &Map<String, Value>) -> Outcome<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let staged = path.with_extension("json.tmp");
    fs::write(&staged, serde_json::to_string(state)?)?;
    Ok(fs::rename(&staged, path)?)
}

fn ask(gate: &Gate, question: &str) -> Outcome<bool> {
    let load = fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let context = format!(
        "Current 1-min load average: {}. Local time: {}.",
        load.split(' ')
            .next()
            .filter(|l| !l.is_empty())
            .unwrap_or("0.00"),
        Local::now().format("%Y-%m-%d %H:%M %A")
    );
    let body = json!({
        "model": gate.model,
        "messages": [
            {"role": "system", "content": "You are a YES/NO gate for a scheduled task. Given the live system state and the question, answer with ONLY the single word YES or NO."},
            {"role": "user", "content": format!("{context}\n\nQuestion: {question}")},
        ],
        "stream": false,
        "max_tokens": 8,
        "temperature": 0.0,
    });
    let base = gate.endpoint.trim_end_matches('/');
    let version = if base.ends_with("/v1") { "" } else { "/v1" };
    let reply = http(
        "POST",
        &format!("{base}{version}/chat/completions"),
        &[("Content-Type", "application/json")],
        Some(body.to_string().as_bytes()),
        Duration::try_from_secs_f64(gate.timeout)?,
    )?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP {}", reply.status).into());
    }
    let reply: Value = serde_json::from_str(&String::from_utf8_lossy(&reply.body))?;
    let answer = reply["choices"][0]["message"]["content"].as_str();
    Ok(answer.is_some_and(|text| text.trim().starts_with(['y', 'Y'])))
}

/// A rule whose gate could not be asked is skipped, never fired blindly.
fn passes(gate: &Gate, question: &str) -> bool {
    question.is_empty()
        || ask(gate, question).unwrap_or_else(|e| {
            let why = e.to_string();
            let why = why.lines().next().unwrap_or("");
            log(&format!("gate eval failed ({why}) -> SKIP (conservative)"));
            false
        })
}

/// Hide the proxies urllib never used for plain http from the shared client, which would send the
/// gate through them; the commands still get what is returned here.
fn hide_proxies(endpoint: &str) -> Vec<(&'static str, OsString)> {
    if endpoint.starts_with("https://") {
        return Vec::new();
    }
    let hide = |name| {
        let value = std::env::var_os(name)?;
        std::env::remove_var(name);
        Some((name, value))
    };
    ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"]
        .into_iter()
        .filter_map(hide)
        .collect()
}

fn fire(rule: &Rule, running: &mut HashMap<String, Child>, proxies: &[(&str, OsString)]) {
    let name = &rule.name;
    running.retain(|_, child| !matches!(child.try_wait(), Ok(Some(_))));
    if let Some(child) = running.get(name) {
        let pid = child.id();
        log(&format!(
            "SKIP rule='{name}': previous run (pid {pid}) still in flight"
        ));
        return;
    }
    log(&format!("FIRE rule='{name}': {}", rule.command));
    let mut command = Command::new("bash");
    command
        .args(["-lc", &rule.command])
        .envs(proxies.iter().map(|(name, value)| (name, value)));
    // SAFETY: only async-signal-safe calls run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::sigprocmask(libc::SIG_UNBLOCK, &hangup(), std::ptr::null_mut());
            libc::setsid();
            Ok(())
        });
    }
    match command.spawn() {
        Ok(child) => {
            running.insert(name.clone(), child);
        }
        Err(e) => log(&format!("rule '{name}' failed to launch: {e}")),
    }
}

fn hangup() -> libc::sigset_t {
    // SAFETY: sigemptyset initialises the set before it is used.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGHUP);
        set
    }
}

/// Sleep for `span`; true when a SIGHUP, which stays blocked elsewhere, asked for a reload.
fn sleep(span: Duration) -> bool {
    let end = Instant::now() + span;
    let mut reload = false;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return reload;
        }
        let left = libc::timespec {
            tv_sec: left.as_secs() as libc::time_t,
            tv_nsec: left.subsec_nanos() as _,
        };
        // SAFETY: both pointers outlive the call and the signal details are not wanted.
        if unsafe { libc::sigtimedwait(&hangup(), std::ptr::null_mut(), &left) } == libc::SIGHUP {
            reload = true;
            log("SIGHUP -> will reload rules");
        }
    }
}

extern "C" fn interrupted(_: libc::c_int) {
    // SAFETY: _exit is async-signal-safe.
    unsafe { libc::_exit(0) }
}

fn main(args: &[String]) -> i32 {
    let doc = format!(
        "Once a minute, runs each [[rule]] of the cron-rules files that is due; one with a gate only\n\
         after a local model says YES. SIGHUP reads the rules again.\n\n\
         MIOS_CRON_RULES      the host's rules (/etc/mios/cron-rules.toml)\n\
         MIOS_CRON_STATE_DIR  the folder of state.json and user-rules.toml ({STATE_DIR})"
    );
    if let Some(code) = standard_flags("mios-cron-director", &doc, args) {
        return code;
    }
    // SAFETY: the handler is async-signal-safe and no other thread runs yet.
    unsafe {
        libc::sigprocmask(libc::SIG_BLOCK, &hangup(), std::ptr::null_mut());
        // An inherited "ignore" would otherwise reach every command.
        libc::signal(libc::SIGHUP, libc::SIG_DFL);
        libc::signal(libc::SIGINT, interrupted as *const () as libc::sighandler_t);
    }
    let state_dir = PathBuf::from(env("MIOS_CRON_STATE_DIR", STATE_DIR));
    let state_path = state_dir.join("state.json");
    let paths = [
        PathBuf::from(env("MIOS_CRON_RULES", "/etc/mios/cron-rules.toml")),
        std::env::var_os("MIOS_CRON_USER_RULES")
            .map_or_else(|| state_dir.join("user-rules.toml"), PathBuf::from),
    ];
    let port = env("MIOS_PORTS_LLM_LIGHT", "8500");
    let Ok(timeout) = env("MIOS_CRON_GATE_TIMEOUT", "20").trim().parse() else {
        eprintln!("mios-cron-director: MIOS_CRON_GATE_TIMEOUT is not a number");
        return 1;
    };
    let gate = Gate {
        endpoint: env(
            "MIOS_CRON_GATE_ENDPOINT",
            &format!("http://127.0.0.1:{port}/v1"),
        ),
        model: env("MIOS_CRON_GATE_MODEL", "granite4.1:8b"),
        timeout,
    };
    let proxies = hide_proxies(&gate.endpoint);
    // create_dir_all accepts an empty path, which would put the state in the working directory.
    let made = match state_dir.as_os_str().is_empty() {
        true => Err(ErrorKind::NotFound.into()),
        false => fs::create_dir_all(&state_dir),
    };
    if let Err(e) = made {
        eprintln!("mios-cron-director: {}: {e}", state_dir.display());
        return 1;
    }
    let mut state: Map<String, Value> = fs::read(&state_path)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    log(&format!(
        "started; rules={} + {} state={} gate={}@{}",
        paths[0].display(),
        paths[1].display(),
        state_path.display(),
        gate.model,
        gate.endpoint
    ));
    let mut rules = Vec::new();
    let mut running = HashMap::new();
    let mut loaded: Option<SystemTime> = None;
    let mut reload = true;
    loop {
        let changed = paths
            .iter()
            .filter_map(|p| fs::metadata(p).ok()?.modified().ok())
            .max();
        if reload || changed != loaded {
            loaded = changed;
            rules = load_rules(&paths);
            let names: Vec<_> = rules.iter().map(|rule| rule.name.as_str()).collect();
            log(&format!(
                "loaded {} rule(s): {}",
                rules.len(),
                names.join(", ")
            ));
        }
        let now = Local::now();
        let minute = now.format("%Y-%m-%dT%H:%M").to_string();
        for rule in rules.iter().filter(|rule| cron_matches(&rule.cron, &now)) {
            if state.get(&rule.name).and_then(Value::as_str) == Some(&minute) {
                continue;
            }
            if passes(&gate, &rule.gate) {
                fire(rule, &mut running, &proxies);
            } else {
                log(&format!("gate NO -> skip rule='{}'", rule.name));
            }
            state.insert(rule.name.clone(), minute.clone().into());
        }
        if let Err(e) = save_state(&state_path, &state) {
            log(&format!("warn: cannot write state: {e}"));
        }
        // One second into the next minute, and never a busy loop near its edge.
        let clock = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let past = clock.as_secs_f64() % 60.0;
        reload = sleep(Duration::from_secs_f64((61.0 - past).max(5.0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn cron_expressions_match_as_before() {
        // Sunday.
        let now = Local.with_ymd_and_hms(2026, 3, 1, 14, 30, 9).unwrap();
        for (cron, want) in [
            ("* * * * *", true),
            ("*/15 9-17 1,15 3 0", true),
            ("5,30 14 * * 0-2", true),
            ("30 14 * * 7", false),
            ("*/0 * * * *", false),
            ("10-40/5 * * * *", false),
            ("5,* * * * *", false),
            ("-30 * * * *", false),
            ("x,30 * * * *", true),
            ("+30 * * * *", false),
            ("30 14 * *", false),
            ("30-9999999999 14 * * *", true),
        ] {
            assert_eq!(cron_matches(cron, &now), want, "{cron}");
        }
    }

    #[test]
    fn rules_come_from_both_files_and_a_broken_one_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a", "broken", "absent", "b"].map(|name| dir.path().join(name));
        fs::write(
            &paths[0],
            "[[rule]]\nname = ' x '\ncron = '* * * * *'\ndo = 'true'\ngate = true\n\
             [[rule]]\nname = 'no command'\ncron = '* * * * *'\n",
        )
        .unwrap();
        fs::write(&paths[1], "[[rule]\n").unwrap();
        fs::write(
            &paths[3],
            "[[rule]]\nname = 7\ncron = '1 * * * *'\ndo = 'id'\n",
        )
        .unwrap();
        let rules = load_rules(&paths);
        let seen: Vec<_> = rules.iter().map(|r| (&*r.name, &*r.gate)).collect();
        assert_eq!(seen, [("x", "true"), ("7", "")]);
    }

    #[test]
    fn a_gate_opens_only_on_a_yes() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut gate = Gate {
            endpoint: format!("http://{}/", server.server_addr()),
            model: "m".into(),
            timeout: 5.0,
        };
        let replies = [
            (200, r#"{"choices":[{"message":{"content":" Yes."}}]}"#),
            (200, r#"{"choices":[{"message":{"content":"no"}}]}"#),
            (200, r#"{"choices":[]}"#),
            (200, "not json"),
            (404, r#"{"choices":[{"message":{"content":"yes"}}]}"#),
        ];
        let worker = std::thread::spawn(move || {
            for (status, body) in replies {
                let request = server.recv().unwrap();
                assert_eq!(request.url(), "/v1/chat/completions");
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        let answers: Vec<_> = replies.iter().map(|_| ask(&gate, "ok?").ok()).collect();
        worker.join().unwrap();
        assert_eq!(answers, [Some(true), Some(false), Some(false), None, None]);
        gate.timeout = -1.0;
        assert!(ask(&gate, "ok?").is_err());
        assert!(!passes(&gate, "ok?") && passes(&gate, ""));
    }

    #[test]
    fn a_rule_runs_again_only_after_its_last_run_ended() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let rule = Rule {
            name: "r".into(),
            cron: String::new(),
            command: format!(
                "echo x >> '{}'; read -r _ < '{}/hold'",
                ran.display(),
                dir.path().display()
            ),
            gate: String::new(),
        };
        let hold = dir.path().join("hold");
        assert!(Command::new("mkfifo")
            .arg(&hold)
            .status()
            .unwrap()
            .success());
        let mut running = HashMap::new();
        fire(&rule, &mut running, &[]);
        let first = running["r"].id();
        fire(&rule, &mut running, &[]);
        assert_eq!(running["r"].id(), first);
        fs::write(&hold, "go\n").unwrap();
        running.get_mut("r").unwrap().wait().unwrap();
        fire(&rule, &mut running, &[]);
        assert_ne!(running["r"].id(), first);
        fs::write(&hold, "go\n").unwrap();
        running.get_mut("r").unwrap().wait().unwrap();
        assert_eq!(fs::read_to_string(&ran).unwrap(), "x\nx\n");
    }
}
