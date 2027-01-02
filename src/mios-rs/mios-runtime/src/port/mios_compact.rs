// AI-hint: Collects recent chats, launch failures, daemon state and commits into one markdown digest under /var/lib/mios/compacted, summarised by the local model.
// AI-related: usr/libexec/mios/mios-compact, usr/libexec/mios/mios-knowledge-add
use crate::{
    shared::sqlite::{first, Sqlite},
    support::{http, quiet_pipe, run, Json, Outcome},
};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-compact", main)];

const USAGE: &str =
    "usage: mios-compact [-h] [--since SINCE] [--chats CHATS] [--out OUT] [--stdout] [--no-llm]";
const HELP: &str =
    "mios-compact -- compact recent agent + system state into a single markdown digest

options:
  -h, --help     show this help message and exit
  --since SINCE  date(1) string, e.g. \"12 hours ago\"
  --chats CHATS  cap N most recent chats (default 12)
  --out OUT      explicit output path (default: timestamped)
  --stdout       print to stdout instead of writing a file
  --no-llm       skip the CPU summarization step";
const SYSTEM: &str =
    "You compact a multi-section MiOS session digest into a structured markdown brief. \
Preserve every fact from the input. NO prose padding, NO 'In summary', NO 'I hope this helps'. \
Output sections in this order:\n\
1. Headline (1 line: most important state change since the window started)\n\
2. Operator asks (bulleted)\n\
3. Agent actions taken (bulleted; cite tool names)\n\
4. Failures + verifier verdicts (bulleted)\n\
5. System state snapshot (1-3 lines)\n\
6. Carry-forward (1-3 lines: open follow-ups or pending state)\n\
Mirror the operator's language.";

fn setting(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// The value as text, or nothing when Python would call it false.
fn text(value: Option<&Json>) -> String {
    match value {
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0)) => String::new(),
        Some(Json::List(rows)) if rows.is_empty() => String::new(),
        Some(Json::Dict(rows)) if rows.is_empty() => String::new(),
        Some(Json::Str(text)) => text.clone(),
        Some(other) => other.dumps(false, false),
    }
}

fn field(record: &Json, key: &str, default: &str) -> String {
    match record.get(key) {
        None => default.into(),
        Some(Json::Null) => "None".into(),
        Some(Json::Str(text)) => text.clone(),
        Some(other) => other.dumps(false, false),
    }
}

fn iso(micros: i64) -> String {
    let format = if micros % 1_000_000 == 0 {
        "%Y-%m-%dT%H:%M:%S"
    } else {
        "%Y-%m-%dT%H:%M:%S%.6f"
    };
    chrono::DateTime::from_timestamp_micros(micros)
        .map_or_else(|| micros.to_string(), |t| t.format(format).to_string())
}

fn since_to_epoch(since: &str) -> i64 {
    run(
        &["date", "-d", since, "+%s"],
        None,
        Some(Duration::from_secs(4)),
    )
    .ok()
    .filter(|done| done.code == 0)
    .and_then(|done| String::from_utf8_lossy(&done.stdout).trim().parse().ok())
    .unwrap_or_else(|| chrono::Utc::now().timestamp() - 86400)
}

fn select(db: &Path, sql: &str) -> Outcome<Vec<Json>> {
    Sqlite {
        path: db,
        wait: Duration::from_secs(5),
        limit: Some(Duration::from_secs(30)),
    }
    .read(sql)
}

fn cell<'a>(row: &'a Json, name: &str) -> Option<&'a str> {
    row.get(name).and_then(Json::as_str)
}

