// AI-hint: Files local notes (md, txt, rst, org) into the pgvector knowledge table with a title, an overview and an embedding.
// AI-related: usr/libexec/mios/mios-summarize, usr/libexec/mios/mios-pg-query
use crate::support::{self, Json, Outcome, float_repr};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-ingest", main)];

const USAGE: &str = "usage: mios-ingest [-h] [--path PATH] [--file FILE] [--ext EXT] [--max MAX]
                   [--dry-run]\n";
const OPTIONS: &str = "
options:
  -h, --help   show this help message and exit
  --path PATH
  --file FILE
  --ext EXT
  --max MAX
  --dry-run\n";
const FLAGS: [&str; 6] = ["--help", "--path", "--file", "--ext", "--max", "--dry-run"];

struct Settings {
    table: String,
    summarize: String,
    pg_query: String,
    embed_model: String,
    embed_url: String,
    embed_chars: usize,
}

struct Args {
    path: String,
    file: String,
    ext: String,
    max: i64,
    dry_run: bool,
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn settings() -> Result<Settings, String> {
    let chars = env("MIOS_INGEST_EMBED_MAX_CHARS", "1200");
    let port = env("MIOS_PORTS_LLM_LIGHT", "8500");
    Ok(Settings {
        table: env("MIOS_KNOWLEDGE_TABLE", "knowledge"),
        summarize: env("MIOS_SUMMARIZE_BIN", "mios-summarize"),
        pg_query: env("MIOS_PG_QUERY_BIN", "/usr/libexec/mios/mios-pg-query"),
        embed_model: env("MIOS_AI_EMBED_MODEL", "nomic-embed-text"),
        embed_url: env(
            "MIOS_VERB_EMBED_URL",
            &format!("http://localhost:{port}/v1/embeddings"),
        ),
        embed_chars: chars
            .trim()
            .parse()
            .map_err(|_| format!("MIOS_INGEST_EMBED_MAX_CHARS is not a count: '{chars}'"))?,
    })
}

/// The flag `arg` names, in full or by a unique prefix, and its `=value`.
fn flag(arg: &str) -> Option<(&'static str, Option<&str>)> {
    if arg == "-h" {
        return Some(("--help", None));
    }
    let (name, value) = arg
        .split_once('=')
        .map_or((arg, None), |(n, v)| (n, Some(v)));
    (name.len() > 2)
        .then(|| FLAGS.into_iter().find(|f| f.starts_with(name)))?
        .map(|f| (f, value))
}

fn is_value(arg: &str) -> bool {
    let number = |rest: &str| rest.chars().all(|c| c.is_ascii_digit() || c == '.');
    flag(arg).is_none() && (arg.strip_prefix('-').is_none_or(number) || arg.contains(' '))
}

/// None means help was asked for.
fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let mut out = Args {
        path: String::new(),
        file: String::new(),
        ext: env("MIOS_INGEST_EXTS", "md,txt,rst,org"),
        max: 100,
        dry_run: false,
    };
    let mut unknown: Vec<&str> = Vec::new();
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            unknown.push(arg);
            unknown.extend(rest.by_ref());
            break;
        }
        let Some((name, inline)) = flag(arg) else {
            unknown.push(arg);
            continue;
        };
        if matches!(name, "--help" | "--dry-run") {
            if let Some(value) = inline {
                return Err(format!(
                    "argument {name}: ignored explicit argument '{value}'"
                ));
            }
            if name == "--help" {
                return Ok(None);
            }
            out.dry_run = true;
            continue;
        }
        let value = inline
            .or_else(|| rest.next_if(|next| is_value(next)))
            .ok_or_else(|| format!("argument {name}: expected one argument"))?;
        match name {
            "--path" => out.path = value.into(),
            "--file" => out.file = value.into(),
            "--ext" => out.ext = value.into(),
            _ => {
                out.max = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("argument --max: invalid int value: '{value}'"))?
            }
        }
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(Some(out))
}

