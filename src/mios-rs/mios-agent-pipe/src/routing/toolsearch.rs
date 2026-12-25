// AI-hint: Semantic search over tools and installed apps: keeps their embeddings, persists them, and serves /v1/tool-search and /v1/app-search.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolsearch.py, usr/libexec/mios/mios-tool-search, usr/libexec/mios/mios-app-search
use crate::{
    app::{App, Part},
    argval::strip,
    ctx,
    kernel::config::{env_set, env_str},
    memory::pg,
    py,
    routing::{jsonsalvage::loads_lenient, verbcatalog::VerbCatalog},
    server::enrich::embed_one,
    transport::mcp_gateway::mcp_client_tools,
};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, PoisonError, RwLock},
    time::Duration,
};

const FOR_DOCUMENT: Option<&str> = Some("search_document: ");
const FOR_QUERY: Option<&str> = Some("search_query: ");
/// The longest number the request validator reads.
const MAX_DIGITS: usize = 4300;
/// The app inventory is listed again when it is older than this.
const INVENTORY_AGE: Duration = Duration::from_secs(300);
const INVENTORY_TIMEOUT: Duration = Duration::from_secs(30);

/// Names with their vectors, in the order they were embedded.
pub type Embeddings = Vec<(String, Vec<f64>)>;

struct AppEntry {
    key: String,
    vec: Vec<f64>,
    record: Value,
}

#[derive(Default)]
pub struct ToolSearch {
    verbs: RwLock<Arc<Embeddings>>,
    /// Held while the verb embeddings are computed.
    verbs_lock: tokio::sync::Mutex<()>,
    mcp: RwLock<Arc<Embeddings>>,
    /// Text hash to vector; None until the persisted cache is read. Held while tools are embedded.
    mcp_cache: tokio::sync::Mutex<Option<BTreeMap<String, Vec<f64>>>>,
    apps: RwLock<Vec<AppEntry>>,
    /// Held while the app inventory is refreshed.
    apps_lock: tokio::sync::Mutex<()>,
    apps_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Unix time until which a failed embedding backend is left alone.
    cooldown_until: Mutex<f64>,
}

impl Part for ToolSearch {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl ToolSearch {
    fn cooling(&self) -> bool {
        py::now()
            < *self
                .cooldown_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
    }

