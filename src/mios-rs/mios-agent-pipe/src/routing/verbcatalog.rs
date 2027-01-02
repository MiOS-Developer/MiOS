// AI-hint: Loads the verb and recipe catalogs from mios.toml and the config database, and turns their rows into planner text and OpenAI tools.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/verbcatalog.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs
use crate::{
    app::{App, Part},
    context::grounding,
    kernel::config,
    memory::pg,
    py,
    server::settings::Settings,
};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
};

type Row = Map<String, Value>;

/// Seconds to wait for a connection to the config database.
const CONNECT_TIMEOUT_S: f64 = 2.0;

/// The verb catalog the server started with, and what is derived from it.
pub struct VerbCatalog {
    /// `_VERB_CATALOG`: verb name to its row.
    pub verbs: Value,
    /// `_MODEL_NAME_TO_VERB`: model-facing name or hidden alias to verb name.
    pub model_name_to_verb: Value,
    /// `_VERB_ARG_SYNONYMS`: verb to argument to its list of aliases.
    pub verb_arg_synonyms: Value,
    /// `_VERB_CATALOG_RENDERED`: the planner's text for all verbs.
    pub rendered: String,
    problems: Vec<String>,
}

impl VerbCatalog {
    /// Err when the catalog did not load in fail mode, or names collide in strict mode. Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(self.problems.join("\n"))
    }
}

impl Part for VerbCatalog {
    fn build(app: &App) -> Self {
        let mut problems = Vec::new();
        let verbs = load_verb_catalog(app).unwrap_or_else(|problem| {
            problems.push(problem);
            json!({})
        });
        let (names, collisions) = model_name_map(&verbs);
        if !collisions.is_empty() {
            let problem = format!(
                "verb model_name alias collisions ({}): {}",
                collisions.len(),
                collisions.join("; ")
            );
            crate::error!("ALIAS-COLLISION: {problem}");
            let strict = config::env_str(app, "MIOS_STRICT_VERB_ALIASES", "");
            if matches!(strict.trim().to_lowercase().as_str(), "1" | "true" | "yes") {
                problems.push(problem);
            }
        }
        VerbCatalog {
            verb_arg_synonyms: arg_synonyms(&verbs),
            rendered: render_verb_catalog(&verbs),
            model_name_to_verb: Value::Object(names),
            verbs,
            problems,
        }
    }
}

/// The recipe catalog the server started with.
pub struct RecipeCatalog {
    /// `_RECIPE_CATALOG`: recipe name to its row.
    pub recipes: Value,
    /// `_RECIPE_CATALOG_RENDERED`: the planner's text for all recipes.
    pub rendered: String,
    problems: Vec<String>,
}

impl RecipeCatalog {
    /// Err when the catalog did not load in fail mode. Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(self.problems.join("\n"))
    }
}

impl Part for RecipeCatalog {
    fn build(app: &App) -> Self {
        let mut problems = Vec::new();
        let recipes = load_recipe_catalog(app).unwrap_or_else(|problem| {
            problems.push(problem);
            json!({})
        });
        RecipeCatalog {
            rendered: render_recipe_catalog(&recipes),
            recipes,
            problems,
        }
    }
}

/// What the catalog's reads of the config database left behind.
#[derive(Default)]
struct CatalogDb {
    /// `_DB_UNREACHABLE`: set by the first failure and never cleared, so later loads do not wait for it again.
    unreachable: AtomicBool,
    divergent: Mutex<BTreeSet<String>>,
}

impl Part for CatalogDb {
    fn build(_: &App) -> Self {
        CatalogDb::default()
    }
}

/// How many verbs differ between mios.toml and the config database, as far as compared:
/// this module's share of `mios_db_config.get_divergences()`.
pub fn catalog_divergences(app: &App) -> usize {
    let db = app.part::<CatalogDb>();
    let divergent = db.divergent.lock().unwrap_or_else(PoisonError::into_inner);
    divergent.len()
}

fn or_null<'a>(row: &'a Row, key: &str) -> &'a Value {
    row.get(key).unwrap_or(&Value::Null)
}

/// `list(value or [])`
fn items(value: &Value) -> Result<Vec<Value>, String> {
    match value {
        value if !py::truthy(value) => Ok(Vec::new()),
        Value::Array(rows) => Ok(rows.clone()),
        Value::Object(rows) => Ok(rows.keys().cloned().map(Value::from).collect()),
        Value::String(text) => Ok(text.chars().map(|c| Value::from(c.to_string())).collect()),
        other => Err(format!("{} is not a list", py::repr(other))),
    }
}

/// The distinct non-blank texts of a list, sorted; null when there are none.
fn texts(value: &Value) -> Result<Value, String> {
    let texts: BTreeSet<String> = items(value)?
        .iter()
        .map(|item| py::strip(&py::str(item)).to_owned())
        .filter(|text| !text.is_empty())
        .collect();
    Ok(if texts.is_empty() {
        Value::Null
    } else {
        texts.into_iter().map(Value::from).collect()
    })
}

fn switch(value: &Value) -> bool {
    match value {
        Value::String(text) => {
            matches!(text.to_lowercase().as_str(), "true" | "1" | "yes" | "on")
        }
        other => py::truthy(other),
    }
}

fn count(row: &Row, key: &str) -> Result<Value, String> {
    let value = or_null(row, key);
    if !py::truthy(value) {
        return Ok(Value::from(0));
    }
    py::int(value)
        .map(Value::from)
        .ok_or_else(|| format!("{key}: {} is not a number", py::repr(value)))
}