/// Python's str.strip(), which also drops the four ASCII separator controls.
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn head(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

/// Adds matching files, a directory's own before its subdirectories', until `max` is reached.
/// A symlink to a directory is neither listed nor entered.
fn walk(dir: &Path, exts: &[String], max: i64, out: &mut Vec<PathBuf>) {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if !path.is_symlink() {
                dirs.push(path);
            }
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let ext = name.rsplit('.').next().unwrap_or_default();
        if exts.is_empty() || exts.iter().any(|e| e == ext) {
            out.push(path);
            if out.len() as i64 >= max {
                return;
            }
        }
    }
    for dir in dirs {
        walk(&dir, exts, max, out);
        if !out.is_empty() && out.len() as i64 >= max {
            return;
        }
    }
}

fn collect(args: &Args) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !args.file.is_empty() {
        let file = PathBuf::from(&args.file);
        if file.is_file() {
            out.push(file);
        }
        return out;
    }
    let exts: Vec<String> = args
        .ext
        .split(',')
        .map(|e| strip(e).to_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    walk(Path::new(&args.path), &exts, args.max, &mut out);
    out
}

/// The `l0` and `l1` tiers; Null when the summarizer gives nothing usable.
fn summarize(cfg: &Settings, raw: &str) -> Json {
    let argv = [&cfg.summarize, "--text", raw, "--tiers", "l0,l1", "--json"];
    support::run(&argv, None, Some(Duration::from_secs(130)))
        .ok()
        .filter(|done| !done.timed_out)
        .and_then(|done| Json::parse(std::str::from_utf8(&done.stdout).ok()?).ok())
        .unwrap_or(Json::Null)
}

/// The proxy urllib would use for `url`. HTTPS_PROXY and ALL_PROXY do not apply to plain http, so
/// note text for the local lane never goes to them.
fn http_proxy(url: &str, var: impl Fn(&str) -> Option<String>) -> Outcome<Option<String>> {
    let named = |lower: &str, upper: &str| var(lower).or_else(|| var(upper)).unwrap_or_default();
    let uri: ureq::http::Uri = url.parse()?;
    let host = uri.host().unwrap_or_default().to_lowercase();
    let with_port = format!("{host}:{}", uri.port_u16().unwrap_or(80));
    let excluded = named("no_proxy", "NO_PROXY");
    let direct = excluded.trim() == "*"
        || excluded.split(',').any(|name| {
            let name = name.trim().trim_start_matches('.').to_lowercase();
            let suffix = format!(".{name}");
            let hit = |h: &str| h == name || h.ends_with(&suffix);
            !name.is_empty() && (hit(&host) || hit(&with_port))
        });
    let proxy = named("http_proxy", "HTTP_PROXY");
    Ok(Some(proxy).filter(|p| !direct && !p.is_empty()))
}

/// The same through a proxy. curl, because ureq tunnels with CONNECT, which plain-http proxies refuse.
/// Its settings go in on stdin: a proxy password or note text must not reach the process list.
fn post_through(proxy: &str, url: &str, body: &str, limit: Duration) -> Outcome<(u16, Vec<u8>)> {
    let mut config = String::from("silent\nshow-error\nlocation\nnoproxy = \"\"\n");
    for (name, value) in [
        ("max-time", limit.as_secs().to_string().as_str()),
        ("proxy", proxy),
        ("url", url),
        ("header", "Content-Type: application/json"),
        ("data-binary", body),
        ("write-out", "\n%{http_code}"),
    ] {
        let value = value.replace('\\', "\\\\").replace('"', "\\\"");
        let value = value.replace('\n', "\\n").replace('\r', "\\r");
        config.push_str(&format!("{name} = \"{value}\"\n"));
    }
    let wait = Some(limit + Duration::from_secs(2));
    let mut done = support::run(&["curl", "-q", "-K", "-"], Some(config.as_bytes()), wait)?;
    if done.code != 0 {
        return Err(String::from_utf8_lossy(&done.stderr).trim().into());
    }
    let cut = done.stdout.iter().rposition(|b| *b == b'\n');
    let cut = cut.ok_or("curl gave no status")?;
    let status = std::str::from_utf8(&done.stdout[cut + 1..])?.parse()?;
    done.stdout.truncate(cut);
    Ok((status, done.stdout))
}