    /// Leave the embedding backend alone for a while: it just failed.
    fn cool(&self, app: &App) {
        let wait = py::float(&env_str(app, "MIOS_EMBED_COOLDOWN_SECS", "").into()).unwrap_or(60.0);
        *self
            .cooldown_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = py::now() + wait;
    }
}

fn held(all: &RwLock<Arc<Embeddings>>) -> Arc<Embeddings> {
    all.read().unwrap_or_else(PoisonError::into_inner).clone()
}

fn add(all: &RwLock<Arc<Embeddings>>, name: &str, vector: Vec<f64>) {
    let mut all = all.write().unwrap_or_else(PoisonError::into_inner);
    Arc::make_mut(&mut all).push((name.to_owned(), vector));
}

/// Cosine similarity; 0.0 for empty, zero or differently sized vectors.
pub fn cosine(a: &[f64], b: &[f64]) -> f64 {
    if a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// `str(row.get(key, ""))`: a null prints as None.
fn field(row: &Value, key: &str) -> String {
    row.get(key).map_or_else(String::new, py::str)
}

/// `facing: description` and the example requests, if there are any.
fn embed_text(facing: &str, description: &str, examples: &Value) -> String {
    let mut text = strip(&format!("{facing}: {description}")).to_owned();
    let examples: Vec<String> = match examples {
        Value::Array(rows) => rows.iter().map(py::str).collect(),
        // What Python makes of a text or an object where the list should be.
        Value::String(text) => text.chars().map(String::from).collect(),
        Value::Object(rows) => rows.keys().cloned().collect(),
        _ => Vec::new(),
    };
    let examples: Vec<_> = examples
        .iter()
        .map(|example| strip(example))
        .filter(|example| !example.is_empty())
        .collect();
    if !examples.is_empty() {
        text.push_str("\nExample requests: ");
        text.push_str(&examples.join(" | "));
    }
    text
}

/// The text a verb is embedded and lexically indexed by; `verb` is its catalog entry.
pub fn verb_embed_text(name: &str, verb: &Value) -> String {
    let facing = py::str_or_empty(&verb["model_name"]);
    let facing = Some(strip(&facing)).filter(|facing| !facing.is_empty());
    embed_text(
        facing.unwrap_or(name),
        &field(verb, "desc"),
        &verb["examples"],
    )
}

fn mcp_embed_text(info: &Value) -> String {
    let tool = py::str_or_empty(&info["tool"]);
    let namespace = py::str_or_empty(&info["namespace"]);
    let namespace = if tool.starts_with(&namespace) {
        ""
    } else {
        &namespace
    };
    embed_text(
        &format!("{namespace}{tool}"),
        &py::str_or_empty(&info["description"]),
        &info["examples"],
    )
}

/// The verbs that get an embedding: all but the rare ones.
fn embeddable(verbs: &Value) -> impl Iterator<Item = (&String, &Value)> {
    let verbs = verbs.as_object().into_iter().flatten();
    verbs.filter(|(_, verb)| verb["tier"] != "rare")
}

fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// `verb_embed_fingerprint` of any catalog.
pub fn fingerprint(verbs: &Value) -> String {
    let mut verbs: Vec<_> = embeddable(verbs).collect();
    verbs.sort_by_key(|(name, _)| *name);
    let texts = verbs
        .iter()
        .map(|(name, verb)| format!("{name}\0{}\0", verb_embed_text(name, verb)));
    sha256_hex(&texts.collect::<String>())
}

/// Hash over the embed text of every verb in the catalog; it changes when any of them does.
pub fn verb_embed_fingerprint(app: &Arc<App>) -> String {
    fingerprint(&app.part::<VerbCatalog>().verbs)
}

/// `_VERB_EMBEDDINGS`: the native verbs embedded so far, by resolved key.
pub fn verb_embeddings(app: &Arc<App>) -> Arc<Embeddings> {
    held(&app.part::<ToolSearch>().verbs)
}

/// The vector of a native verb (resolved key) or an external tool (`mcp.<id>.<tool>`).
pub fn tool_embedding(app: &Arc<App>, name: &str) -> Option<Vec<f64>> {
    let search = app.part::<ToolSearch>();
    let find = |all: Arc<Embeddings>| {
        let found = all.iter().find(|(have, _)| have == name);
        found.map(|(_, vector)| vector.clone())
    };
    find(held(&search.verbs)).or_else(|| find(held(&search.mcp)))
}

/// A stored vector: a list, or the text PostgreSQL shows for one. None when it is empty or not numbers.
fn vector(value: &Value) -> Option<Vec<f64>> {
    let parsed: Value;
    let rows = match value {
        Value::String(text) => {
            parsed = serde_json::from_str(text).ok()?;
            parsed.as_array()?
        }
        other => other.as_array()?,
    };
    let vector: Option<Vec<f64>> = rows.iter().map(py::float).collect();
    vector.filter(|vector| !vector.is_empty())
}

/// The object in a cache file; {} when there is none.
async fn load(path: String) -> Map<String, Value> {
    let read = move || serde_json::from_slice(&std::fs::read(path).ok()?).ok();
    let found = tokio::task::spawn_blocking(read).await.ok().flatten();
    found.unwrap_or_default()
}

async fn save(path: String, data: Map<String, Value>) {
    let write = move || {
        let temporary = format!("{path}.tmp");
        std::fs::write(&temporary, py::dumps(&Value::Object(data)))
            .and_then(|()| std::fs::rename(&temporary, &path))
            .map_err(|why| crate::warning!("embedding persist failed: {path} -> {why}"))
    };
    let _ = tokio::task::spawn_blocking(write).await;
}

fn mcp_cache_file(app: &App) -> String {
    env_str(
        app,
        "MIOS_MCP_EMBED_PERSIST",
        "/var/lib/mios/agent-env/mcp-embeddings.json",
    )
}
fn verb_cache_file(app: &App) -> String {
    env_str(
        app,
        "MIOS_VERB_EMBED_PERSIST",
        "/var/lib/mios/agent-env/verb-embeddings.json",
    )
}
fn app_cache_file(app: &App) -> String {
    env_str(
        app,
        "MIOS_APP_EMBED_PERSIST",
        "/var/lib/mios/agent-env/apps-embeddings.json",
    )
}

/// Embed registered external tools that have no vector yet; a failure only leaves them without one.
pub fn mcp_embed_new_tools<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let search = app.part::<ToolSearch>();
        let mut cache = search.mcp_cache.lock().await;
        if cache.is_none() {
            let stored = load(mcp_cache_file(app)).await;
            *cache = Some(
                stored
                    .iter()
                    .filter_map(|(k, v)| Some((k.clone(), vector(v)?)))
                    .collect(),
            );
        }
        let Some(cache) = cache.as_mut() else { return };
        let done = held(&search.mcp);
        let mut added = false;
        for (key, info) in mcp_client_tools(app) {
            if done.iter().any(|(name, _)| *name == key) {
                continue;
            }
            let text = mcp_embed_text(&info);
            let hash = sha256_hex(&text);
            let vector = match cache.get(&hash) {
                Some(vector) => vector.clone(),
                None => {
                    if search.cooling() {
                        break;
                    }
                    let Some(vector) =
                        embed_one(app, &text, FOR_DOCUMENT, "mcp_embed_new_tools", true).await
                    else {
                        search.cool(app);
                        break;
                    };
                    cache.insert(hash, vector.clone());
                    added = true;
                    vector
                }
            };
            add(&search.mcp, &key, vector);
        }
        if added {
            let rows = cache
                .iter()
                .map(|(hash, vector)| (hash.clone(), vector.clone().into()));
            save(mcp_cache_file(app), rows.collect()).await;
        }
    })
}

/// Fill the verb embeddings on first use; a failure only leaves some verbs without one.
pub fn ensure_verb_embeddings<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let app = app.clone();
        // A task of its own: a caller that goes away must not leave the set half filled for good.
        let _ = ctx::spawn(async move { fill_verb_embeddings(&app).await }).await;
    })
}

