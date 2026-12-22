// AI-hint: Archives and purges kernel crash dumps from pstore, and embeds the docs into pgvector for retrieval by agents.
// AI-related: usr/lib/systemd/system/mios-pstore.service, usr/libexec/mios/mios-ai-clear, usr/libexec/mios/mios-pg-query, usr/lib/mios/agent-pipe/server.py
use crate::support::{self, Json, Outcome};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-pstore", pstore), ("mios-rag", rag)];

const PSTORE_USAGE: &str = "usage: mios-pstore [-h] [--pstore-dir PSTORE_DIR] [--archive-dir ARCHIVE_DIR] [--extract] [--purge] [--dry-run] [--json]";
const RAG_USAGE: &str = "usage: mios-rag [-h] {ingest [--dir DIR]... | query [--k K] text}";
const PG_QUERY: &str = "/usr/libexec/mios/mios-pg-query";

fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn misuse(usage: &str, problem: &str) -> i32 {
    eprintln!("{usage}\nerror: {problem}");
    2
}

/// Splits a command line as argparse does: (option, value), with "" naming a positional.
/// `spec` pairs each option with whether it takes a value. Err holds the exit status.
fn options<'a>(
    usage: &str,
    spec: &[(&'a str, bool)],
    args: &[String],
) -> Result<Vec<(&'a str, String)>, i32> {
    let named = |arg: &str| -> Vec<(&'a str, bool)> {
        let name = arg.split('=').next().unwrap_or_default();
        let exact = spec.iter().filter(|o| o.0 == name);
        let close = spec
            .iter()
            .filter(|o| name.len() > 2 && o.0.starts_with(name));
        match exact.clone().count() {
            0 => close.copied().collect(),
            _ => exact.copied().collect(),
        }
    };
    // Free text that merely starts with a dash (a list item, a negative number) is a value.
    let is_option = |arg: &str| {
        arg.len() > 1
            && arg.starts_with('-')
            && (!named(arg).is_empty() || !(arg.contains(' ') || arg.parse::<f64>().is_ok()))
    };
    let mut found = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            found.extend(args.map(|rest| ("", rest.clone())));
            break;
        }
        if !is_option(arg) {
            found.push(("", arg.clone()));
            continue;
        }
        if arg == "-h" || (arg.len() > 2 && "--help".starts_with(arg.as_str())) {
            say(usage);
            return Err(0);
        }
        let [(name, takes_value)] = named(arg)[..] else {
            return Err(misuse(usage, &format!("unknown or ambiguous option {arg}")));
        };
        let value = match (takes_value, arg.split_once('=')) {
            (true, Some((_, value))) => value.to_owned(),
            (true, None) => args
                .next_if(|next| !is_option(next))
                .ok_or_else(|| misuse(usage, &format!("{name} expects one argument")))?
                .clone(),
            (false, None) => String::new(),
            (false, Some(_)) => return Err(misuse(usage, &format!("{name} takes no argument"))),
        };
        found.push((name, value));
    }
    Ok(found)
}

/// `str.strip()`, which also takes the ASCII separators that `trim` leaves.
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}

/// Undecodable bytes become U+FFFD and every line ending becomes `\n`.
fn read_text(path: &Path) -> std::io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn capture(pattern: &str, content: &str) -> Option<String> {
    let found = regex::Regex::new(pattern).ok()?.captures(content)?;
    Some(strip(found.get(1)?.as_str()).to_owned())
}

/// The line without its `[  120.450123] ` prefix.
fn unstamped(line: &str) -> Option<&str> {
    let inner = line.strip_prefix('[')?.trim_start();
    let rest = inner.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    let stamped = rest.len() < inner.len();
    let rest = rest.trim_start().strip_prefix(']')?.trim_start();
    stamped.then_some(rest)
}

/// Whether the line holds a `[<hex>]` address.
fn has_address(line: &str) -> bool {
    line.split("[<").skip(1).any(|tail| {
        let rest = tail.trim_start_matches(|c: char| c.is_ascii_hexdigit());
        rest.len() < tail.len() && rest.starts_with(">]")
    })
}

