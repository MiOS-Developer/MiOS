// AI-hint: Builds the chat-format fine-tuning JSONL for a MiOS role model by having a local teacher model write and label requests against the live verb catalog.
// AI-related: usr/libexec/mios/mios-finetune-dataset, usr/lib/mios/mios_agent_helpers.py, usr/share/mios/mios.toml [finetune]
use crate::support::{self, Json, Outcome};
use std::{collections::HashMap, collections::HashSet, ffi::OsString, path::Path, time::Duration};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-finetune-dataset", main)];

const USAGE: &str = "usage: mios-finetune-dataset [-h] [--role {refiner,micro}] [--limit LIMIT] [--out OUT] [--dry-run]";
const HELP: &str = "
options:
  -h, --help            show this help message and exit
  --role {refiner,micro}
                        Target role dataset to generate (default: refiner)
  --limit LIMIT         smoke mode: only this many catalog verbs + 1 intent
                        class
  --out OUT             override dataset_path
  --dry-run             Validate configuration and catalog reachability without
                        generating dataset";
const PIPE_URL: &str = "http://127.0.0.1:8700";
const PIPE_TIMEOUT: Duration = Duration::from_secs(10);
const TEACHER_TIMEOUT: Duration = Duration::from_secs(120);

const GEN_SYS: &str = r#"You generate TRAINING DATA: realistic first-person user requests someone would
actually type to a local AI operating system. Vary phrasing, length, and
formality. No numbering, no commentary. Output ONLY a JSON OBJECT of the exact
form {"requests": ["...", "..."]} -- the value is a flat array of the request
strings. (A JSON object is required by the response grammar; an array literal
would be rejected, which is why the array is wrapped in the `requests` key.)"#;

const LABEL_SYS: &str = r#"You are MiOS-Agent's refine pass. Read the user's message and output ONE
compact JSON object (no prose) with these fields:
  "intent": one of chat | dispatch | agent | multi_task
  "refined_text": the request rewritten as a clear, ACTIONABLE query; for
    current/live info make it a concrete search anchored to now.
  "news": true ONLY for current-events / breaking-news asks.
  "browser_action": true ONLY when the user wants an INTERACTIVE action
    performed ON a site/app (sign up, log in, set up an alert, book,
    submit a form, post) -- not a mere lookup.
  "local_state": true when the answer comes from inspecting THIS computer
    (system/hardware, services, processes, containers, installed apps/games,
    logs, recent activity) -- NOT the web.
  "intended_outcome": one line -- what the user expects back.
  "hint_tools": array of verb names FROM THE CATALOG the agent will need
    (use ONLY exact catalog names; never invent one; empty if none fits).
  "tool" + "args": ONLY for intent=dispatch -- the exact catalog verb +
    its arguments using the concrete target the user named (strip filler).
  "reply": ONLY for intent=chat -- a short direct reply.
  "tasks": ONLY for intent=multi_task -- >=2 entries, one independent facet each.
Classify by what the request fundamentally NEEDS, never by keywords. Default
to agent when it is not pure conversation. A request about THIS machine's own
state is local_state (local tools), never a web search. A repeating 'do X
every N' request is dispatch with the schedule verb.

VALID verb names (use ONLY these for hint_tools/tool):
"#;

const INTENT_SEEDS: [(&str, &str); 3] = [
    (
        "PURE CONVERSATION (no lookup, fetch, computation, or machine action needed)",
        "Greetings, opinions, explanations of general knowledge, chit-chat.",
    ),
    (
        "a CURRENT / WORLD lookup that needs a live WEB search",
        "News, events, prices, scores, weather, or facts about the outside world that \
         change over time and are NOT about this computer.",
    ),
    (
        "a BROAD, COMPREHENSIVE topic the user wants covered widely (multi_task)",
        "A single subject they want the whole picture on, splittable into several \
         independent facets researched concurrently.",
    ),
];

struct Verb {
    name: String,
    description: String,
}

struct Teacher {
    endpoint: String,
    model: String,
}