/// `_normalize_verb_catalog_entry`: absent and empty texts, lists and params all become null, and lists are sorted, so
/// that a row compares equal wherever it came from.
fn normalized(mut row: Row) -> Result<Value, String> {
    for key in [
        "sig",
        "desc",
        "cmd",
        "section",
        "model_name",
        "conflict_group",
    ] {
        let value = or_null(&row, key);
        let text = if value.is_null() || value == "" {
            Value::Null
        } else {
            Value::from(py::strip(&py::str(value)))
        };
        row.insert(key.into(), text);
    }
    let examples = texts(or_null(&row, "examples"))?;
    row.insert("examples".into(), examples);
    let mut aliases = items(or_null(&row, "hidden_aliases"))?;
    aliases.extend(items(&row.shift_remove("aliases").unwrap_or_default())?);
    row.insert("hidden_aliases".into(), texts(&Value::Array(aliases))?);
    let hidden = switch(or_null(&row, "hidden"));
    row.insert("hidden".into(), hidden.into());
    if let Some(sensitive) = row.get_mut("sensitive") {
        *sensitive = switch(sensitive).into();
    }
    for key in ["parallel_limit", "max_result_chars"] {
        let number = count(&row, key)?;
        row.insert(key.into(), number);
    }
    let params = match row.get("params") {
        Some(Value::Object(params)) if !params.is_empty() => {
            let mut sorted: Vec<_> = params.iter().collect();
            sorted.sort_by_key(|(name, _)| *name);
            sorted
                .into_iter()
                .map(|(name, spec)| Ok((name.clone(), normalized_param(spec)?)))
                .collect::<Result<Row, String>>()?
                .into()
        }
        _ => Value::Null,
    };
    row.insert("params".into(), params);
    Ok(Value::Object(row))
}

fn normalized_param(spec: &Value) -> Result<Value, String> {
    let mut spec = spec.clone();
    let Value::Object(param) = &mut spec else {
        return Ok(spec);
    };
    if let Some(required) = param.get_mut("required") {
        *required = switch(required).into();
    }
    for key in ["type", "desc"] {
        if let Some(text) = param.get_mut(key).filter(|text| !text.is_null()) {
            *text = py::strip(&py::str(text)).into();
        }
    }
    for key in ["aliases", "enum"] {
        if let Some(list) = param.get_mut(key) {
            *list = texts(list)?;
        }
    }
    let kind = py::str_or_empty(or_null(param, "type")).to_lowercase();
    if let Some(default) = param.get_mut("default") {
        *default = match (kind.as_str(), &*default) {
            ("boolean", value) => switch(value).into(),
            ("integer" | "number", value) => py::integer(value)
                .or_else(|| py::float(value).map(Value::from))
                .unwrap_or_else(|| value.clone()),
            (_, Value::String(text)) if text.eq_ignore_ascii_case("true") => true.into(),
            (_, Value::String(text)) if text.eq_ignore_ascii_case("false") => false.into(),
            (_, value) => value.clone(),
        };
    }
    Ok(spec)
}

fn fail_mode(app: &App) -> bool {
    app.part::<Settings>().catalog_fail_mode == "fail"
}

/// The language whose translations the database rows use.
fn language(app: &App) -> String {
    let locale = config::env_set(app, "MIOS_LOCALE_LANGUAGE")
        .unwrap_or_else(|| config::env_str(app, "LANG", "en"));
    let end = locale.find(['_', '.']).unwrap_or(locale.len());
    locale[..end].to_lowercase()
}

/// The protection marks of a verb, which only mios.toml holds: the verb table has no column for them.
const POLICY_FIELDS: [&str; 2] = ["sensitive", "sandbox_profile"];

/// Copies the marks from mios.toml onto a catalog of the database, by verb name.
fn with_policy(mut catalog: Row, toml: &Row) -> Row {
    for (name, verb) in &mut catalog {
        for field in POLICY_FIELDS {
            if let Some(mark) = toml.get(name).and_then(|own| own.get(field)) {
                verb[field] = mark.clone();
            }
        }
    }
    catalog
}

/// One verb of mios.toml, or None for a `[verbs.*]` table that is not an agent verb (it has no section).
fn toml_row(defaults: &Row, verb: &Row) -> Result<Option<Value>, String> {
    let mut merged = defaults.clone();
    merged.extend(verb.clone());
    if !merged.contains_key("section") {
        return Ok(None);
    }
    let text = |key: &str, default: &str| merged.get(key).map_or(default.into(), py::str);
    let or_blank = |key: &str| py::str_or_empty(or_null(&merged, key));
    let row = json!({
        "section": text("section", ""),
        "sig": text("sig", ""),
        "desc": text("desc", ""),
        "tier": text("tier", "common"),
        "permission": text("permission", "read"),
        "params": or_null(&merged, "params"),
        "cmd": or_blank("cmd"),
        "max_result_chars": count(&merged, "max_result_chars")?,
        "model_name": or_blank("model_name"),
        "examples": or_null(&merged, "examples"),
        "hidden": py::truthy(or_null(&merged, "hidden")),
        "hidden_aliases": or_null(&merged, "hidden_aliases"),
        "parallel_limit": count(&merged, "parallel_limit")?,
        "conflict_group": or_blank("conflict_group"),
    });
    let Value::Object(mut row) = row else {
        return Ok(None);
    };
    for field in POLICY_FIELDS {
        if let Some(mark) = merged.get(field).filter(|mark| py::truthy(mark)) {
            row.insert(field.into(), mark.clone());
        }
    }
    normalized(row).map(Some)
}

/// The verbs of mios.toml up to the first one that cannot be read, and what was wrong with that one.
fn toml_catalog(app: &App) -> (Row, Result<(), String>) {
    let verbs = config::section(&config::merged(app), "verbs");
    let mut catalog = Row::new();
    let mut fill = || {
        let defaults = match &verbs["_defaults"] {
            Value::Object(defaults) => defaults.clone(),
            other if !py::truthy(other) => Row::new(),
            _ => return Err("[verbs._defaults] is not a table".to_owned()),
        };
        for (name, verb) in verbs.as_object().into_iter().flatten() {
            let Some(verb) = verb.as_object().filter(|_| name != "_defaults") else {
                continue;
            };
            if let Some(row) = toml_row(&defaults, verb).map_err(|e| format!("{name}: {e}"))? {
                catalog.insert(name.clone(), row);
            }
        }
        Ok(())
    };
    let read = fill();
    (catalog, read)
}

/// What the config database says about verbs.
struct Stored {
    /// Every row of `verb`, by name.
    rows: Vec<Row>,
    /// `[verbs._defaults]` as seeded; unreadable defaults still leave the rows usable.
    defaults: Result<Row, String>,
}