async fn fill_verb_embeddings(app: &Arc<App>) {
    let search = app.part::<ToolSearch>();
    let _filling = search.verbs_lock.lock().await;
    if !held(&search.verbs).is_empty() {
        return;
    }
    let catalog = app.part::<VerbCatalog>();
    let current = fingerprint(&catalog.verbs);
    // The vectors come as text: the driver stalls on a large answer in a type it must first look up.
    let rows = pg::execute(
        app,
        "SELECT name, emb::text AS emb, emb_version FROM verb WHERE hidden = false AND (tier = 'core' OR tier = 'common')",
        &Value::Null,
    )
    .await;
    let in_database = rows.is_some();
    let stored: HashMap<String, Vec<f64>> = match rows {
        Some(rows) => rows
            .iter()
            .filter(|row| row["emb_version"] == *current)
            .filter_map(|row| Some((row["name"].as_str()?.to_owned(), vector(&row["emb"])?)))
            .collect(),
        None => {
            let cached = load(verb_cache_file(app)).await;
            let fresh = cached
                .get("__fingerprint__")
                .is_some_and(|have| *have == *current);
            let cached = cached.iter().filter(|_| fresh);
            cached
                .filter_map(|(name, v)| Some((name.clone(), vector(v)?)))
                .collect()
        }
    };
    for (name, _) in embeddable(&catalog.verbs) {
        if let Some(vector) = stored.get(name) {
            add(&search.verbs, name, vector.clone());
        }
    }
    // Vectors kept in the file have always been made with the query prefix.
    let prefix = if in_database { FOR_DOCUMENT } else { FOR_QUERY };
    let model = env_set(app, "MIOS_AI_EMBED_MODEL").unwrap_or_else(|| "nomic-embed-text".into());
    let mut rebuilt = false;
    for (name, verb) in embeddable(&catalog.verbs) {
        if stored.contains_key(name) {
            continue;
        }
        if search.cooling() {
            break;
        }
        let text = verb_embed_text(name, verb);
        let Some(vector) = embed_one(app, &text, prefix, "ensure_verb_embeddings", false).await
        else {
            search.cool(app);
            break;
        };
        rebuilt = true;
        if in_database {
            pg::execute(
                app,
                "UPDATE verb SET emb = %(emb)s::vector, emb_model = %(model)s, emb_version = %(ver)s WHERE name = %(name)s",
                &json!({"emb": vector, "model": model, "ver": current, "name": name}),
            )
            .await;
        }
        add(&search.verbs, name, vector);
    }
    let all = held(&search.verbs);
    if rebuilt && !in_database {
        let mut data = Map::from_iter([("__fingerprint__".to_owned(), current.into())]);
        data.extend(
            all.iter()
                .map(|(name, vector)| (name.clone(), vector.clone().into())),
        );
        save(verb_cache_file(app), data).await;
    }
    crate::info!(
        "verb {} embeddings ready: {} entries (rebuilt={rebuilt})",
        if in_database { "database" } else { "JSON" },
        all.len()
    );
}

/// Bring the app inventory up to date; `background` embeds yield to live chat turns.
pub fn refresh_app_inventory<'a>(app: &'a Arc<App>, background: bool) -> BoxFuture<'a, ()> {
    Box::pin(refresh_from(app, background, "/usr/libexec/mios/mios-apps"))
}

/// The inventory `lister` prints, one JSON object a line, kept in `file`.
async fn list_apps(lister: &str, file: &Path) -> Result<(), String> {
    let failed = |what: &Path| {
        let what = what.display().to_string();
        move |why: std::io::Error| format!("{what}: {why}")
    };
    if let Some(folder) = file.parent() {
        let made = tokio::fs::create_dir_all(folder).await;
        made.map_err(failed(folder))?;
    }
    let program = failed(Path::new(lister));
    let mut lister = tokio::process::Command::new(lister);
    lister
        .arg("--json")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let listed = tokio::time::timeout(INVENTORY_TIMEOUT, lister.output()).await;
    let listed = listed.map_err(|_| "it took too long")?.map_err(program)?;
    let written = tokio::fs::write(file, listed.stdout).await;
    written.map_err(failed(file))
}

async fn refresh_from(app: &Arc<App>, background: bool, lister: &str) {
    let search = app.part::<ToolSearch>();
    let _refreshing = search.apps_lock.lock().await;
    let apps = || search.apps.write().unwrap_or_else(PoisonError::into_inner);
    if apps().is_empty() {
        let stored = load(app_cache_file(app)).await;
        apps().extend(stored.into_iter().filter_map(|(key, mut entry)| {
            let vec = vector(&entry["vec"])?;
            let record = entry["record"].take();
            record.is_object().then_some(AppEntry { key, vec, record })
        }));
    }
    let file = env_str(
        app,
        "MIOS_APP_INV_CACHE",
        "/var/lib/mios/agent-env/apps-inventory.ndjson",
    );
    let file = Path::new(&file);
    let written = tokio::fs::metadata(file)
        .await
        .and_then(|found| found.modified());
    let fresh = written.is_ok_and(|at| at.elapsed().map_or(true, |age| age <= INVENTORY_AGE));
    if !fresh {
        if let Err(why) = list_apps(lister, file).await {
            crate::warning!("mios-apps inventory refresh failed: {why}");
            return;
        }
    }
    let Ok(lines) = tokio::fs::read(file).await else {
        return;
    };
    let mut known: HashSet<String> = apps().iter().map(|entry| entry.key.clone()).collect();
    let mut seen = HashSet::new();
    let mut added = 0;
    for line in String::from_utf8_lossy(&lines).lines() {
        let Some(record) = loads_lenient(strip(line)) else {
            continue;
        };
        let key = ["category", "name", "launch"]
            .map(|part| field(&record, part))
            .join("::");
        seen.insert(key.clone());
        if known.contains(&key) || search.cooling() {
            continue;
        }
        let text = format!(
            "{}: {}",
            field(&record, "name"),
            field(&record, "description")
        );
        let caller = "refresh_app_inventory";
        let Some(vec) = embed_one(app, strip(&text), FOR_DOCUMENT, caller, background).await else {
            search.cool(app);
            continue;
        };
        known.insert(key.clone());
        apps().push(AppEntry { key, vec, record });
        added += 1;
    }
    let (stale, total, data) = {
        let mut apps = apps();
        let before = apps.len();
        apps.retain(|entry| seen.contains(&entry.key));
        let stale = before - apps.len();
        let changed = added > 0 || stale > 0;
        let data = changed.then(|| {
            let rows = apps.iter();
            rows.map(|a| (a.key.clone(), json!({"vec": a.vec, "record": a.record})))
                .collect()
        });
        (stale, apps.len(), data)
    };
    if let Some(data) = data {
        save(app_cache_file(app), data).await;
        crate::info!("app inventory: +{added} new / -{stale} stale = {total} total");
    }
}

/// One background inventory refresh at a time.
fn refresh_app_inventory_soon(app: &Arc<App>) {
    let search = app.part::<ToolSearch>();
    let mut task = search
        .apps_task
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if task.as_ref().is_none_or(|task| task.is_finished()) {
        let app = app.clone();
        *task = Some(ctx::spawn(async move {
            refresh_app_inventory(&app, true).await
        }));
    }
}

