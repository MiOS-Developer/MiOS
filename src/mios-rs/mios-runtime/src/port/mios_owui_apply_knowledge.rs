// AI-hint: Registers the MiOS documentation files in the web UI's database as one Knowledge collection bound to the MiOS model rows, and has the web UI index them when it holds no vectors.
// AI-related: usr/libexec/mios/mios-owui-apply-knowledge, usr/libexec/mios/mios-hermes-firstboot, usr/libexec/mios/mios-cache-clear
use super::mios_owui_bootstrap_admin::usable_key;
use crate::{
    shared::{
        mios_agent_helpers::admin_user_id,
        mios_credentials::{operator_load, surface_password, RANDOM_OPT_IN},
        mios_owui_accounts::admin_session,
        sqlite::{first, Sqlite},
    },
    support::{at, config, http, Json, Outcome, Reply},
};
use mios_resolver::{emit, names, stack_offset_of};
use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-owui-apply-knowledge", main)];

/// Also the `managed_by` mark that mios-cache-clear keeps.
const NAME: &str = "mios-owui-apply-knowledge";
const TITLE: &str = "MiOS Documentation";
const DESCRIPTION: &str = "MiOS canonical documentation -- system surface map, architectural \
     laws, day-0 / day-n cookbooks, agent skills, and host system prompts. \
     Sourced directly from the FHS (/usr/share/mios, /etc/mios, repo root).";
/// uuid5 in namespace 00000000-0000-0000-0000-4d694f53000d of `mios-documentation/v1`, and below of
/// `mios-doc-file/<path>`: installed databases hold rows under these ids.
const COLLECTION: &str = "8c721cc0-3dd4-5e8d-ad9c-5913a7368dfe";
#[rustfmt::skip]
const CORPUS: &[(&str, &str)] = &[
    ("/usr/share/mios/ai/system.md", "e0fb9908-c2b7-5890-8899-0b0ac7a7d76f"),
    ("/usr/share/mios/ai/INDEX.md", "731d5977-d2fc-572c-a5fd-0aa925aa060f"),
    ("/usr/share/mios/ai/audit-prompt.md", "aa07dacc-dfd9-55de-996a-9c3f18c1688c"),
    ("/usr/share/mios/ai/hermes-soul.md", "69fcfca4-5f43-524b-88d0-3d04dfae419a"),
    ("/usr/share/mios/ai/hermes-soul-full.md", "853081ce-bab3-5a2e-b7ee-a3e6f3d4aa84"),
    ("/usr/share/mios/open-webui/system-prompts/mios-agent.md", "b7b5807b-dea9-5848-9d29-25cb70e7729d"),
    ("/usr/share/mios/ai/v1/models.json", "bb303756-a91a-5b6b-a012-6031a800c90e"),
    ("/usr/share/mios/ai/v1/agents.json", "974ac57a-8c46-5927-923b-98c37dd83999"),
    ("/usr/share/mios/ai/v1/tools.json", "d5e0b885-138a-5b61-ba13-81def9a6522a"),
    ("/usr/share/mios/ai/v1/mcp.json", "07334aad-1946-562e-9f78-a76c124bfe33"),
    ("/usr/share/mios/ai/v1/surface.json", "4b66a652-aec2-5d8d-9396-dece62bec3b5"),
    ("/usr/share/mios/ai/v1/context.json", "05567383-e342-53b4-b676-150c066bf0bc"),
    ("/usr/share/mios/ai/v1/config.json", "e441ccf5-4e48-5404-ad1f-de78363f325a"),
    ("/usr/share/mios/ai/v1/system-prompts.json", "015a9ad2-5749-5630-8498-cdb2a249b075"),
    ("/usr/share/mios/docs/day-0/BOOTSTRAP.md", "f05ba083-7429-5a0f-81eb-ec782f1fb402"),
    ("/usr/share/mios/docs/day-0/FIRST-BOOT.md", "8132ba6c-634c-5228-b26a-1919391bf807"),
    ("/usr/share/mios/docs/day-n/SELF-REPLICATION.md", "15de8c34-b4e5-52a6-a8c7-7e8b824bee0b"),
    ("/usr/share/mios/docs/root-origin/DUAL-WHITELIST.md", "66d4b65b-ac51-511d-9552-d77d828525c2"),
    ("/usr/share/mios/docs/root-origin/REPO-IS-ROOT.md", "7621d6fe-62ed-5e47-8514-a7b3c9666a70"),
    ("/usr/share/mios/docs/terminal/INVOCATIONS.md", "cac7ec2f-b897-5c88-95d6-f9660d67a22a"),
    ("/usr/share/mios/cookbooks/local-rag-day0.md", "cdaa7137-6b7b-501a-a3fb-18ba5a6cfb16"),
    ("/usr/share/mios/cookbooks/ingest-kb.md", "c6095c6e-778d-541a-b91a-a1b2bb3dc93b"),
    ("/usr/share/mios/cookbooks/finetune-flow.md", "b54ebd0b-f087-5d37-b847-f66366b2ec9b"),
    ("/usr/share/mios/hermes/skills/mios-environment/SKILL.md", "288e1ea4-90de-574a-8eef-0d132a502286"),
    ("/usr/share/mios/hermes/skills/parallel-fanout/SKILL.md", "423ce7b3-86be-519f-af5b-5d0efde26b74"),
    ("/etc/mios/system-prompts/mios-engineer.md", "a3825122-05b0-5f1d-9d7f-377cf098fb13"),
    ("/etc/mios/system-prompts/mios-reviewer.md", "f6e31aaa-8c23-5b8b-bf64-c082702844b2"),
    ("/etc/mios/system-prompts/mios-troubleshoot.md", "81207dd3-64ea-5ffc-afe1-adeda10b073f"),
    ("/CLAUDE.md", "3f91b700-9eb1-51df-9c31-eaba5f61cf39"),
    ("/AGENTS.md", "126babfa-61a9-5b12-8600-763be515edf9"),
    ("/usr/share/mios/mios.toml", "bea0bece-95f5-5926-bbfb-33d8ce1fed3d"),
    ("/usr/share/doc/mios/reference/PACKAGES.md", "f00d780b-aae4-53ed-9db1-6a6a37b674b4"),
];