fn parse_panic_dump(content: &str) -> (String, Json) {
    let kind = [
        (
            "Kernel panic - not syncing:",
            r"Kernel panic - not syncing:\s*(.+)",
        ),
        (
            "BUG: unable to handle page fault",
            "(BUG: unable to handle page fault.+)",
        ),
        ("Oops:", r"(Oops:\s*.+)"),
    ]
    .into_iter()
    .find(|kind| content.contains(kind.0));
    let reason = kind
        .and_then(|kind| capture(kind.1, content))
        .unwrap_or_default();

    let mut backtrace = Vec::new();
    let mut in_trace = false;
    // Every line boundary str.splitlines() knows; a dump can hold control bytes.
    let boundary = |c| matches!(c, '\n' | '\x0b'..='\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
    for raw in content.split(boundary) {
        let line = unstamped(raw).unwrap_or(raw);
        if line.contains("Call Trace:") {
            in_trace = true;
        } else if !in_trace || line.starts_with("<TASK>") || line.starts_with("</TASK>") {
        } else if line.starts_with(['[', '?']) || has_address(line) {
            backtrace.push(text(strip(line)));
        } else if line.starts_with("---[ end trace")
            || line.starts_with("Kernel panic")
            || strip(line).is_empty()
        {
            in_trace = false;
        }
    }

    let registers = [
        (
            "RIP",
            r"RIP:\s*([0-9a-fA-F:]+\s+\[<[0-9a-fA-F]+>\]\s+[^\n]+)",
        ),
        ("CR2", r"CR2:\s*([0-9a-fA-F]+)"),
    ]
    .into_iter()
    .filter_map(|(name, pattern)| Some((name.to_owned(), text(capture(pattern, content)?))))
    .collect();
    let parsed = dict([
        ("is_panic", Json::Bool(kind.is_some())),
        ("reason", text(reason.clone())),
        ("backtrace", Json::List(backtrace)),
        ("registers", Json::Dict(registers)),
        ("timestamp", Json::Null),
    ]);
    (reason, parsed)
}

fn archive(dir: &Path, name: &str, content: &str) -> Option<Json> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let to = dir.join(format!("{now}-{name}"));
    fs::write(&to, content).ok()?;
    Some(text(to.to_string_lossy()))
}

/// Returns the JSON report and the plain one.
fn extract(source: &str, archive_dir: &Path, purge: bool, dry_run: bool) -> (Json, String) {
    let present = Path::new(source).exists();
    let mut names: Vec<OsString> = fs::read_dir(source)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| name.as_encoded_bytes().starts_with(b"dmesg-ramoops-"))
        .collect();
    names.sort();
    if !names.is_empty() && !dry_run && !archive_dir.exists() {
        // Only the archive itself is private; missing parents get the usual mode.
        if let Some(parent) = archive_dir.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::DirBuilder::new().mode(0o750).create(archive_dir);
    }

    let mut plain = format!("[pstore] Scanned {source}: found {} dump(s)", names.len());
    let mut panics = Vec::new();
    for name in &names {
        let path = Path::new(source).join(name);
        let name = name.to_string_lossy();
        let Ok(content) = read_text(&path) else {
            continue;
        };
        let size = content.chars().count();
        let (reason, parsed) = parse_panic_dump(&content);
        let label = match reason.as_str() {
            "" => "General / Non-panic log",
            reason => reason,
        };
        plain.push_str(&format!("\n  - {name} ({size} bytes): {label}"));

        let mut entry = vec![
            ("source_file".to_owned(), text(path.to_string_lossy())),
            ("filename".to_owned(), text(name.as_ref())),
            ("size_bytes".to_owned(), Json::Int(size as i64)),
            ("parsed".to_owned(), parsed),
        ];
        if !dry_run && archive_dir.is_dir() {
            entry
                .extend(archive(archive_dir, &name, &content).map(|to| ("archived_to".into(), to)));
        }
        let purged = purge && !dry_run && fs::remove_file(&path).is_ok();
        entry.push(("purged".to_owned(), Json::Bool(purged)));
        panics.push(Json::Dict(entry));
    }
    let report = dict([
        ("status", text(if present { "success" } else { "absent" })),
        ("pstore_dir", text(source)),
        ("dumps_found", Json::Int(names.len() as i64)),
        ("panics", Json::List(panics)),
    ]);
    (report, plain)
}

