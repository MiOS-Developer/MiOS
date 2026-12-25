// AI-hint: Probes the host's environment and launchable apps, keeps the snapshot in the sys_env table, and prints it for agents.
// AI-related: usr/libexec/mios/mios-env-probe, usr/libexec/mios/mios-apps, usr/libexec/mios/mios-pg-query, usr/lib/systemd/system/mios-sys-env-refresh.service
use crate::support::{self, Json, Outcome};
use std::{
    env,
    io::Read,
    process::{Command, Stdio},
    sync::mpsc::{channel, Receiver},
    thread,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-sys-env", main)];

const DOC: &str = "\
mios-sys-env <refresh|get|help> [--json]

Snapshot of the live system, kept in the shared database so every agent reads
one current copy: the mios-env-probe envelope and the launchable apps by category.

  refresh [--json]       Probe now and store the snapshot.
  get [--json] [--full]  Print the stored snapshot, or a live probe when none is
                         stored. Apps are counts and a sample unless --full.
  help                   Print this text.
";
const RECORD: &str = "current";
const CATEGORIES: &str =
    "linux-flatpak,linux-rpm-gui,windows-gui,windows-app,mios-shim,agent-cli,service-url";

type Rows = Vec<(String, Json)>;

fn setting(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

fn number<T: std::str::FromStr>(name: &str, default: &str) -> Outcome<T> {
    let text = setting(name, default);
    let parsed = text.trim().parse();
    parsed.map_err(|_| format!("{name}={text:?} is not a valid number").into())
}

/// A command's exit code, stdout and stderr; a timeout or undecodable output is an error.
/// The limit holds even when a grandchild outlives the command with its pipes open, which
/// support::run would wait for: the probes are shell scripts that start slow commands.
fn output(argv: &[&str], limit: Duration) -> Outcome<(i32, String, String)> {
    let (program, args) = argv.split_first().ok_or("empty command")?;
    let started = Instant::now();
    let left = || limit.saturating_sub(started.elapsed());
    let mut command = Command::new(program);
    command.args(args);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let (stdout, stderr) = (collect(child.stdout.take()), collect(child.stderr.take()));
    let texts = stdout.recv_timeout(left()).and_then(|stdout| {
        let stderr = stderr.recv_timeout(left())?;
        Ok((stdout, stderr))
    });
    let mut status = child.try_wait()?;
    while texts.is_ok() && status.is_none() && !left().is_zero() {
        thread::sleep(Duration::from_millis(2));
        status = child.try_wait()?;
    }
    let (Ok((stdout, stderr)), Some(status)) = (texts, status) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("timed out after {:.0}s", limit.as_secs_f64()).into());
    };
    let stderr = String::from_utf8_lossy(&stderr).trim().to_owned();
    let code = status.code().unwrap_or(-1);
    Ok((code, String::from_utf8(stdout)?, stderr))
}

/// Everything `pipe` yields, sent once it closes.
fn collect(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (send, receive) = channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = send.send(bytes);
    });
    receive
}

/// One statement through mios-pg-query; a failure is reported on stderr.
fn query(sql: &str) -> Option<String> {
    let program = setting("MIOS_PG_QUERY_BIN", "/usr/libexec/mios/mios-pg-query");
    let error = match output(&[&program, sql], Duration::from_secs(30)) {
        Ok((0, stdout, _)) => return Some(stdout),
        Ok((_, _, stderr)) => stderr,
        Err(e) => e.to_string(),
    };
    eprintln!("mios-sys-env: db error: {error}");
    None
}

fn table() -> String {
    setting("MIOS_SYS_ENV_TABLE", "sys_env")
}

fn probe() -> Outcome<(Json, Rows)> {
    let cap = number("MIOS_SYS_ENV_APPS_CAP", "300")?;
    let limit = Duration::try_from_secs_f64(number("MIOS_SYS_ENV_PROBE_TIMEOUT", "60")?)?;
    let env = output(&["mios-env-probe", "--json"], limit)
        .and_then(|(_, text, _)| match text.trim() {
            "" | "null" => Ok(Json::Dict(vec![])),
            text => Json::parse(text),
        })
        .unwrap_or_else(|e| {
            eprintln!("mios-sys-env: mios-env-probe failed: {e}");
            Json::Dict(vec![])
        });
    let mut categories = setting("MIOS_SYS_ENV_APP_CATEGORIES", "");
    if categories.is_empty() {
        categories = CATEGORIES.into();
    }
    let mut apps = Rows::new();
    let categories = categories.split(',').map(str::trim);
    for category in categories.filter(|category| !category.is_empty()) {
        let argv = ["mios-apps", "--names", "--category", category];
        let mut names = output(&argv, Duration::from_secs(20)).map_or(vec![], |(_, text, _)| {
            let names = text.lines().map(str::trim).filter(|name| !name.is_empty());
            names.map(text_value).collect()
        });
        if !names.is_empty() {
            names.truncate(cap);
            set(&mut apps, category, Json::List(names));
        }
    }
    Ok((env, apps))
}