struct Site {
    db: String,
    vectors: String,
    corpus: Vec<(String, String)>,
}

struct Source {
    path: String,
    id: String,
    content: String,
    hash: String,
}

fn main(_: &[String]) -> i32 {
    let site = Site {
        db: env("MIOS_OWUI_DB").unwrap_or_else(|| "/var/lib/mios/open-webui/webui.db".into()),
        vectors: "/var/lib/mios/open-webui/vector_db".into(),
        corpus: CORPUS
            .iter()
            .map(|(path, id)| (path.to_string(), id.to_string()))
            .collect(),
    };
    let models = || {
        let settings = settings()?;
        targets(|name| setting(&settings, name))
    };
    register(&site, models, || {
        let base = env("MIOS_OWUI_URL")
            .or_else(|| setting(&settings().ok()?, "MIOS_URLS_OPEN_WEBUI").ok())
            .unwrap_or_else(|| "http://localhost:8200".into());
        let base = base.trim_end_matches('/').to_owned();
        let token = token(&site.db, &base);
        (base, token)
    })
    .unwrap_or_else(|why| {
        log(&format!("{}: {why}", site.db));
        1
    })
}

/// The model row the web UI serves, and its backend's.
fn targets(setting: impl Fn(&str) -> Outcome<String>) -> Outcome<Vec<String>> {
    let mut ids = vec![
        setting("MIOS_OWUI_MODEL_ID")?,
        setting("MIOS_AI_AGENT_MODEL")?,
    ];
    ids.dedup();
    Ok(ids)
}

/// A closed stderr does not stop the registration.
fn log(line: &str) {
    let _ = writeln!(std::io::stderr(), "[{NAME}] {line}");
}

fn env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?.trim().to_owned();
    Some(value).filter(|value| !value.is_empty())
}

/// `mios_toml.resolved_export()` for every name: a host or user file that does not parse is left out, as in the Python.
fn settings() -> Outcome<BTreeMap<String, String>> {
    let mut merged = config()?;
    names::overlay_inputs(&mut merged, |key| std::env::var(key).ok())?;
    let mut exports = emit::build_exports_map(&merged, stack_offset_of(&merged));
    emit::resolve_cross_references(&mut exports);
    Ok(exports)
}

fn setting(settings: &BTreeMap<String, String>, name: &str) -> Outcome<String> {
    std::env::var(name)
        .ok()
        .as_ref()
        .filter(|value| !value.is_empty())
        .or_else(|| settings.get(name))
        .filter(|value| !value.is_empty() && !value.contains("${"))
        .cloned()
        .ok_or_else(|| format!("{name} does not resolve from the layered mios.toml SSOT").into())
}

/// Register the corpus, then index it at the web UI `api` names (address, token) if that has no vectors of it.
fn register(
    site: &Site,
    targets: impl FnOnce() -> Outcome<Vec<String>>,
    api: impl FnOnce() -> (String, String),
) -> Outcome<i32> {
    if !Path::new(&site.db).try_exists()? {
        log(&format!(
            "OWUI db {} not present yet -- skipping (re-run after OWUI first start)",
            site.db
        ));
        return Ok(0);
    }
    let sources = sources(&site.corpus);
    if sources.is_empty() {
        log("FATAL: no source files readable");
        return Ok(2);
    }
    let db = database(&site.db);
    let tables = first(&db.write("SELECT name FROM sqlite_master")?);
    for table in ["file", "knowledge", "knowledge_file", "model"] {
        if !tables.iter().any(|name| name == table) {
            log(&format!("FATAL: table '{table}' missing in {}", site.db));
            return Ok(3);
        }
    }
    let admin = admin_user_id(|query| value(&db, query).map(Some))?;
    let Some(admin) = admin.filter(|id| !id.is_empty()) else {
        log("no admin user yet -- skipping (run mios-owui-bootstrap-admin first)");
        return Ok(0);
    };
    let targets = targets()?;
    let query = state_query(&sources, &targets);
    let mut tries = 0;
    let report = loop {
        let state = value(&db, &query)?;
        let (script, report) = changes(site, &sources, &targets, &admin, &query, &state)?;
        match db.write(&script) {
            Ok(_) => break report,
            // The web UI wrote one of these rows since they were read.
            Err(why) if tries < 3 && why.to_string().contains("malformed JSON") => tries += 1,
            Err(why) => return Err(why),
        }
    };
    report.iter().for_each(|line| log(line));
    heal(site, &sources, api);
    Ok(0)
}