/// (role, content) of the newest three user and three assistant rows of the active branch, oldest first.
/// A stale pointer, broken link or cycle anywhere in the ancestry gives nothing: messages of another
/// branch must not stand in.
fn active_branch(chat_id: &str, rows: &[Json], leaf: Option<&str>) -> Vec<(String, String)> {
    let prefix = format!("{chat_id}-");
    let mut by_id = HashMap::new();
    for row in rows {
        if let Some(id) = cell(row, "id") {
            by_id.insert(id.strip_prefix(&prefix).unwrap_or(id), row);
        }
    }
    let mut current = leaf;
    if current.is_none() {
        let parents: HashSet<_> = by_id
            .values()
            .filter_map(|row| cell(row, "parent_id"))
            .collect();
        let mut leaves = by_id.keys().filter(|id| !parents.contains(*id));
        current = leaves.next().copied();
        if current.is_none() || leaves.next().is_some() {
            return Vec::new();
        }
    }
    let mut picked: Vec<(String, String)> = Vec::new();
    while let Some(id) = current {
        // Removing each visited row makes a cycle look like a broken link.
        let Some(row) = by_id.remove(id) else {
            return Vec::new();
        };
        let role = cell(row, "role").unwrap_or_default();
        if matches!(role, "user" | "assistant") && picked.iter().filter(|p| p.0 == role).count() < 3
        {
            // Of rows that share an id, the first has the text.
            let first = rows
                .iter()
                .find(|other| cell(other, "id") == cell(row, "id"));
            let raw = first
                .and_then(|row| cell(row, "content"))
                .unwrap_or_default();
            let content = Json::parse(raw).map_or_else(|_| raw.into(), |v| text(Some(&v)));
            picked.push((role.into(), content));
        }
        current = cell(row, "parent_id");
    }
    picked.reverse();
    picked
}

fn render_chat(row: &Json, messages: Option<Vec<(String, String)>>) -> String {
    let chat = Json::parse(&text(row.get("chat"))).unwrap_or(Json::Null);
    let title = [
        text(chat.get("title")),
        text(row.get("title")),
        "(untitled)".into(),
    ]
    .into_iter()
    .find(|title| !title.is_empty())
    .unwrap_or_default();
    let messages = messages.unwrap_or_else(|| match chat.get("messages") {
        Some(Json::List(rows)) => rows
            .iter()
            .map(|m| (text(m.get("role")), text(m.get("content"))))
            .collect(),
        _ => Vec::new(),
    });
    let updated = match row.get("updated_at") {
        Some(Json::Int(seconds)) => iso(seconds.saturating_mul(1_000_000)),
        Some(Json::Float(seconds)) => iso((seconds * 1e6).round() as i64),
        other => text(other),
    };
    let mut out = format!(
        "### {}\n_chat_id: {}, updated: {updated}Z_\n",
        cut(&title, 80),
        cut(&text(row.get("id")), 12)
    );
    for (role, label, limit) in [("user", "user", 300), ("assistant", "agent", 400)] {
        let said: Vec<_> = messages.iter().filter(|m| m.0 == role).collect();
        for (_, content) in &said[said.len().saturating_sub(3)..] {
            let mut content = content.trim();
            if role == "assistant" && content.contains("<details") {
                content = content
                    .split_once("</details>")
                    .map_or(content, |(_, rest)| rest.trim());
            }
            out.push_str(&format!("- **{label}**: {}\n", cut(content, limit)));
        }
    }
    out
}

fn recent_chats(db: &Path, since: i64, max_chats: i64) -> String {
    if !db.is_file() {
        return format!("_OWUI db not present at {}_", db.display());
    }
    let scan = || -> Outcome<Vec<String>> {
        // Rows are looked up by column name, so every query names its columns: SQLite would give the name as declared.
        let columns = |table: &str| -> Outcome<HashSet<String>> {
            let sql = format!("SELECT name FROM pragma_table_info('{table}')");
            Ok(first(&select(db, &sql)?).into_iter().collect())
        };
        let chat = columns("chat")?;
        let message = columns("chat_message")?;
        let normalized = chat.contains("current_message_id")
            && ["id", "chat_id", "role", "parent_id", "content"]
                .iter()
                .all(|name| message.contains(*name));
        let title = if chat.contains("title") {
            "title"
        } else {
            "NULL"
        };
        let leaf = if normalized {
            "current_message_id"
        } else {
            "NULL"
        };
        let sql = format!(
            "SELECT id AS id, CAST(chat AS TEXT) AS chat, updated_at AS updated_at, {title} AS title, {leaf} AS leaf \
             FROM chat WHERE updated_at > {since} ORDER BY updated_at DESC LIMIT {max_chats}"
        );
        let render = |row: &Json| {
            let id = text(row.get("id"));
            let rows = if normalized {
                let sql = format!(
                    "SELECT id AS id, parent_id AS parent_id, role AS role, CAST(content AS TEXT) AS content \
                     FROM chat_message WHERE chat_id = '{}'",
                    id.replace('\'', "''")
                );
                select(db, &sql)?
            } else {
                Vec::new()
            };
            let branch = || active_branch(&id, &rows, cell(row, "leaf"));
            Ok(render_chat(row, (!rows.is_empty()).then(branch)))
        };
        select(db, &sql)?.iter().map(render).collect()
    };
    match scan() {
        Err(e) => format!("_chat scan failed: {e}_"),
        Ok(chats) if chats.is_empty() => "_no chats in window_".into(),
        Ok(chats) => chats.join("\n"),
    }
}