/// Reads the database on a thread and a runtime of its own, so that it works from any caller.
fn read_stored(dsn: String) -> Result<Stored, String> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(async {
            let client = pg::connect(&dsn, CONNECT_TIMEOUT_S).await?;
            // One json value per row, whatever columns this database has; the vector is large and not needed.
            let rows = "SELECT to_jsonb(v) - 'emb' AS row FROM verb v ORDER BY v.name";
            let rows = pg::query(&client, rows, &Value::Null).await?;
            let defaults = "SELECT value FROM config_kv \
                            WHERE scope = 'verbs' AND key = '_defaults' AND layer = 0";
            let defaults = pg::query(&client, defaults, &Value::Null).await;
            Ok(Stored {
                rows: rows
                    .iter()
                    .filter_map(|row| row["row"].as_object().cloned())
                    .collect(),
                defaults: defaults.and_then(|found| stored_defaults(found.first())),
            })
        })
    })
    .join()
    .unwrap_or_else(|_| Err("reading the verb table failed".into()))
}

fn stored_defaults(found: Option<&Value>) -> Result<Row, String> {
    let Some(found) = found else {
        return Ok(Row::new());
    };
    let value = match &found["value"] {
        Value::String(text) => serde_json::from_str(text).unwrap_or_else(|_| json!({})),
        value => value.clone(),
    };
    match value {
        Value::Object(defaults) => Ok(defaults),
        _ => Err("the stored verb defaults are not an object".into()),
    }
}

/// The description and params of a database row, in `language` where it is translated.
fn localized(row: &Row, language: &str) -> (Value, Value) {
    let mut desc = or_null(row, "desc_default").clone();
    let mut params = or_null(row, "params").clone();
    let translated = &or_null(row, "i18n")[language];
    if let Some(text) = translated.get("desc") {
        desc = text.clone();
    }
    for (name, param) in params.as_object_mut().into_iter().flatten() {
        if let (Some(text), Some(param)) = (translated["params"].get(name), param.as_object_mut()) {
            param.insert("desc".into(), text.clone());
        }
    }
    (desc, params)
}

/// The catalog the database holds on its own: active verbs with a section.
fn stored_catalog(rows: &[Row], defaults: &Row, language: &str) -> Result<Row, String> {
    let mut catalog = Row::new();
    for row in rows {
        if !py::truthy(or_null(row, "is_active")) || !py::truthy(or_null(row, "section")) {
            continue;
        }
        let or = |key: &str, default: &str| {
            Value::from(match py::str_or_empty(or_null(row, key)) {
                text if text.is_empty() => default.to_owned(),
                text => text,
            })
        };
        let (desc, params) = localized(row, language);
        let mut verb = defaults.clone();
        for (key, value) in [
            ("section", or("section", "")),
            ("sig", or("sig", "")),
            ("desc", py::str_or_empty(&desc).into()),
            ("tier", or("tier", "common")),
            ("permission", or("permission", "read")),
            ("params", params),
            ("cmd", or("cmd", "")),
            ("max_result_chars", count(row, "max_result_chars")?),
            ("model_name", or("model_name", "")),
            ("examples", or_null(row, "examples").clone()),
            ("hidden", py::truthy(or_null(row, "hidden")).into()),
            ("hidden_aliases", or_null(row, "aliases").clone()),
            ("parallel_limit", count(row, "parallel_limit")?),
            ("conflict_group", or("conflict_group", "")),
        ] {
            verb.insert(key.into(), value);
        }
        catalog.insert(py::str(or_null(row, "name")), normalized(verb)?);
    }
    Ok(catalog)
}

/// Lays the database rows over the catalog of mios.toml, for a database that has no usable catalog of its own.
fn overlay(catalog: &mut Row, rows: &[Row], language: &str) {
    for row in rows {
        let name = py::str(or_null(row, "name"));
        if !py::truthy(or_null(row, "is_active")) {
            catalog.shift_remove(&name);
            continue;
        }
        let (desc, params) = localized(row, language);
        let verb = catalog.entry(name).or_insert_with(|| {
            json!({
                "section": "Misc", "sig": null, "desc": null, "tier": null, "permission": null,
                "params": null, "cmd": null, "max_result_chars": 0, "model_name": "",
                "examples": [], "hidden": false, "hidden_aliases": [], "parallel_limit": 0,
                "conflict_group": "",
            })
        });
        verb["sig"] = or_null(row, "sig").clone();
        verb["desc"] = desc;
        verb["tier"] = or_null(row, "tier").clone();
        verb["permission"] = or_null(row, "permission").clone();
        verb["cmd"] = py::str_or_empty(or_null(row, "cmd")).into();
        verb["params"] = if py::truthy(&params) {
            params
        } else {
            json!({})
        };
    }
}

/// `_compare_catalogs`: the verbs that differ, as `verbs.<name>`.
fn differences(toml: &Row, stored: &Row) -> BTreeSet<String> {
    let names: BTreeSet<&String> = toml.keys().chain(stored.keys()).collect();
    names
        .into_iter()
        .filter(|name| {
            match (toml.get(*name), stored.get(*name)) {
                (Some(here), Some(there)) if here == there => return false,
                (Some(here), Some(there)) => crate::warning!(
                    "Verb '{name}' differences: TOML={}, DB={}",
                    py::repr(here),
                    py::repr(there)
                ),
                (None, _) => crate::warning!("Verb '{name}' exists in DB but not in TOML"),
                (_, None) => crate::warning!("Verb '{name}' exists in TOML but not in DB"),
            }
            true
        })
        .map(|name| format!("verbs.{name}"))
        .collect()
}

/// Compares the catalog of mios.toml with the database's and records what differs.
fn shadow_compare(db: &CatalogDb, dsn: Result<String, String>, toml: &Row, language: &str) {
    if db.unreachable.load(Ordering::Relaxed) {
        return;
    }
    let stored = dsn
        .and_then(read_stored)
        .and_then(|stored| stored_catalog(&stored.rows, &stored.defaults?, language));
    let Ok(stored) = stored else {
        db.unreachable.store(true, Ordering::Relaxed);
        return;
    };
    if stored.is_empty() {
        return;
    }
    let found = differences(toml, &with_policy(stored, toml));
    if !found.is_empty() {
        crate::warning!(
            "Verb catalog divergence detected between TOML/Overlay and DB on keys: {}",
            found.iter().cloned().collect::<Vec<_>>().join(", ")
        );
        let mut divergent = db.divergent.lock().unwrap_or_else(PoisonError::into_inner);
        divergent.extend(found);
    }
}