fn pstore(args: &[String]) -> i32 {
    let spec = [
        ("--pstore-dir", true),
        ("--archive-dir", true),
        ("--extract", false), // accepted for the unit; every run extracts
        ("--purge", false),
        ("--dry-run", false),
        ("--json", false),
    ];
    let given = match options(PSTORE_USAGE, &spec, args) {
        Ok(given) => given,
        Err(code) => return code,
    };
    if given.iter().any(|option| option.0.is_empty()) {
        return misuse(PSTORE_USAGE, "unrecognized arguments");
    }
    let last = |name| given.iter().rev().find(|o| o.0 == name).map(|o| &*o.1);
    let (report, plain) = extract(
        last("--pstore-dir").unwrap_or("/sys/fs/pstore"),
        Path::new(last("--archive-dir").unwrap_or("/var/log/mios/panics")),
        last("--purge").is_some(),
        last("--dry-run").is_some(),
    );
    say(&match last("--json") {
        Some(_) => report.pretty(2, false, true),
        None => plain,
    });
    0
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn embed_endpoint() -> String {
    let lane = || format!("http://localhost:{}", env("MIOS_PORTS_LLM_LIGHT", "8500"));
    let base = std::env::var("MIOS_RAG_EMBED_ENDPOINT").unwrap_or_else(|_| lane());
    let base = base.trim_end_matches('/');
    format!("{}/v1/embeddings", base.strip_suffix("/v1").unwrap_or(base))
}

/// The text's embedding as a pgvector literal; None when the lane stays unreachable or gives none.
fn embed(url: &str, input: &str) -> Option<String> {
    let body = dict([
        (
            "model",
            text(env("MIOS_RAG_EMBED_MODEL", "nomic-embed-text")),
        ),
        ("input", text(input.chars().take(4000).collect::<String>())),
    ])
    .dumps(false, true);
    let ask = || -> Outcome<Json> {
        let reply = support::http(
            "POST",
            url,
            &[("Content-Type", "application/json")],
            Some(body.as_bytes()),
            Duration::from_secs(15),
        )?;
        if !(200..300).contains(&reply.status) {
            return Err(format!("HTTP {}", reply.status).into());
        }
        let answer = Json::parse(std::str::from_utf8(&reply.body)?)?;
        let first = match answer.get("data") {
            Some(Json::List(rows)) => rows.first(),
            _ => None,
        };
        let found = first.unwrap_or(&answer).get("embedding").cloned();
        found
            .or(first.map(|_| Json::Null))
            .ok_or_else(|| "no embedding".into())
    };
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
        let Ok(embedding) = ask() else { continue };
        let Json::List(numbers) = embedding else {
            return None;
        };
        let numbers: Option<Vec<String>> = numbers
            .iter()
            .map(|number| match number {
                Json::Int(n) => Some(format!("{:.6}", *n as f64)),
                Json::Float(n) => Some(format!("{n:.6}")),
                _ => None,
            })
            .collect();
        return numbers
            .filter(|n| !n.is_empty())
            .map(|n| format!("[{}]", n.join(",")));
    }
    None
}

/// Rows of string columns. With `params`, values are bound out of band and never spliced into SQL.
fn pg(client: &str, sql: &str, params: Option<&[&str]>) -> Outcome<Vec<Vec<String>>> {
    let envelope = params.map(|params| {
        let params = params.iter().map(|p| text(*p)).collect();
        dict([("sql", text(sql)), ("params", Json::List(params))]).dumps(false, true)
    });
    let argument = if envelope.is_some() {
        "--exec-json"
    } else {
        sql
    };
    let done = support::run(
        &[client, argument],
        envelope.as_deref().map(str::as_bytes),
        Some(Duration::from_secs(90)),
    )
    .map_err(|error| format!("{client}: {error}"))?;
    if done.timed_out {
        return Err(format!("{client} timed out").into());
    }
    if done.code != 0 {
        let why = String::from_utf8_lossy(&done.stderr);
        return Err(format!("pg error: {}", why.chars().take(200).collect::<String>()).into());
    }
    Ok(String::from_utf8_lossy(&done.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| line.split('\t').map(str::to_owned).collect())
        .collect())
}

/// Paragraphs packed to about `limit` characters, each chunk opening with the tail of the last.
fn chunks(content: &str, limit: i64) -> Vec<String> {
    const OVERLAP: usize = 150;
    let mut out = Vec::new();
    let mut buffer = String::new();
    for paragraph in content.split("\n\n").map(strip) {
        if paragraph.is_empty() {
            continue;
        }
        let held = buffer.chars().count();
        if held > 0 && (held + paragraph.chars().count() + 2) as i64 > limit {
            out.push(strip(&buffer).to_owned());
            let tail: String = buffer.chars().skip(held.saturating_sub(OVERLAP)).collect();
            buffer = tail.split_once(' ').map_or(&*tail, |cut| cut.1).to_owned() + "\n\n";
        }
        buffer.push_str(paragraph);
        buffer.push_str("\n\n");
    }
    if !buffer.is_empty() {
        out.push(strip(&buffer).to_owned());
    }
    out
}