/// POSTs JSON; returns the status and the body.
fn post(url: &str, body: &str) -> Outcome<(u16, Vec<u8>)> {
    let json = ("Content-Type", "application/json");
    let limit = Duration::from_secs(60);
    if !url.starts_with("http://") {
        let reply = support::http("POST", url, &[json], Some(body.as_bytes()), limit)?;
        return Ok((reply.status, reply.body));
    }
    if let Some(proxy) = http_proxy(url, |name| std::env::var(name).ok())? {
        return post_through(&proxy, url, body, limit);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(limit))
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let mut reply = agent.post(url).header(json.0, json.1).send(body)?;
    let bytes = reply.body_mut().with_config().limit(256 << 20);
    let bytes = bytes.read_to_vec()?;
    Ok((reply.status().as_u16(), bytes))
}

/// The embedding as a pgvector literal. Any failure gives None, and the row is stored without one.
fn embed(cfg: &Settings, input: &str) -> Option<String> {
    let input = strip(input);
    if input.is_empty() {
        return None;
    }
    let ask = || -> Outcome<Option<Json>> {
        let body = dict(vec![
            ("model", text(&cfg.embed_model)),
            ("input", text(head(input, cfg.embed_chars))),
        ]);
        let (status, body) = post(&cfg.embed_url, &body.dumps(false, true))?;
        match status {
            200 => Ok(Some(Json::parse(std::str::from_utf8(&body)?)?)),
            201..=299 => Ok(None),
            status => Err(format!("HTTP Error {status}").into()),
        }
    };
    let reply = match ask() {
        Ok(reply) => reply?,
        Err(e) => {
            let why = e.to_string();
            let _ = writeln!(
                io::stderr(),
                "[mios-ingest] embed call failed (emb NULL): {}",
                head(&why, 160)
            );
            return None;
        }
    };
    let Some(Json::List(data)) = reply.get("data") else {
        return None;
    };
    let Some(Json::List(vector)) = data.first()?.get("embedding") else {
        return None;
    };
    let numbers: Option<Vec<String>> = vector
        .iter()
        .map(|x| match x {
            Json::Int(n) => Some(float_repr(*n as f64)),
            Json::Float(n) => Some(float_repr(*n)),
            _ => None,
        })
        .collect();
    numbers
        .filter(|n| !n.is_empty())
        .map(|n| format!("[{}]", n.join(",")))
}

/// Replaces the source's row in one transaction. File text is only ever a bound parameter.
fn store(cfg: &Settings, source: &str, l0: &str, l1: &str, emb: Option<&str>) -> Outcome<()> {
    let table = &cfg.table;
    let sources = Json::List(vec![text(source)]).dumps(false, true);
    let answer = format!("[ingested from {source}]\n\n{l1}");
    let mut params = vec![
        text(head(l0, 300)),
        text(head(&answer, 6000)),
        text(&sources),
    ];
    let (column, value) = match emb {
        Some(vector) => {
            params.push(text(vector));
            (", emb", ", $4::vector")
        }
        None => ("", ""),
    };
    let statement = |sql: String, params| {
        dict(vec![
            ("sql", Json::Str(sql)),
            ("params", Json::List(params)),
        ])
    };
    let batch = dict(vec![(
        "statements",
        Json::List(vec![
            statement(
                format!(
                    "DELETE FROM {table} WHERE sources @> $1::jsonb AND session_id = 'ingest';"
                ),
                vec![text(&sources)],
            ),
            statement(
                format!(
                    "INSERT INTO {table} (q, answer, sources, session_id{column}) VALUES ($1, $2, $3::jsonb, 'ingest'{value});"
                ),
                params,
            ),
        ]),
    )]);
    let done = support::run(
        &[&cfg.pg_query, "--exec-json"],
        Some(batch.dumps(false, true).as_bytes()),
        Some(Duration::from_secs(90)),
    )
    .map_err(|e| format!("{}: {e}", cfg.pg_query))?;
    if done.timed_out {
        return Err(format!("{} timed out after 90 seconds", cfg.pg_query).into());
    }
    if done.code != 0 {
        return Err(format!("pg error: {}", String::from_utf8_lossy(&done.stderr)).into());
    }
    Ok(())
}