/// A search's query parameters. Of a repeated one the last counts, as in FastAPI.
struct Ask(Vec<(String, String)>);

impl Ask {
    fn text(&self, name: &str) -> &str {
        let last = self.0.iter().rev().find(|(have, _)| have == name);
        last.map_or("", |(_, value)| value)
    }

    /// `limit or 5`. Err is FastAPI's answer to a value that is not a whole number.
    fn limit(&self) -> Result<i64, Response> {
        static WHOLE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^([+-]?)([0-9]+(?:_[0-9]+)*)(?:\.0+)?$")
                .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
        });
        if !self.0.iter().any(|(name, _)| name == "limit") {
            return Ok(5);
        }
        let text = self.text("limit");
        let number = text.strip_prefix('-').unwrap_or(text);
        let digits = number.bytes().take_while(u8::is_ascii_digit).count();
        // The validator tells a number that is only too long from other text when it starts with its first digit.
        let too_long = digits > MAX_DIGITS && !number.starts_with('0');
        let whole = WHOLE.captures(text.trim()).filter(|whole| {
            let digits = whole[2].trim_start_matches(['0', '_']).bytes();
            digits.filter(u8::is_ascii_digit).count() <= MAX_DIGITS
        });
        let Some(whole) = whole else {
            let (kind, why) = if too_long {
                (
                    "int_parsing_size",
                    "Unable to parse input string as an integer, exceeded maximum size",
                )
            } else {
                (
                    "int_parsing",
                    "Input should be a valid integer, unable to parse string as an integer",
                )
            };
            let detail = json!([{
                "type": kind,
                "loc": ["query", "limit"],
                "msg": why,
                "input": text,
            }]);
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": detail})),
            )
                .into_response());
        };
        let size = whole[2].replace('_', "").parse().unwrap_or(i64::MAX);
        Ok(match (size, &whole[1]) {
            (0, _) => 5,
            (size, "-") => -size,
            (size, _) => size,
        })
    }
}

/// How many ranked hits an answer may hold.
fn cap(limit: i64) -> usize {
    limit.clamp(1, 20) as usize
}

fn empty_query() -> Response {
    Json(json!({"hits": [], "error": "empty query"})).into_response()
}

/// `round(score, 4)`
fn rounded(score: f64) -> f64 {
    format!("{score:.4}").parse().unwrap_or(score)
}

/// What a tool hit shows, and what the filters read.
struct Meta {
    namespace: String,
    tier: String,
    sig: String,
    desc: String,
}

impl Meta {
    fn of(name: &str, verbs: &Value, tools: &HashMap<String, Arc<Value>>) -> Meta {
        if name.starts_with("mcp.") {
            let info = tools.get(name).map_or(&Value::Null, |info| info);
            let tier = py::str_or_empty(&info["tier"]);
            return Meta {
                namespace: py::str_or_empty(&info["namespace"]),
                tier: if tier.is_empty() { "rare".into() } else { tier },
                sig: String::new(),
                desc: py::str_or_empty(&info["description"]),
            };
        }
        let verb = &verbs[name];
        Meta {
            namespace: String::new(),
            tier: py::str_or_empty(&verb["tier"]),
            sig: py::str_or_empty(&verb["sig"]),
            desc: py::str_or_empty(&verb["desc"]),
        }
    }
}

/// The best tools that pass the filters: by score, or the verbs that contain the query when nothing has a score.
fn tool_hits(
    ask: &Ask,
    limit: i64,
    detail: &str,
    mut scored: Vec<(f64, String)>,
    verbs: &Value,
    tools: &HashMap<String, Arc<Value>>,
) -> Vec<Value> {
    let (namespace, tier) = (
        strip(ask.text("namespace")),
        strip(ask.text("tier")).to_lowercase(),
    );
    if scored.is_empty() {
        let query = ask.text("query").to_lowercase();
        let all = verbs.as_object().into_iter().flatten();
        scored = all
            .filter(|(_, verb)| verb["tier"] != "rare" || tier == "rare")
            .filter(|(name, verb)| {
                format!("{name} {}", field(verb, "desc"))
                    .to_lowercase()
                    .contains(&query)
            })
            .map(|(name, _)| (1.0, name.clone()))
            .collect();
    } else {
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    }
    let known = scored.into_iter().map(|(score, name)| {
        let meta = Meta::of(&name, verbs, tools);
        (rounded(score), name, meta)
    });
    known
        .filter(|(_, _, meta)| {
            (namespace.is_empty() || meta.namespace == namespace)
                && (tier.is_empty() || meta.tier == tier)
        })
        .take(cap(limit))
        .map(|(score, name, meta)| match detail {
            "names" => json!({"name": name, "score": score}),
            "brief" => json!({"name": name, "desc": meta.desc, "tier": meta.tier, "score": score}),
            _ => json!({"name": name, "sig": meta.sig, "desc": meta.desc, "tier": meta.tier,
                        "namespace": meta.namespace, "score": score}),
        })
        .collect()
}

/// The verbs in the database by nearness to `query`; None when it cannot answer.
async fn nearest_verbs(app: &Arc<App>, query: &[f64]) -> Option<Vec<(f64, String)>> {
    let rows = pg::execute(
        app,
        "SELECT name, 1 - (emb <=> %(qvec)s::vector) AS score FROM verb WHERE hidden = false AND emb IS NOT NULL",
        &json!({"qvec": query}),
    )
    .await?;
    rows.iter()
        .map(|row| Some((py::float(&row["score"])?, row["name"].as_str()?.to_owned())))
        .collect()
}