/// Every visible .md and .txt under `dir`, following links. An empty `dir` is the current one.
fn sources(dir: &Path, found: &mut BTreeSet<OsString>) {
    let dir = match dir.as_os_str().is_empty() {
        true => Path::new("."),
        false => dir,
    };
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.as_encoded_bytes();
        let path = entry.path();
        if name.starts_with(b".") {
            continue;
        }
        if name.ends_with(b".md") || name.ends_with(b".txt") {
            found.insert(path.clone().into());
        }
        if path.is_dir() {
            sources(&path, found);
        }
    }
}

/// `path` relative to `/`, with `.` and `..` folded.
fn from_root(path: &Path) -> String {
    let mut out = PathBuf::new();
    for part in std::path::absolute(path)
        .unwrap_or_else(|_| path.into())
        .components()
    {
        match part {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => drop(out.pop()),
            _ => {}
        }
    }
    out.to_string_lossy().into_owned()
}

fn ingest(client: &str, url: &str, dirs: &[String], limit: i64) -> Outcome<Json> {
    let mut files = BTreeSet::new();
    for dir in dirs {
        sources(Path::new(dir), &mut files);
    }
    if files.is_empty() {
        return Err("no source files found".into());
    }
    pg(client, "CREATE TABLE IF NOT EXISTS mios_rag (id bigserial PRIMARY KEY, source text, content text, emb vector(768));", None)?;
    // Without the index, search is only slower.
    let _ = pg(client, "CREATE INDEX IF NOT EXISTS mios_rag_emb_idx ON mios_rag USING hnsw (emb vector_cosine_ops);", None);
    pg(client, "TRUNCATE mios_rag;", None)?;
    let mut stored = 0;
    for file in files.iter().map(Path::new) {
        let Ok(content) = read_text(file) else {
            continue;
        };
        let source = from_root(file);
        for chunk in chunks(&content, limit) {
            let Some(vector) = embed(url, &chunk) else {
                continue;
            };
            let insert = "INSERT INTO mios_rag (source, content, emb) VALUES ($1, $2, $3::vector)";
            if pg(client, insert, Some(&[&source, &chunk, &vector])).is_ok() {
                stored += 1;
            }
        }
    }
    Ok(dict([
        ("ok", Json::Bool(true)),
        ("files", Json::Int(files.len() as i64)),
        ("chunks", Json::Int(stored)),
    ]))
}

fn query(client: &str, url: &str, question: &str, count: i64) -> Outcome<Json> {
    let vector = embed(url, question).ok_or("embed_failed")?;
    let sql = format!(
        "SELECT source, translate(content, E'\\n\\t\\r', '   '), \
         round((1 - (emb <=> $1::vector))::numeric, 4) \
         FROM mios_rag ORDER BY emb <=> $1::vector LIMIT {count};"
    );
    let hits = pg(client, &sql, Some(&[&vector]))?
        .into_iter()
        .filter(|row| row.len() >= 3)
        .map(|row| {
            dict([
                ("source", text(&row[0])),
                ("text", text(&row[1])),
                ("score", Json::Float(row[2].parse().unwrap_or(0.0))),
            ])
        })
        .collect();
    Ok(dict([("ok", Json::Bool(true)), ("hits", Json::List(hits))]))
}

