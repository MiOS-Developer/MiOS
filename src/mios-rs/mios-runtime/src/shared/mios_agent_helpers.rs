// AI-hint: Helpers the agent tools share: pgvector rows, the web UI's admin user id, A2A artifact text, one embedding call and the finetune settings.
// AI-related: usr/lib/mios/mios_agent_helpers.py, usr/libexec/mios/mios-db, tools/native/mios-resolver/src/lib.rs
use crate::support::{http, run, Json, Outcome, Reply};
use mios_resolver::{emit, merge, palette, ports, runtime};
use std::{path::PathBuf, sync::mpsc, time::Duration};

pub const TOOLS: &[crate::Tool] = &[];

/// Rows of `inner_sql` as dicts through `mios-db --pg-json`. `$1..$n` bind to `params`
/// out of band. Any failure is an empty list.
pub fn pg_rows(inner_sql: &str, params: &[Json]) -> Vec<Json> {
    let db = std::env::var("MIOS_DB_BIN").unwrap_or_else(|_| "/usr/libexec/mios/mios-db".into());
    pg_rows_from(&db, inner_sql, params, Duration::from_secs(15)).unwrap_or_default()
}

fn pg_rows_from(db: &str, inner_sql: &str, params: &[Json], limit: Duration) -> Outcome<Vec<Json>> {
    let sql = format!("SELECT coalesce(json_agg(row_to_json(t)),'[]') FROM ({inner_sql}) t;");
    let request = Json::Dict(vec![
        ("sql".into(), Json::Str(sql)),
        ("params".into(), Json::List(params.to_vec())),
    ]);
    let (db, input) = (db.to_owned(), request.dumps(false, true));
    let (finished, wait) = mpsc::channel();
    std::thread::spawn(move || {
        let argv = [db.as_str(), "--pg-json"];
        let _ = finished.send(run(&argv, Some(input.as_bytes()), Some(limit)));
    });
    // A process mios-db started can hold its pipes open past the limit, and `run` waits for them.
    let done = wait
        .recv_timeout(limit + Duration::from_millis(500))
        .map_err(|_| "mios-db timed out")??;
    if done.timed_out {
        return Err("mios-db timed out".into());
    }
    match Json::parse(std::str::from_utf8(&done.stdout)?)? {
        Json::List(rows) => Ok(rows),
        _ => Err("mios-db did not return a list".into()),
    }
}

/// The oldest web UI admin's id, or None. `first` runs the statement on the caller's own database
/// connection and returns the first column of the first row.
pub fn admin_user_id(
    first: impl FnOnce(&str) -> Outcome<Option<String>>,
) -> Outcome<Option<String>> {
    first("SELECT id FROM user WHERE role='admin' ORDER BY created_at LIMIT 1")
}

/// The peer's answer in an A2A task: the first artifact text, else the last agent message's text.
pub fn extract_artifact_text(task: &Json) -> String {
    let first_text = |holder: &Json| {
        items(holder, "parts")
            .iter()
            .filter(|part| part.get("kind").and_then(Json::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Json::as_str))
            .find(|text| !text.is_empty())
            .map(str::to_owned)
    };
    items(task, "artifacts")
        .iter()
        .find_map(first_text)
        .or_else(|| {
            items(task, "history")
                .iter()
                .rev()
                .filter(|msg| msg.get("role").and_then(Json::as_str) == Some("agent"))
                .find_map(first_text)
        })
        .unwrap_or_default()
}

fn items<'a>(holder: &'a Json, key: &str) -> &'a [Json] {
    match holder.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

/// The embedding of `text` from the OpenAI-compatible lane; empty when every attempt fails.
/// An error means that no endpoint is configured.
pub fn kb_embed(text: &str) -> Outcome<Vec<f64>> {
    let endpoint = match std::env::var("MIOS_RAG_EMBED_ENDPOINT") {
        Ok(set) if !set.is_empty() => set,
        _ => format!(
            "http://localhost:{}",
            runtime::require("MIOS_PORTS_LLM_LIGHT")?
        ),
    };
    let model = std::env::var("MIOS_RAG_EMBED_MODEL").unwrap_or_else(|_| "nomic-embed-text".into());
    Ok(embed_at(&endpoint, &model, text, 3))
}

fn embed_at(endpoint: &str, model: &str, text: &str, attempts: u32) -> Vec<f64> {
    let base = endpoint.trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    let url = format!("{base}/v1/embeddings");
    let body = Json::Dict(vec![
        ("model".into(), Json::Str(model.into())),
        (
            "input".into(),
            Json::Str(text.chars().take(4000).collect::<String>()),
        ),
    ])
    .dumps(false, true);
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Some(found) = embed_once(&url, body.as_bytes()) {
            return found;
        }
    }
    Vec::new()
}