fn text_value(text: &str) -> Json {
    Json::Str(text.into())
}

fn set(rows: &mut Rows, key: &str, value: Json) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.into(), value)),
    }
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Rows {
    rows.map(|(key, value)| (key.into(), value)).into()
}

fn now() -> Json {
    Json::Str(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false))
}

fn show(rows: Rows, json: bool) {
    let value = Json::Dict(rows);
    let text = if json {
        value.dumps(false, true)
    } else {
        value.pretty(2, false, true)
    };
    println!("{text}");
}

/// Every app list as its length, and the total.
fn totals(apps: &Rows) -> (Rows, i64) {
    let mut total = 0;
    let counts = apps.iter().filter_map(|(category, names)| match names {
        Json::List(names) => {
            total += names.len() as i64;
            Some((category.clone(), Json::Int(names.len() as i64)))
        }
        _ => None,
    });
    (counts.collect(), total)
}

fn upsert(table: &str, row: Rows) -> String {
    let data = Json::Dict(row).dumps(false, true).replace('\'', "''");
    format!(
        "INSERT INTO {table} (id, data, ts) VALUES ('{RECORD}', '{data}'::jsonb, now()) \
         ON CONFLICT (id) DO UPDATE SET data = EXCLUDED.data, ts = EXCLUDED.ts;"
    )
}

fn refresh(json: bool) -> Outcome<i32> {
    let (env, apps) = probe()?;
    let Json::Dict(sections) = &env else {
        return Err("mios-env-probe did not print a JSON object; nothing stored".into());
    };
    let sections = sections.iter().map(|row| text_value(&row.0)).collect();
    let host = env.get("identity").and_then(|id| id.get("hostname_live"));
    let host = host
        .filter(|host| **host != Json::Null)
        .cloned()
        .unwrap_or_else(|| text_value(""));
    let (counts, total) = totals(&apps);
    let now = now();
    let row = dict([
        ("env", env),
        ("apps", Json::Dict(apps)),
        ("host", host.clone()),
        ("source", text_value("mios-sys-env")),
        ("indexed_at", now.clone()),
    ]);
    let ok = query(&upsert(&table(), row)).is_some();
    let mut out = dict([
        ("ok", Json::Bool(ok)),
        ("verb", text_value("sys_env_refresh")),
        ("record", text_value(RECORD)),
        ("indexed_at", now),
        ("host", host),
        ("app_count", Json::Int(total)),
        ("app_categories", Json::Dict(counts)),
        ("env_sections", Json::List(sections)),
    ]);
    if !ok {
        let error = text_value("pgvector upsert failed (see stderr)");
        set(&mut out, "error", error);
    }
    show(out, json);
    Ok(i32::from(!ok))
}

/// The snapshot in mios-pg-query's output, unless it is missing, empty or not an object.
fn stored(output: &str) -> Option<Rows> {
    let line = output.lines().find(|line| !line.is_empty())?;
    match Json::parse(line.split('\t').next()?) {
        Ok(Json::Dict(rows)) if !rows.is_empty() => Some(rows),
        _ => None,
    }
}

/// `body` over `out`; with `sample`, each app list is cut to that many names beside its full count.
fn merge(mut out: Rows, body: Rows, sample: Option<usize>) -> Rows {
    for (key, value) in body {
        set(&mut out, &key, value);
    }
    let apps = out.iter_mut().find(|row| row.0 == "apps");
    if let (Some(sample), Some((_, Json::Dict(apps)))) = (sample, apps) {
        let (counts, _) = totals(apps);
        for (_, names) in apps {
            if let Json::List(names) = names {
                names.truncate(sample);
            }
        }
        set(&mut out, "app_counts", Json::Dict(counts));
        let note = format!(
            "sampled {sample}/category (full totals in app_counts); call app_search or mios_apps \
             to resolve a specific app, or `mios-sys-env get --full` for the complete inventory"
        );
        set(&mut out, "apps_note", Json::Str(note));
    }
    out
}