/// Reads the catalog again. It blocks on files and the database: use `spawn_blocking` in async code.
/// Err only in fail mode.
pub fn load_verb_catalog(app: &App) -> Result<Value, String> {
    let (mut catalog, read) = toml_catalog(app);
    if let Err(problem) = read {
        crate::warning!("verb catalog load failed: {problem}");
        if fail_mode(app) {
            return Err(format!("verb catalog load failed: {problem}"));
        }
    }
    let db = app.part::<CatalogDb>();
    let language = language(app);
    if !config::db_authoritative(app) {
        // A test's App must not reach a database that happens to run on this machine.
        if app.test_toml().is_none() && !db.unreachable.load(Ordering::Relaxed) {
            let (dsn, toml) = (pg::dsn(app), catalog.clone());
            std::thread::spawn(move || shadow_compare(&db, dsn, &toml, &language));
        }
        return Ok(Value::Object(catalog));
    }
    if db.unreachable.load(Ordering::Relaxed) {
        return Ok(Value::Object(catalog));
    }
    let Ok(stored) = pg::dsn(app).and_then(read_stored) else {
        db.unreachable.store(true, Ordering::Relaxed);
        return Ok(Value::Object(catalog));
    };
    let whole = stored
        .defaults
        .and_then(|defaults| stored_catalog(&stored.rows, &defaults, &language));
    match whole {
        Ok(whole) if !whole.is_empty() => return Ok(Value::Object(with_policy(whole, &catalog))),
        Ok(_) => {}
        Err(_) => db.unreachable.store(true, Ordering::Relaxed),
    }
    overlay(&mut catalog, &stored.rows, &language);
    Ok(Value::Object(catalog))
}

/// Reads the recipes again from the configuration. Err only in fail mode.
pub fn load_recipe_catalog(app: &App) -> Result<Value, String> {
    let mut recipes = Row::new();
    for (name, cfg) in config::section(&config::merged(app), "recipes")
        .as_object()
        .into_iter()
        .flatten()
    {
        let Some(cfg) = cfg.as_object() else {
            continue;
        };
        let args = match items(or_null(cfg, "args")) {
            Ok(args) => args,
            Err(problem) => {
                crate::warning!("recipe catalog load failed: {name}: {problem}");
                if fail_mode(app) {
                    return Err(format!("recipe catalog load failed: {name}: {problem}"));
                }
                break;
            }
        };
        let row = json!({
            "description": cfg.get("description").map_or(String::new(), py::str),
            "args": args,
            "permission": cfg.get("permission").map_or("read".into(), py::str),
        });
        recipes.insert(name.clone(), row);
    }
    Ok(Value::Object(recipes))
}

/// Verb to argument to the aliases of that argument, for those that have any.
fn arg_synonyms(catalog: &Value) -> Value {
    let mut synonyms = Row::new();
    for (verb, row) in catalog.as_object().into_iter().flatten() {
        let mut args = Row::new();
        for (arg, spec) in row["params"].as_object().into_iter().flatten() {
            let aliases = items(&spec["aliases"]).unwrap_or_default();
            if !aliases.is_empty() {
                args.insert(arg.clone(), aliases.iter().map(py::str).collect());
            }
        }
        if !args.is_empty() {
            synonyms.insert(verb.clone(), Value::Object(args));
        }
    }
    Value::Object(synonyms)
}

/// The planner's text for these verbs, rare ones included.
pub fn render_verb_catalog(cat: &Value) -> String {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for (name, row) in cat.as_object().into_iter().flatten() {
        let text = |key: &str, default: &str| row.get(key).map_or(default.into(), py::str);
        let call = format!("  {name}({})", text("sig", ""));
        let line = format!("{call:<48}-- {}", text("desc", ""));
        let section = text("section", "Misc");
        match sections.iter_mut().find(|(known, _)| *known == section) {
            Some((_, lines)) => lines.push(line),
            None => sections.push((section, vec![line])),
        }
    }
    let parts: Vec<String> = sections
        .into_iter()
        .map(|(section, lines)| format!("  -- {section} --\n{}\n", lines.join("\n")))
        .collect();
    parts.join("\n").trim_end().to_owned()
}

fn render_recipe_catalog(recipes: &Value) -> String {
    let Some(recipes) = recipes.as_object().filter(|recipes| !recipes.is_empty()) else {
        return String::new();
    };
    let mut lines =
        vec!["  -- OS recipes (run via os_recipe(name=..., params={...})) --".to_owned()];
    for (name, row) in recipes {
        let args = items(&row["args"]).unwrap_or_default();
        let args: Vec<String> = args.iter().map(py::str).collect();
        let call = format!("  {name}({})", args.join(","));
        let tag = match py::str(&row["permission"]) {
            read if read == "read" => String::new(),
            other => format!(" [{other}]"),
        };
        lines.push(format!(
            "{call:<34}-- {}{tag}",
            py::str(&row["description"])
        ));
    }
    lines.join("\n")
}

/// The answer to "what are you": empty when there is no capability text.
pub fn identity_answer(app: &Arc<App>) -> String {
    let capabilities = grounding::capability_grounding(app, &app.part::<VerbCatalog>().verbs);
    if capabilities.is_empty() {
        return String::new();
    }
    let intro = "I'm **MiOS-Agent**, the local AI assistant built into MiOS. I'm not \
                 just a chatbot: I run on a local model and can act on this system \
                 through a live tool surface, and I answer from real tool results, the \
                 web, and facts you've asked me to remember -- not guesswork.";
    let body = capabilities
        .split_once(":\n")
        .map_or("", |(_, body)| body.trim());
    if body.is_empty() {
        return intro.to_owned();
    }
    format!(
        "{intro}\n\nHere's my actual capability surface on this system, by area:\n\n{body}\n\n\
         Just ask in plain English and I'll pick the right tools to do it."
    )
}

/// Every other name a verb goes by, to the verb, and the names that could not be used. A verb's own key always wins,
/// then the first verb that claims a name; model names go before hidden aliases.
fn model_name_map(catalog: &Value) -> (Row, Vec<String>) {
    let mut verbs = Row::new();
    let mut collisions = Vec::new();
    let Some(catalog) = catalog.as_object() else {
        return (verbs, collisions);
    };
    let model_names = catalog
        .iter()
        .map(|(verb, row)| ("alias", verb, row["model_name"].clone()));
    let aliases = catalog.iter().flat_map(|(verb, row)| {
        let aliases = items(&row["hidden_aliases"]).unwrap_or_default();
        aliases
            .into_iter()
            .map(move |alias| ("hidden_alias", verb, alias))
    });
    for (kind, verb, name) in model_names.chain(aliases) {
        let name = py::strip(&py::str_or_empty(&name)).to_owned();
        if name.is_empty() || name == *verb {
            continue;
        }
        let (shown, owner) = (py::repr_str(&name), py::repr_str(verb));
        if catalog.contains_key(&name) {
            collisions.push(format!("{kind} {shown} (verb {owner}) == a real verb key"));
            continue;
        }
        match verbs.get(&name) {
            None => {
                verbs.insert(name, verb.clone().into());
            }
            Some(first) if first == verb => {}
            Some(first) => collisions.push(format!(
                "{kind} {shown} claimed by both {} and {owner}",
                py::repr(first)
            )),
        }
    }
    (verbs, collisions)
}