/// None asks for another attempt; a reply that has data but no vector is final.
fn embed_once(url: &str, body: &[u8]) -> Option<Vec<f64>> {
    let limit = Duration::from_secs(15);
    let reply = if url.starts_with("https://") {
        let headers = [("Content-Type", "application/json")];
        http("POST", url, &headers, Some(body), limit).ok()?
    } else {
        direct(url, body, limit).ok()?
    };
    if !(200..300).contains(&reply.status) {
        return None;
    }
    let reply = Json::parse(std::str::from_utf8(&reply.body).ok()?).ok()?;
    if let Some(first @ Json::Dict(_)) = items(&reply, "data").first() {
        return Some(vector(items(first, "embedding")));
    }
    let bare = vector(items(&reply, "embedding"));
    (!bare.is_empty()).then_some(bare)
}

/// `support::http` sends plain http through HTTPS_PROXY too, which cannot reach a lane on this host.
fn direct(url: &str, body: &[u8], limit: Duration) -> Outcome<Reply> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(limit))
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let mut reply = agent
        .post(url)
        .header("Content-Type", "application/json")
        .send(body)?;
    Ok(Reply {
        status: reply.status().as_u16(),
        body: reply.body_mut().read_to_vec()?,
    })
}

fn vector(values: &[Json]) -> Vec<f64> {
    values
        .iter()
        .map(|value| match value {
            Json::Int(whole) => Some(*whole as f64),
            Json::Float(real) => Some(*real),
            _ => None,
        })
        .collect::<Option<_>>()
        .unwrap_or_default()
}

/// The [finetune] table, or [finetune.micro] for role "micro", with MIOS_FINETUNE_[<ROLE>_]<KEY>
/// overrides applied as strings and `${MIOS_*}` references expanded.
pub fn finetune_cfg(role: Option<&str>) -> Outcome<toml::Table> {
    let home = std::env::home_dir().unwrap_or_else(|| "/".into());
    let layers = [
        PathBuf::from("/usr/share/mios/mios.toml"),
        PathBuf::from("/etc/mios/mios.toml"),
        home.join(".config/mios/mios.toml"),
    ];
    finetune_from(&layers, role, |name| std::env::var(name).ok())
}