/// GET /v1/tool-search
async fn tool_search(
    State(app): State<Arc<App>>,
    Query(ask): Query<Vec<(String, String)>>,
) -> Response {
    let ask = Ask(ask);
    let limit = match ask.limit() {
        Ok(limit) => limit,
        Err(refusal) => return refusal,
    };
    let query = ask.text("query");
    if strip(query).is_empty() {
        return empty_query();
    }
    let detail = Some(ask.text("detail_level")).filter(|level| !level.is_empty());
    let detail = strip(detail.unwrap_or("full")).to_lowercase();
    ensure_verb_embeddings(&app).await;
    let vector = embed_one(&app, query, FOR_QUERY, "tool_search", false).await;
    let mut scored = Vec::new();
    if let Some(vector) = &vector {
        scored = nearest_verbs(&app, vector).await.unwrap_or_default();
        let ranked: HashSet<String> = scored.iter().map(|(_, name)| name.clone()).collect();
        let verbs = verb_embeddings(&app);
        let mcp = held(&app.part::<ToolSearch>().mcp);
        let others = verbs
            .iter()
            .filter(|(name, _)| !ranked.contains(name))
            .chain(mcp.iter());
        scored.extend(others.map(|(name, have)| (cosine(vector, have), name.clone())));
    }
    let tools = mcp_client_tools(&app).into_iter().collect();
    let hits = tool_hits(
        &ask,
        limit,
        &detail,
        scored,
        &app.part::<VerbCatalog>().verbs,
        &tools,
    );
    Json(json!({
        "hits": hits,
        "query": query,
        "embedded": vector.is_some(),
        "namespace": strip(ask.text("namespace")),
        "tier": strip(ask.text("tier")).to_lowercase(),
        "detail_level": detail,
    }))
    .into_response()
}

/// GET /v1/app-search
async fn app_search(
    State(app): State<Arc<App>>,
    Query(ask): Query<Vec<(String, String)>>,
) -> Response {
    let ask = Ask(ask);
    let limit = match ask.limit() {
        Ok(limit) => limit,
        Err(refusal) => return refusal,
    };
    let query = ask.text("query");
    if strip(query).is_empty() {
        return empty_query();
    }
    let search = app.part::<ToolSearch>();
    let empty = search
        .apps
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .is_empty();
    if empty {
        let app = app.clone();
        // A task of its own: what it has embedded is kept when the caller goes away.
        let _ = ctx::spawn(async move { refresh_app_inventory(&app, false).await }).await;
    } else {
        // A live question never waits for this: it yields to chats, so the next search sees the result.
        refresh_app_inventory_soon(&app);
    }
    let vector = embed_one(&app, query, FOR_QUERY, "app_search", false).await;
    let apps = search.apps.read().unwrap_or_else(PoisonError::into_inner);
    Json(json!({
        "hits": app_hits(&apps, query, vector.as_deref(), limit),
        "query": query,
        "embedded": vector.is_some(),
        "inventory_size": apps.len(),
    }))
    .into_response()
}

fn app_hits(apps: &[AppEntry], query: &str, vector: Option<&[f64]>, limit: i64) -> Vec<Value> {
    let hit = |score: f64, entry: &AppEntry| {
        let mut hit = entry.record.clone();
        hit["score"] = rounded(score).into();
        hit
    };
    if let Some(vector) = vector {
        let mut scored: Vec<_> = apps.iter().map(|a| (cosine(vector, &a.vec), a)).collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        return scored
            .iter()
            .take(cap(limit))
            .map(|(score, entry)| hit(*score, entry))
            .collect();
    }
    let query = query.to_lowercase();
    // A negative limit has always looked at the first app alone.
    let (look, most) = usize::try_from(limit).map_or((1, 1), |most| (apps.len(), most));
    let found = apps.iter().take(look).filter(|entry| {
        let text = format!(
            "{} {}",
            field(&entry.record, "name"),
            field(&entry.record, "description")
        );
        text.to_lowercase().contains(&query)
    });
    found.take(most).map(|entry| hit(1.0, entry)).collect()
}