fn get(json: bool, full: bool) -> Outcome<i32> {
    let sample = number("MIOS_SYS_ENV_SAMPLE", "15")?;
    let sql = format!("SELECT data FROM {} WHERE id = '{RECORD}';", table());
    let mut out = dict([("ok", Json::Bool(true)), ("verb", text_value("sys_env"))]);
    let body = match query(&sql).as_deref().and_then(stored) {
        Some(row) => {
            set(&mut out, "source", text_value("db"));
            row
        }
        None => {
            let (env, apps) = probe()?;
            let note = "sys_env:current not yet persisted; call sys_env_refresh";
            set(&mut out, "source", text_value("live-fallback"));
            set(&mut out, "indexed_at", now());
            set(&mut out, "note", text_value(note));
            dict([("env", env), ("apps", Json::Dict(apps))])
        }
    };
    show(merge(out, body, (!full).then_some(sample)), json);
    Ok(0)
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    if let Some(code) = support::standard_flags("mios-sys-env", DOC, args) {
        return code;
    }
    let has = |flag: &str| args.iter().skip(1).any(|arg| arg == flag);
    let done = match args.first().map_or("help", String::as_str) {
        "-h" | "help" => {
            print!("{DOC}");
            Ok(0)
        }
        "refresh" => refresh(has("--json")),
        "get" => get(has("--json"), has("--full")),
        other => {
            eprintln!("mios-sys-env: unknown subcommand '{other}' (try: refresh, get, help)");
            Ok(2)
        }
    };
    done.unwrap_or_else(|e| {
        eprintln!("mios-sys-env: {e}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_is_stored_read_back_and_sampled_unless_full() {
        let stored_row = r#"{"env": {"a": 1}, "apps": {"x": ["1", "2", "3"], "y": []}, "host": "h", "source": "mios-sys-env", "indexed_at": "t"}"#;
        let row = stored(&format!("{stored_row}\n")).unwrap();
        for (sample, shown) in [
            (
                Some(2),
                r#"{"ok": true, "source": "mios-sys-env", "env": {"a": 1}, "apps": {"x": ["1", "2"], "y": []}, "host": "h", "indexed_at": "t", "app_counts": {"x": 3, "y": 0}, "apps_note": "sampled 2/category (full totals in app_counts); call app_search or mios_apps to resolve a specific app, or `mios-sys-env get --full` for the complete inventory"}"#,
            ),
            (
                None,
                r#"{"ok": true, "source": "mios-sys-env", "env": {"a": 1}, "apps": {"x": ["1", "2", "3"], "y": []}, "host": "h", "indexed_at": "t"}"#,
            ),
        ] {
            let head = dict([("ok", Json::Bool(true)), ("source", text_value("db"))]);
            let merged = Json::Dict(merge(head, row.clone(), sample));
            assert_eq!(merged.dumps(false, true), shown, "{sample:?}");
        }
        for unusable in ["", "\n", "{}\n", "[1]\n", "{nope\n"] {
            assert_eq!(stored(unusable), None, "{unusable:?}");
        }
        // A quote in the data must not end the SQL literal.
        assert_eq!(
            upsert("sys_env", dict([("host", text_value("h'\u{e9}1"))])),
            r#"INSERT INTO sys_env (id, data, ts) VALUES ('current', '{"host": "h''\u00e91"}'::jsonb, now()) ON CONFLICT (id) DO UPDATE SET data = EXCLUDED.data, ts = EXCLUDED.ts;"#
        );
    }

    #[test]
    fn a_command_ends_within_its_limit_and_prints_text() {
        // The last two leave a grandchild that keeps the pipes open.
        let refused: [(&[&str], u64, &str); 4] = [
            (&["sleep", "9"], 600, "timed out after 1s"),
            (
                &["printf", "\\377"],
                5000,
                "invalid utf-8 sequence of 1 bytes from index 0",
            ),
            (
                &["sh", "-c", "sleep 5; echo late"],
                300,
                "timed out after 0s",
            ),
            (
                &["sh", "-c", "sleep 5 & echo early"],
                300,
                "timed out after 0s",
            ),
        ];
        for (argv, limit, why) in refused {
            let started = Instant::now();
            let error = output(argv, Duration::from_millis(limit)).unwrap_err();
            assert_eq!(error.to_string(), why, "{argv:?}");
            assert!(started.elapsed() < Duration::from_secs(3), "{argv:?}");
        }
        let large = "head -c 300000 /dev/zero | tee /dev/stderr; exit 3";
        let (code, stdout, stderr) = output(&["sh", "-c", large], Duration::MAX).unwrap();
        assert_eq!((code, stdout.len(), stderr.len()), (3, 300000, 300000));
    }
}
