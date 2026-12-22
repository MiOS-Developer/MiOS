// AI-hint: Asks the small local model for starter chips drawn from the verb catalog and recent MiOS activity, and hands them to Open WebUI.
// AI-related: usr/libexec/mios/mios-suggestion-refresh, usr/lib/systemd/system/mios-suggestion-refresh.service, usr/libexec/mios/mios-owui-apply-system-prompt, usr/share/mios/mios.toml
use crate::{
    shared::sqlite::Sqlite,
    support::{at, config, http, run, Json, Outcome},
};
use mios_resolver::{
    layers::{merge_layer_files, resolve_layer_paths},
    ports::derive_ports,
};
use std::{
    env,
    hash::{BuildHasher, RandomState},
    io::{Read, Write},
    path::Path,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-suggestion-refresh", main)];

const PG_QUERY: &str = "/usr/libexec/mios/mios-pg-query";
const CATALOG: [&str; 2] = ["/usr/share/mios/mios.toml", "/etc/mios/mios.toml"];
const BASELINE: [&str; 8] = [
    "Show me the dashboard",
    "What's running on my system",
    "Take a screenshot",
    "Open my browser",
    "List my installed apps",
    "Check my kanban board",
    "Summarize what happened today",
    "Search my files for project notes",
];

fn var(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

fn clip(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

fn text_at(doc: &toml::Value, key: &str) -> String {
    match at(doc, key) {
        Some(toml::Value::String(text)) => text.trim().into(),
        Some(toml::Value::Integer(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn read_capped(path: &str, chars: usize) -> String {
    let mut bytes = Vec::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(4 * chars as u64).read_to_end(&mut bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    clip(&text.replace("\r\n", "\n").replace('\r', "\n"), chars)
}

/// The first column of each row; a database that does not answer gives no rows.
fn pg(program: &str, sql: &str) -> Vec<String> {
    let limit = Some(Duration::from_secs(4));
    let text = match run(&[program, sql], None, limit) {
        Ok(done) if done.code == 0 && !done.timed_out => String::from_utf8(done.stdout),
        _ => return Vec::new(),
    };
    text.unwrap_or_default()
        .split(['\n', '\r'])
        .filter_map(|line| line.split('\t').next())
        .filter(|cell| !cell.is_empty())
        .map(Into::into)
        .collect()
}

/// What was asked lately, and the open kanban cards.
fn activity(program: &str) -> [Vec<String>; 2] {
    [
        "SELECT summary FROM event WHERE kind = 'refine' ORDER BY ts DESC LIMIT 5;",
        "SELECT title FROM kanban WHERE status NOT IN ('done', 'completed') ORDER BY ts DESC LIMIT 5;",
    ]
    .map(|sql| pg(program, sql))
}

fn webui(db: &str, sql: &str) -> Outcome<Vec<Json>> {
    if !Path::new(db).is_file() {
        return Err("no Open WebUI database".into());
    }
    Sqlite {
        path: Path::new(db),
        wait: Duration::from_secs(5),
        limit: Some(Duration::from_secs(30)),
    }
    .read(sql)
}

fn row_is_current(rows: &[Json]) -> bool {
    rows.first().and_then(|row| row.get("base_model_id")) == Some(&Json::Null)
}

/// Open WebUI refuses every message while its stored row for the MiOS model is missing or names a
/// provider id an update has changed, and first boot repairs that row only once.
fn repair_model_row(db: &str, model_id: &str) -> Outcome<()> {
    let id = model_id.replace('\'', "''");
    let sql = format!("SELECT base_model_id FROM model WHERE id = '{id}'");
    let rows = webui(db, &sql)?;
    if model_id.is_empty() || row_is_current(&rows) {
        return Ok(());
    }
    let done = run(
        &[
            "/usr/libexec/mios/mios-owui-apply-system-prompt",
            "--identity-only",
        ],
        None,
        Some(Duration::from_secs(300)),
    )?;
    let _ = std::io::stdout().write_all(&done.stdout);
    let _ = std::io::stderr().write_all(&done.stderr);
    if done.timed_out {
        return Err("the repair timed out".into());
    }
    Ok(())
}

/// The merged configuration; when a layer does not parse it is named and left out, so the others still count.
fn readable_config() -> toml::Value {
    config().unwrap_or_else(|e| {
        eprintln!("  {e}");
        let mut layers = resolve_layer_paths(None);
        layers.retain(|layer| merge_layer_files(&[layer]).is_ok());
        let merged = merge_layer_files(&layers);
        let mut doc = merged.unwrap_or_else(|_| toml::Value::Table(Default::default()));
        derive_ports(&mut doc);
        doc
    })
}

/// The first capabilities the catalog declares, as "name: description".
fn capabilities(layers: &[&str]) -> Vec<String> {
    // An unreadable host file leaves the shipped catalog.
    let doc = merge_layer_files(layers).or_else(|_| merge_layer_files(&layers[..1]));
    let mut found: Vec<String> = Vec::new();
    for table in ["verbs", "recipes"] {
        let rows = doc.as_ref().ok().and_then(|doc| doc.get(table)?.as_table());
        for (name, row) in rows.into_iter().flatten().filter(|row| row.1.is_table()) {
            let text = ["desc", "description"]
                .iter()
                .find_map(|key| row.get(key)?.as_str().filter(|text| !text.is_empty()));
            let entry = match text.unwrap_or_default().trim() {
                "" => name.clone(),
                text => format!("{name}: {}", clip(text, 48)),
            };
            if !found.contains(&entry) {
                found.push(entry);
            }
        }
    }
    found.truncate(14);
    if found.is_empty() {
        found = BASELINE.map(Into::into).into();
    }
    found
}

fn build_prompt(
    num: i64,
    launch_failures: &Json,
    nudges: &str,
    intents: &[String],
    kanban: &[String],
    verbs: &[String],
) -> String {
    let block = |title: &str, rows: &[String], none: &str| match rows {
        [] => none.to_owned(),
        rows => format!("{title}\n  - {}", rows.join("\n  - ")),
    };
    let kanban = block(
        "Operator's currently-open kanban tasks (good chip seeds):",
        kanban,
        "(no open kanban tasks)",
    );
    let intents = block(
        "Operator's recent chat themes (avoid repeating verbatim, but suggest natural follow-ups):",
        intents,
        "(no recent chat themes)",
    );
    let nudges = if nudges.trim().is_empty() {
        "(no daemon nudges)".to_owned()
    } else {
        clip(
            &format!("Recent system nudges from mios-daemon:\n{nudges}"),
            800,
        )
    };
    let verbs = verbs.join("\n  - ");
    let failures = clip(&launch_failures.pretty(2, false, true), 600);
    format!(
        r#"You generate starter-prompt chips for the operator's MiOS chat interface. The operator just opened a NEW empty chat and is choosing what to do.

RULES:
- Emit exactly {num} chips.
- Each chip is a SHORT imperative phrase (3-8 words) the operator could click to populate the chat input. Match the language of the context blocks below (locale-neutral).
- Bias toward DAILY-USE actions the operator would actually click: launch apps, open URLs, take screenshots, query system state, manage installed software, check kanban, summarise recent activity. NOT diagnostic / debug chips (no 'debug logs', 'check HTTP codes', 'review errors' -- those are noise from the daemon's journal scanner, not what the operator opens a new chat to do).
- COVERAGE: most chips should span the BREADTH of MiOS capabilities in the actions list -- vary across different areas (launching apps, finding + opening files, querying + controlling the system, web search, media, settings, automation/recipes) so the operator sees a vast, representative set of what MiOS can do out of the box. A smaller portion (about a quarter) should reflect the operator's CURRENT context below (open kanban tasks, recent themes) so the set iterates with use. Paraphrase to vary phrasing across refreshes.
- VARIETY (critical): draw each chip from a DIFFERENT capability in the list below -- the list already spans many real areas, so let the spread of actual capabilities drive the variety. No two chips may share the same action or be near-duplicates, and never emit a run of the same opening verb.
- Each capability below is '<internal-id>: <plain-language description>'. Phrase the chip from the DESCRIPTION as the user-facing ACTION it performs -- what it does FOR the operator. NEVER emit the internal id, and never the raw files, paths, commands, or flags a description happens to mention; refer to anything internal by what it IS to the user. Chips are concrete (never 'Open <app>' placeholders) but read like natural, plain language.
- Output JSON only:
  {{"chips":["chip 1","chip 2", ..., "chip N"]}}
- No prose around the JSON.

── Example MiOS actions (rewrite, don't copy) ──
  - {verbs}

── Operator's open kanban tasks ──
{kanban}

── Operator's recent chat themes ──
{intents}

── Real launch failures (only mention if non-empty) ──
{failures}

── Daemon nudges (only mention if non-empty) ──
{nudges}
"#
    )
}

fn cpu_node_busy(port: &str) -> bool {
    if port.is_empty() {
        return false;
    }
    let url = format!("http://127.0.0.1:{port}/slots");
    let slots = http("GET", &url, &[], None, Duration::from_secs(2))
        .ok()
        .filter(|reply| reply.status < 300)
        .and_then(|reply| Json::parse(&String::from_utf8_lossy(&reply.body)).ok());
    matches!(slots, Some(Json::List(slots))
        if slots.iter().any(|slot| slot.get("is_processing") == Some(&Json::Bool(true))))
}

fn ask_model(endpoint: &str, model: &str, limit: Duration, prompt: &str) -> Outcome<Vec<String>> {
    let base = endpoint.trim_end_matches('/');
    let v1 = if base.ends_with("/v1") { "" } else { "/v1" };
    let payload = serde_json::json!({
        "model": model,
        "messages": [
            {"role": "system", "content": "You emit JSON only. No prose around it."},
            {"role": "user", "content": clip(prompt, 4000)},
        ],
        "chat_template_kwargs": {"enable_thinking": false},
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "chips", "strict": true, "schema": {
                "type": "object",
                "properties": {"chips": {"type": "array", "items": {"type": "string"}}},
                "required": ["chips"], "additionalProperties": false,
            },
        }},
        "stream": false,
        "temperature": 0.4,
        "max_tokens": 450,
    });
    let reply = http(
        "POST",
        &format!("{base}{v1}/chat/completions"),
        &[("Content-Type", "application/json")],
        Some(payload.to_string().as_bytes()),
        limit,
    )
    .and_then(|reply| match reply.status {
        200..=299 => Ok(serde_json::from_slice::<serde_json::Value>(&reply.body)?),
        status => Err(format!("HTTP Error {status}").into()),
    })
    .map_err(|e| format!("refine call failed: {e}"))?;
    let message = &reply["choices"][0]["message"];
    let content = ["content", "reasoning"]
        .iter()
        .filter_map(|key| message[key].as_str())
        .find(|text| !text.trim().is_empty());
    parse_chips(content.unwrap_or_default().trim())
}

/// The chips in the model's answer, without its thinking, surrounding prose or repeats.
fn parse_chips(content: &str) -> Outcome<Vec<String>> {
    let thinking = regex::Regex::new(r"(?is)<think>.*?(</think>\s*|\z)")?;
    let content = thinking.replace_all(content, "");
    let object = match (content.find('{'), content.rfind('}')) {
        (Some(start), Some(end)) if start < end => &content[start..=end],
        _ => &content,
    };
    let answer = Json::parse(object)
        .map_err(|_| format!("unparseable model output: {:?}", clip(object, 200)))?;
    let mut chips: Vec<String> = Vec::new();
    if let Some(Json::List(rows)) = answer.get("chips") {
        for chip in rows.iter().filter_map(Json::as_str).map(str::trim) {
            let lower = chip.to_lowercase();
            if !chip.is_empty() && chips.iter().all(|seen| seen.to_lowercase() != lower) {
                chips.push(chip.into());
            }
        }
    }
    Ok(chips)
}

/// Through Open WebUI's API, because a value written straight to its database stays unseen until it restarts.
fn write_chips(url: &str, token: &str, chips: &[String]) -> Outcome<()> {
    let rows: Vec<_> = chips
        .iter()
        .map(|chip| serde_json::json!({"title": [chip, ""], "content": chip}))
        .collect();
    let reply = http(
        "POST",
        &format!("{url}/api/v1/configs/suggestions"),
        &[
            ("Authorization", &format!("Bearer {token}")),
            ("Content-Type", "application/json"),
        ],
        Some(
            serde_json::json!({ "suggestions": rows })
                .to_string()
                .as_bytes(),
        ),
        Duration::from_secs(10),
    )
    .map_err(|e| format!("OWUI suggestions POST error: {e}"))?;
    if reply.status >= 300 {
        let body = clip(&String::from_utf8_lossy(&reply.body), 200);
        return Err(format!("OWUI suggestions POST failed: {} {body}", reply.status).into());
    }
    Ok(())
}

fn admin_token(db: &str) -> Option<String> {
    let sql = "SELECT a.key FROM api_key a JOIN user u ON u.id = a.user_id \
               WHERE u.role = 'admin' ORDER BY a.created_at DESC LIMIT 1;";
    let rows = webui(db, sql).ok()?;
    let key = rows.first()?.get("key")?.as_str()?;
    (!key.is_empty()).then(|| key.into())
}

fn refresh(num: i64, dry_run: bool, limit: Duration) -> i32 {
    let doc = readable_config();
    let db = var("MIOS_OWUI_DB", "/var/lib/mios/open-webui/webui.db");
    if !dry_run {
        if let Err(e) = repair_model_row(&db, &text_at(&doc, "owui.model_id")) {
            eprintln!("  model row not repaired: {e}");
        }
    }
    let state = Json::parse(&read_capped("/var/lib/mios/daemon/state.json", 4000)).ok();
    let failures = match state
        .as_ref()
        .and_then(|state| state.get("launch_failures"))
    {
        Some(Json::Null | Json::Bool(false)) | None => Json::List(Vec::new()),
        Some(failures) => failures.clone(),
    };
    let nudges = read_capped("/var/lib/mios/scratch/agent-nudges.md", 2000);
    let [intents, kanban] = activity(PG_QUERY);
    let mut verbs = capabilities(&CATALOG);
    let order = RandomState::new();
    verbs.sort_by_cached_key(|verb| order.hash_one(verb));
    let prompt = build_prompt(num, &failures, &nudges, &intents, &kanban, &verbs);

    let micro = text_at(&doc, "ai.micro_model");
    let model = match var("MIOS_SUGGESTION_MODEL", "").trim() {
        "" => micro.clone(),
        named => named.into(),
    };
    let cpu_port = match var("MIOS_PORTS_CPU_NODE", "").trim() {
        "" => text_at(&doc, "ports.cpu_node"),
        port => port.into(),
    };
    let light = var("MIOS_PORTS_LLM_LIGHT", "8500");
    let endpoint = var(
        "MIOS_SUGGESTION_ENDPOINT",
        &format!("http://localhost:{light}"),
    );
    let answer = if model.is_empty() {
        Ok(Vec::new())
    } else if model != micro && cpu_node_busy(&cpu_port) {
        Err("cpu-node busy; skipping suggestion refresh this tick".into())
    } else {
        ask_model(&endpoint, &model, limit, &prompt)
    };
    let chips = answer.unwrap_or_else(|e| {
        eprintln!("  {e}");
        Vec::new()
    });

    let list = |rows: &[String]| Json::List(rows.iter().cloned().map(Json::Str).collect());
    let dict = |rows: Vec<(&str, Json)>| {
        Json::Dict(rows.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    };
    let envelope = if chips.is_empty() {
        dict(vec![
            ("ok", Json::Bool(false)),
            ("error", Json::Str("no_chips_from_model".into())),
            ("recent_intents", list(&intents)),
        ])
    } else {
        if !dry_run {
            let web = var("MIOS_PORTS_OPEN_WEBUI", "8200");
            let url = var("MIOS_OWUI_URL", &format!("http://localhost:{web}"));
            let pushed = match admin_token(&db) {
                Some(token) => write_chips(&url, &token, &chips),
                None => Err("no admin api_key -- can't push to OWUI".into()),
            };
            if let Err(e) = pushed {
                eprintln!("  {e}");
            }
        }
        let signals = dict(vec![
            (
                "status_keys",
                list(&["launch_failures".into(), "satisfaction".into()]),
            ),
            ("nudges_chars", Json::Int(nudges.chars().count() as i64)),
            ("recent_intents", list(&intents)),
            ("kanban_titles", list(&kanban)),
        ]);
        dict(vec![
            ("ok", Json::Bool(true)),
            ("wrote", Json::Bool(!dry_run)),
            ("chips", list(&chips)),
            ("context_signals", signals),
        ])
    };
    let _ = writeln!(std::io::stdout(), "{}", envelope.dumps(false, true));
    i32::from(chips.is_empty())
}

fn main(args: &[String]) -> i32 {
    const USAGE: &str = "usage: mios-suggestion-refresh [-h] [--num NUM] [--dry-run]";
    let count = var("MIOS_SUGGESTION_COUNT", "12").trim().parse::<i64>();
    let limit = var("MIOS_SUGGESTION_TIMEOUT_S", "30").trim().parse::<u64>();
    let (Ok(mut num), Ok(limit)) = (count, limit) else {
        eprintln!("mios-suggestion-refresh: MIOS_SUGGESTION_COUNT and MIOS_SUGGESTION_TIMEOUT_S must be whole numbers");
        return 1;
    };
    let default = num;
    let mut dry_run = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}\n\noptions:\n  -h, --help  show this help message and exit\n  --num NUM   Number of chips to generate (default {default}).\n  --dry-run   Print envelope but don't write to webui.db.");
                return 0;
            }
            "--dry-run" => {
                dry_run = true;
                continue;
            }
            "--num" => args.next().map(String::as_str),
            other => other.strip_prefix("--num="),
        };
        match value.map(|text| text.trim().parse()) {
            Some(Ok(asked)) => num = asked,
            _ => {
                eprintln!("{USAGE}\nmios-suggestion-refresh: error: invalid argument: {arg}");
                return 2;
            }
        }
    }
    refresh(num, dry_run, Duration::from_secs(limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chips_survive_thinking_prose_and_repeats() {
        let answer = "<think>{no}</think>\nSure: {\"chips\": [\" Open Files \", \"open files\", 3, \"\", \"Écoute\"]} done";
        assert_eq!(parse_chips(answer).unwrap(), ["Open Files", "Écoute"]);
        assert!(parse_chips("{\"chips\": 1}").unwrap().is_empty());
        for broken in ["<THINK>never closed {\"chips\":[\"a\"]}", "no json", "}{"] {
            assert!(parse_chips(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn capabilities_come_from_the_catalog_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let (vendor, host) = (dir.path().join("v.toml"), dir.path().join("h.toml"));
        let layers = [vendor.to_str().unwrap(), host.to_str().unwrap()];
        assert_eq!(capabilities(&layers), BASELINE);
        std::fs::write(
            &vendor,
            "[verbs]\nflat = 1\n[verbs.zoom]\ndesc = \"\"\ndescription = \" Zoom in \"\n[verbs.bare]\n[recipes.tidy]\ndesc = \"Tidy\"\n",
        )
        .unwrap();
        std::fs::write(&host, "[verbs.bare]\ndesc = \"Host words\"\n").unwrap();
        assert_eq!(
            capabilities(&layers),
            ["zoom: Zoom in", "bare: Host words", "tidy: Tidy"]
        );
        std::fs::write(&host, "[verbs").unwrap();
        assert_eq!(
            capabilities(&layers),
            ["zoom: Zoom in", "bare", "tidy: Tidy"]
        );
    }

    #[test]
    fn a_current_model_row_needs_no_repair_and_the_newest_admin_key_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let (file, link) = (dir.path().join("webui.db"), dir.path().join("link.db"));
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let (db, link) = (file.to_str().unwrap(), link.to_str().unwrap());
        // Opening a pipe would wait for its writer.
        let pipe = dir.path().join("pipe");
        assert_eq!(
            run(&["mkfifo", pipe.to_str().unwrap()], None, None)
                .unwrap()
                .code,
            0
        );
        for none in [db, pipe.to_str().unwrap()] {
            let refused = webui(none, "SELECT 1").unwrap_err();
            assert_eq!(refused.to_string(), "no Open WebUI database");
        }
        assert!(!file.exists());

        // Open WebUI's side: it stays connected, with everything still in its write-ahead log.
        let owner = rusqlite::Connection::open(&file).unwrap();
        owner
            .execute_batch(
                "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE model (id TEXT, base_model_id TEXT);
                 INSERT INTO model VALUES ('it''s', NULL), ('renamed', 'MiOS AI');
                 CREATE TABLE user (id TEXT, role TEXT);
                 INSERT INTO user VALUES ('a', 'admin'), ('u', 'user');
                 CREATE TABLE api_key (user_id TEXT, key TEXT, created_at INTEGER);",
            )
            .unwrap();
        assert_eq!(admin_token(db), None);
        owner
            .execute_batch(
                "INSERT INTO api_key VALUES ('a', 'old', 1), ('a', 'new', 2), ('u', 'other', 3);
                 BEGIN IMMEDIATE; UPDATE api_key SET key = 'unsaved';",
            )
            .unwrap();
        for db in [db, link] {
            assert_eq!(admin_token(db).as_deref(), Some("new"));
            repair_model_row(db, "it's").unwrap();
            for id in ["renamed", "missing"] {
                let sql = format!("SELECT base_model_id FROM model WHERE id = '{id}'");
                assert!(!row_is_current(&webui(db, &sql).unwrap()), "{id}");
            }
        }

        let broken = dir.path().join("broken.db");
        std::fs::write(
            &broken,
            "not a database, but long enough to look at".repeat(9),
        )
        .unwrap();
        let broken = broken.to_str().unwrap();
        assert_eq!(admin_token(broken), None);
        let refused = repair_model_row(broken, "it's").unwrap_err();
        assert_eq!(refused.to_string(), "file is not a database");
    }

    #[test]
    fn a_state_file_is_cut_by_characters_with_plain_line_ends() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nudges.md");
        std::fs::write(&file, b"\xc3\xa9\r\nb\rc\xffd").unwrap();
        assert_eq!(read_capped(file.to_str().unwrap(), 6), "é\nb\nc\u{fffd}");
        assert_eq!(read_capped("/nonexistent/nudges.md", 6), "");
    }

    #[test]
    fn a_failed_database_query_gives_no_rows() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("query");
        let answers = "#!/bin/sh\nprintf 'one\\tx\\n\\n\\ty\\ntwo\\n'\nexit $1\n";
        std::fs::write(&tool, answers).unwrap();
        std::fs::set_permissions(&tool, PermissionsExt::from_mode(0o700)).unwrap();
        let tool = tool.to_str().unwrap();
        assert_eq!(pg(tool, "0"), ["one", "two"]);
        assert!(pg(tool, "1").is_empty());
        assert!(pg("/nonexistent/query", "0").is_empty());
    }

    #[test]
    fn its_login_may_read_what_it_asks_for() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("query");
        std::fs::write(&tool, "#!/bin/sh\necho \"$1\"\n").unwrap();
        std::fs::set_permissions(&tool, PermissionsExt::from_mode(0o700)).unwrap();
        let asked = activity(tool.to_str().unwrap()).concat().join("\n");
        assert_eq!(
            crate::port::mios_backup_pgvector::allowed("mios_suggestions", &asked),
            ["SELECT event", "SELECT kanban"]
        );
    }

    #[test]
    fn the_prompt_is_the_one_the_python_wrote() {
        use sha2::{Digest, Sha256};
        let failures = Json::parse(r#"[{"app": "é", "rc": 1}]"#).unwrap();
        let rows = |text: &str| text.split(',').map(Into::into).collect::<Vec<String>>();
        let full = build_prompt(
            7,
            &failures,
            &"n".repeat(900),
            &rows("a,b"),
            &rows("k"),
            &rows("v: one,w"),
        );
        let empty = build_prompt(12, &Json::List(vec![]), " \n", &[], &[], &rows("v"));
        let digest = |text: &str| format!("{:x}", Sha256::digest(text));
        assert_eq!(
            digest(&full),
            "71143869833513ea1de28f4b387f08c6768a08e39e59bcd22146facc43467c4d"
        );
        assert_eq!(
            digest(&empty),
            "b8ca22c488d7b396dd7cf2c1a767c9ef4363bc219d12b91254f43f19e2582e72"
        );
    }

    /// One reply per entry; gives back each request's path, Authorization and body.
    fn serve(replies: Vec<(u16, &'static str)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, text) in replies {
                let mut request = server.recv().unwrap();
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let auth = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Authorization"))
                    .map(|h| h.value.to_string());
                seen.push(format!(
                    "{} {} {body}",
                    request.url(),
                    auth.unwrap_or_default()
                ));
                let reply = tiny_http::Response::from_string(text).with_status_code(status);
                request.respond(reply).unwrap();
            }
            seen
        });
        (url, worker)
    }

    #[test]
    fn the_model_and_open_webui_get_the_requests_they_expect() {
        let (url, worker) = serve(vec![
            (
                200,
                r#"{"choices":[{"message":{"content":"","reasoning":"{\"chips\":[\"Open maps\"]}"}}]}"#,
            ),
            (500, "loading"),
            (200, "[]"),
            (401, "denied"),
            (200, r#"[{"is_processing":false},{"is_processing":true}]"#),
        ]);
        let limit = Duration::from_secs(5);
        let chips = ask_model(&format!("{url}/v1/"), "small", limit, "ask").unwrap();
        assert_eq!(chips, ["Open maps"]);
        let failed = ask_model(&url, "small", limit, "ask").unwrap_err();
        assert_eq!(failed.to_string(), "refine call failed: HTTP Error 500");
        write_chips(&url, "k", &chips).unwrap();
        let denied = write_chips(&url, "k", &chips).unwrap_err();
        assert_eq!(
            denied.to_string(),
            "OWUI suggestions POST failed: 401 denied"
        );
        assert!(cpu_node_busy(url.rsplit(':').next().unwrap()));
        let seen = worker.join().unwrap();
        assert!(seen[0].starts_with("/v1/chat/completions  {"));
        assert!(seen[1].starts_with("/v1/chat/completions  {"));
        assert_eq!(
            seen[2],
            r#"/api/v1/configs/suggestions Bearer k {"suggestions":[{"title":["Open maps",""],"content":"Open maps"}]}"#
        );
    }
}