/// `toolsearch_router`: GET /v1/tool-search and GET /v1/app-search.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/v1/tool-search", get(tool_search))
        .route("/v1/app-search", get(app_search))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{routing::embedgate::chat_turn, transport::mcp_gateway::put_test_tool};
    use tower::ServiceExt;

    /// The fingerprint names stored vectors, so it must be the one the Python computed.
    const FINGERPRINT: &str = "319f8a51b044a5b73ca8379357fac419049a5f9b94b0216242cec4c5fedcb391";

    fn verbs() -> Value {
        json!({
            "web_search": {"tier": "core", "sig": "web_search(q)", "desc": "search the web"},
            "read_file": {"tier": "common", "sig": "read_file(p)", "desc": "read a file"},
            "reboot": {"tier": "rare", "sig": null, "desc": "reboot the host"},
        })
    }

    #[test]
    fn texts_scores_and_limits() {
        for (case, a, b, expected) in [
            ("same", vec![1.0, 0.0], vec![1.0, 0.0], 1.0),
            ("same, not on an axis", vec![3.0, 4.0], vec![3.0, 4.0], 1.0),
            ("longer", vec![2.0, 0.0], vec![5.0, 0.0], 1.0),
            ("opposite", vec![1.0, 0.0], vec![-1.0, 0.0], -1.0),
            ("orthogonal", vec![1.0, 0.0], vec![0.0, 1.0], 0.0),
            ("empty", vec![], vec![1.0], 0.0),
            ("other size", vec![1.0, 2.0], vec![1.0], 0.0),
            ("zero", vec![0.0, 0.0], vec![1.0, 1.0], 0.0),
        ] {
            assert_eq!(cosine(&a, &b), expected, "{case}");
        }

        let searching = json!({"model_name": "search_the_web", "desc": "search the web",
                               "examples": ["find news", " ", "look it up"]});
        let mcp = |info: Value| mcp_embed_text(&info);
        for (case, got, expected) in [
            (
                "model name and examples",
                verb_embed_text("web_search", &searching),
                "search_the_web: search the web\nExample requests: find news | look it up",
            ),
            (
                "plain verb",
                verb_embed_text("reboot", &verbs()["reboot"]),
                "reboot: reboot the host",
            ),
            (
                "nulls",
                verb_embed_text("x", &json!({"desc": null, "examples": null})),
                "x: None",
            ),
            (
                "external tool",
                mcp(
                    json!({"namespace": "duckdb_", "tool": "query", "description": "run a SQL query"}),
                ),
                "duckdb_query: run a SQL query",
            ),
            (
                "namespace already in the name",
                mcp(json!({"namespace": "db_", "tool": "db_query", "description": null})),
                "db_query:",
            ),
            (
                "examples written as a text",
                mcp(json!({"tool": "t", "examples": "a é"})),
                "t:\nExample requests: a | é",
            ),
            (
                "examples written as an object",
                mcp(json!({"tool": "t", "examples": {"k": 1, "l": 2}})),
                "t:\nExample requests: k | l",
            ),
        ] {
            assert_eq!(got, expected, "{case}");
        }

        for (case, verb, same) in [
            ("rare verb", "reboot", true),
            ("embedded verb", "read_file", false),
        ] {
            let mut changed = verbs();
            changed[verb]["desc"] = "another".into();
            assert_eq!(fingerprint(&changed) == FINGERPRINT, same, "{case} changed");
        }

        for (stored, expected) in [
            (json!([0.5, 1]), Some(vec![0.5, 1.0])),
            (json!("[0.5,1]"), Some(vec![0.5, 1.0])),
            (json!([]), None),
            (json!([null]), None),
        ] {
            assert_eq!(vector(&stored), expected, "{stored}");
        }

        let ask = |query: &str| {
            let pairs = axum::http::Uri::try_from(format!("/?{query}")).unwrap();
            Ask(Query::try_from_uri(&pairs).unwrap().0)
        };
        let tool = json!({"namespace": "duckdb_", "description": "run a SQL query"});
        let tools = HashMap::from([("mcp.srv.query".to_owned(), Arc::new(tool))]);
        let scored = [
            ("read_file", 0.03125),
            ("mcp.srv.query", 1.0),
            ("web_search", 1.0),
        ];
        let file = json!({"name": "read_file", "score": 0.0312});
        for (query, with_scores, detail, expected) in [
            (
                "",
                true,
                "full",
                json!([
                    {"name": "web_search", "sig": "web_search(q)", "desc": "search the web",
                     "tier": "core", "namespace": "", "score": 1.0},
                    {"name": "mcp.srv.query", "sig": "", "desc": "run a SQL query",
                     "tier": "rare", "namespace": "duckdb_", "score": 1.0},
                    {"name": "read_file", "sig": "read_file(p)", "desc": "read a file",
                     "tier": "common", "namespace": "", "score": 0.0312},
                ]),
            ),
            (
                "namespace=duckdb_",
                true,
                "brief",
                json!([{"name": "mcp.srv.query", "desc": "run a SQL query", "tier": "rare", "score": 1.0}]),
            ),
            ("tier=+Common", true, "names", json!([file])),
            (
                "limit=-3",
                true,
                "names",
                json!([{"name": "web_search", "score": 1.0}]),
            ),
            // Without scores the query is looked for in the text; rare verbs only when asked for.
            (
                "query=FILE",
                false,
                "names",
                json!([{"name": "read_file", "score": 1.0}]),
            ),
            ("query=reboot", false, "names", json!([])),
            (
                "query=reboot&tier=rare",
                false,
                "names",
                json!([{"name": "reboot", "score": 1.0}]),
            ),
        ] {
            let scored = scored.map(|(name, score)| (score, name.to_owned()));
            let scored = if with_scores { scored.to_vec() } else { vec![] };
            let ask = ask(query);
            let hits = tool_hits(&ask, ask.limit().unwrap(), detail, scored, &verbs(), &tools);
            assert_eq!(json!(hits), expected, "tools for {query:?}");
        }

        let app = |name: &str, vec: [f64; 2]| AppEntry {
            key: name.into(),
            vec: vec.into(),
            record: json!({"score": 9, "name": name, "description": "Surf"}),
        };
        let apps = [app("Editor", [0.0, 1.0]), app("Browser", [3.0, 4.0])];
        for (query, vector, limit, expected) in [
            ("x", Some([1.0, 0.0]), 1, vec![("Browser", 0.6)]),
            ("surf", None, 5, vec![("Editor", 1.0), ("Browser", 1.0)]),
            ("surf", None, 1, vec![("Editor", 1.0)]),
            ("nothing", None, 5, vec![]),
            ("surf", None, -5, vec![("Editor", 1.0)]),
            ("browser", None, -5, vec![]),
        ] {
            let hits = app_hits(&apps, query, vector.as_ref().map(|v| &v[..]), limit);
            let expected: Vec<Value> = expected
                .iter()
                .map(|(name, score)| json!({"score": score, "name": name, "description": "Surf"}))
                .collect();
            assert_eq!(hits, expected, "apps for {query:?}, limit {limit}");
        }

        // A limit is read as the request validator reads it.
        let (most, over) = ("9".repeat(4300), "9".repeat(4301));
        for (text, expected) in [
            (most.clone(), i64::MAX.to_string()),
            (format!("-{most}.0"), (-i64::MAX).to_string()),
            (format!(" 0_0{most} "), i64::MAX.to_string()),
            ("0".repeat(5000), "5".into()),
            (over.clone(), "int_parsing_size".into()),
            (format!("-{over}"), "int_parsing_size".into()),
            (format!("{over}x"), "int_parsing_size".into()),
            (format!("+{over}"), "int_parsing".into()),
            (format!(" {over}"), "int_parsing".into()),
            (format!("0{over}"), "int_parsing".into()),
            (format!("9_{most}"), "int_parsing".into()),
        ] {
            let read = match Ask(vec![("limit".into(), text.clone())]).limit() {
                Ok(limit) => limit.to_string(),
                Err(answer) => {
                    let body = axum::body::to_bytes(answer.into_body(), 99_999);
                    let body = futures_util::FutureExt::now_or_never(body);
                    let body: Value = serde_json::from_slice(&body.unwrap().unwrap()).unwrap();
                    py::str(&body["detail"][0]["type"])
                }
            };
            let start: String = text.chars().take(4).collect();
            assert_eq!(read, expected, "{start}..., {} characters", text.len());
        }
    }

    type Seen = Arc<Mutex<Vec<String>>>;

    /// An embedding lane that knows these texts and fails for any other; it keeps what it was asked.
    async fn lane(known: &'static [(&'static str, [f64; 2])]) -> (String, Seen) {
        let seen = Seen::default();
        let asked = seen.clone();
        let answer = move |Json(body): Json<Value>| async move {
            let text = py::str(&body["input"]);
            let found = known.iter().find(|(have, _)| *have == text);
            asked.lock().unwrap().push(text);
            match found {
                Some((_, vector)) => Json(json!({"data": [{"embedding": vector}]})).into_response(),
                None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let routes = axum::Router::new().fallback(axum::routing::post(answer));
        tokio::spawn(async move { axum::serve(listener, routes).await });
        (url, seen)
    }

    async fn get(app: &Arc<App>, uri: &str) -> (u16, Value) {
        let (status, body) = get_text(app, uri).await;
        (status, serde_json::from_str(&body).unwrap())
    }

    async fn get_text(app: &Arc<App>, uri: &str) -> (u16, String) {
        let request = axum::http::Request::get(uri)
            .body(axum::body::Body::empty())
            .unwrap();
        let answer = router()
            .with_state(app.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), 99_999)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn searches_and_their_stored_vectors() {
        const KNOWN: &[(&str, [f64; 2])] = &[
            ("search_query: web_search: search the web", [0.25, 0.5]),
            ("search_query: read_file: read a file", [0.0, 1.0]),
            ("search_document: duckdb_q0: tool 0", [0.5, 1.0]),
            ("search_document: duckdb_q1: tool 1", [1.0, 0.0]),
            ("search_document: duckdb_q2: tool 2", [2.0, 0.0]),
            ("search_document: New: just installed", [0.0, 1.0]),
            ("search_query: find on the web", [0.5, 1.0]),
            ("search_query: surf", [1.0, 0.0]),
        ];
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| folder.path().join(name).display().to_string();
        let files = [
            ("MIOS_VERB_EMBED_PERSIST", file("verbs.json")),
            ("MIOS_MCP_EMBED_PERSIST", file("mcp.json")),
            ("MIOS_APP_EMBED_PERSIST", file("apps.json")),
            ("MIOS_APP_INV_CACHE", file("apps.ndjson")),
        ];
        let settings = toml::to_string(&json!({"verbs": {
            "web_search": {"section": "S", "tier": "core", "sig": "web_search(q)", "desc": "search the web"},
            "read_file": {"section": "S", "tier": "common", "sig": "read_file(p)", "desc": "read a file"},
            "reboot": {"section": "S", "tier": "rare", "desc": "reboot the host"}}}))
        .unwrap();
        // What a start of the server on that lane and those files looks like.
        let start = |url: &str| {
            let mut env = vec![("MIOS_VERB_EMBED_URL", url)];
            env.extend(files.iter().map(|(name, path)| (*name, path.as_str())));
            let app = App::for_test(&settings, &env);
            for n in 0..3 {
                let info = json!({"namespace": "duckdb_", "tool": format!("q{n}"),
                    "description": format!("tool {n}")});
                put_test_tool(&app, &format!("mcp.srv.q{n}"), info);
            }
            app
        };
        let taken = |seen: &Seen| std::mem::take(&mut *seen.lock().unwrap());

        // A failing lane is asked once, then left alone.
        let (url, seen) = lane(&[]).await;
        let app = start(&url);
        for pass in ["first pass", "second pass"] {
            mcp_embed_new_tools(&app).await;
            assert_eq!(
                *seen.lock().unwrap(),
                ["search_document: duckdb_q0: tool 0"],
                "{pass}"
            );
            assert_eq!(tool_embedding(&app, "mcp.srv.q0"), None, "{pass}");
        }
        let (_, body) = get(&app, "/v1/tool-search?query=file&detail_level=names").await;
        let hits = json!([{"name": "read_file", "score": 1.0}]);
        assert_eq!(
            (&body["embedded"], &body["hits"]),
            (&json!(false), &hits),
            "no vectors"
        );
        assert_eq!(
            std::fs::read_dir(folder.path()).unwrap().count(),
            0,
            "nothing to keep"
        );

        let (url, seen) = lane(KNOWN).await;
        for (case, asked) in [("first start", &KNOWN[..5]), ("restart", &[])] {
            let app = start(&url);
            assert_eq!(verb_embed_fingerprint(&app), FINGERPRINT, "{case}");
            ensure_verb_embeddings(&app).await;
            mcp_embed_new_tools(&app).await;
            let asked: Vec<_> = asked.iter().map(|(text, _)| *text).collect();
            assert_eq!(taken(&seen), asked, "{case}");
            for (name, expected) in [
                ("web_search", Some(vec![0.25, 0.5])),
                ("mcp.srv.q2", Some(vec![2.0, 0.0])),
                ("reboot", None),
                ("missing", None),
            ] {
                assert_eq!(tool_embedding(&app, name), expected, "{case}: {name}");
            }
        }
        let kept = format!(
            r#"{{"__fingerprint__": "{FINGERPRINT}", "web_search": [0.25, 0.5], "read_file": [0.0, 1.0]}}"#
        );
        assert_eq!(std::fs::read_to_string(file("verbs.json")).unwrap(), kept);
        assert_eq!(
            std::fs::read_dir(folder.path()).unwrap().count(),
            2,
            "no temporary file stays"
        );

        let app = start(&url);
        mcp_embed_new_tools(&app).await;
        for (query, names) in [
            ("limit=1", json!([["web_search", 1.0]])),
            ("tier=common", json!([["read_file", 0.8944]])),
            (
                "limit=3",
                json!([
                    ["web_search", 1.0],
                    ["mcp.srv.q0", 1.0],
                    ["read_file", 0.8944]
                ]),
            ),
            (
                "namespace=duckdb_",
                json!([
                    ["mcp.srv.q0", 1.0],
                    ["mcp.srv.q2", 0.4472],
                    ["mcp.srv.q1", 0.4472]
                ]),
            ),
        ] {
            let uri = format!("/v1/tool-search?query=find+on+the+web&{query}&detail_level=+Names");
            let (status, body) = get(&app, &uri).await;
            let hits = body["hits"].as_array().unwrap();
            let hits: Vec<_> = hits
                .iter()
                .map(|hit| json!([hit["name"], hit["score"]]))
                .collect();
            assert_eq!((status, &body["embedded"]), (200, &json!(true)), "{query}");
            assert_eq!(json!(hits), names, "{query}");
            assert_eq!(taken(&seen), ["search_query: find on the web"], "{query}");
        }

        // What the routes refuse, and how.
        for uri in [
            "/v1/tool-search",
            "/v1/tool-search?query=%1c",
            "/v1/app-search?query=+&limit=5.0",
            "/v1/app-search?limit=x&limit=%207",
        ] {
            let refused = r#"{"hits":[],"error":"empty query"}"#.to_owned();
            assert_eq!(get_text(&app, uri).await, (200, refused), "{uri}");
        }
        for limit in ["5.5", "", "1__0", "1e2", "--1"] {
            let (status, body) = get(&app, &format!("/v1/tool-search?query=a&limit={limit}")).await;
            assert_eq!((status, &body["detail"][0]["input"]), (422, &json!(limit)));
        }

        // A search never waits for the inventory, whose refresh lets a live chat go first.
        let record = |name: &str, about: &str| json!({"category": "c", "name": name, "launch": "l", "description": about});
        let records = [
            record("Editor", "edit text"),
            record("Browser", "surf"),
            record("New", "just installed"),
        ];
        let listed = records.each_ref().map(Value::to_string).join("\n");
        std::fs::write(file("apps.ndjson"), listed).unwrap();
        let known = json!({
            "c::Editor::l": {"vec": [0.0, 1.0], "record": records[0]},
            "c::Browser::l": {"vec": [1.0, 0.0], "record": records[1]},
            "bad": {}});
        std::fs::write(file("apps.json"), known.to_string()).unwrap();
        let search = app.part::<ToolSearch>();
        let held = || search.apps.read().unwrap().len();
        for (key, entry) in known
            .as_object()
            .unwrap()
            .iter()
            .filter(|(key, _)| *key != "bad")
        {
            let (key, vec) = (key.clone(), vector(&entry["vec"]).unwrap());
            let record = entry["record"].clone();
            search
                .apps
                .write()
                .unwrap()
                .push(AppEntry { key, vec, record });
        }
        let chat = chat_turn(&app);
        let mut refreshes = Vec::new();
        for pass in ["first search", "refresh still running"] {
            let answer = get(&app, "/v1/app-search?query=surf&limit=1");
            let answer = tokio::time::timeout(Duration::from_secs(2), answer).await;
            let (_, body) = answer.unwrap_or_else(|_| panic!("{pass}: it waited"));
            let mut browser = records[1].clone();
            browser["score"] = json!(1.0);
            let expected =
                json!({"hits": [browser], "query": "surf", "embedded": true, "inventory_size": 2});
            assert_eq!(body, expected, "{pass}");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(taken(&seen), ["search_query: surf"], "{pass}");
            let task = search.apps_task.lock().unwrap();
            refreshes.push(task.as_ref().unwrap().id());
        }
        assert_eq!(refreshes[0], refreshes[1], "one refresh for both");
        drop(chat);
        for _ in 0..500 {
            if held() == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(held(), 3, "the refresh goes on after the chat");
        assert_eq!(taken(&seen), ["search_document: New: just installed"]);

        // A failed listing keeps the old file and apps.
        let inventory = folder.path().join("sub/apps.ndjson");
        assert!(list_apps("/nonexistent/lister", &inventory).await.is_err());
        assert!(!inventory.exists());
        list_apps("/bin/echo", &inventory).await.unwrap();
        assert_eq!(std::fs::read_to_string(&inventory).unwrap(), "--json\n");
        std::fs::write(file("apps.json"), known.to_string()).unwrap();
        let gone = file("none/apps.ndjson");
        let kept = file("apps.json");
        let env = [
            ("MIOS_APP_EMBED_PERSIST", kept.as_str()),
            ("MIOS_APP_INV_CACHE", gone.as_str()),
        ];
        let app = App::for_test("", &env);
        refresh_from(&app, true, "/nonexistent/lister").await;
        assert_eq!(
            app.part::<ToolSearch>().apps.read().unwrap().len(),
            2,
            "apps kept"
        );

        // Files are written as Python writes them; a broken one counts as empty.
        let path = file("v.json");
        let data = json!({"__fingerprint__": "f", "web_search": [0.25, 0.5], "é": [0.0, 1.0]});
        save(path.clone(), data.as_object().unwrap().clone()).await;
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"__fingerprint__": "f", "web_search": [0.25, 0.5], "\u00e9": [0.0, 1.0]}"#
        );
        assert_eq!(Value::Object(load(path.clone()).await), data);
        std::fs::write(&path, "[1]").unwrap();
        assert!(load(path).await.is_empty());
    }
}