fn finetune_from(
    layers: &[PathBuf],
    role: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Outcome<toml::Table> {
    let mut merged = toml::Value::Table(toml::Table::new());
    for path in layers {
        // A layer that is absent or does not parse counts as empty, as for every reader of this table.
        let parsed = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok());
        if let Some(table) = parsed {
            let mut layer = toml::Value::Table(table);
            merge::normalize_mons_layer(&mut layer);
            merge::deep_merge(&mut merged, layer);
        }
    }
    palette::apply_named(&mut merged);
    ports::derive_ports(&mut merged);

    let whole = merged.get("finetune").and_then(toml::Value::as_table);
    let micro = whole
        .filter(|_| role == Some("micro"))
        .and_then(|table| table.get("micro")?.as_table());
    let mut settings = micro.or(whole).cloned().unwrap_or_default();
    let prefix = match role {
        None | Some("" | "refiner") => "MIOS_FINETUNE_".to_owned(),
        Some(role) => format!("MIOS_FINETUNE_{}_", role.to_uppercase()),
    };
    let mut exports = None;
    for (key, value) in settings.iter_mut() {
        if let Some(set) = env(&format!("{prefix}{}", key.to_uppercase())) {
            *value = toml::Value::String(set);
        }
        let toml::Value::String(text) = value else {
            continue;
        };
        if !text.contains("${") {
            continue;
        }
        let exports = exports.get_or_insert_with(|| {
            let offset = mios_resolver::stack_offset_of(&merged);
            let mut all = emit::build_exports_map(&merged, offset);
            emit::resolve_cross_references(&mut all);
            all
        });
        let full = runtime::expand_refs_with(text, |name| {
            exports
                .get(name)
                .filter(|_| name.starts_with("MIOS_"))
                .cloned()
        })
        .ok()
        .filter(|full| !full.contains("${"))
        .ok_or_else(|| format!("[finetune] {key}: unresolved reference in {text:?}"))?;
        *text = full;
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn rows_the_admin_and_embeddings_come_from_their_services() {
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("stub");
        let ask = |body: &str, limit| {
            let _ = fs::remove_file(&stub);
            fs::write(&stub, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
            let params = [Json::Str("é".into()), Json::Int(2), Json::Null];
            pg_rows_from(stub.to_str().unwrap(), "SELECT $1", &params, limit)
        };
        let echo = r#"test "$1" = --pg-json || exit 9; printf '[{"in":'; cat; printf '}]'; exit 3"#;
        let sent = r#"{"in":{"sql":"SELECT coalesce(json_agg(row_to_json(t)),'[]') FROM (SELECT $1) t;","params":["é",2,null]}}"#;
        assert_eq!(
            ask(echo, Duration::from_secs(10)).unwrap(),
            [Json::parse(sent).unwrap()]
        );
        let limit = Duration::from_millis(500);
        let began = std::time::Instant::now();
        for body in [
            "echo nope",
            "true",
            "echo {}",
            "exec sleep 9",
            "sleep 9; :",
            "sleep 9 & echo '[]'",
        ] {
            assert!(ask(body, limit).is_err(), "{body}");
        }
        assert!(began.elapsed() < Duration::from_secs(8));
        assert!(pg_rows_from("/no/such", "SELECT 1", &[], limit).is_err());

        let oldest = |sql: &str| {
            assert!(sql.contains("role='admin' ORDER BY created_at LIMIT 1"));
            Ok(Some("a-1".to_owned()))
        };
        assert_eq!(admin_user_id(oldest).unwrap().as_deref(), Some("a-1"));
        assert_eq!(admin_user_id(|_| Ok(None)).unwrap(), None);
        assert!(admin_user_id(|_| Err("no such table: user".into())).is_err());

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}//", server.server_addr());
        let request_body = format!(r#"{{"model": "m", "input": "{}"}}"#, r"\u00e9".repeat(4000));
        type Case<'a> = (&'a str, &'a [(u16, &'a str)], &'a [f64]);
        let cases: [Case; 3] = [
            (
                "data",
                &[(200, r#"{"data":[{"embedding":[1,0.5]}]}"#)],
                &[1.0, 0.5],
            ),
            (
                "bare vector after an error status",
                &[(500, r#"{"embedding":[9]}"#), (200, r#"{"embedding":[2]}"#)],
                &[2.0],
            ),
            ("no vector at all", &[(200, "{}"), (200, "[]")], &[]),
        ];
        for (label, replies, want) in cases {
            let found = std::thread::scope(|scope| {
                scope.spawn(|| {
                    for (status, body) in replies {
                        let waited = server.recv_timeout(Duration::from_secs(5)).unwrap();
                        let mut request = waited.expect(label);
                        let mut sent = String::new();
                        request.as_reader().read_to_string(&mut sent).unwrap();
                        assert_eq!(request.url(), "/v1/embeddings", "{label}");
                        assert_eq!(sent, request_body, "{label}");
                        let reply = tiny_http::Response::from_string(*body);
                        request.respond(reply.with_status_code(*status)).unwrap();
                    }
                });
                embed_at(&endpoint, "m", &"é".repeat(4001), replies.len() as u32)
            });
            assert_eq!(found, want, "{label}");
        }
    }

    #[test]
    fn artifact_text_and_finetune_settings_are_resolved() {
        for (label, task, text) in [
            ("empty task", "{}", ""),
            (
                "an artifact wins over history",
                r#"{"artifacts":[{"parts":[{"kind":"data"},{"kind":"text","text":""}]},{"parts":[{"kind":"text","text":"é ok"}]}],
                    "history":[{"role":"agent","parts":[{"kind":"text","text":"h"}]}]}"#,
                "é ok",
            ),
            (
                "the last agent message",
                r#"{"artifacts":[],"history":[{"role":"agent","parts":[{"kind":"text","text":"old"}]},
                    {"role":"agent","parts":[{"kind":"text","text":"new"}]},{"role":"agent","parts":null},
                    {"role":"user","parts":[{"kind":"text","text":"u"}]}]}"#,
                "new",
            ),
            ("odd shapes", r#"{"artifacts":null,"history":["x"]}"#, ""),
        ] {
            let task = Json::parse(task).unwrap();
            assert_eq!(extract_artifact_text(&task), text, "{label}");
        }

        let dir = tempfile::tempdir().unwrap();
        let layers = [
            (
                "vendor",
                "[ports]\nllm_light = 1\n[ports.categories.ai]\nbase = 8500\nstride = 10\nmembers = [\"llm_light\"]\n\
                 [finetune]\nepochs = 2\nhf_base = \"b\"\nteacher = \"http://localhost:${MIOS_PORTS_LLM_LIGHT}\"\n\
                 [finetune.micro]\nepochs = 3\nbatch_size = 4\n",
            ),
            ("host", "not toml ="),
            ("user", "[finetune]\nhf_base = \"\"\nepochs = 5\n"),
        ]
        .map(|(name, text)| {
            let path = dir.path().join(name);
            fs::write(&path, text).unwrap();
            path
        });
        let env = |name: &str| match name {
            "MIOS_FINETUNE_EPOCHS" => Some("7".to_owned()),
            "MIOS_FINETUNE_MICRO_BATCH_SIZE" => Some(String::new()),
            _ => None,
        };
        for (role, key, want) in [
            (None, "epochs", toml::Value::from("7")),
            (None, "hf_base", "b".into()),
            (None, "teacher", "http://localhost:8500".into()),
            (Some("micro"), "epochs", 3_i64.into()),
            (Some("micro"), "batch_size", "".into()),
        ] {
            let settings = finetune_from(&layers, role, env).unwrap();
            assert_eq!(settings[key], want, "{role:?} {key}");
        }
        for (role, value) in [(Some("refiner"), "${MIOS_NONE}"), (None, "a${MIOS_")] {
            let env = |name: &str| (name == "MIOS_FINETUNE_HF_BASE").then(|| value.to_owned());
            assert_eq!(
                finetune_from(&layers, role, env).unwrap_err().to_string(),
                format!("[finetune] hf_base: unresolved reference in {value:?}")
            );
        }
    }
}