fn read_json(path: &Path) -> Outcome<Json> {
    Json::parse(&fs::read_to_string(path)?)
}

fn launch_failures(path: &Path) -> String {
    if !path.is_file() {
        return "_no launch_failures.json (mios-daemon launch_verifier not yet ticked)_".into();
    }
    let rows = match read_json(path) {
        Ok(Json::List(rows)) => rows,
        Ok(other) if text(Some(&other)).is_empty() => Vec::new(),
        Ok(_) => return "_failures file unreadable: not a list_".into(),
        Err(e) => return format!("_failures file unreadable: {e}_"),
    };
    if rows.is_empty() {
        return "_no false-success launches recorded_".into();
    }
    let lines: Vec<_> = rows[rows.len().saturating_sub(20)..]
        .iter()
        .map(|row| {
            format!(
                "- `{}` app=**{}** verdict=`{}` prompt: _{}_",
                field(row, "ts", "?"),
                field(row, "app", "?"),
                field(row, "verifier_summary", "?"),
                cut(&text(row.get("user_prompt")), 120)
            )
        })
        .collect();
    lines.join("\n")
}

fn daemon_state(path: &Path) -> String {
    if !path.is_file() {
        return "_no daemon state.json_".into();
    }
    let state = match read_json(path) {
        Ok(state) => state,
        Err(e) => return format!("_state.json unreadable: {e}_"),
    };
    let part = |key: &str| state.get(key).filter(|v| !text(Some(v)).is_empty());
    let mut out = Vec::new();
    if let Some(v) = part("classify") {
        out.push(format!(
            "- **classify** ({}): {}",
            field(v, "severity", "?"),
            field(v, "summary", "?")
        ));
    }
    if let Some(v) = part("refusal") {
        out.push(format!(
            "- **refusal**: model=`{}` phrase=_{}_",
            field(v, "model", "?"),
            cut(&text(v.get("phrase")), 120)
        ));
    }
    if let Some(v) = part("suggestions") {
        out.push(format!(
            "- **suggestions** ts={} count={}",
            field(v, "ts", "?"),
            field(v, "count", "?")
        ));
    }
    if let Some(v) = part("launch_verifier") {
        out.push(format!(
            "- **launch_verifier** ts={} scanned={} false_success={}",
            field(v, "ts", "?"),
            field(v, "claims_scanned", "0"),
            field(v, "false_success_count", "0")
        ));
    }
    if out.is_empty() {
        return "_state empty_".into();
    }
    out.join("\n")
}

fn git_commits(repo: &str, since_iso: &str) -> String {
    if !Path::new(repo).join(".git").is_dir() {
        return format!("_repo not at {repo}_");
    }
    let since = format!("--since={since_iso}");
    let argv = [
        "git",
        "-C",
        repo,
        "log",
        &since,
        "--oneline",
        "--no-decorate",
    ];
    let done = match run(&argv, None, Some(Duration::from_secs(8))) {
        Ok(done) if done.timed_out => {
            return "_git query failed: timed out after 8 seconds_".into()
        }
        Ok(done) => done,
        Err(e) => return format!("_git query failed: {e}_"),
    };
    let log = String::from_utf8_lossy(&done.stdout);
    let lines: Vec<_> = log
        .trim()
        .lines()
        .take(30)
        .map(|line| format!("- `{line}`"))
        .collect();
    if lines.is_empty() {
        return "_no commits in window_".into();
    }
    lines.join("\n")
}