fn sources(corpus: &[(String, String)]) -> Vec<Source> {
    let read = |(path, id): &(String, String)| {
        if !Path::new(path).is_file() {
            log(&format!("skip (missing): {path}"));
            return None;
        }
        let content = fs::read_to_string(path)
            .map_err(|why| log(&format!("skip ({why}): {path}")))
            .ok()?
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        Some(Source {
            path: path.clone(),
            id: id.clone(),
            hash: format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(&content)),
            content,
        })
    };
    corpus.iter().filter_map(read).collect()
}

fn database(path: &str) -> Sqlite<'_> {
    Sqlite {
        path: Path::new(path),
        wait: Duration::from_secs(5),
        limit: None,
    }
}

/// The one text `query` selects, empty for none. Bytes that are no UTF-8 are an error: written back they would be
/// another text, and `changes` would have cleared vectors before its script fails.
fn value(db: &Sqlite, query: &str) -> Outcome<String> {
    let text = first(&db.write(query)?).concat();
    if text.contains(char::REPLACEMENT_CHARACTER) {
        let same = format!("SELECT ({query}) = {}", quoted(&text));
        if first(&db.write(&same)?) != ["1"] {
            return Err("a stored value is not UTF-8".into());
        }
    }
    Ok(text)
}

/// A NUL would end the script.
fn quoted(text: &str) -> String {
    let text = text.replace('\'', "''").replace('\0', "'||char(0)||'");
    format!("'{text}'")
}

fn dict(rows: &[(&str, Json)]) -> Json {
    Json::Dict(
        rows.iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect(),
    )
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

/// Selects, as one JSON text, all that `changes` decides from.
fn state_query(sources: &[Source], targets: &[String]) -> String {
    let list = |ids: Vec<&String>| {
        let ids: Vec<_> = ids.into_iter().map(|id| quoted(id)).collect();
        ids.join(",")
    };
    format!(
        "SELECT json_object(\
         'known', (SELECT count(*) FROM knowledge WHERE id='{COLLECTION}'), \
         'data', (SELECT data FROM knowledge WHERE id='{COLLECTION}'), \
         'hashes', json((SELECT json_group_object(id, hash) FROM file WHERE id IN ({}))), \
         'links', json((SELECT json_group_array(file_id) FROM knowledge_file WHERE knowledge_id='{COLLECTION}')), \
         'columns', json((SELECT json_group_array(name) FROM pragma_table_info('knowledge_file'))), \
         'models', json((SELECT json_group_object(id, meta) FROM model WHERE id IN ({}))))",
        list(sources.iter().map(|source| &source.id).collect()),
        list(targets.iter().collect()),
    )
}

/// The object a JSON column holds; an empty column is an empty object.
fn object(column: Option<&Json>, place: &str) -> Outcome<Vec<(String, Json)>> {
    let held = match column {
        None | Some(Json::Null) => return Ok(Vec::new()),
        Some(Json::Str(held)) if held.is_empty() => return Ok(Vec::new()),
        Some(Json::Str(held)) => Json::parse_exact(held),
        Some(_) => Err("no JSON text".into()),
    };
    match held {
        Ok(Json::Dict(rows)) => Ok(rows),
        Ok(_) => Err(format!("{place} is not an object").into()),
        Err(why) => Err(format!("{place}: {why}").into()),
    }
}

fn set(rows: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.into(), value)),
    }
}

