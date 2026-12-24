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
const REPAIR: &str = "/usr/libexec/mios/mios-owui-apply-system-prompt";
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
fn repair_model_row(
    rows: impl FnOnce(&str) -> Outcome<Vec<Json>>,
    model_id: &str,
    program: &str,
) -> Outcome<()> {
    let id = model_id.replace('\'', "''");
    let sql = format!("SELECT base_model_id FROM model WHERE id = '{id}'");
    let rows = rows(&sql)?;
    if model_id.is_empty() || row_is_current(&rows) {
        return Ok(());
    }
    let done = run(
        &[program, "--identity-only"],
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
        let rows = |sql: &str| webui(&db, sql);
        if let Err(e) = repair_model_row(rows, &text_at(&doc, "owui.model_id"), REPAIR) {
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
    fn suggestion_refresh_reads_its_sources_and_the_answer() {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let paths = ["v.toml", "h.toml", "nudges.md", "query"].map(|name| dir.path().join(name));
        let [vendor, host, nudges, query] = paths.each_ref().map(|path| path.to_str().unwrap());

        for (answer, chips) in [
            (
                "<think>{no}</think>\nSure: {\"chips\": [\" Open Files \", \"open files\", 3, \"\", \"Écoute\"]} done",
                Some(vec!["Open Files", "Écoute"]),
            ),
            ("{\"chips\": 1}", Some(vec![])),
            ("<THINK>never closed {\"chips\":[\"a\"]}", None),
            ("no json", None),
            ("}{", None),
        ] {
            let chips: Option<Vec<String>> =
                chips.map(|chips| chips.into_iter().map(String::from).collect());
            assert_eq!(parse_chips(answer).ok(), chips, "{answer}");
        }

        assert_eq!(capabilities(&[vendor, host]), BASELINE);
        std::fs::write(
            vendor,
            "[verbs]\nflat = 1\n[verbs.zoom]\ndesc = \"\"\ndescription = \" Zoom in \"\n[verbs.bare]\n[recipes.tidy]\ndesc = \"Tidy\"\n",
        )
        .unwrap();
        for (layer, bare) in [
            ("[verbs.bare]\ndesc = \"Host words\"\n", "bare: Host words"),
            ("[verbs", "bare"),
        ] {
            std::fs::write(host, layer).unwrap();
            let expected = ["zoom: Zoom in", bare, "tidy: Tidy"];
            assert_eq!(capabilities(&[vendor, host]), expected, "{layer}");
        }

        for (text, current) in [
            (r#"[{"base_model_id": null}]"#, true),
            (r#"[{"base_model_id": "MiOS AI"}]"#, false),
            ("[]", false),
        ] {
            let Ok(Json::List(rows)) = Json::parse(text) else {
                panic!("{text}")
            };
            assert_eq!(row_is_current(&rows), current, "{text}");
        }
        assert!(webui("/nonexistent/webui.db", "SELECT 1").is_err());

        // Cut by characters, not bytes.
        std::fs::write(nudges, b"\xc3\xa9\r\nb\rc\xffd").unwrap();
        assert_eq!(read_capped(nudges, 6), "é\nb\nc\u{fffd}");
        assert_eq!(read_capped("/nonexistent/nudges.md", 6), "");

        // 0 and 1 answer rows with that exit code; anything else is repeated back.
        std::fs::write(
            query,
            "#!/bin/sh\ncase $1 in\n0|1) printf 'one\\tx\\n\\n\\ty\\ntwo\\n'; exit $1 ;;\n*) echo \"$1\" ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(query, PermissionsExt::from_mode(0o700)).unwrap();
        assert_eq!(pg(query, "0"), ["one", "two"]);
        assert!(pg(query, "1").is_empty());
        assert!(pg("/nonexistent/query", "0").is_empty());
        // The login the timer uses must be allowed to read what it asks for.
        assert_eq!(
            crate::port::mios_backup_pgvector::allowed(
                "mios_suggestions",
                &activity(query).concat().join("\n")
            ),
            ["SELECT event", "SELECT kanban"]
        );

        // The hashes are of the Python program's prompts for the same input.
        let failures = Json::parse(r#"[{"app": "é", "rc": 1}]"#).unwrap();
        let rows = |text: &str| text.split(',').map(Into::into).collect::<Vec<String>>();
        for (label, prompt, digest) in [
            (
                "full",
                build_prompt(
                    7,
                    &failures,
                    &"n".repeat(900),
                    &rows("a,b"),
                    &rows("k"),
                    &rows("v: one,w"),
                ),
                "71143869833513ea1de28f4b387f08c6768a08e39e59bcd22146facc43467c4d",
            ),
            (
                "empty",
                build_prompt(12, &Json::List(vec![]), " \n", &[], &[], &rows("v")),
                "b8ca22c488d7b396dd7cf2c1a767c9ef4363bc219d12b91254f43f19e2582e72",
            ),
        ] {
            assert_eq!(format!("{:x}", Sha256::digest(prompt)), digest, "{label}");
        }
    }

    #[test]
    fn suggestion_refresh_sends_the_requests_its_servers_expect() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        // Gives back each request's path, Authorization and body.
        let worker = std::thread::spawn(move || {
            [
                (
                    200,
                    r#"{"choices":[{"message":{"content":"","reasoning":"{\"chips\":[\"Open maps\"]}"}}]}"#,
                ),
                (500, "loading"),
                (200, "[]"),
                (401, "denied"),
                (200, r#"[{"is_processing":false},{"is_processing":true}]"#),
            ]
            .map(|(status, text)| {
                let mut request = server.recv().unwrap();
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let mut headers = request.headers().iter();
                let auth = headers
                    .find(|h| h.field.equiv("Authorization"))
                    .map(|h| h.value.to_string());
                let seen = format!("{} {} {body}", request.url(), auth.unwrap_or_default());
                let reply = tiny_http::Response::from_string(text).with_status_code(status);
                request.respond(reply).unwrap();
                seen
            })
        });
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
        for asked in &seen[..2] {
            assert!(asked.starts_with("/v1/chat/completions  {"), "{asked}");
        }
        assert_eq!(
            seen[2],
            r#"/api/v1/configs/suggestions Bearer k {"suggestions":[{"title":["Open maps",""],"content":"Open maps"}]}"#
        );
    }

    #[test]
    fn from_test_owui_tool_visibility() {
        use std::os::unix::fs::PermissionsExt;
        for (rows, repairs) in [
            ("('m','MiOS AI')", "1 --identity-only\n"),
            ("('MiOS AI',NULL)", "1 --identity-only\n"),
            ("('m',NULL), ('other','MiOS AI')", ""),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("repair");
            std::fs::write(&program, "#!/bin/sh\necho \"$#\" \"$@\" >>\"$0.ran\"\n").unwrap();
            std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700)).unwrap();
            let db = dir.path().join("webui.db");
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute_batch(&format!(
                    "CREATE TABLE model(id, base_model_id); INSERT INTO model VALUES {rows};"
                ))
                .unwrap();
            let query = |sql: &str| webui(db.to_str().unwrap(), sql);
            repair_model_row(query, "m", program.to_str().unwrap()).unwrap();
            let ran = std::fs::read_to_string(dir.path().join("repair.ran"));
            assert_eq!(ran.unwrap_or_default(), repairs, "{rows}");
        }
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
            repair_model_row(|sql| webui(db, sql), "it's", "/nonexistent").unwrap();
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
        let refused = repair_model_row(|sql| webui(broken, sql), "it's", "").unwrap_err();
        assert_eq!(refused.to_string(), "file is not a database");
    }
}