/// The verb behind a model-facing name; any other name comes back unchanged.
pub fn resolve_verb_key(app: &Arc<App>, name: &str) -> String {
    let catalog = app.part::<VerbCatalog>();
    if catalog.verbs.get(name).is_some() {
        return name.to_string();
    }
    let verb = catalog.model_name_to_verb.get(name).and_then(Value::as_str);
    verb.unwrap_or(name).to_string()
}

/// The parameters of a strict function: every property is required, an optional one may be null.
fn strict_parameters(props: Row) -> Value {
    let required: Vec<String> = props.keys().cloned().collect();
    json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": false,
    })
}

pub fn recipe_to_openai_tool(name: &str, cfg: &Value) -> Value {
    let mut props = Row::new();
    match &cfg["args"] {
        Value::Object(args) => {
            for (arg, about) in args {
                let kind = about.get("type").cloned().unwrap_or("string".into());
                let mut spec = json!({"type": [kind, "null"]});
                let desc = [&about["desc"], &about["description"]];
                if let Some(desc) = desc.into_iter().find(|desc| py::truthy(desc)) {
                    spec["description"] = desc.clone();
                }
                if let Some(choices) = about.get("enum") {
                    let mut choices = items(choices).unwrap_or_default();
                    choices.push(Value::Null);
                    spec["enum"] = choices.into();
                }
                props.insert(arg.clone(), spec);
            }
        }
        args => {
            for arg in args.as_array().into_iter().flatten() {
                if let Some(arg) = arg.as_str().filter(|arg| !arg.is_empty()) {
                    props.insert(arg.into(), json!({"type": ["string", "null"]}));
                }
            }
        }
    }
    props.entry("os").or_insert_with(
        || json!({"type": ["string", "null"], "description": "Target OS; defaults to host"}),
    );
    let safe_name = name.replace(|c: char| c != '_' && !c.is_ascii_alphanumeric(), "_");
    let description = match &cfg["description"] {
        text if py::truthy(text) => text.clone(),
        _ => format!("MiOS OS recipe {name}").into(),
    };
    json!({
        "type": "function",
        "function": {
            "name": format!("mios_recipe__{safe_name}"),
            "description": description,
            "strict": true,
            "parameters": strict_parameters(props),
        },
        "x-mios-recipe": name,
        "x-mios-permission": cfg.get("permission").cloned().unwrap_or("read".into()),
    })
}