/// The one transaction that brings the database from `state` to the corpus, and what to report of it. It fails with
/// "malformed JSON", changing nothing, when `query` no longer answers `state`.
fn changes(
    site: &Site,
    sources: &[Source],
    targets: &[String],
    admin: &str,
    query: &str,
    state: &str,
) -> Outcome<(String, Vec<String>)> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let user = quoted(admin);
    let json = |value: Json| quoted(&value.dumps(false, true));
    let mut script = format!(
        "BEGIN IMMEDIATE;\nSELECT json(iif(({query}) = {}, 'null', 'changed'));\n",
        quoted(state)
    );
    let state = Json::parse(state)?;
    let holds = |key: &str, wanted: &str| matches!(state.get(key), Some(Json::List(rows)) if rows.contains(&text(wanted)));

    let mut data = object(state.get("data"), "the collection's data")?;
    let ids = sources.iter().map(|source| text(&source.id)).collect();
    set(&mut data, "file_ids", Json::List(ids));
    let data = json(Json::Dict(data));
    let mut report = Vec::new();
    if state.get("known") == Some(&Json::Int(0)) {
        script += &format!(
            "INSERT INTO knowledge (id, user_id, name, description, data, meta, created_at, updated_at) \
             VALUES ('{COLLECTION}', {user}, '{TITLE}', {}, {data}, {}, {now}, {now});\n",
            quoted(DESCRIPTION),
            json(dict(&[("managed_by", text(NAME))])),
        );
        report.push(format!("created knowledge row '{COLLECTION}' ('{TITLE}')"));
    } else {
        script += &format!(
            "UPDATE knowledge SET data={data}, updated_at={now} WHERE id='{COLLECTION}';\n"
        );
        report.push(format!("knowledge row '{COLLECTION}' already present"));
    }

    for target in targets {
        let Some(meta) = state.get("models").and_then(|models| models.get(target)) else {
            report.push(format!(
                "model '{target}' absent; knowledge collection still created"
            ));
            continue;
        };
        let place = format!("the meta of model '{target}'");
        let mut meta = object(Some(meta), &place)?;
        let mut bound = match meta
            .iter()
            .find(|row| row.0 == "knowledge")
            .map(|row| &row.1)
        {
            Some(Json::List(rows)) => rows.clone(),
            // Python's `or []`: any empty value counts as no list.
            None | Some(Json::Null | Json::Bool(false) | Json::Int(0)) => Vec::new(),
            Some(Json::Str(held)) if held.is_empty() => Vec::new(),
            Some(Json::Dict(held)) if held.is_empty() => Vec::new(),
            Some(Json::Float(held)) if *held == 0.0 => Vec::new(),
            Some(_) => return Err(format!("{place}: knowledge is not a list").into()),
        };
        bound.retain(|entry| entry.get("id").and_then(Json::as_str) != Some(COLLECTION));
        bound.push(dict(&[
            ("type", text("collection")),
            ("id", text(COLLECTION)),
            ("name", text(TITLE)),
            ("description", text(DESCRIPTION)),
        ]));
        set(&mut meta, "knowledge", Json::List(bound));
        script += &format!(
            "UPDATE model SET meta={}, updated_at={now} WHERE id={};\n",
            json(Json::Dict(meta)),
            quoted(target)
        );
        report.push(format!(
            "attached knowledge '{COLLECTION}' to model '{target}'"
        ));
    }

    let linkable = [
        "id",
        "knowledge_id",
        "file_id",
        "user_id",
        "created_at",
        "updated_at",
    ]
    .iter()
    .all(|column| holds("columns", column));
    let (mut added, mut updated) = (Vec::new(), Vec::new());
    for source in sources {
        let (path, name) = (
            &source.path,
            source.path.rsplit('/').next().unwrap_or_default(),
        );
        let kind = match name.rsplit_once('.').map(|(_, ending)| ending) {
            Some("md") => "text/markdown",
            Some("json") => "application/json",
            Some("toml") => "application/toml",
            _ => "text/plain",
        };
        let meta = || {
            json(dict(&[
                ("name", text(name)),
                ("content_type", text(kind)),
                ("size", Json::Int(source.content.len() as i64)),
                ("managed_by", text(NAME)),
            ]))
        };
        let held = || json(dict(&[("content", text(&source.content))]));
        let (id, hash) = (&source.id, &source.hash);
        match state.get("hashes").and_then(|hashes| hashes.get(id)) {
            None => {
                script += &format!(
                    "INSERT INTO file (id, user_id, hash, filename, path, data, meta, created_at, updated_at) \
                     VALUES ('{id}', {user}, '{hash}', {}, {}, {}, {}, {now}, {now});\n",
                    quoted(name),
                    quoted(path),
                    held(),
                    meta()
                );
                added.push(format!("  + {path}"));
            }
            Some(old) if old.as_str() != Some(hash) => {
                script += &format!(
                    "UPDATE file SET hash='{hash}', path={}, data={}, meta={}, updated_at={now} WHERE id='{id}';\n",
                    quoted(path),
                    held(),
                    meta()
                );
                // Before the new hash is stored: a run that ends in between clears them again.
                updated.push(match clear_vectors(&site.vectors, id) {
                    0 => format!("  ~ {path}"),
                    cleared => format!("  ~ {path} [vec cleared:{cleared}]"),
                });
            }
            Some(_) => {}
        }
        if linkable && !holds("links", id) {
            script += &format!(
                "INSERT INTO knowledge_file (id, knowledge_id, file_id, user_id, created_at, updated_at) \
                 VALUES ('{}', '{COLLECTION}', '{id}', {user}, {now}, {now});\n",
                fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim()
            );
        }
    }
    report.push(format!(
        "summary: {} new, {} updated, {} unchanged",
        added.len(),
        updated.len(),
        sources.len() - added.len() - updated.len()
    ));
    report.extend(added);
    report.extend(updated);
    Ok((script + "COMMIT;\n", report))
}

/// Delete what the vector store keeps of a file, so that the web UI indexes it anew; returns how many entries went.
fn clear_vectors(folder: &str, id: &str) -> usize {
    let collection = format!("file-{id}");
    let mut cleared = 0;
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if !entry.file_name().to_string_lossy().contains(&collection) {
            continue;
        }
        let path = entry.path();
        let gone = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match gone {
            Ok(()) => cleared += 1,
            Err(why) => log(&format!(
                "  could not clear vector dir {}: {why}",
                path.display()
            )),
        }
    }
    cleared
}