fn ingest(cfg: &Settings, args: &Args) -> (Json, i32) {
    if args.path.is_empty() && args.file.is_empty() {
        let error = text("need --path or --file");
        return (dict(vec![("ok", Json::Bool(false)), ("error", error)]), 2);
    }
    let found = collect(args);
    let (mut ingested, mut skipped, mut report) = (0, 0, Vec::new());
    for path in &found {
        let source = path.to_string_lossy();
        let raw = fs::read(path).unwrap_or_default();
        let raw = String::from_utf8_lossy(&raw)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let raw = strip(&raw);
        if raw.is_empty() {
            skipped += 1;
            continue;
        }
        let mut row = vec![("source", text(&source))];
        if args.dry_run {
            ingested += 1;
            row.push(("chars", Json::Int(raw.chars().count() as i64)));
            row.push(("action", text("would-ingest")));
            report.push(dict(row));
            continue;
        }
        // A lossy path would neither lead back to the file nor match it on the next run.
        let stored = if path.to_str().is_none() {
            Err("the path is not UTF-8".into())
        } else {
            let tiers = summarize(cfg, head(raw, 12000));
            let tier = |key| {
                let value = tiers.get(key).and_then(Json::as_str);
                value.filter(|v| !v.is_empty()).map(strip)
            };
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let l0 = tier("l0").unwrap_or(strip(&name));
            let l1 = tier("l1").unwrap_or(strip(head(raw, 2000)));
            let emb = embed(cfg, &format!("{l0}\n{l1}"));
            store(cfg, &source, l0, l1, emb.as_deref())
                .map(|()| (head(l0, 120).to_owned(), emb.is_some()))
        };
        match stored {
            Ok((l0, embedded)) => {
                ingested += 1;
                row.push(("l0", Json::Str(l0)));
                row.push(("embedded", Json::Bool(embedded)));
            }
            Err(e) => {
                skipped += 1;
                row.push(("error", text(head(&e.to_string(), 120))));
            }
        }
        report.push(dict(row));
    }
    report.truncate(50);
    let extra = if found.is_empty() {
        ("note", text("no matching files"))
    } else {
        ("dry_run", Json::Bool(args.dry_run))
    };
    let result = dict(vec![
        ("ok", Json::Bool(true)),
        ("ingested", Json::Int(ingested)),
        ("skipped", Json::Int(skipped)),
        extra,
        ("sources", Json::List(report)),
    ]);
    (result, 0)
}