/// The [finetune] table (or [finetune.micro]) with its MIOS_FINETUNE_* overrides and references expanded.
fn role_config(merged: &Value, role: &str) -> Outcome<Table> {
    let micro = support::at(merged, "finetune.micro").and_then(Value::as_table);
    let (table, prefix) = match (role, micro) {
        ("micro", Some(table)) => (Some(table), "MIOS_FINETUNE_MICRO_"),
        ("micro", None) => (
            merged.get("finetune").and_then(Value::as_table),
            "MIOS_FINETUNE_MICRO_",
        ),
        _ => (
            merged.get("finetune").and_then(Value::as_table),
            "MIOS_FINETUNE_",
        ),
    };
    let mut table = table.cloned().unwrap_or_default();
    let mut exports = None;
    for (key, value) in table.iter_mut() {
        if let Ok(set) = std::env::var(format!("{prefix}{}", key.to_uppercase())) {
            *value = Value::String(set);
        }
        let Value::String(text) = value else { continue };
        if !text.contains("${") {
            continue;
        }
        let exports = exports.get_or_insert_with(|| {
            let offset = mios_resolver::stack_offset_of(merged);
            let mut map = mios_resolver::emit::build_exports_map(merged, offset);
            mios_resolver::emit::resolve_cross_references(&mut map);
            map
        });
        let expanded = mios_resolver::expand::expand(text, exports).text;
        if expanded.contains("${") {
            return Err(format!("[finetune].{key}: unresolved reference in {text:?}").into());
        }
        *text = expanded;
    }
    Ok(table)
}

/// The setting as text; `default` when it is absent, empty, false or zero.
fn text(cfg: &Table, key: &str, default: &str) -> String {
    match cfg.get(key) {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        None | Some(Value::String(_) | Value::Boolean(false) | Value::Integer(0)) => default.into(),
        Some(other) => other.to_string(),
    }
}

/// support::http, except that HTTPS_PROXY and ALL_PROXY never capture a plain http endpoint, so a
/// local teacher stays reachable (and its prompts stay local) on a host that sets only those.
fn send(method: &str, url: &str, body: Option<&[u8]>, limit: Duration) -> Outcome<support::Reply> {
    let proxied = ["http_proxy", "HTTP_PROXY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if proxied || !url.starts_with("http://") {
        let headers = body.map(|_| ("Content-Type", "application/json"));
        return support::http(method, url, headers.as_slice(), body, limit);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(limit))
        .http_status_as_error(false)
        .build()
        .into();
    let request = ureq::http::Request::builder().method(method).uri(url);
    let mut response = match body {
        Some(bytes) => agent.run(
            request
                .header("Content-Type", "application/json")
                .body(bytes)?,
        )?,
        None => agent.run(request.body(())?)?,
    };
    Ok(support::Reply {
        status: response.status().as_u16(),
        body: response
            .body_mut()
            .with_config()
            .limit(256 << 20)
            .read_to_vec()?,
    })
}

fn get(base: &str, path: &str) -> Outcome<Json> {
    let url = format!("{}{path}", base.trim_end_matches('/'));
    parsed(send("GET", &url, None, PIPE_TIMEOUT)?)
}

fn parsed(reply: support::Reply) -> Outcome<Json> {
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP status {}", reply.status).into());
    }
    Json::parse(&String::from_utf8_lossy(&reply.body))
}

fn filled(value: Option<&Json>) -> Option<&str> {
    value.and_then(Json::as_str).filter(|text| !text.is_empty())
}