fn rag(args: &[String]) -> i32 {
    let (command, rest) = match args.split_first() {
        Some((command, rest)) if command == "ingest" || command == "query" => (&**command, rest),
        _ => {
            return options(RAG_USAGE, &[], args).map_or_else(
                |code| code,
                |_| misuse(RAG_USAGE, "expected ingest or query"),
            )
        }
    };
    let option = if command == "ingest" { "--dir" } else { "--k" };
    let given = match options(RAG_USAGE, &[(option, true)], rest) {
        Ok(given) => given,
        Err(code) => return code,
    };
    let (texts, values): (Vec<_>, Vec<_>) = given.into_iter().partition(|o| o.0.is_empty());
    let mut values = values.into_iter().map(|option| option.1);
    let url = embed_endpoint();
    if command == "ingest" {
        if !texts.is_empty() {
            return misuse(RAG_USAGE, "unrecognized arguments");
        }
        let docs = env("MIOS_RAG_DOCS_DIR", "/usr/share/mios/docs");
        let dirs: Vec<String> = std::iter::once(docs).chain(values).collect();
        let done = env("MIOS_RAG_CHUNK_CHARS", "700")
            .trim()
            .parse()
            .map_err(|error| format!("MIOS_RAG_CHUNK_CHARS: {error}").into())
            .and_then(|limit| ingest(PG_QUERY, &url, &dirs, limit));
        return match done {
            Ok(report) => {
                say(&report.dumps(false, true));
                0
            }
            Err(error) => {
                eprintln!("mios-rag: {error}");
                1
            }
        };
    }
    let [(_, question)] = &texts[..] else {
        return misuse(RAG_USAGE, "query takes one text");
    };
    let Ok(count) = values.next_back().map_or(Ok(4), |k| k.trim().parse()) else {
        return misuse(RAG_USAGE, "--k takes an integer");
    };
    let (report, code) = match query(PG_QUERY, &url, question, count) {
        Ok(report) => (report, 0),
        Err(error) => {
            let failed = dict([
                ("ok", Json::Bool(false)),
                ("error", text(error.to_string())),
                ("hits", Json::List(Vec::new())),
            ]);
            (failed, 1)
        }
    };
    say(&report.dumps(false, true));
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const PANIC: &str = "[  120.450123] Kernel panic - not syncing: Fatal exception in interrupt\r
[  120.450160] RIP: 0010: [<ffffffff810a1234>]  faulting_instruction+0x14/0x30
[  120.450175] CR2: 00007f9012345000
[  120.450180] Call Trace:
[  120.450185]  <TASK>
[  120.450190]  [<ffffffff810b2345>] subfunction_a+0x25/0x50
[  120.450192]  not_an_address+0x1/0x2
[  120.450195]  ? tensor_worker+0x110/0x200
[  120.450205] ---[ end trace 0000000000000000 ]---
[  120.450210] ? after the trace
";

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_panic_is_parsed_archived_and_purged() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("pstore");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("dmesg-ramoops-0"), PANIC).unwrap();
        fs::write(source.join("console-ramoops-0"), "kept").unwrap();
        let archive_dir = root.path().join("log/panics");
        let source = source.to_str().unwrap();

        let (dry, _) = extract(source, &archive_dir, true, true);
        assert_eq!(dry.get("dumps_found"), Some(&Json::Int(1)));
        assert!(!archive_dir.exists());

        let (report, plain) = extract(source, &archive_dir, true, false);
        let Some(Json::List(panics)) = report.get("panics") else {
            panic!("no panics")
        };
        assert_eq!(
            panics[0].get("parsed").unwrap().dumps(false, true),
            r#"{"is_panic": true, "reason": "Fatal exception in interrupt", "backtrace": ["[<ffffffff810b2345>] subfunction_a+0x25/0x50", "? tensor_worker+0x110/0x200"], "registers": {"RIP": "0010: [<ffffffff810a1234>]  faulting_instruction+0x14/0x30", "CR2": "00007f9012345000"}, "timestamp": null}"#
        );
        assert!(
            plain.ends_with("(467 bytes): Fatal exception in interrupt"),
            "{plain}"
        );
        let archived = panics[0].get("archived_to").and_then(Json::as_str).unwrap();
        assert_eq!(
            fs::read_to_string(archived).unwrap(),
            PANIC.replace('\r', "")
        );
        assert_eq!(mode(&archive_dir), 0o750);
        assert_eq!(panics[0].get("purged"), Some(&Json::Bool(true)));
        assert_eq!(fs::read_dir(source).unwrap().count(), 1);
    }

    #[test]
    fn a_missing_pstore_is_absent_not_an_error() {
        let (report, _) = extract(
            "/nonexistent/pstore",
            Path::new("/nonexistent/a"),
            true,
            false,
        );
        assert_eq!(
            report.dumps(false, true),
            r#"{"status": "absent", "pstore_dir": "/nonexistent/pstore", "dumps_found": 0, "panics": []}"#
        );
    }

    #[test]
    fn free_text_with_a_dash_is_a_positional() {
        let parse = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            options(RAG_USAGE, &[("--k", true)], &args)
        };
        assert_eq!(
            parse(&["- a list item", "--k", "-5"]),
            Ok(vec![("", "- a list item".into()), ("--k", "-5".into())])
        );
        assert_eq!(parse(&["--", "--k"]), Ok(vec![("", "--k".into())]));
        assert_eq!(parse(&["--k"]), Err(2));
        assert_eq!(parse(&["--other"]), Err(2));
    }

    #[test]
    fn chunks_overlap_as_before() {
        assert_eq!(chunks("one \x0b\x1c\n\n\x1f\n\ntwo", 700), ["one\n\ntwo"]);
        assert_eq!(
            chunks(
                "One two three.\n\n  é four five six \n\n\n\nseven eight nine ten eleven\n\nlast",
                40
            ),
            [
                "One two three.\n\né four five six",
                "two three.\n\né four five six\n\n\n\nseven eight nine ten eleven",
                "three.\n\né four five six\n\n\n\nseven eight nine ten eleven\n\n\n\nlast"
            ]
        );
    }

    #[test]
    fn documents_are_embedded_stored_and_found() {
        let root = tempfile::tempdir().unwrap();
        let docs = root.path().join("docs");
        fs::create_dir_all(docs.join("a/.hidden")).unwrap();
        fs::write(docs.join("a/one.md"), "a 'quoted'; text").unwrap();
        fs::write(docs.join("a/.hidden/two.md"), "no").unwrap();
        fs::write(docs.join("bad.txt"), "refused").unwrap();
        let log = root.path().join("log");
        let client = root.path().join("client");
        fs::write(
            &client,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --exec-json ]; then i=$(cat); else i=$1; fi\n\
                 printf '%s\\n' \"$i\" >>'{}'\ncase $i in\n*hnsw*|*refused*) echo no >&2; exit 1;;\n\
                 *SELECT*) printf 'a.md\\tbody\\t0.5\\nshort\\n';;\nesac\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&client, fs::Permissions::from_mode(0o755)).unwrap();
        let client = client.to_str().unwrap();

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/embeddings", server.server_addr());
        let lane = std::thread::spawn(move || {
            for reply in [
                r#"{"data":[{"embedding":[1,-0.12345678]}]}"#,
                r#"{"data":[{"embedding":[2]}]}"#,
                r#"{"data":[{"embedding":[3]}]}"#,
                r#"{"data":[{}]}"#,
            ] {
                let request = server.recv().unwrap();
                request
                    .respond(tiny_http::Response::from_string(reply))
                    .unwrap();
            }
        });
        let dirs = [docs.to_str().unwrap().to_owned()];
        assert_eq!(
            ingest(client, &url, &dirs, 700).unwrap().dumps(false, true),
            r#"{"ok": true, "files": 2, "chunks": 1}"#
        );
        let sent = fs::read_to_string(&log).unwrap();
        assert!(sent.contains("\nTRUNCATE mios_rag;\n"));
        assert!(
            sent.contains(r#"/docs/a/one.md", "a 'quoted'; text", "[1.000000,-0.123457]"]}"#),
            "{sent}"
        );
        assert_eq!(
            query(client, &url, "q", 2).unwrap().dumps(false, true),
            r#"{"ok": true, "hits": [{"source": "a.md", "text": "body", "score": 0.5}]}"#
        );
        let failed = query(client, &url, "q", 2).unwrap_err();
        assert_eq!(failed.to_string(), "embed_failed");
        lane.join().unwrap();
        assert!(ingest(client, &url, &["/nonexistent".into()], 700).is_err());
    }

    #[test]
    fn from_test_pstore_crash_py() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("pstore");
        fs::create_dir(&source).unwrap();
        for (flags, kept, archived) in [
            ("--extract --purge --dry-run", 1, 0),
            ("--extract --json", 1, 1),
            ("--extract --purge --json", 0, 1),
            ("--extract --purge", 0, 1),
        ] {
            fs::write(source.join("dmesg-ramoops-0"), PANIC).unwrap();
            let archive_dir = tempfile::tempdir_in(root.path()).unwrap();
            let mut args = vec![
                format!("--pstore-dir={}", source.display()),
                "--archive-dir".into(),
                archive_dir.path().display().to_string(),
            ];
            args.extend(flags.split(' ').map(str::to_owned));
            assert_eq!(pstore(&args), 0, "{flags}");
            assert_eq!(fs::read_dir(&source).unwrap().count(), kept, "{flags}");
            let names: Vec<_> = fs::read_dir(archive_dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(names.len(), archived, "{flags}");
            assert!(names.iter().all(|name| name.ends_with("-dmesg-ramoops-0")));
        }
    }
}