/// The model's summary of `digest`, or `digest` itself when the model gives none.
fn summarize(base: &str, model: &str, digest: &str) -> String {
    let ask = || -> Outcome<String> {
        let payload = serde_json::json!({
            "model": model,
            "messages": [
                {"role": "system", "content": SYSTEM},
                {"role": "user", "content": cut(digest, 32000)},
            ],
            "max_tokens": 700, "temperature": 0.0, "stream": false,
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let base = base.trim_end_matches('/');
        let reply = http(
            "POST",
            &format!(
                "{}/v1/chat/completions",
                base.strip_suffix("/v1").unwrap_or(base)
            ),
            &[("Content-Type", "application/json")],
            Some(payload.to_string().as_bytes()),
            Duration::from_secs(90),
        )?;
        if !(200..300).contains(&reply.status) {
            return Err(format!("HTTP Error {}", reply.status).into());
        }
        let body: serde_json::Value = serde_json::from_slice(&reply.body)?;
        let message = &body["choices"][0]["message"];
        Ok(["content", "reasoning_content", "reasoning"]
            .iter()
            .filter_map(|key| message[key].as_str().map(str::trim))
            .find(|said| !said.is_empty())
            .unwrap_or(digest)
            .into())
    };
    ask().unwrap_or_else(|e| {
        eprintln!("[mios-compact] llm-summarize failed: {e}");
        digest.into()
    })
}

#[derive(Debug, PartialEq)]
struct Args {
    since: String,
    chats: i64,
    out: String,
    stdout: bool,
    no_llm: bool,
}

/// None means help was asked for. Long options may be abbreviated, as argparse allows.
fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let mut parsed = Args {
        since: "24 hours ago".into(),
        chats: 12,
        out: String::new(),
        stdout: false,
        no_llm: false,
    };
    // Reported last, so that a later --help still wins.
    let mut unknown: Vec<&str> = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "-h" {
            return Ok(None);
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        let known = [
            "--since", "--chats", "--out", "--stdout", "--no-llm", "--help",
        ];
        let mut matching = known
            .iter()
            .filter(|known| name.len() > 2 && known.starts_with(name));
        let option = match (matching.next(), matching.next()) {
            (Some(option), None) => *option,
            (Some(_), _) => return Err(format!("ambiguous option: {name}")),
            _ => {
                unknown.push(arg);
                continue;
            }
        };
        if matches!(option, "--stdout" | "--no-llm" | "--help") {
            if inline.is_some() {
                return Err(format!("argument {option}: takes no value"));
            }
            match option {
                "--stdout" => parsed.stdout = true,
                "--no-llm" => parsed.no_llm = true,
                _ => return Ok(None),
            }
            continue;
        }
        let is_option = |v: &str| {
            v.len() > 1 && v.starts_with('-') && !v.contains(' ') && v.parse::<f64>().is_err()
        };
        let value = inline
            .or_else(|| rest.next().map(String::as_str).filter(|v| !is_option(v)))
            .ok_or_else(|| format!("argument {option}: expected one argument"))?;
        match option {
            "--since" => parsed.since = value.into(),
            "--out" => parsed.out = value.into(),
            _ => {
                parsed.chats = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("argument --chats: invalid int value: '{value}'"))?;
            }
        }
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(Some(parsed))
}

fn main(args: &[String]) -> i32 {
    let args = match parse(args) {
        Ok(Some(args)) => args,
        Ok(None) => {
            quiet_pipe();
            println!("{USAGE}\n\n{HELP}");
            return 0;
        }
        Err(e) => {
            eprintln!("{USAGE}\nmios-compact: error: {e}");
            return 2;
        }
    };
    let since = since_to_epoch(&args.since);
    let since_iso = iso(since.saturating_mul(1_000_000));
    let now = chrono::Utc::now();
    let now_iso = iso(now.timestamp_micros());
    let state_file = |name, default| PathBuf::from(setting(name, default));

    let raw = format!(
        "# MiOS session digest\n_window: {since_iso}Z → {now_iso}Z_\n\n\
         ## Recent operator chats\n{}\n\n\
         ## Launch verifier failures\n{}\n\n\
         ## Daemon state snapshot\n{}\n\n\
         ## Git commits this window\n{}",
        recent_chats(
            &state_file("MIOS_OWUI_DB", "/var/lib/mios/open-webui/webui.db"),
            since,
            args.chats
        ),
        launch_failures(&state_file(
            "MIOS_DAEMON_LAUNCH_FAILURES",
            "/var/lib/mios/daemon/launch_failures.json"
        )),
        daemon_state(&state_file(
            "MIOS_DAEMON_STATE",
            "/var/lib/mios/daemon/state.json"
        )),
        git_commits(&setting("MIOS_REPO_ROOT", "/mnt/c/MiOS"), &since_iso),
    );
    let digest = if args.no_llm {
        raw
    } else {
        let model = setting("MIOS_COMPACT_MODEL", "granite4.1:8b");
        let port = setting("MIOS_PORTS_LLM_LIGHT", "8500");
        let url = setting("MIOS_LLM_URL", &format!("http://127.0.0.1:{port}"));
        format!(
            "# MiOS session digest (compacted)\n\n\
             _compacted by `{model}` at {now_iso}Z; raw digest covers {since_iso}Z → {now_iso}Z._\n\n\
             {}\n\n---\n\n\
             <details><summary>Raw section dumps (uncompacted)</summary>\n\n{raw}\n\n</details>",
            summarize(&url, &model, &raw)
        )
    };

    quiet_pipe();
    if args.stdout {
        return match writeln!(std::io::stdout(), "{digest}") {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("mios-compact: cannot write to stdout: {e}");
                1
            }
        };
    }
    let folder = state_file("MIOS_COMPACTED_DIR", "/var/lib/mios/compacted");
    let path = if args.out.is_empty() {
        folder.join(format!(
            "digest-{}.md",
            chrono::Utc::now().format("%Y-%m-%dT%H-%M-%SZ")
        ))
    } else {
        PathBuf::from(&args.out)
    };
    if let Err(e) = fs::create_dir_all(&folder).and_then(|()| fs::write(&path, &digest)) {
        eprintln!("mios-compact: cannot write {}: {e}", path.display());
        return 1;
    }
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
    println!(
        "[mios-compact] wrote {} ({} chars)",
        path.display(),
        digest.chars().count()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_read_and_each_section_renders() {
        let parse = |words: &[&str]| {
            let words: Vec<_> = words.iter().map(|w| w.to_string()).collect();
            super::parse(&words)
        };
        let window = ["--sin", "-2 hours", "--chats=-1", "--no"];
        let got = parse(&window).unwrap().unwrap();
        assert_eq!(
            (got.since.as_str(), got.chats, got.no_llm),
            ("-2 hours", -1, true)
        );
        for (words, why) in [
            (&["--s", "x"][..], "ambiguous option: --s"),
            (
                &["--out", "--stdout"][..],
                "argument --out: expected one argument",
            ),
            (
                &["--chats", "x"][..],
                "argument --chats: invalid int value: 'x'",
            ),
            (&["extra"][..], "unrecognized arguments: extra"),
        ] {
            assert_eq!(parse(words), Err(why.into()), "{words:?}");
        }
        assert_eq!(parse(&["--help"]), Ok(None));
        assert_eq!(parse(&["extra", "--bad", "-h"]), Ok(None));

        let tree = [
            ("c-u", None, "user"),
            ("c-a", Some("u"), "assistant"),
            ("c-b", Some("u"), "assistant"),
            ("c-x", Some("gone"), "user"),
        ];
        let cycle = [("c-a", Some("b"), "assistant"), ("c-b", Some("a"), "user")];
        for (label, rows, leaf, expected) in [
            ("whole branch", &tree[..], Some("a"), "c-u c-a"),
            ("broken link", &tree[..], Some("x"), ""),
            ("stale pointer", &tree[..], Some("stale"), ""),
            ("several leaves", &tree[..], None, ""),
            ("one leaf", &tree[..2], None, "c-u c-a"),
            ("cycle", &cycle[..], Some("a"), ""),
        ] {
            let text = |text: &str| Json::Str(text.into());
            let rows: Vec<_> = rows
                .iter()
                .map(|(id, parent, role)| {
                    Json::Dict(vec![
                        ("id".into(), text(id)),
                        ("parent_id".into(), parent.map_or(Json::Null, text)),
                        ("role".into(), text(role)),
                        ("content".into(), text(id)),
                    ])
                })
                .collect();
            let picked = active_branch("c", &rows, leaf);
            let ids: Vec<_> = picked.into_iter().map(|row| row.1).collect();
            assert_eq!(ids.join(" "), expected, "{label}");
        }

        let chat = r#"{"title":"Legacy","messages":[{"role":"user","content":"q0"},{"role":"user","content":"q1"},{"role":"user","content":" q2 "},{"role":"user","content":"q3"},7,{"role":"assistant","content":"<details>think</details>\nanswer"},{"role":"assistant","content":null}]}"#;
        let row = Json::Dict(vec![
            ("id".into(), Json::Str("0123456789abcdef".into())),
            ("chat".into(), Json::Str(chat.into())),
            ("updated_at".into(), Json::Float(300000.5)),
            ("title".into(), Json::Str("column title".into())),
        ]);
        assert_eq!(
            render_chat(&row, None),
            "### Legacy\n_chat_id: 0123456789ab, updated: 1970-01-04T11:20:00.500000Z_\n- **user**: q1\n- **user**: q2\n- **user**: q3\n- **agent**: answer\n- **agent**: \n"
        );

        // JSON that only Python accepts.
        let value = Json::parse(
            r#"{"cut":"NaN \"x\ud83d","odd":[NaN,-Infinity],"pair":"\ud83d\ude00","plain":"\\ud83d"}"#,
        )
        .unwrap();
        assert_eq!(field(&value, "cut", ""), "NaN \"x\u{fffd}");
        assert_eq!(field(&value, "odd", ""), "[NaN, -Infinity]");
        assert_eq!(field(&value, "pair", ""), "\u{1f600}");
        assert_eq!(field(&value, "plain", ""), r"\ud83d");
        assert!(Json::parse("{bad").is_err());

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.json");
        assert_eq!(daemon_state(&file), "_no daemon state.json_");
        fs::write(&file, r#"{"classify":{"severity":null,"summary":"ok"},"refusal":{},"launch_verifier":{"ts":5}}"#).unwrap();
        assert_eq!(
            daemon_state(&file),
            "- **classify** (None): ok\n- **launch_verifier** ts=5 scanned=0 false_success=0"
        );
        fs::write(&file, r#"[{"ts":"t","app":"a","user_prompt":null}]"#).unwrap();
        assert_eq!(
            launch_failures(&file),
            "- `t` app=**a** verdict=`?` prompt: __"
        );
        fs::write(&file, "{").unwrap();
        assert!(launch_failures(&file).starts_with("_failures file unreadable: "));
    }

    #[test]
    fn the_summary_falls_back_to_the_digest() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1/", server.server_addr());
        let cases = [
            (
                200,
                r#"{"choices":[{"message":{"content":" ","reasoning":" brief "}}]}"#,
                "brief",
            ),
            (200, r#"{"choices":[]}"#, "raw"),
            (500, "no", "raw"),
        ];
        let worker = std::thread::spawn(move || {
            for (code, body, _) in cases {
                let request = server.recv().unwrap();
                assert_eq!(request.url(), "/v1/chat/completions");
                request
                    .respond(tiny_http::Response::from_string(body).with_status_code(code))
                    .unwrap();
            }
        });
        for (code, body, expected) in cases {
            assert_eq!(summarize(&base, "m", "raw"), expected, "{code} {body}");
        }
        worker.join().unwrap();
    }

    #[test]
    fn chats_are_read_while_open_webui_writes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("webui.db");
        let owner = rusqlite::Connection::open(&file).unwrap();
        owner
            .execute_batch(
                r#"PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
                CREATE TABLE chat (ID TEXT, title TEXT, chat JSON, Updated_At INTEGER, current_message_id TEXT);
                CREATE TABLE chat_message (id TEXT, chat_id TEXT, role TEXT, parent_id TEXT, content JSON);
                INSERT INTO chat VALUES ('it''s', 'Two' || char(10) || 'lines', '{}', 200, 'a'),
                  ('old', 'Old', '{}', 5, NULL),
                  ('plain', NULL, '{"messages":[{"role":"user","content":"kept"}]}', 100, NULL);
                INSERT INTO chat_message VALUES ('it''s-u', 'it''s', 'user', NULL, '"one\ntwo"'),
                  ('it''s-a', 'it''s', 'assistant', 'u', 'not' || char(10) || 'json'),
                  ('it''s-a', 'it''s', 'assistant', 'u', 'same id'),
                  ('it''s-n', 'it''s', 'assistant', 'a', NULL);
                BEGIN IMMEDIATE; DELETE FROM chat;"#,
            )
            .unwrap();
        let expected = "### Two\nlines\n_chat_id: it's, updated: 1970-01-01T00:03:20Z_\n\
            - **user**: one\ntwo\n- **agent**: not\njson\n\n\
            ### (untitled)\n_chat_id: plain, updated: 1970-01-01T00:01:40Z_\n- **user**: kept\n";
        assert_eq!(recent_chats(&file, 10, 9), expected);
        let link = dir.path().join("link.db");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(recent_chats(&link, 10, 9), expected);
        assert_eq!(recent_chats(&file, 200, 9), "_no chats in window_");
    }

    #[test]
    fn a_database_that_cannot_be_read_is_named_in_the_digest() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("webui.db");
        let scan = || recent_chats(&file, 0, 9);
        assert_eq!(
            scan(),
            format!("_OWUI db not present at {}_", file.display())
        );
        fs::write(&file, "").unwrap();
        assert_eq!(scan(), "_chat scan failed: no such table: chat_");
        fs::write(
            &file,
            "not a database, but long enough to look at".repeat(9),
        )
        .unwrap();
        assert_eq!(scan(), "_chat scan failed: file is not a database_");
    }

    #[test]
    fn from_test_mios_compact_owui_py() {
        const NORMALIZED: &str = "CREATE TABLE chat (id TEXT, title TEXT, chat JSON, updated_at INTEGER, current_message_id TEXT);
            CREATE TABLE chat_message (id TEXT PRIMARY KEY, chat_id TEXT, role TEXT, parent_id TEXT, content JSON);";
        let root = tempfile::tempdir().unwrap();
        let since = since_to_epoch("1970-01-02 UTC");
        assert_eq!(since, 86400);
        for (name, schema, rows, has, lacks) in [
            (
                "active branch #1.db",
                NORMALIZED,
                r#"INSERT INTO chat VALUES
                    ('c-one', 'Normalized title', '{}', 300000, 'a-current'),
                    ('c-two', 'No current candidate', '{}', 200000, 'unknown'),
                    ('c-hidden', 'Outside count', '{}', 100000, 'a');
                INSERT INTO chat_message VALUES
                    ('c-one-u', 'c-one', 'user', NULL, '"active question"'),
                    ('c-one-a-current', 'c-one', 'assistant', 'u', '"active answer"'),
                    ('c-one-a-alternate', 'c-one', 'assistant', 'u', '"do not include sibling"'),
                    ('c-two-unknown', 'c-other', 'user', NULL, '"do not cross into another chat"'),
                    ('c-two-other', 'c-two', 'user', NULL, '"do not guess a branch"'),
                    ('c-hidden-a', 'c-hidden', 'assistant', NULL, '"outside count"');"#,
                &[
                    "### Normalized title\n",
                    "- **user**: active question\n",
                    "- **agent**: active answer\n",
                    "### No current candidate\n",
                ][..],
                &["do not ", "outside count", "Outside count"][..],
            ),
            (
                "legacy.db",
                "CREATE TABLE chat (id TEXT, chat JSON, updated_at INTEGER);",
                r#"INSERT INTO chat VALUES ('legacy', '{"title": "Legacy title", "messages": [
                    {"role": "user", "content": "legacy question"},
                    {"role": "assistant", "content": "legacy answer"}]}', 300000);
                INSERT INTO chat VALUES ('old', '{"title": "Before the window"}', 86400);"#,
                &[
                    "### Legacy title\n",
                    "- **user**: legacy question\n",
                    "- **agent**: legacy answer\n",
                ],
                &["Before the window"],
            ),
            (
                "mixed.db",
                NORMALIZED,
                r#"INSERT INTO chat VALUES ('mixed', 'Imported title', '{"messages": [
                    {"role": "user", "content": "turn 0"}, {"role": "user", "content": "turn 1"},
                    {"role": "user", "content": "turn 2"}, {"role": "user", "content": "turn 3"},
                    {"role": "user", "content": "turn 4"}]}', 300000, NULL);"#,
                &[
                    "### Imported title\n",
                    "- **user**: turn 2\n- **user**: turn 3\n- **user**: turn 4\n",
                ],
                &["turn 0", "turn 1"],
            ),
            (
                "cycle.db",
                NORMALIZED,
                r#"INSERT INTO chat VALUES ('c', 'Cycle', '{}', 300000, 'a');
                INSERT INTO chat_message VALUES
                    ('c-a', 'c', 'assistant', 'b', '"cycle answer"'),
                    ('c-b', 'c', 'user', 'a', '"cycle question"');"#,
                &["### Cycle\n"],
                &["cycle answer", "cycle question"],
            ),
        ] {
            let db = root.path().join(name);
            let owner = rusqlite::Connection::open(&db).unwrap();
            owner.execute_batch(&format!("{schema}{rows}")).unwrap();
            let digest = recent_chats(&db, since, 2);
            for part in has {
                assert!(digest.contains(part), "{name} lacks {part}: {digest}");
            }
            for part in lacks {
                assert!(!digest.contains(part), "{name} has {part}: {digest}");
            }
        }
    }
}