pub fn verb_to_openai_tool(vname: &str, vcfg: &Value) -> Value {
    let get = |key: &str, default: &str| vcfg.get(key).cloned().unwrap_or(default.into());
    let mut props = Row::new();
    for (arg, about) in vcfg["params"].as_object().into_iter().flatten() {
        if !about.is_object() {
            continue;
        }
        let optional = about.get("default").is_some();
        let mut spec = Row::new();
        if py::truthy(&about["desc"]) {
            spec.insert("description".into(), about["desc"].clone());
        }
        let mut choices = items(&about["enum"]).unwrap_or_default();
        if !choices.is_empty() {
            if optional {
                choices.push(Value::Null);
            }
            spec.insert("enum".into(), choices.into());
        }
        let kind = about.get("type").cloned().unwrap_or("string".into());
        let kind = if optional {
            Value::Array(vec![kind, "null".into()])
        } else {
            kind
        };
        spec.insert("type".into(), kind);
        props.insert(arg.clone(), Value::Object(spec));
    }
    let model_name = py::str_or_empty(&vcfg["model_name"]);
    let model_name = py::strip(&model_name);
    let mut tool = json!({
        "type": "function",
        "function": {
            "name": if model_name.is_empty() { vname } else { model_name },
            "description": get("desc", ""),
            "strict": true,
            "parameters": strict_parameters(props),
        },
        "x-mios-verb": vname,
        "x-mios-permission": get("permission", "read"),
        "x-mios-section": get("section", ""),
    });
    if vcfg["tier"] == "destructive" || vcfg["destructive"] == true {
        tool["x-mios-destructive"] = true.into();
    }
    // A client may approve a read-only tool by itself, so only a declared read verb is marked as one.
    if vcfg["permission"] == "read" {
        tool["x-mios-read-only"] = true.into();
    }
    tool
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTINGS: &str = r#"
[verbs._defaults]
tier = "common"
permission = "read"
[verbs.open_app]
section = "Window / app launch"
sig = "name"
desc = "Open an application by name"
permission = "write"
model_name = "launch_application"
sandbox_profile = "workspace"
hidden_aliases = ["start_app", "open_application"]
[verbs.open_app.params.name]
type = "string"
desc = "application name"
aliases = ["query", "title", "app", "target", "program", "path", "file", "binary", "exe"]
[verbs.recall]
section = "Memory"
sig = "query"
desc = "Recall a stored fact"
sensitive = true
params.query = { type = "string", desc = "what to recall", default = "" }
params.limit = { type = "integer", default = 30, aliases = ["top_k", "n"] }
[verbs.odd]
section = " Misc "
sig = ""
examples = ["b", " a ", "b", ""]
cmd = 7
tier = "destructive"
hidden = true
parallel_limit = "2"
model_name = "open_app"
hidden_aliases = ["start_app", "odd", "odd2"]
params.y = { type = "boolean", default = "yes", required = "no" }
params.x = { desc = " d ", enum = ["b", "a", "a"], default = "TRUE" }
params.w = { type = "integer", default = 2.9, enum = [] }
[verbs.ui_button]
label = "Build"
[recipes."a-b.c"]
args = ["x", ""]
permission = "write"
[recipes.toast]
description = "Show a desktop toast"
args = ["message"]
"#;

    fn row(value: Value) -> Row {
        value.as_object().unwrap().clone()
    }

    // Every expected text is what the Python gives for the same settings.
    #[test]
    fn settings_become_rows_texts_and_tools() {
        let app = App::for_test(SETTINGS, &[]);
        let catalog = app.part::<VerbCatalog>();
        let recipes = app.part::<RecipeCatalog>();
        let verb = |name: &str| py::dumps(&catalog.verbs[name]);
        let verb_tool = |name: &str| py::dumps(&verb_to_openai_tool(name, &catalog.verbs[name]));
        let recipe_tool = |name: &str, row: &Value| py::dumps(&recipe_to_openai_tool(name, row));
        let rich = json!({"description": "Rich toast", "permission": "read", "args": {
            "message": {"type": "string", "description": "the message"},
            "duration": {"type": "integer", "description": "duration in seconds"}}});
        let choice =
            json!({"args": {"n": {"type": "integer", "description": "how long", "enum": [1]}}});
        // Database defaults and control characters are cleaned as Python cleans them.
        let cleaned = normalized(row(json!({
            "model_name": "\u{1c}name\u{1f}", "desc": "\u{1d} d \u{1e}", "examples": ["\u{1c}b", "\u{1f}"],
            "params": {
                "a": {"type": "integer", "default": 1e19},
                "b": {"type": "number", "default": "18446744073709551615"},
                "c": {"type": "number", "default": "1.5"},
                "d": {"type": "integer", "default": "many"}}})))
        .unwrap();
        let defaults = ["a", "b", "c", "d"].map(|name| &cleaned["params"][name]["default"]);
        for (case, got, expected) in [
            (
                "verb with a model name",
                verb("open_app"),
                r#"{"section": "Window / app launch", "sig": "name", "desc": "Open an application by name", "tier": "common", "permission": "write", "params": {"name": {"type": "string", "desc": "application name", "aliases": ["app", "binary", "exe", "file", "path", "program", "query", "target", "title"]}}, "cmd": null, "max_result_chars": 0, "model_name": "launch_application", "examples": null, "hidden": false, "hidden_aliases": ["open_application", "start_app"], "parallel_limit": 0, "conflict_group": null, "sandbox_profile": "workspace"}"#,
            ),
            (
                "sensitive verb",
                verb("recall"),
                r#"{"section": "Memory", "sig": "query", "desc": "Recall a stored fact", "tier": "common", "permission": "read", "params": {"limit": {"type": "integer", "default": 30, "aliases": ["n", "top_k"]}, "query": {"type": "string", "desc": "what to recall", "default": ""}}, "cmd": null, "max_result_chars": 0, "model_name": null, "examples": null, "hidden": false, "hidden_aliases": null, "parallel_limit": 0, "conflict_group": null, "sensitive": true}"#,
            ),
            (
                "untidy verb",
                verb("odd"),
                r#"{"section": "Misc", "sig": null, "desc": null, "tier": "destructive", "permission": "read", "params": {"w": {"type": "integer", "default": 2, "enum": null}, "x": {"desc": "d", "enum": ["a", "b"], "default": true}, "y": {"type": "boolean", "default": true, "required": false}}, "cmd": "7", "max_result_chars": 0, "model_name": "open_app", "examples": ["a", "b"], "hidden": true, "hidden_aliases": ["odd", "odd2", "start_app"], "parallel_limit": 2, "conflict_group": null}"#,
            ),
            ("table without a section", verb("ui_button"), "null"),
            (
                "control characters",
                py::dumps(&json!([cleaned["model_name"], cleaned["desc"], cleaned["examples"]])),
                r#"["name", "d", ["b"]]"#,
            ),
            (
                "large defaults",
                json!(defaults).to_string(),
                r#"[10000000000000000000,18446744073709551615,1.5,"many"]"#,
            ),
            (
                "argument synonyms",
                py::dumps(&catalog.verb_arg_synonyms),
                r#"{"open_app": {"name": ["app", "binary", "exe", "file", "path", "program", "query", "target", "title"]}, "recall": {"limit": ["n", "top_k"]}}"#,
            ),
            (
                "names",
                py::dumps(&catalog.model_name_to_verb),
                r#"{"launch_application": "open_app", "open_application": "open_app", "start_app": "open_app", "odd2": "odd"}"#,
            ),
            (
                "verb text",
                catalog.rendered.clone(),
                "  -- Window / app launch --\n  open_app(name)                                -- Open an application by name\n\n  \
                 -- Memory --\n  recall(query)                                 -- Recall a stored fact\n\n  \
                 -- Misc --\n  odd(None)                                     -- None",
            ),
            (
                "recipe text",
                recipes.rendered.clone(),
                "  -- OS recipes (run via os_recipe(name=..., params={...})) --\n  \
                 a-b.c(x,)                       --  [write]\n  \
                 toast(message)                  -- Show a desktop toast",
            ),
            (
                "tool under its model name",
                verb_tool("open_app"),
                r#"{"type": "function", "function": {"name": "launch_application", "description": "Open an application by name", "strict": true, "parameters": {"type": "object", "properties": {"name": {"description": "application name", "type": "string"}}, "required": ["name"], "additionalProperties": false}}, "x-mios-verb": "open_app", "x-mios-permission": "write", "x-mios-section": "Window / app launch"}"#,
            ),
            (
                "tool with optional parameters",
                verb_tool("recall"),
                r#"{"type": "function", "function": {"name": "recall", "description": "Recall a stored fact", "strict": true, "parameters": {"type": "object", "properties": {"limit": {"type": ["integer", "null"]}, "query": {"description": "what to recall", "type": ["string", "null"]}}, "required": ["limit", "query"], "additionalProperties": false}}, "x-mios-verb": "recall", "x-mios-permission": "read", "x-mios-section": "Memory", "x-mios-read-only": true}"#,
            ),
            (
                "destructive tool",
                verb_tool("odd"),
                r#"{"type": "function", "function": {"name": "open_app", "description": null, "strict": true, "parameters": {"type": "object", "properties": {"w": {"type": ["integer", "null"]}, "x": {"description": "d", "enum": ["a", "b", null], "type": ["string", "null"]}, "y": {"type": ["boolean", "null"]}}, "required": ["w", "x", "y"], "additionalProperties": false}}, "x-mios-verb": "odd", "x-mios-permission": "read", "x-mios-section": "Misc", "x-mios-destructive": true, "x-mios-read-only": true}"#,
            ),
            (
                "recipe tool",
                recipe_tool("a-b.c", &recipes.recipes["a-b.c"]),
                r#"{"type": "function", "function": {"name": "mios_recipe__a_b_c", "description": "MiOS OS recipe a-b.c", "strict": true, "parameters": {"type": "object", "properties": {"x": {"type": ["string", "null"]}, "os": {"type": ["string", "null"], "description": "Target OS; defaults to host"}}, "required": ["x", "os"], "additionalProperties": false}}, "x-mios-recipe": "a-b.c", "x-mios-permission": "write"}"#,
            ),
            (
                "described recipe tool",
                recipe_tool("toast", &recipes.recipes["toast"]),
                r#"{"type": "function", "function": {"name": "mios_recipe__toast", "description": "Show a desktop toast", "strict": true, "parameters": {"type": "object", "properties": {"message": {"type": ["string", "null"]}, "os": {"type": ["string", "null"], "description": "Target OS; defaults to host"}}, "required": ["message", "os"], "additionalProperties": false}}, "x-mios-recipe": "toast", "x-mios-permission": "read"}"#,
            ),
            (
                "recipe tool with detailed arguments",
                recipe_tool("toast_rich", &rich),
                r#"{"type": "function", "function": {"name": "mios_recipe__toast_rich", "description": "Rich toast", "strict": true, "parameters": {"type": "object", "properties": {"message": {"type": ["string", "null"], "description": "the message"}, "duration": {"type": ["integer", "null"], "description": "duration in seconds"}, "os": {"type": ["string", "null"], "description": "Target OS; defaults to host"}}, "required": ["message", "duration", "os"], "additionalProperties": false}}, "x-mios-recipe": "toast_rich", "x-mios-permission": "read"}"#,
            ),
            (
                "recipe tool with a choice",
                recipe_tool("toast", &choice),
                r#"{"type": "function", "function": {"name": "mios_recipe__toast", "description": "MiOS OS recipe toast", "strict": true, "parameters": {"type": "object", "properties": {"n": {"type": ["integer", "null"], "description": "how long", "enum": [1, null]}, "os": {"type": ["string", "null"], "description": "Target OS; defaults to host"}}, "required": ["n", "os"], "additionalProperties": false}}, "x-mios-recipe": "toast", "x-mios-permission": "read"}"#,
            ),
            (
                "identity",
                identity_answer(&app),
                "I'm **MiOS-Agent**, the local AI assistant built into MiOS. I'm not just a chatbot: I run on a local model and can act on this system through a live tool surface, and I answer from real tool results, the web, and facts you've asked me to remember -- not guesswork.\n\nHere's my actual capability surface on this system, by area:\n\n- Window / app launch: launch_application\n- Memory: recall\n- Misc: open_app\n\nJust ask in plain English and I'll pick the right tools to do it.",
            ),
            ("identity without verbs", identity_answer(&App::for_test("", &[])), ""),
        ] {
            assert_eq!(got, expected, "{case}");
        }
        for (name, verb) in [
            ("launch_application", "open_app"),
            ("start_app", "open_app"),
            ("open_app", "open_app"),
            ("odd", "odd"),
            ("nope", "nope"),
            ("", ""),
        ] {
            assert_eq!(resolve_verb_key(&app, name), verb, "resolving {name:?}");
        }

        let bad_row = "[verbs.a]\nsection = 'S'\n[verbs.b]\nsection = 'S'\nparallel_limit = 'x'\n\
                       [verbs.c]\nsection = 'S'\n[recipes.r]\nargs = 5";
        let collisions = "verb model_name alias collisions (2): alias 'open_app' (verb 'odd') == a real verb key; \
                          hidden_alias 'start_app' claimed by both 'open_app' and 'odd'";
        let bad_verb = "verb catalog load failed: b: parallel_limit: 'x' is not a number";
        let bad_recipe = "recipe catalog load failed: r: 5 is not a list";
        for (case, settings, env, rows, verbs, recipes) in [
            ("collisions", SETTINGS, ("", ""), 3, Ok(()), Ok(())),
            (
                "strict names",
                SETTINGS,
                ("MIOS_STRICT_VERB_ALIASES", "true"),
                3,
                Err(collisions),
                Ok(()),
            ),
            ("bad row", bad_row, ("", ""), 1, Ok(()), Ok(())),
            (
                "bad row, fail mode",
                bad_row,
                ("MIOS_CATALOG_FAIL_MODE", "Fail"),
                0,
                Err(bad_verb),
                Err(bad_recipe),
            ),
        ] {
            let app = App::for_test(settings, &[env]);
            let catalog = app.part::<VerbCatalog>();
            let owned = |found: Result<(), &str>| found.map_err(str::to_owned);
            assert_eq!(catalog.verbs.as_object().unwrap().len(), rows, "{case}");
            assert_eq!(catalog.check(), owned(verbs), "{case}");
            assert_eq!(
                app.part::<RecipeCatalog>().check(),
                owned(recipes),
                "{case}"
            );
        }
    }

    #[test]
    fn database_rows_and_protection_marks() {
        let rows: Vec<Row> = serde_json::from_value(json!([
            {"name": "new", "is_active": true, "section": "DB", "sig": "", "desc_default": "",
             "tier": "common", "permission": "read", "params": null, "examples": ["z", " a "]},
            {"name": "odd", "is_active": false, "section": "Misc", "sig": "x"},
            {"name": "open_app", "is_active": true, "section": null, "sig": "name",
             "desc_default": "Open", "tier": "common", "permission": "write",
             "params": {"name": {"type": "string"}},
             "i18n": {"fr": {"desc": "Ouvrir", "params": {"name": "nom"}}}},
        ]))
        .unwrap();
        let defaults = json!({"value": {"sensitive": "no", "aliases": ["d"]}});
        let defaults = stored_defaults(Some(&defaults)).unwrap();
        let stored = stored_catalog(&rows, &defaults, "fr").unwrap();
        let (settings, _) = toml_catalog(&App::for_test(SETTINGS, &[]));
        let mut laid_over = settings.clone();
        overlay(&mut laid_over, &rows, "fr");
        let open = &laid_over["open_app"];

        let (marked, read) = toml_catalog(&App::for_test(
            r#"
            [verbs]
            _defaults.section = "Test"
            guarded = {cmd = "x", cmd_args = "x {args*}", sensitive = "yes", sandbox_profile = "strict"}
            open = {cmd = "x", sensitive = false, sandbox_profile = ""}
            "#,
            &[],
        ));
        read.unwrap();
        let [guarded, plain] = ["guarded", "open"].map(|name| &marked[name]);
        let plain_rows = ["guarded", "open"].map(|name| {
            row(json!({"name": name, "is_active": true, "section": "Test", "cmd": "x"}))
        });
        let unmarked = stored_catalog(&plain_rows, &Row::new(), "en").unwrap();
        let own = row(json!({"recall": {"cmd": "x"}, "only_in_db": {}}));

        for (case, got, expected) in [
            (
                "a usable database catalog",
                json!(stored),
                json!({"new": {"sensitive": false, "section": "DB", "sig": null, "desc": null,
                    "tier": "common", "permission": "read", "params": null, "cmd": null,
                    "max_result_chars": 0, "model_name": null, "examples": ["a", "z"],
                    "hidden": false, "hidden_aliases": ["d"], "parallel_limit": 0,
                    "conflict_group": null}}),
            ),
            (
                "what differs",
                json!(differences(&settings, &stored)),
                json!(["verbs.new", "verbs.odd", "verbs.open_app", "verbs.recall"]),
            ),
            (
                "rows laid over the settings",
                json!([
                    laid_over.contains_key("odd"),
                    open["desc"],
                    open["params"]["name"]["desc"],
                    open["model_name"],
                    laid_over["new"]["section"]
                ]),
                json!([false, "Ouvrir", "nom", "launch_application", "Misc"]),
            ),
            (
                "defaults that are not an object",
                json!(stored_defaults(Some(&json!({"value": 3}))).is_err()),
                json!(true),
            ),
            (
                "marks of the settings",
                json!([
                    guarded["sensitive"],
                    guarded["sandbox_profile"],
                    guarded.get("cmd_args"),
                    plain.get("sensitive"),
                    plain.get("sandbox_profile")
                ]),
                json!([true, "strict", null, null, null]),
            ),
            (
                "rows without marks differ",
                json!(differences(&marked, &unmarked)),
                json!(["verbs.guarded"]),
            ),
            (
                "rows with the marks do not",
                json!(differences(&marked, &with_policy(unmarked, &marked))),
                json!([]),
            ),
            (
                "marks go by name",
                json!(with_policy(own, &settings)),
                json!({"recall": {"cmd": "x", "sensitive": true}, "only_in_db": {}}),
            ),
        ] {
            assert_eq!(got, expected, "{case}");
        }

        // Every mark in the shipped file reaches the catalog.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        let mut table: toml::Table = text.parse().unwrap();
        table.retain(|name, _| name == "verbs");
        let (shipped, read) = toml_catalog(&App::for_test(&table.to_string(), &[]));
        read.unwrap();
        let declared = row(py::from_toml(&table["verbs"]));
        for mark in POLICY_FIELDS {
            let marked = |rows: &Row| -> Row {
                let marked = rows.iter().filter(|(_, row)| py::truthy(&row[mark]));
                marked
                    .map(|(name, row)| (name.clone(), row[mark].clone()))
                    .collect()
            };
            let wanted = marked(&declared);
            assert!(wanted.len() > 5, "{mark}");
            assert_eq!(marked(&shipped), wanted, "{mark}");
        }

        // A database that failed once is not asked again.
        let app = App::for_test("", &[]);
        let db = app.part::<CatalogDb>();
        shadow_compare(&db, Err("no login".into()), &Row::new(), "en");
        assert!(db.unreachable.load(Ordering::Relaxed));
        assert_eq!(catalog_divergences(&app), 0);
    }
    /// Apart from the others because it needs a real PostgreSQL.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_seeded_database_agrees_until_one_of_its_rows_changes() {
        use mios_runtime::port::seed_db_config::{self, Param};
        use tokio_postgres::types::ToSql;

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let file = root.join("usr/share/mios/mios.toml");
        let shipped = seed_db_config::load(file.to_str().unwrap()).unwrap();
        let mut statements = Vec::new();
        let mut keep = |sql: &str, values: &[Param]| {
            let values = values.iter().map(|value| -> Box<dyn ToSql + Sync + Send> {
                match value {
                    Param::Text(text) => Box::new(text.clone()),
                    Param::Json(value) => Box::new(value.clone()),
                    Param::Flag(on) => Box::new(*on),
                    Param::Whole(number) => Box::new(*number),
                }
            });
            statements.push((sql.to_owned(), values.collect::<Vec<_>>()));
            Ok(())
        };
        seed_db_config::fill(&mut keep, &shipped, &[], &root, &mut |_, _| {}).unwrap();
        let database = pg::testing::Database::with_schema("verb_catalog").await;
        for (sql, values) in statements {
            let values: Vec<_> = values
                .iter()
                .map(|value| &**value as &(dyn ToSql + Sync))
                .collect();
            database.client.execute(&sql, &values).await.expect(&sql);
        }

        let mut verbs = toml::Table::new();
        verbs.insert("verbs".into(), shipped["verbs"].clone());
        let verbs = verbs.to_string();
        let app = |decides: &str| database.app(&verbs, &[("MIOS_DB_AUTHORITATIVE", decides)]);
        for (limit, differs, decided) in [(None, 0, 0), (Some(99), 1, 99)] {
            if let Some(limit) = limit {
                let sql =
                    format!("UPDATE verb SET parallel_limit = {limit} WHERE name = 'list_windows'");
                assert_eq!(database.client.execute(&sql, &[]).await.unwrap(), 1);
            }
            let files = app("False");
            let read = load_verb_catalog(&files).unwrap();
            assert!(read.as_object().unwrap().len() > 100, "{limit:?}");
            assert_eq!(
                read["list_windows"]["parallel_limit"], 0,
                "the files decide: {limit:?}"
            );
            let db = files.part::<CatalogDb>();
            shadow_compare(&db, pg::dsn(&files), read.as_object().unwrap(), "en");
            assert!(!db.unreachable.load(Ordering::Relaxed), "{limit:?}");
            assert_eq!(
                catalog_divergences(&files),
                differs,
                "{limit:?}: {:?}",
                db.divergent
            );
            let stored = load_verb_catalog(&app("True")).unwrap();
            assert_eq!(
                stored["list_windows"]["parallel_limit"], decided,
                "the database decides: {limit:?}"
            );
        }
    }
}