fn main(args: &[String]) -> i32 {
    let cfg = match settings() {
        Ok(cfg) => cfg,
        Err(e) => {
            let _ = writeln!(io::stderr(), "mios-ingest: error: {e}");
            return 1;
        }
    };
    // SIGPIPE stays ignored: a database client that exits before reading must not end the run.
    let (out, code) = match parse(args) {
        Ok(Some(args)) => {
            let (result, code) = ingest(&cfg, &args);
            (result.dumps(false, true) + "\n", code)
        }
        Ok(None) => (format!("{USAGE}{OPTIONS}"), 0),
        Err(e) => {
            let _ = writeln!(io::stderr(), "{USAGE}mios-ingest: error: {e}");
            return 2;
        }
    };
    match io::stdout().write_all(out.as_bytes()) {
        Ok(()) => code,
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn parsed(args: &[&str]) -> Result<Option<Args>, String> {
        parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    fn tool(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().into()
    }

    /// Settings whose helpers live in `dir`; the embedding port refuses connections.
    fn local(dir: &Path, pg: &str) -> Settings {
        Settings {
            table: "knowledge".into(),
            summarize: tool(
                dir,
                "sum",
                r#"printf '%s' '{"l0":" Tïtle ","l1":"Over\nview"}'"#,
            ),
            pg_query: tool(dir, "pg", pg),
            embed_model: "m".into(),
            embed_url: "http://127.0.0.1:1/".into(),
            embed_chars: 8,
        }
    }

    #[test]
    fn arguments_follow_argparse() {
        let args = parsed(&["--pa", "-a b", "--max=-3", "--dry"])
            .unwrap()
            .unwrap();
        assert_eq!(
            (args.path.as_str(), args.max, args.dry_run),
            ("-a b", -3, true)
        );
        for (args, error) in [
            (&["--path"][..], "argument --path: expected one argument"),
            (&["--path", "-x"], "argument --path: expected one argument"),
            (&["--max", "x"], "argument --max: invalid int value: 'x'"),
            (&["a", "--bogus"], "unrecognized arguments: a --bogus"),
            (
                &["--", "--path", "d"],
                "unrecognized arguments: -- --path d",
            ),
        ] {
            assert_eq!(parsed(args).err().as_deref(), Some(error));
        }
        assert!(parsed(&["-h"]).unwrap().is_none());
    }

    #[test]
    fn only_the_http_proxy_carries_note_text() {
        let pick = |url: &str, set: &[(&str, &str)]| {
            let var = |name: &str| set.iter().find(|v| v.0 == name).map(|v| v.1.to_owned());
            http_proxy(url, var).unwrap()
        };
        let (url, http) = ("http://a.lan:8500/v1", ("HTTP_PROXY", "http://p:3"));
        assert_eq!(
            pick(url, &[("HTTPS_PROXY", "http://p:1"), ("ALL_PROXY", "p:2")]),
            None
        );
        assert_eq!(pick(url, &[http]), Some("http://p:3".into()));
        assert_eq!(pick(url, &[http, ("http_proxy", "")]), None);
        for skip in ["*", "x, .LAN", "a.lan", "a.lan:8500"] {
            assert_eq!(pick(url, &[http, ("no_proxy", skip)]), None, "{skip}");
        }
        assert_eq!(
            pick(url, &[http, ("no_proxy", "an,b.lan,")]),
            Some("http://p:3".into())
        );
    }

    #[test]
    fn a_dry_run_counts_text_and_skips_empty_or_unreadable_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(
            dir.path().join("sub/b.MD"),
            b"\x1c # Caf\xc3\xa9 \r\nbad \xff byte\r\n",
        )
        .unwrap();
        fs::write(dir.path().join("empty.md"), "").unwrap();
        fs::write(dir.path().join("skip.py"), "x").unwrap();
        std::os::unix::fs::symlink("nope", dir.path().join("dangling.md")).unwrap();
        std::os::unix::fs::symlink("sub", dir.path().join("again")).unwrap();
        let args = parsed(&["--path", root, "--ext", " MD ,txt", "--dry-run"])
            .unwrap()
            .unwrap();
        let (result, code) = ingest(&local(dir.path(), "exit 9"), &args);
        assert_eq!(code, 0);
        assert_eq!(
            result.dumps(false, true),
            format!(
                r#"{{"ok": true, "ingested": 1, "skipped": 2, "dry_run": true, "sources": [{{"source": "{root}/sub/b.MD", "chars": 18, "action": "would-ingest"}}]}}"#
            )
        );
    }

    #[test]
    fn a_file_is_bound_and_a_database_error_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "plain").unwrap();
        let (file, log) = (file.to_str().unwrap(), dir.path().join("log"));
        let args = parsed(&["--file", file]).unwrap().unwrap();

        let mut cfg = local(dir.path(), &format!("cat > {}", log.display()));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        cfg.embed_url = format!("http://{}/", server.server_addr());
        let worker = std::thread::spawn(move || {
            let mut request = server.recv().unwrap();
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let reply = r#"{"data":[{"embedding":[1,0.25,-1e-7,3e20]}]}"#;
            request
                .respond(tiny_http::Response::from_string(reply))
                .unwrap();
            body
        });
        let (result, _) = ingest(&cfg, &args);
        assert_eq!(
            worker.join().unwrap(),
            r#"{"model": "m", "input": "T\u00eftle\nOv"}"#
        );
        assert_eq!(
            result.dumps(false, true),
            format!(
                r#"{{"ok": true, "ingested": 1, "skipped": 0, "dry_run": false, "sources": [{{"source": "{file}", "l0": "T\u00eftle", "embedded": true}}]}}"#
            )
        );
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            format!(
                r#"{{"statements": [{{"sql": "DELETE FROM knowledge WHERE sources @> $1::jsonb AND session_id = 'ingest';", "params": ["[\"{file}\"]"]}}, {{"sql": "INSERT INTO knowledge (q, answer, sources, session_id, emb) VALUES ($1, $2, $3::jsonb, 'ingest', $4::vector);", "params": ["T\u00eftle", "[ingested from {file}]\n\nOver\nview", "[\"{file}\"]", "[1.0,0.25,-1e-07,3e+20]"]}}]}}"#
            )
        );

        let (result, code) = ingest(&local(dir.path(), "echo boom >&2; exit 3"), &args);
        assert_eq!(code, 0);
        assert_eq!(
            result.dumps(false, true),
            format!(
                r#"{{"ok": true, "ingested": 0, "skipped": 1, "dry_run": false, "sources": [{{"source": "{file}", "error": "pg error: boom\n"}}]}}"#
            )
        );
    }
}