/// An administrator's token for the web UI's API, or an empty text.
fn token(db: &str, base: &str) -> String {
    let file = |path: String| {
        let held = fs::read_to_string(path).ok()?.trim().to_owned();
        Some(held).filter(|held| !held.is_empty())
    };
    env("MIOS_OWUI_API_KEY")
        .or_else(|| file("/etc/mios/owui-admin.key".into()))
        .or_else(|| file(env("MIOS_OWUI_API_KEY_FILE")?))
        .or_else(|| stored_key(db))
        .or_else(|| {
            // Without the trusted header there is no session here, and the password below is tried.
            let (_, session) = admin_session(|| Ok((String::new(), Json::Null))).ok()?;
            session_token(&session)
        })
        .or_else(|| password_token(base).ok().flatten())
        .unwrap_or_default()
}

fn stored_key(db: &str) -> Option<String> {
    let query = "SELECT a.key FROM api_key a JOIN user u ON u.id = a.user_id \
                 WHERE u.role = 'admin' ORDER BY a.created_at DESC LIMIT 1";
    let key = first(&database(db).read(query).ok()?).pop()?;
    usable_key(&key)
        .filter(|key| !key.is_empty())
        .map(Into::into)
}

fn session_token(session: &Json) -> Option<String> {
    let token = session.get("token")?.as_str()?;
    Some(token.to_owned()).filter(|token| !token.is_empty())
}

fn password_token(base: &str) -> Outcome<Option<String>> {
    let data = operator_load()?.data;
    let password = surface_password("owui", &data)?.value;
    let email = at(&data, "identity.email").and_then(toml::Value::as_str);
    if password.is_empty() || password == RANDOM_OPT_IN {
        return Ok(None);
    }
    let form = dict(&[
        ("email", text(email.ok_or("no [identity].email")?)),
        ("password", text(&password)),
    ]);
    let url = format!("{base}/api/v1/auths/signin");
    let reply = call("POST", &url, None, Some(&form), 15)?;
    Ok(session_token(&answer(&reply)?))
}

fn call(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&Json>,
    seconds: u64,
) -> Outcome<Reply> {
    let bearer = token.map(|token| format!("Bearer {token}"));
    let mut headers = Vec::new();
    headers.extend(bearer.as_deref().map(|bearer| ("Authorization", bearer)));
    headers.extend(body.map(|_| ("Content-Type", "application/json")));
    let body = body.map(|body| body.dumps(false, true));
    let limit = Duration::from_secs(seconds);
    http(
        method,
        url,
        &headers,
        body.as_deref().map(str::as_bytes),
        limit,
    )
}

fn answer(reply: &Reply) -> Outcome<Json> {
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP status {}", reply.status).into());
    }
    Json::parse(&String::from_utf8_lossy(&reply.body))
}

/// The local embedding lane serves one request at a time and answers a flood with 429.
fn serialize_embeddings(base: &str, token: &str) -> Outcome<bool> {
    let url = format!("{base}/api/v1/retrieval/embedding");
    let config = answer(&call("GET", &url, Some(token), None, 10)?)?;
    let one = Json::Int(1);
    if !matches!(config, Json::Dict(_))
        || (config.get("RAG_EMBEDDING_CONCURRENT_REQUESTS") == Some(&one)
            && config.get("ENABLE_ASYNC_EMBEDDING") == Some(&Json::Bool(false)))
    {
        return Ok(false);
    }
    let keep = |key: &str, other: Json| config.get(key).cloned().unwrap_or(other);
    let batch = match config.get("RAG_EMBEDDING_BATCH_SIZE") {
        Some(Json::Int(size)) => Json::Int(*size.max(&1)),
        _ => one.clone(),
    };
    let wanted = dict(&[
        (
            "RAG_EMBEDDING_ENGINE",
            keep("RAG_EMBEDDING_ENGINE", text("openai")),
        ),
        ("RAG_EMBEDDING_MODEL", keep("RAG_EMBEDDING_MODEL", text(""))),
        ("RAG_EMBEDDING_BATCH_SIZE", batch),
        ("ENABLE_ASYNC_EMBEDDING", Json::Bool(false)),
        ("RAG_EMBEDDING_CONCURRENT_REQUESTS", one),
        ("openai_config", keep("openai_config", Json::Null)),
        ("ollama_config", keep("ollama_config", Json::Null)),
        (
            "azure_openai_config",
            keep("azure_openai_config", Json::Null),
        ),
    ]);
    let reply = call(
        "POST",
        &format!("{url}/update"),
        Some(token),
        Some(&wanted),
        15,
    )?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP status {}", reply.status).into());
    }
    Ok(reply.status == 200)
}