fn rows(value: Option<&Json>) -> &[Json] {
    match value {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn string(text: &str) -> Json {
    Json::Str(text.into())
}

fn dict(pairs: Vec<(&str, Json)>) -> Json {
    Json::Dict(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn messages(turns: &[(&str, &str)]) -> Json {
    let turn =
        |(role, text): &(&str, &str)| dict(vec![("role", string(role)), ("content", string(text))]);
    Json::List(turns.iter().map(turn).collect())
}

impl Teacher {
    /// The teacher's JSON-mode reply; some backends put the JSON into reasoning_content.
    fn chat(&self, system: &str, user: &str) -> Outcome<String> {
        let payload = dict(vec![
            ("model", string(&self.model)),
            ("messages", messages(&[("system", system), ("user", user)])),
            ("stream", Json::Bool(false)),
            ("temperature", Json::Float(0.0)),
            (
                "chat_template_kwargs",
                dict(vec![("enable_thinking", Json::Bool(false))]),
            ),
            (
                "response_format",
                dict(vec![("type", string("json_object"))]),
            ),
        ]);
        let body = parsed(send(
            "POST",
            &format!(
                "{}/v1/chat/completions",
                self.endpoint.trim_end_matches('/')
            ),
            Some(payload.dumps(false, true).as_bytes()),
            TEACHER_TIMEOUT,
        )?)?;
        if !matches!(body, Json::Dict(_)) {
            return Err("the reply is not a JSON object".into());
        }
        let message = rows(body.get("choices"))
            .first()
            .and_then(|c| c.get("message"));
        let said = filled(message.and_then(|m| m.get("content")))
            .or_else(|| filled(message.and_then(|m| m.get("reasoning_content"))))
            .or_else(|| filled(body.get("message").and_then(|m| m.get("content"))));
        Ok(said.unwrap_or_default().trim().to_owned())
    }

    /// Up to `n` requests the teacher writes for `user`; a failure is a warning about `what`.
    fn requests(&self, what: &str, user: &str, n: usize) -> Vec<String> {
        let reply = match self.chat(GEN_SYS, user) {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("[finetune-dataset] WARN gen {what}: {error}");
                return Vec::new();
            }
        };
        loose_array(&reply)
            .iter()
            .map(plain)
            .filter(|q| !q.is_empty())
            .take(n)
            .collect()
    }
}

fn plain(value: &Json) -> String {
    match value {
        Json::Str(text) => text.trim().to_owned(),
        other => other.dumps(false, false),
    }
}

/// The whole text as JSON, else its first `{` to its last `}`.
fn loose(text: &str) -> Option<Json> {
    let text = text.trim();
    Json::parse(text).ok().or_else(|| {
        let (from, to) = (text.find('{')?, text.rfind('}')?);
        Json::parse(text.get(from..=to)?).ok()
    })
}

fn first_list(value: &Json) -> Option<&[Json]> {
    match value {
        Json::List(rows) => Some(rows),
        Json::Dict(rows) => rows.iter().find_map(|row| first_list(&row.1)),
        _ => None,
    }
}

fn loose_array(text: &str) -> Vec<Json> {
    let value = if text.starts_with(['[', '{']) {
        loose(text)
    } else {
        loose(&format!("{{\"a\":{text}}}"))
    };
    value
        .as_ref()
        .and_then(first_list)
        .unwrap_or_default()
        .to_vec()
}

/// The pipe's live tool catalog, or the merged [verbs] table when the pipe gives none.
fn fetch_catalog(merged: &Value, pipe_url: &str) -> Vec<Verb> {
    let reply = get(pipe_url, "/v1/verbs/openai-tools").unwrap_or(Json::Null);
    let tools = match &reply {
        Json::List(rows) => rows.as_slice(),
        other => Some(rows(other.get("tools")))
            .filter(|tools| !tools.is_empty())
            .unwrap_or_else(|| rows(other.get("data"))),
    };
    if tools.is_empty() {
        let verbs = merged.get("verbs").and_then(Value::as_table);
        return verbs
            .into_iter()
            .flatten()
            .filter_map(|(name, verb)| {
                let verb = verb.as_table()?;
                let told = verb.get("description").or_else(|| verb.get("summary"));
                Some(Verb {
                    name: name.clone(),
                    description: told.and_then(Value::as_str).unwrap_or_default().into(),
                })
            })
            .collect();
    }
    tools
        .iter()
        .filter_map(|tool| {
            let function = tool.get("function").unwrap_or(tool);
            Some(Verb {
                name: filled(function.get("name"))?.into(),
                description: filled(function.get("description"))
                    .unwrap_or_default()
                    .trim()
                    .into(),
            })
        })
        .collect()
}

/// Operator questions already stored; not every build has an endpoint for them.
fn stored_queries(pipe_url: &str, limit: usize) -> Vec<String> {
    for path in ["/v1/knowledge/recent", "/portal/knowledge"] {
        let Ok(data) = get(pipe_url, &format!("{path}?limit={limit}")) else {
            continue;
        };
        let found = match &data {
            Json::List(rows) => rows.as_slice(),
            other => rows(other.get("rows")),
        };
        let queries: Vec<String> = found
            .iter()
            .filter_map(|row| {
                let asked = ["question", "query", "q"]
                    .iter()
                    .find_map(|key| filled(row.get(key)))?;
                Some(asked.trim().to_owned()).filter(|q| !q.is_empty())
            })
            .take(limit)
            .collect();
        if !queries.is_empty() {
            return queries;
        }
    }
    Vec::new()
}

fn set(label: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match label.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => label.push((key.into(), value)),
    }
}

/// Ground a label in the catalog: real verbs only, in catalog spelling, always with the verb the
/// query was written for. False when the label teaches no verb and is not chat.
fn ground(label: &mut Json, names: &HashMap<String, &str>, source: Option<&str>) -> bool {
    let real = |name: &str| names.get(&name.trim().to_lowercase()).copied();
    let chat = label.get("intent").and_then(Json::as_str) == Some("chat");
    let dispatch = label.get("intent").and_then(Json::as_str) == Some("dispatch");
    let mut hints: Vec<&str> = Vec::new();
    // Some teachers answer {"verb": args} instead of a list; its keys are the hints.
    let hinted: Vec<&str> = match label.get("hint_tools") {
        Some(Json::Dict(fields)) => fields.iter().map(|row| row.0.as_str()).collect(),
        other => rows(other).iter().filter_map(Json::as_str).collect(),
    };
    for hint in hinted {
        if let Some(name) = real(hint) {
            if !hints.contains(&name) {
                hints.push(name);
            }
        }
    }
    if let Some(source) = source.filter(|s| !chat && !hints.contains(s)) {
        hints.insert(0, source);
    }
    let named = label.get("tool").filter(|tool| **tool != Json::Null);
    let (invented, tool) = (named.is_some(), named.and_then(Json::as_str).and_then(real));
    let Json::Dict(fields) = label else {
        return false;
    };
    let hinted = !hints.is_empty();
    set(
        fields,
        "hint_tools",
        Json::List(hints.into_iter().map(string).collect()),
    );
    if let Some(tool) = tool {
        set(fields, "tool", string(tool));
    } else if invented {
        fields.retain(|row| row.0 != "tool" && row.0 != "args");
        if dispatch {
            set(fields, "intent", string("agent"));
        }
    }
    chat || hinted || tool.is_some()
}

fn failed(why: &str) -> Json {
    dict(vec![("success", Json::Bool(false)), ("error", string(why))])
}

fn build(merged: &Value, cfg: &Table, limit: Option<i64>) -> Outcome<Json> {
    let port = std::env::var("MIOS_PORTS_LLM_LIGHT").unwrap_or_else(|_| "8500".into());
    let teacher = Teacher {
        endpoint: text(cfg, "teacher_endpoint", &format!("http://localhost:{port}")),
        model: text(cfg, "teacher_model", "gemma4:12b"),
    };
    let pipe_url = text(cfg, "pipe_url", PIPE_URL);
    let seeds = match cfg.get("seeds_per_capability") {
        Some(Value::Integer(n)) => (*n).max(0) as usize,
        Some(Value::Float(n)) => *n as usize,
        Some(Value::String(n)) => n.trim().parse::<f64>().map_or(4, |n| n as usize),
        _ => 4,
    };
    let out_path = text(
        cfg,
        "dataset_path",
        "/var/lib/mios/finetune/refiner-sft.jsonl",
    );

    println!(
        "[finetune-dataset] teacher={} @ {}  pipe={pipe_url}",
        teacher.model, teacher.endpoint
    );
    let catalog = fetch_catalog(merged, &pipe_url);
    if catalog.is_empty() {
        return Ok(failed("empty verb catalog from pipe"));
    }
    println!("[finetune-dataset] live catalog: {} verbs", catalog.len());
    let listed: Vec<&str> = catalog.iter().map(|verb| verb.name.as_str()).collect();
    let system = format!("{LABEL_SYS}{}", listed.join(", "));
    let names: HashMap<String, &str> = listed.iter().map(|n| (n.to_lowercase(), *n)).collect();

    let (caps, intents, per_cap, per_intent) = match limit {
        None => (catalog.len(), INTENT_SEEDS.len(), seeds, seeds.max(8)),
        Some(n) => (n.max(1) as usize, 1, seeds.min(2), seeds.min(2)),
    };
    let mut seeded: Vec<(String, Option<&str>)> = Vec::new();
    for Verb { name, description } in catalog.iter().take(caps) {
        let what: String = description.chars().take(400).collect();
        let user = format!(
            "The system capability below lets a user do one thing. Write {per_cap} short,\n\
             DIVERSE, realistic user requests that would trigger THIS capability.\n\
             Capability name: {name}\nWhat it does: {what}"
        );
        let written = teacher.requests(name, &user, per_cap);
        seeded.extend(written.into_iter().map(|q| (q, Some(name.as_str()))));
    }
    for (kind, definition) in &INTENT_SEEDS[..intents] {
        let user = format!(
            "Write {per_intent} DIVERSE, realistic user messages that are {kind}. {definition}"
        );
        let written = teacher.requests(kind, &user, per_intent);
        seeded.extend(written.into_iter().map(|q| (q, None)));
    }
    let mine = text(cfg, "include_knowledge", "").to_lowercase();
    if limit.is_none() && ["1", "true", "yes", "on"].contains(&mine.as_str()) {
        let stored = stored_queries(&pipe_url, 80);
        if !stored.is_empty() {
            println!(
                "[finetune-dataset] + {} real operator queries (knowledge)",
                stored.len()
            );
            seeded.extend(stored.into_iter().map(|q| (q, None)));
        }
    }

    let mut seen = HashSet::new();
    seeded.retain(|(query, _)| {
        let lower = query.to_lowercase();
        let key = lower.split_whitespace().collect::<Vec<_>>().join(" ");
        !key.is_empty() && seen.insert(key)
    });
    let total = seeded.len();
    println!("[finetune-dataset] {total} unique queries -> label + catalog-validate");

    let (mut corpus, mut examples, mut fails, mut dropped) = (String::new(), 0, 0, 0);
    let mut intents: Vec<(String, Json)> = Vec::new();
    for (index, (query, source)) in seeded.iter().enumerate() {
        let reply = teacher.chat(&system, query).ok();
        let label = reply.and_then(|reply| loose(&reply));
        let Some(mut label) = label.filter(|label| label.get("intent").is_some()) else {
            fails += 1;
            continue;
        };
        if !ground(&mut label, &names, *source) {
            dropped += 1;
            continue;
        }
        let turns = [
            ("system", system.as_str()),
            ("user", query),
            ("assistant", &label.dumps(false, false)),
        ];
        corpus.push_str(&dict(vec![("messages", messages(&turns))]).dumps(false, false));
        corpus.push('\n');
        examples += 1;
        let intent = label.get("intent").map(plain).unwrap_or_default();
        match intents.iter_mut().find(|row| row.0 == intent) {
            Some((_, Json::Int(count))) => *count += 1,
            _ => intents.push((intent, Json::Int(1))),
        }
        if (index + 1) % 20 == 0 {
            println!(
                "[finetune-dataset]   {}/{total} (fails {fails}, dropped {dropped})",
                index + 1
            );
        }
    }
    if examples == 0 {
        return Ok(failed("no examples produced (teacher unreachable?)"));
    }
    if let Some(folder) = Path::new(&out_path).parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    std::fs::write(&out_path, corpus).map_err(|e| format!("{out_path}: {e}"))?;
    Ok(dict(vec![
        ("success", Json::Bool(true)),
        ("examples", Json::Int(examples)),
        ("label_fails", Json::Int(fails)),
        ("dropped_ungrounded", Json::Int(dropped)),
        ("queries", Json::Int(total as i64)),
        ("verbs", Json::Int(catalog.len() as i64)),
        ("intents", Json::Dict(intents)),
        ("path", string(&out_path)),
        ("smoke", Json::Bool(limit.is_some())),
    ]))
}

/// A new owner-only file in `dir` (the user's runtime directory), else the temp directory: an exclusive
/// create under a random name, so a planted link cannot redirect the write.
fn smoke_path(role: &str, dir: Option<OsString>) -> Outcome<String> {
    let prefix = format!("mios-finetune-{role}-smoke-");
    let mut named = tempfile::Builder::new();
    named.prefix(&prefix).suffix(".jsonl").rand_bytes(8);
    let file = dir
        .filter(|dir| !dir.is_empty())
        .and_then(|dir| named.tempfile_in(dir).ok())
        .map_or_else(|| named.tempfile(), Ok)?;
    let (_, path) = file.keep()?;
    Ok(path.to_string_lossy().into_owned())
}

struct Options {
    role: String,
    limit: Option<i64>,
    out: Option<String>,
    dry_run: bool,
}

/// None asks for the help text.
fn options(args: &[String]) -> Result<Option<Options>, String> {
    let mut found = Options {
        role: "refiner".into(),
        limit: None,
        out: None,
        dry_run: false,
    };
    let mut args = args.iter();
    // Reported last, as argparse does, so a later --help is still answered.
    let mut unknown: Vec<&str> = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "-h" {
            return Ok(None);
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
        let known = ["--help", "--role", "--limit", "--out", "--dry-run"];
        // An unambiguous abbreviation is accepted; no two flags share a first letter.
        let Some(flag) = known
            .into_iter()
            .find(|name| flag.len() > 2 && name.starts_with(flag))
        else {
            unknown.push(arg);
            if arg == "--" {
                unknown.extend(args.by_ref().map(String::as_str));
            }
            continue;
        };
        if matches!(flag, "--help" | "--dry-run") {
            if let Some(value) = inline {
                return Err(format!(
                    "argument {flag}: ignored explicit argument '{value}'"
                ));
            }
            if flag == "--help" {
                return Ok(None);
            }
            found.dry_run = true;
            continue;
        }
        let value = inline
            .or_else(|| {
                let number = |v: &String| v.parse::<f64>().is_ok();
                let next = args.as_slice().first()?;
                (!next.starts_with('-') || next == "-" || number(next))
                    .then(|| args.next())?
                    .map(String::as_str)
            })
            .ok_or_else(|| format!("argument {flag}: expected one argument"))?;
        match flag {
            "--role" if ["refiner", "micro"].contains(&value) => found.role = value.into(),
            "--role" => {
                return Err(format!(
                    "argument --role: invalid choice: '{value}' (choose from refiner, micro)"
                ))
            }
            "--limit" => {
                found.limit = Some(
                    value
                        .trim()
                        .parse()
                        .map_err(|_| format!("argument --limit: invalid int value: '{value}'"))?,
                )
            }
            _ => found.out = Some(value.into()).filter(|out: &String| !out.is_empty()),
        }
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(Some(found))
}

fn work(asked: Options) -> Outcome<i32> {
    let merged = support::config()?;
    let mut cfg = role_config(&merged, &asked.role)?;
    let out = match (asked.out, asked.limit) {
        (Some(out), _) => Some(out),
        (None, Some(_)) => Some(smoke_path(
            &asked.role,
            std::env::var_os("XDG_RUNTIME_DIR"),
        )?),
        _ => None,
    };
    if let Some(out) = out {
        cfg.insert("dataset_path".into(), Value::String(out));
    }
    if asked.dry_run {
        let verbs = fetch_catalog(&merged, &text(&cfg, "pipe_url", PIPE_URL)).len();
        let setting = |key: &str| -> Outcome<Json> {
            Ok(match cfg.get(key) {
                Some(value) => Json::parse(&serde_json::to_string(value)?)?,
                None => Json::Null,
            })
        };
        let plan = dict(vec![
            ("target_role", Json::Str(asked.role)),
            ("teacher_endpoint", setting("teacher_endpoint")?),
            ("dataset_path", setting("dataset_path")?),
            ("catalog_verbs", Json::Int(verbs as i64)),
            ("dry_run", Json::Bool(true)),
            ("ready", Json::Bool(verbs > 0)),
        ]);
        let result = dict(vec![("success", Json::Bool(true)), ("plan", plan)]);
        println!("{}", result.pretty(2, false, true));
        return Ok(0);
    }
    let result = build(&merged, &cfg, asked.limit)?;
    println!("{}", result.pretty(2, false, true));
    Ok(i32::from(result.get("success") != Some(&Json::Bool(true))))
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let asked = match options(args) {
        Ok(Some(asked)) => asked,
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}\nmios-finetune-dataset: error: {why}");
            return 2;
        }
    };
    work(asked).unwrap_or_else(|error| {
        eprintln!("mios-finetune-dataset: {error}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Response, Server};

    /// A loopback pipe and teacher; `answer` maps the user turn to the teacher's text, or None for a 500.
    fn serve(answer: fn(&str) -> Option<&'static str>) -> String {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let reply = if request.url() == "/v1/verbs/openai-tools" {
                    Some(r#"{"tools":[{"function":{"name":"Open_App","description":"d"}},{"name":"service_status"},"junk"]}"#.to_owned())
                } else {
                    let asked = Json::parse(&body).unwrap();
                    let user = rows(asked.get("messages"))[1].get("content");
                    answer(user.and_then(Json::as_str).unwrap()).map(|said| {
                        let message = dict(vec![
                            ("content", string("")),
                            ("reasoning_content", string(said)),
                        ]);
                        dict(vec![(
                            "choices",
                            Json::List(vec![dict(vec![("message", message)])]),
                        )])
                        .dumps(false, true)
                    })
                };
                let status = if reply.is_some() { 200 } else { 500 };
                let _ = request.respond(
                    Response::from_string(reply.unwrap_or_default()).with_status_code(status),
                );
            }
        });
        url
    }

    fn settings(url: &str, out: &Path) -> Table {
        let mut cfg = Table::new();
        for (key, value) in [("teacher_endpoint", url), ("pipe_url", url)] {
            cfg.insert(key.into(), Value::String(value.into()));
        }
        cfg.insert(
            "dataset_path".into(),
            Value::String(out.display().to_string()),
        );
        cfg
    }

    #[test]
    fn labels_are_grounded_as_the_python_grounded_them() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("sub/out.jsonl");
        let url = serve(|user| {
            Some(match user {
                "open 0" => {
                    r#"Sure {"intent":"dispatch","hint_tools":[" open_app ","SERVICE_STATUS","open_app","docker ps"],"tool":"OPEN_APP","args":{"n":1.50,"z":1e20}} ok"#
                }
                "open 1" => r#"{"intent":"dispatch","tool":"nope","args":{},"refined_text":"\n"}"#,
                "hi  there" => r#"{"intent":"chat","reply":"hé","hint_tools":null}"#,
                "tell me" => r#"{"intent":"agent","hint_tools":["news_search"],"tool":null}"#,
                "map" => r#"{"intent":"agent","hint_tools":{"SERVICE_STATUS":{}}}"#,
                "huh" => "nonsense",
                user if user.contains("PURE") => {
                    r#"["hi  there","HI there","tell me","huh","map"]"#
                }
                _ => r#"{"n":1,"w":{"requests":["open 0","open 1","open 2"]}}"#,
            })
        });
        let empty = Value::Table(Table::new());
        let mut cfg = settings(&url, &out);
        cfg.insert("seeds_per_capability".into(), Value::Integer(4));
        let short = build(&empty, &cfg, Some(1)).unwrap();
        assert_eq!(short.get("queries"), Some(&Json::Int(3)));

        cfg.insert("seeds_per_capability".into(), Value::String("2".into()));
        let done = build(&empty, &cfg, None).unwrap();
        assert_eq!(
            done.get("intents").unwrap().dumps(false, true),
            r#"{"dispatch": 1, "agent": 2, "chat": 1}"#
        );
        assert_eq!(done.get("label_fails"), Some(&Json::Int(2)));
        assert_eq!(done.get("dropped_ungrounded"), Some(&Json::Int(1)));
        let labels: Vec<String> = std::fs::read_to_string(&out)
            .unwrap()
            .lines()
            .map(|line| {
                let turns = Json::parse(line).unwrap();
                rows(turns.get("messages"))[2]
                    .get("content")
                    .and_then(Json::as_str)
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            labels,
            [
                r#"{"intent": "dispatch", "hint_tools": ["Open_App", "service_status"], "tool": "Open_App", "args": {"n": 1.5, "z": 1e+20}}"#,
                r#"{"intent": "agent", "refined_text": "\n", "hint_tools": ["Open_App"]}"#,
                r#"{"intent": "chat", "reply": "hé", "hint_tools": []}"#,
                r#"{"intent": "agent", "hint_tools": ["service_status"]}"#,
            ]
        );
    }

    #[test]
    fn a_failing_teacher_leaves_the_old_dataset_alone() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.jsonl");
        std::fs::write(&out, "kept").unwrap();
        let cfg = settings(&serve(|_| None), &out);
        let result = build(&Value::Table(Table::new()), &cfg, None).unwrap();
        assert_eq!(
            result.dumps(false, true),
            r#"{"success": false, "error": "no examples produced (teacher unreachable?)"}"#
        );
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "kept");
    }

    #[test]
    fn settings_expand_references_or_refuse() {
        let merged: Value = toml::from_str(
            "[ports]\nllm_light = 18533\n[finetune]\nteacher_endpoint = \"http://h:${MIOS_PORTS_LLM_LIGHT}\"\n[finetune.micro]\npipe_url = \"${MIOS_NO_SUCH_NAME}\"",
        )
        .unwrap();
        let refiner = role_config(&merged, "refiner").unwrap();
        assert_eq!(text(&refiner, "teacher_endpoint", ""), "http://h:18533");
        assert!(role_config(&merged, "micro").is_err());
    }

    #[test]
    fn smoke_files_are_private_and_new() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        let planted = dir.path().join("mios-finetune-micro-smoke-x.jsonl");
        std::os::unix::fs::symlink(&victim, planted).unwrap();
        let (runtime, missing) = (dir.path().to_path_buf(), dir.path().join("missing"));
        let mut seen = Vec::new();
        for (asked, parent) in [
            (Some(runtime.clone()), runtime.clone()),
            (Some(runtime.clone()), runtime),
            (Some(missing), std::env::temp_dir()),
            (Some("".into()), std::env::temp_dir()),
            (None, std::env::temp_dir()),
        ] {
            let path = smoke_path("micro", asked.map(Into::into)).unwrap();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert!(meta.is_file());
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
            assert_eq!(std::path::Path::new(&path).parent(), Some(parent.as_path()));
            assert!(!seen.contains(&path));
            seen.push(path);
        }
        assert!(!victim.exists());
    }

    #[test]
    fn flags_follow_argparse() {
        let parse = |line: &str| options(&line.split(' ').map(String::from).collect::<Vec<_>>());
        let asked = parse("--lim -2 --role=micro --dry").unwrap().unwrap();
        assert_eq!(
            (asked.limit, asked.role.as_str(), asked.dry_run),
            (Some(-2), "micro", true)
        );
        assert!(parse("--help").unwrap().is_none());
        assert!(parse("extra --help").unwrap().is_none());
        for bad in [
            "--limit x",
            "--role other",
            "--out --dry-run",
            "extra",
            "--version",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