/// Have the web UI index every file, unless its vector store already holds some of the collection.
fn heal(site: &Site, sources: &[Source], api: impl FnOnce() -> (String, String)) {
    let store = format!("{}/chroma.sqlite3", site.vectors);
    let count = format!(
        "SELECT count(*) FROM embeddings e JOIN segments s ON e.segment_id = s.id \
         JOIN collections c ON s.collection = c.id WHERE c.name = '{COLLECTION}'"
    );
    if Path::new(&store).is_file()
        && database(&store)
            .read(&count)
            .is_ok_and(|rows| first(&rows) != ["0"])
    {
        return;
    }
    let (base, token) = api();
    if token.is_empty() {
        log("vector-heal: no OWUI admin token available; skipping");
        return;
    }
    match serialize_embeddings(&base, &token) {
        Ok(true) => {
            log("vector-heal: serialized OWUI embedding concurrency (concurrent=1, async=false)")
        }
        Ok(false) => {}
        Err(why) => log(&format!(
            "vector-heal: embedding concurrency check skipped ({why})"
        )),
    }
    let total = sources.len();
    log(&format!(
        "vector-heal: collection {COLLECTION} has 0 chroma vectors + {total} files; \
         triggering /file/add (and /file/update fallback) to build chunks + embeddings"
    ));
    let index = |source: &&Source| {
        let body = dict(&[("file_id", text(&source.id))]);
        for way in ["add", "update"] {
            let url = format!("{base}/api/v1/knowledge/{COLLECTION}/file/{way}");
            match call("POST", &url, Some(&token), Some(&body), 120) {
                Ok(reply) if reply.status == 200 => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
        false
    };
    let done = sources.iter().filter(index).count();
    log(&format!(
        "vector-heal: indexed {done}/{total} files into collection {COLLECTION}"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLES: &str = "CREATE TABLE user(id TEXT, role TEXT, created_at INTEGER);
CREATE TABLE api_key(user_id TEXT, key TEXT, created_at INTEGER);
CREATE TABLE knowledge(id TEXT PRIMARY KEY, user_id TEXT, name TEXT, description TEXT, data JSON, meta JSON, created_at INTEGER, updated_at INTEGER);
CREATE TABLE file(id TEXT PRIMARY KEY, user_id TEXT, hash TEXT, filename TEXT, path TEXT, data JSON, meta JSON, created_at INTEGER, updated_at INTEGER);
CREATE TABLE knowledge_file(id TEXT PRIMARY KEY, knowledge_id TEXT, file_id TEXT, user_id TEXT, created_at INTEGER, updated_at INTEGER);
CREATE TABLE model(id TEXT PRIMARY KEY, meta JSON, updated_at INTEGER);
INSERT INTO user VALUES ('late','admin',9), ('adm','admin',1);
INSERT INTO api_key VALUES ('adm','old',1), ('adm','new',2);
INSERT INTO model VALUES ('it''s','{\"custom\": 1.50, \"n\": \"é\", \"knowledge\": [{\"id\": \"8c721cc0-3dd4-5e8d-ad9c-5913a7368dfe\"}, \"x\", {\"id\": \"p\"}]}',1);
";

    fn site() -> (tempfile::TempDir, Site) {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        fs::write(path("d.md"), "a\r\nb\rc é \0😀\"'\n").unwrap();
        fs::write(path("t.json"), "{}\n").unwrap();
        fs::write(path("bad.md"), b"\xff").unwrap();
        fs::write(path("w.db"), "").unwrap();
        let site = Site {
            db: path("w.db"),
            vectors: path("vectors"),
            corpus: ["d.md", "t.json", "bad.md", "none"]
                .map(|name| (path(name), format!("id-{name}")))
                .into(),
        };
        sql(&site.db, TABLES).unwrap();
        (folder, site)
    }

    fn sql(db: &str, script: &str) -> Outcome<Vec<String>> {
        Ok(first(&database(db).create(script)?))
    }

    fn apply(site: &Site) -> Outcome<i32> {
        let targets = || Ok(vec!["it's".into(), "absent".into()]);
        register(site, targets, Default::default)
    }

    #[test]
    fn the_corpus_is_registered_or_nothing_changes() {
        let (folder, mut site) = site();
        let db = site.db.clone();
        let ask = |query: &str| sql(&db, &format!("{query};\n")).unwrap().join("\n");
        let set_meta = |meta: &str| ask(&format!("UPDATE model SET meta={}", quoted(meta)));
        let (meta, files) = ("SELECT meta FROM model", "SELECT count(*) FROM file");
        let original = ask(meta);

        // A row changed since it was read is not overwritten.
        let (found, targets) = (sources(&site.corpus), ["it's".to_owned()]);
        let query = state_query(&found, &targets);
        let (script, _) = changes(&site, &found, &targets, "adm", &query, &ask(&query)).unwrap();
        set_meta("{}");
        let why = sql(&db, &script).unwrap_err().to_string();
        assert!(why.contains("malformed JSON"), "{why}");
        assert_eq!(ask(meta), "{}");
        assert_eq!(ask(files), "0");

        for wrong in ["{x", "[1]", r#"{"knowledge": 5}"#, r#"{"a": "\ud83d"}"#] {
            set_meta(wrong);
            assert!(apply(&site).is_err(), "{wrong}");
            assert_eq!(ask(meta), wrong);
        }
        assert_eq!(ask("SELECT count(*) FROM knowledge"), "0");

        // The rows the Python wrote.
        set_meta(&original);
        assert_eq!(apply(&site).unwrap(), 0);
        assert_eq!(
            ask("SELECT user_id||hash||filename||data||meta FROM file ORDER BY rowid"),
            [
                r#"adm152afe68452d2ca28d5ab9c7b4b1e7d6eebe010214e4a4dda521006158585496d.md{"content": "a\nb\nc \u00e9 \u0000\ud83d\ude00\"'\n"}{"name": "d.md", "content_type": "text/markdown", "size": 17, "managed_by": "mios-owui-apply-knowledge"}"#,
                r#"admca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356t.json{"content": "{}\n"}{"name": "t.json", "content_type": "application/json", "size": 3, "managed_by": "mios-owui-apply-knowledge"}"#
            ]
            .join("\n")
        );
        assert_eq!(
            ask("SELECT user_id||name||data||meta FROM knowledge"),
            r#"admMiOS Documentation{"file_ids": ["id-d.md", "id-t.json"]}{"managed_by": "mios-owui-apply-knowledge"}"#
        );
        let bound = r#"{"custom": 1.5, "n": "\u00e9", "knowledge": ["x", {"id": "p"}, {"type": "collection", "id": "8c721cc0-3dd4-5e8d-ad9c-5913a7368dfe", "name": "MiOS Documentation", "description": "MiOS canonical documentation -- system surface map, architectural laws, day-0 / day-n cookbooks, agent skills, and host system prompts. Sourced directly from the FHS (/usr/share/mios, /etc/mios, repo root)."}]}"#;
        assert_eq!(ask(meta), bound);

        fs::write(folder.path().join("t.json"), "changed\n").unwrap();
        for name in ["x-file-id-t.json", "file-id-d.md"] {
            fs::create_dir_all(format!("{}/{name}", site.vectors)).unwrap();
        }
        ask("UPDATE knowledge SET data='{\"k\": 1}'");
        assert_eq!(apply(&site).unwrap(), 0);
        for (query, expected) in [
            (
                "SELECT data FROM file WHERE filename='t.json'",
                r#"{"content": "changed\n"}"#,
            ),
            (
                "SELECT data FROM knowledge",
                r#"{"k": 1, "file_ids": ["id-d.md", "id-t.json"]}"#,
            ),
            (meta, bound),
            ("SELECT count(*) FROM knowledge_file", "2"),
        ] {
            assert_eq!(ask(query), expected, "{query}");
        }
        assert_eq!(fs::read_dir(&site.vectors).unwrap().count(), 1);

        for empty in ["\"\"", "0", "0.0", "false", "null", "{}", "[]"] {
            set_meta(&format!("{{\"knowledge\": {empty}}}"));
            assert_eq!(apply(&site).unwrap(), 0, "{empty}");
        }
        ask("DELETE FROM user");
        ask("DELETE FROM file");
        assert_eq!(apply(&site).unwrap(), 0, "no admin");
        assert_eq!(ask(files), "0");
        ask("DROP TABLE model");
        assert_eq!(apply(&site).unwrap(), 3, "no model table");
        site.corpus.clear();
        assert_eq!(apply(&site).unwrap(), 2, "no corpus");
        site.db += ".none";
        assert_eq!(apply(&site).unwrap(), 0, "no database");
        assert!(!Path::new(&site.db).exists());
    }

    /// The requests are the ones the Python sent.
    #[test]
    fn a_collection_without_vectors_is_indexed() {
        let (_folder, site) = site();
        assert_eq!(stored_key(&site.db).as_deref(), Some("new"));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            [200, 200, 400, 200, 500, 404].map(|status| {
                let mut request = server.recv().unwrap();
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let seen = format!("{} {} {body}", request.method(), request.url());
                let auth = |h: &tiny_http::Header| h.field.equiv("Authorization") && h.value == "Bearer t";
                assert!(request.headers().iter().any(auth));
                let config = r#"{"RAG_EMBEDDING_MODEL": "m", "RAG_EMBEDDING_BATCH_SIZE": 4, "openai_config": {"url": "u"}}"#;
                let reply = tiny_http::Response::from_string(config).with_status_code(status);
                request.respond(reply).unwrap();
                seen
            })
        });
        heal(&site, &sources(&site.corpus), || (base, "t".into()));
        let one = format!("POST /api/v1/knowledge/{COLLECTION}/file");
        assert_eq!(
            worker.join().unwrap(),
            [
                "GET /api/v1/retrieval/embedding ".to_owned(),
                r#"POST /api/v1/retrieval/embedding/update {"RAG_EMBEDDING_ENGINE": "openai", "RAG_EMBEDDING_MODEL": "m", "RAG_EMBEDDING_BATCH_SIZE": 4, "ENABLE_ASYNC_EMBEDDING": false, "RAG_EMBEDDING_CONCURRENT_REQUESTS": 1, "openai_config": {"url": "u"}, "ollama_config": null, "azure_openai_config": null}"#.into(),
                format!(r#"{one}/add {{"file_id": "id-d.md"}}"#),
                format!(r#"{one}/update {{"file_id": "id-d.md"}}"#),
                format!(r#"{one}/add {{"file_id": "id-t.json"}}"#),
                format!(r#"{one}/update {{"file_id": "id-t.json"}}"#),
            ]
        );
        fs::create_dir(&site.vectors).unwrap();
        let store = format!("{}/chroma.sqlite3", site.vectors);
        fs::write(&store, "").unwrap();
        let tables = format!(
            "CREATE TABLE embeddings(segment_id);\nCREATE TABLE segments(id, collection);\n\
             CREATE TABLE collections(id, name);\nINSERT INTO collections VALUES (1,'{COLLECTION}');\n\
             INSERT INTO segments VALUES (2,1);\nINSERT INTO embeddings VALUES (2);\n"
        );
        sql(&store, &tables).unwrap();
        heal(&site, &sources(&site.corpus), || panic!("it has vectors"));
    }

    fn ask(site: &Site, query: &str) -> Vec<String> {
        sql(&site.db, &format!("{query};\n")).unwrap()
    }

    #[test]
    fn both_configured_models_get_the_collection_and_no_other_row_does() {
        let (_folder, site) = site();
        let old = r#"{"toolIds": ["custom-tool"], "knowledge": [{"id": "private-collection"}]}"#;
        ask(&site, "ALTER TABLE model ADD COLUMN params");
        ask(&site, &format!("INSERT INTO model VALUES ('mios-ai','{old}',1,'p'), ('MiOS AI','{old}',1,'p'), ('unrelated','{old}',1,'p')"));
        let configured = |name: &str| match name {
            "MIOS_OWUI_MODEL_ID" => Ok("mios-ai".into()),
            "MIOS_AI_AGENT_MODEL" => Ok("MiOS AI".into()),
            _ => Err(name.into()),
        };
        for _ in 0..2 {
            let done = register(&site, || targets(configured), Default::default);
            assert_eq!(done.unwrap(), 0);
        }
        let rows = "SELECT meta->>'$.toolIds'||params||(SELECT group_concat(value->>'id') FROM json_each(meta,'$.knowledge')) FROM model WHERE id<>'it''s' ORDER BY rowid";
        let kept = r#"["custom-tool"]pprivate-collection"#;
        let joined = format!("{kept},{COLLECTION}");
        assert_eq!(ask(&site, rows), [joined.as_str(), &joined, kept]);
        assert_eq!(ask(&site, "SELECT count(*) FROM knowledge_file"), ["2"]);
        assert_eq!(targets(|_| Ok("one".into())).unwrap(), ["one"]);
        assert!(targets(|name| Err(name.into())).is_err());
    }

    #[test]
    fn a_damaged_database_is_refused_and_one_in_use_is_brought_up_to_date() {
        let (folder, site) = site();
        // The next way to a token is tried for a key that is none.
        for (stored, key) in [
            ("'new'", Some("new")),
            ("'sk'||char(10)", Some("sk")),
            ("'sk-r'||char(13)", Some("sk-r")),
            ("char(13)", None),
            ("X'61FF62'", None),
            ("''", None),
        ] {
            let set = format!("UPDATE api_key SET key=CAST({stored} AS TEXT)");
            ask(&site, &set);
            assert_eq!(stored_key(&site.db).as_deref(), key, "{stored}");
        }

        ask(&site, "PRAGMA journal_mode=WAL");
        let web = rusqlite::Connection::open(&site.db).unwrap();
        web.execute_batch(
            "BEGIN; UPDATE user SET id='a''\nb' WHERE id='adm'; COMMIT; BEGIN; SELECT * FROM file;",
        )
        .unwrap();
        assert_eq!(apply(&site).unwrap(), 0);
        web.execute_batch("COMMIT;").unwrap();
        let owners = "SELECT group_concat(DISTINCT user_id) FROM file";
        let owners: String = web.query_row(owners, [], |row| row.get(0)).unwrap();
        assert_eq!(owners, "a'\nb");
        web.execute_batch(
            "DELETE FROM file; UPDATE user SET id='a'||char(0)||'b' WHERE id<>'late';",
        )
        .unwrap();
        assert_eq!(apply(&site).unwrap(), 0);
        let owners: String = web
            .query_row("SELECT user_id FROM file", [], |row| row.get(0))
            .unwrap();
        assert_eq!(owners, "a\0b");
        drop(web);

        fs::write(folder.path().join("t.json"), "changed\n").unwrap();
        let vectors = format!("{}/file-id-t.json", site.vectors);
        fs::create_dir_all(&vectors).unwrap();
        ask(
            &site,
            "UPDATE model SET meta=CAST(X'7B2261223A22FF227D' AS TEXT)",
        );
        let refused = || {
            let why = apply(&site).unwrap_err().to_string();
            assert_eq!(why, "a stored value is not UTF-8");
            assert!(Path::new(&vectors).exists());
        };
        refused();
        ask(&site, "UPDATE model SET meta='{}'; UPDATE user SET id=CAST(X'61FF62' AS TEXT) WHERE id<>'late'");
        refused();
        ask(&site, "UPDATE user SET id='\u{fffd}' WHERE id<>'late'");
        ask(&site, "UPDATE model SET meta='{\"a\": \"\u{fffd}\"}'");
        assert_eq!(apply(&site).unwrap(), 0);
        assert!(!Path::new(&vectors).exists());

        fs::write(&site.db, "no database, only text").unwrap();
        let why = apply(&site).unwrap_err().to_string();
        assert_eq!(why, "file is not a database");
    }
}
