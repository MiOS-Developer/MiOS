// AI-hint: Skills of the datastore: reads them, shows them as function tools, runs their steps with a record of each run, and writes finished answers down as episodic skill files.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/skills.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs, src/mios-rs/mios-agent-pipe/src/federation/http_caps.rs
use crate::{
    app::App,
    ctx, db,
    dbwrite::{db_write, pg_mirror, session_literal, Create},
    dispatch::{has_inexact_number, INEXACT},
    federation::a2a_msg::a2a_now,
    identity::principal::passport_sign,
    info,
    memory::{knowledge::TurnVolatile, pg},
    py,
    server::settings::Settings,
    warning,
};
use futures_util::future::BoxFuture;
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, LazyLock},
};

static PARAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$([A-Za-z_][A-Za-z0-9_]*)")
        .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
});

/// The rows of a database answer's last statement.
fn rows(answer: Option<Value>) -> Vec<Value> {
    let last = match answer {
        Some(Value::Array(mut statements)) => statements.pop(),
        _ => None,
    };
    match last.and_then(|mut last| Some(last.get_mut("result")?.take())) {
        Some(Value::Array(rows)) => rows,
        _ => Vec::new(),
    }
}

/// The skill row with this name, whatever its status; None when it is missing or the database cannot be read.
pub fn skill_fetch<'a>(app: &'a Arc<App>, name: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        if name.is_empty() {
            return None;
        }
        let columns = "id, name, body, status, source, version, description, support, confidence";
        let sql = format!(
            "SELECT {columns} FROM skill WHERE name = {} LIMIT 1;",
            py::dumps(&json!(name))
        );
        let pg_sql = format!("SELECT {columns} FROM skill WHERE name = %(n)s LIMIT 1");
        let answer = db::read(app, &sql, Some(&pg_sql), &json!({"n": name})).await;
        rows(answer).into_iter().next().filter(Value::is_object)
    })
}

/// Skill rows by name; `status` and `source` do not filter when "" or "all". Empty when the database cannot be read.
/// Python's defaults are "promoted", None and 200.
pub fn skill_list<'a>(
    app: &'a Arc<App>,
    status: &'a str,
    source: Option<&'a str>,
    limit: i64,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        let (mut plain, mut bound, mut params) = (Vec::new(), Vec::new(), Map::new());
        for (column, wanted) in [("status", status), ("source", source.unwrap_or(""))] {
            if !matches!(wanted, "" | "all") {
                plain.push(format!("{column} = {}", py::dumps(&json!(wanted))));
                bound.push(format!("{column} = %({column})s"));
                params.insert(column.into(), wanted.into());
            }
        }
        let select = |filters: Vec<String>| {
            let clause = if filters.is_empty() {
                "true".into()
            } else {
                filters.join(" AND ")
            };
            format!(
                "SELECT name, description, body, source, status, support, confidence, version \
                 FROM skill WHERE {clause} ORDER BY name LIMIT {limit}"
            )
        };
        let sql = select(plain) + ";";
        let answer = db::read(app, &sql, Some(&select(bound)), &Value::Object(params)).await;
        rows(answer).into_iter().filter(Value::is_object).collect()
    })
}

/// Run a promoted skill. The result always has `success`, `skill`, `steps` and `failures`, and `error` for a skill
/// that could not run. `params` that is not an object counts as empty.
pub fn execute_skill<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    params: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        run(app, name, params, session_id, &|verb, args| {
            Box::pin(async move {
                crate::dispatch::dispatch_mios_verb(app, &verb, &args, session_id).await
            })
        })
        .await
    })
}

type Dispatch<'a> =
    dyn Fn(String, Value) -> BoxFuture<'a, Result<Value, String>> + Send + Sync + 'a;

fn refusal(name: &str, error: &str, failures: &[&str]) -> Value {
    json!({"success": false, "skill": name, "error": error, "steps": [], "failures": failures})
}

/// The answer for a run that stops at a step nobody can run; one without a verb is refused for that.
fn malformed(
    name: &str,
    mut results: Vec<Value>,
    mut failures: Vec<String>,
    idx: usize,
    verb: &str,
    why: &str,
) -> Value {
    failures.push(if verb.is_empty() {
        format!("step {idx}: missing or invalid verb")
    } else {
        format!("step {idx} ({verb}): {why}")
    });
    results.push(json!({"step": idx, "verb": verb, "success": false, "error": "malformed_step"}));
    json!({"success": false, "skill": name, "error": "malformed_step",
        "steps": results, "failures": failures, "aborted": true})
}

/// `value[key][:n]` of a tool's result, "" when it is missing.
fn clip(result: &Value, key: &str, n: usize) -> String {
    let text = result.get(key).map(py::str).unwrap_or_default();
    py::head(&text, n).to_owned()
}

async fn run<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    params: &'a Value,
    session_id: Option<&'a str>,
    dispatch: &Dispatch<'a>,
) -> Value {
    if !app.part::<Settings>().skills_enabled {
        let why = "skills disabled via MIOS_SKILLS_ENABLE";
        return refusal(name, "skills_disabled", &[why]);
    }
    if py::strip(name).is_empty() {
        return refusal(name, "not_found", &[]);
    }
    // A step takes them as text, where `dispatch_mios_verb` could not tell a rounded number any more.
    if has_inexact_number(params) {
        return refusal(name, "inexact_number", &[INEXACT]);
    }
    let empty = Map::new();
    let params = params.as_object().unwrap_or(&empty);
    let Some(row) = skill_fetch(app, name).await.filter(py::truthy) else {
        return refusal(name, "not_found", &[]);
    };
    if row["status"] != "promoted" {
        return json!({"success": false, "skill": name, "error": "not_promoted",
            "status": row["status"], "steps": [], "failures": []});
    }
    let body = &row["body"];
    if !matches!(body, Value::Null | Value::Object(_)) {
        let why = "skill body must be a mapping";
        return refusal(name, "malformed_body", &[why]);
    }
    let steps = match &body["steps"] {
        Value::Null => &[],
        Value::Array(steps) => steps.as_slice(),
        _ => return refusal(name, "malformed_body", &["skill body.steps must be a list"]),
    };
    if steps.is_empty() {
        return refusal(name, "empty_body", &[]);
    }
    let try_each = py::str(&body["mode"]).to_lowercase() == "try-each";
    let run = Invocation::open(app, &row["id"], params, session_id).await;
    let steps = match expand(steps, params) {
        Ok(steps) => steps,
        Err((idx, why)) => {
            let verb = steps[idx]["verb"].as_str().map_or("", py::strip);
            run.close(app, false).await;
            return malformed(name, Vec::new(), Vec::new(), idx, verb, why);
        }
    };
    if steps.is_empty() {
        run.close(app, false).await;
        return refusal(name, "empty_body", &["no executable steps"]);
    }

    let (mut results, mut failures): (Vec<Value>, Vec<String>) = Default::default();
    for (idx, step) in steps.iter().enumerate() {
        let verb = step.get("verb").and_then(Value::as_str);
        let verb = verb.map_or("", py::strip);
        let no_args = json!({});
        let args = match step.get("args") {
            None | Some(Value::Null) => &no_args,
            Some(args) => args,
        };
        if verb.is_empty() || !args.is_object() {
            run.close(app, false).await;
            let why = "args must be a mapping";
            return malformed(name, results, failures, idx, verb, why);
        }
        let rendered = if step.get("_expanded_from").is_some_and(py::truthy) {
            args.clone()
        } else {
            render_args(args, params)
        };
        let leftover: Value = rendered
            .as_object()
            .into_iter()
            .flat_map(Map::values)
            .filter(|value| value.as_str().is_some_and(|text| PARAM.is_match(text)))
            .cloned()
            .collect();
        if py::truthy(&leftover) {
            failures.push(format!(
                "step {idx} ({verb}): missing params {}",
                py::repr(&leftover)
            ));
            results.push(json!({"step": idx, "verb": verb, "success": false,
                "error": "missing_params", "leftover": leftover}));
            run.close(app, false).await;
            return json!({"success": false, "skill": name, "steps": results,
                "failures": failures, "aborted": true});
        }
        let result = match dispatch(verb.to_owned(), rendered.clone()).await {
            Ok(result) => result,
            Err(why) => {
                failures.push(format!("step {idx} ({verb}): {why}"));
                run.close(app, false).await;
                return json!({"success": false, "skill": name, "error": why,
                    "steps": results, "failures": failures, "aborted": true});
            }
        };
        let on = |key: &str| result.get(key).is_some_and(py::truthy);
        let ok = on("success");
        results.push(json!({
            "step": idx, "verb": verb, "args": rendered,
            "success": ok,
            "exit_code": result["exit_code"],
            "output": clip(&result, "output", 400),
            "stderr": clip(&result, "stderr", 400),
            "tainted": result.get("tainted").unwrap_or(&json!(false)),
            "taint_reason": result.get("taint_reason").unwrap_or(&json!("")),
            "firewall_blocked": on("firewall_blocked"),
            "hitl_blocked": on("hitl_blocked") || on("hitl_pending"),
        }));
        if let Some(session) = session_id.filter(|session| !session.is_empty()) {
            let sql = format!(
                "SELECT id, ts FROM tool_call WHERE session = {session} AND tool = {} \
                 ORDER BY ts DESC LIMIT 1;",
                py::dumps(&json!(verb)),
                session = session_literal(session)
            );
            if let Some(call) = rows(db::post(app, &sql).await).first() {
                run.attribute(app, &call["id"], idx).await;
            }
        }
        if ok && try_each {
            run.close(app, true).await;
            touch(app, &row["id"]).await;
            record(
                app,
                "info",
                format!("{name} ok at step {idx} (try-each)"),
                json!({"skill": name, "winning_step": idx, "mode": "try-each",
                    "steps_attempted": idx + 1}),
            );
            return json!({"success": true, "skill": name, "steps": results,
                "failures": failures, "aborted": false, "winning_step": idx, "mode": "try-each"});
        }
        if !ok {
            failures.push(format!(
                "step {idx} ({verb}): exit={} stderr={}",
                py::str(&result["exit_code"]),
                clip(&result, "stderr", 200)
            ));
            if try_each {
                continue;
            }
            run.close(app, false).await;
            record(
                app,
                "warn",
                format!("{name} failed at step {idx}"),
                json!({"skill": name, "step": idx, "verb": verb,
                    "stderr": clip(&result, "stderr", 300)}),
            );
            return json!({"success": false, "skill": name, "steps": results,
                "failures": failures, "aborted": true});
        }
    }
    if try_each {
        run.close(app, false).await;
        record(
            app,
            "warn",
            format!("{name} exhausted (try-each)"),
            json!({"skill": name, "mode": "try-each", "steps_attempted": steps.len()}),
        );
        return json!({"success": false, "skill": name, "steps": results,
            "failures": failures, "aborted": true, "mode": "try-each"});
    }
    run.close(app, true).await;
    touch(app, &row["id"]).await;
    record(
        app,
        "info",
        format!("{name} ok ({} steps)", steps.len()),
        json!({"skill": name, "steps_run": steps.len()}),
    );
    json!({"success": true, "skill": name, "steps": results, "failures": [], "aborted": false})
}

/// The steps to run: one with `expand_from` becomes one per item of that list parameter, its arguments already filled in.
/// A list or an object where a parameter's name belongs is refused with the step's place, before any step runs.
fn expand(
    steps: &[Value],
    params: &Map<String, Value>,
) -> Result<Vec<Map<String, Value>>, (usize, &'static str)> {
    let nested = |value: &Value| value.is_array() || value.is_object();
    let mut out = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        let Some(step) = step.as_object() else {
            continue;
        };
        let Some(from) = step.get("expand_from").filter(|from| py::truthy(from)) else {
            out.push(step.clone());
            continue;
        };
        if nested(from) {
            return Err((idx, "expand_from must name a parameter"));
        }
        let items = from.as_str().and_then(|from| params.get(from)?.as_array());
        let Some(items) = items.filter(|items| !items.is_empty()) else {
            continue;
        };
        let bind = match step.get("bind_as").filter(|name| py::truthy(name)) {
            Some(name) if nested(name) => return Err((idx, "bind_as must be a name")),
            // `true` or a number is a name that no `$name` can spell.
            Some(name) => name.as_str(),
            None => Some("item"),
        };
        for item in items {
            let mut bound = params.clone();
            if let Some(bind) = bind {
                bound.insert(bind.to_owned(), item.clone());
            }
            let args = step.get("args").unwrap_or(&Value::Null);
            let mut step = step.clone();
            step.remove("expand_from");
            step.remove("bind_as");
            step.insert("args".into(), render_args(args, &bound));
            step.insert("_expanded_from".into(), from.clone());
            out.push(step);
        }
    }
    Ok(out)
}

/// The arguments with every `$name` replaced by that parameter; an unknown or null one stays as written.
fn render_args(args: &Value, params: &Map<String, Value>) -> Value {
    let fill = |found: &Captures| match params.get(&found[1]) {
        None | Some(Value::Null) => found[0].to_owned(),
        Some(value) => py::str(value),
    };
    let filled = args.as_object().into_iter().flatten().map(|(key, value)| {
        let value = match value {
            Value::String(text) => PARAM.replace_all(text, fill).into(),
            other => other.clone(),
        };
        (key.clone(), value)
    });
    Value::Object(filled.collect())
}

async fn touch(app: &Arc<App>, id: &Value) {
    db::update(
        app,
        &format!("UPDATE {} SET last_used_at = time::now();", py::str(id)),
        Some("UPDATE skill SET last_used_at = now() WHERE id = %(id)s"),
        &json!({"id": pg::rid_to_pg_id(id)}),
    )
    .await;
}

fn record(app: &Arc<App>, severity: &str, summary: String, payload: Value) {
    let event = json!({"source": "agent-pipe", "kind": "skill_run", "severity": severity,
        "summary": summary, "payload": payload});
    let options = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    db_write(app, "event", &event, options);
}

/// The stored record of one run. A database failure never stops the skill.
struct Invocation<'a> {
    id: String,
    /// The PostgreSQL row; None when only the older endpoint, or no database at all, has the record.
    row: Option<i64>,
    skill: &'a Value,
    session: Option<&'a str>,
}

/// What the record of a run is signed over: the text that is stored, so without its secrets and NULs.
fn signed_fields(
    app: &App,
    skill: &Value,
    params: &Map<String, Value>,
    session: Option<&str>,
) -> Value {
    let mut fields = json!({"started_at": "time::now()", "skill": skill, "params": params});
    if let Some(session) = session.filter(|session| !session.is_empty()) {
        fields["session"] = session.into();
    }
    pg::redacted(app, "skill_invocation", &fields)
}

impl<'a> Invocation<'a> {
    async fn open(
        app: &Arc<App>,
        skill: &'a Value,
        params: &Map<String, Value>,
        session: Option<&'a str>,
    ) -> Self {
        let signed = signed_fields(app, skill, params, session);
        let params_text = py::dumps(&signed["params"]);
        let mut sql = format!(
            "CREATE skill_invocation SET started_at = time::now(), skill = {}, params = {params_text}",
            py::str(skill)
        );
        if let Some(session) = signed["session"].as_str() {
            sql += &format!(", session = {}", session_literal(session));
        }
        let passport = passport_sign(app, "skill_invocation", &signed).map(|p| py::dumps(&p));
        if let Some(passport) = &passport {
            sql += &format!(", passport = {passport}");
        }
        sql += " RETURN AFTER;";
        let answer = db::post(app, &sql)
            .await
            .filter(|answer| matches!(answer.as_array().and_then(|a| a.last()), Some(last) if last["status"] == "OK"));
        let id = rows(answer)
            .first()
            .map(|row| py::str_or_empty(&row["id"]))
            .filter(|id| !id.is_empty());
        if let Some(id) = id {
            return Invocation {
                id,
                row: None,
                skill,
                session,
            };
        }
        let inserted = pg::execute(
            app,
            "INSERT INTO skill_invocation (skill, session_id, started_at, params, passport) \
             VALUES (%(skill)s, %(session)s, now(), %(params)s::jsonb, %(passport)s::jsonb) \
             RETURNING id",
            &json!({"skill": py::str(skill), "session": session, "params": params_text,
                "passport": passport}),
        )
        .await;
        let row = inserted.and_then(|rows| py::int(&rows.first()?["id"]));
        Invocation {
            id: match row {
                Some(row) => format!("skill_invocation:pg#{row}"),
                None => format!("skill_invocation:pg-{}", py::uuid_hex()),
            },
            row,
            skill,
            session,
        }
    }

    async fn close(self, app: &Arc<App>, success: bool) {
        match self.row {
            Some(row) => {
                pg::execute(
                    app,
                    "UPDATE skill_invocation SET ended_at = now(), success = %(ok)s WHERE id = %(id)s",
                    &json!({"ok": success, "id": row}),
                )
                .await;
            }
            None => {
                let fields =
                    json!({"skill": self.skill, "success": success, "session_id": self.session});
                pg_mirror(app, "skill_invocation", &fields, None);
            }
        }
        let sql = format!(
            "UPDATE {} SET ended_at = time::now(), success = {success};",
            self.id
        );
        db::post(app, &sql).await;
    }

    /// Tie a tool call to this run, so that the skill miner leaves out what skills themselves did.
    async fn attribute(&self, app: &Arc<App>, call: &Value, step: usize) {
        if !py::truthy(call) {
            return;
        }
        let call = py::str(call);
        if let Some(row) = self.row {
            pg::execute(
                app,
                "INSERT INTO skill_tool_call (invocation_id, tool_call_id, step_index) \
                 VALUES (%(inv)s, %(tc)s, %(step)s) ON CONFLICT (invocation_id, tool_call_id) \
                 DO UPDATE SET step_index = EXCLUDED.step_index",
                &json!({"inv": row, "tc": call, "step": step}),
            )
            .await;
        }
        let sql = format!(
            "RELATE {}->emitted->{call} SET step_index = {step};",
            self.id
        );
        db::post(app, &sql).await;
    }
}

/// The strict function tool `mios_skill__<name>` for a skill row.
pub fn skill_to_openai_tool(row: &Value) -> Value {
    let name = py::str_or_empty(&row["name"]);
    let safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let description = match &row["description"] {
        text if py::truthy(text) => text.clone(),
        _ => format!("MiOS skill {name}").into(),
    };
    let plain =
        |param: &str| json!({"type": "string", "description": format!("value for ${param}")});
    let (mut properties, mut required) = (Map::new(), Vec::new());
    match &row["body"]["params"] {
        Value::Object(params) => {
            for (param, given) in params {
                let mut spec = plain(param);
                if let Some(kind) = given.get("type") {
                    spec["type"] = kind.clone();
                }
                let about = [&given["desc"], &given["description"]];
                if let Some(text) = about.into_iter().find(|text| py::truthy(text)) {
                    spec["description"] = text.clone();
                }
                // Python takes `list()` of the choices; what has none is left out, or it would spoil the whole schema.
                let choices = match given.get("enum") {
                    Some(Value::Array(choices)) => Some(choices.clone()),
                    Some(Value::String(text)) => {
                        Some(text.chars().map(|c| c.to_string().into()).collect())
                    }
                    Some(Value::Object(choices)) => {
                        Some(choices.keys().map(|key| key.as_str().into()).collect())
                    }
                    _ => None,
                };
                if let Some(choices) = choices {
                    spec["enum"] = Value::Array(choices);
                }
                if let Some(items) = given.get("items") {
                    spec["items"] = items.clone();
                }
                properties.insert(param.clone(), spec);
                required.push(param.clone());
            }
        }
        Value::Array(params) => {
            for param in params.iter().map(py::str) {
                properties.insert(param.clone(), plain(&param));
                required.push(param);
            }
        }
        _ => {}
    }
    json!({
        "type": "function",
        "function": {
            "name": format!("mios_skill__{safe}"),
            "description": description,
            "strict": true,
            "parameters": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
        },
        "x-mios-skill": name,
    })
}

fn slug(query: &str) -> String {
    let lower = query.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !matches!(c, 'a'..='z' | '0'..='9'))
        .filter(|word| !word.is_empty())
        .collect();
    let slug = words.join("-");
    match py::head(&slug, 60) {
        "" => "skill".into(),
        slug => slug.into(),
    }
}

fn skill_md(query: &str, answer: &str, tool_history: &[Value], session_id: Option<&str>) -> String {
    let calls: Vec<_> = tool_history.iter().filter_map(Value::as_object).collect();
    let verbs: BTreeSet<String> = calls
        .iter()
        .filter_map(|call| call.get("tool").filter(|tool| py::truthy(tool)))
        .map(py::str)
        .collect();
    let workflow = if calls.is_empty() {
        "(answer produced without explicit tool calls)".to_owned()
    } else {
        let lines = calls.iter().enumerate().map(|(at, call)| {
            let tool = call.get("tool").map_or_else(|| "?".into(), py::str);
            let args = call.get("args").filter(|args| py::truthy(args));
            let args = args.map_or_else(|| "{}".into(), py::dumps);
            format!("{}. `{tool}` with args {}", at + 1, py::head(&args, 200))
        });
        lines.collect::<Vec<_>>().join("\n")
    };
    format!(
        "---\n\
         name: skill-{}-{}\n\
         ts: {}\n\
         source: episodic\n\
         session: {}\n\
         verbs_used: [{}]\n\
         goal: {}\n\
         ---\n\
         # Goal\n{query}\n\n\
         # Workflow\n{workflow}\n\n\
         # Outcome\n{}\n\n\
         # Re-use\n\
         This run is recorded as episodic memory; semantic-recall via \
         the knowledge table surfaces it when a similar query lands. \
         Treat as prior work, NOT fresh ground truth.\n",
        py::now() as i64,
        slug(query),
        a2a_now(),
        session_id.filter(|s| !s.is_empty()).unwrap_or("unknown"),
        verbs.into_iter().collect::<Vec<_>>().join(", "),
        py::repr_str(py::head(query, 200)),
        py::head(answer, 4000),
    )
}

/// Record an answer as an episodic skill file, unless this turn's facts are volatile. Failures are only logged.
pub fn write_skill_md_fire(
    app: &Arc<App>,
    query: &str,
    answer: &str,
    tool_history: &[Value],
    session_id: Option<&str>,
) {
    if ctx::get::<TurnVolatile>().is_some_and(|turn| turn.0) {
        info!("skill md: skipped volatile/point-in-time facts; no durable learned skill");
        return;
    }
    let config = app.part::<Settings>();
    if !config.skills_episodic_enabled {
        info!("skill md: disabled by env");
        return;
    }
    let (query, answer) = (query.trim(), answer.trim());
    if query.is_empty() || answer.is_empty() {
        info!("skill md: empty query or answer -> skip");
        return;
    }
    let write = || {
        // Python's makedirs refuses "", create_dir_all does not and the file would land in the working directory.
        if config.skills_episodic_dir.is_empty() {
            return Err(std::io::Error::other("MIOS_SKILLS_EPISODIC_DIR is empty"));
        }
        std::fs::create_dir_all(&config.skills_episodic_dir)?;
        let stamp = chrono::Local::now().format("%Y-%m-%dT%H-%M-%S");
        let path =
            Path::new(&config.skills_episodic_dir).join(format!("{stamp}-{}.md", slug(query)));
        std::fs::write(&path, skill_md(query, answer, tool_history, session_id))?;
        Ok(path)
    };
    match write() {
        Ok(path) => info!("skill md: wrote {}", path.display()),
        Err(why) => warning!("skill md write skipped: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::principal::{passport_verify, tests::keyed_app},
        memory::pg::testing::Database,
    };
    use axum::{extract::State, routing::post};
    use std::sync::Mutex;

    fn app(env: &[(&str, &str)]) -> Arc<App> {
        App::for_test("", env)
    }

    #[tokio::test]
    async fn skills_read_as_tools_arguments_and_files() {
        let rich = json!({"name": "rich é!", "body": {"params": {
            "u": {"type": "string", "description": "URL"},
            "d": {"enum": ["a"], "desc": "w", "type": ["string", "null"]},
            "l": {"type": "array", "items": {"type": "integer"}},
            "x": 3,
        }}});
        let expected = r#"{"type":"function","function":{"name":"mios_skill__rich___","description":"MiOS skill rich é!","strict":true,"parameters":{"type":"object","properties":{"u":{"type":"string","description":"URL"},"d":{"type":["string","null"],"description":"w","enum":["a"]},"l":{"type":"array","description":"value for $l","items":{"type":"integer"}},"x":{"type":"string","description":"value for $x"}},"required":["u","d","l","x"],"additionalProperties":false}},"x-mios-skill":"rich é!"}"#;
        assert_eq!(
            skill_to_openai_tool(&rich),
            serde_json::from_str::<Value>(expected).unwrap(),
            "every kind of parameter"
        );
        let value = |of: &str| json!({"type": "string", "description": format!("value for ${of}")});
        for (case, body, properties, required) in [
            (
                "listed",
                json!({"params": ["url", 1, "url"]}),
                json!({"url": value("url"), "1": value("1")}),
                json!(["url", "1", "url"]),
            ),
            (
                "body that is text",
                json!("not a dict"),
                json!({}),
                json!([]),
            ),
            (
                "parameters that are text",
                json!({"params": "oops"}),
                json!({}),
                json!([]),
            ),
        ] {
            let tool = skill_to_openai_tool(
                &json!({"name": "my skill!", "description": "does it", "body": body}),
            );
            let expected = json!({"type": "function", "function": {"name": "mios_skill__my_skill_",
                "description": "does it", "strict": true, "parameters": {"type": "object", "properties": properties,
                "required": required, "additionalProperties": false}}, "x-mios-skill": "my skill!"});
            assert_eq!(tool, expected, "{case}");
        }
        for (given, choices) in [
            (json!("ab"), Some(json!(["a", "b"]))),
            (json!({"x": 1, "y": 2}), Some(json!(["x", "y"]))),
            (json!(null), None),
            (json!(5), None),
        ] {
            let tool = skill_to_openai_tool(&json!({"body": {"params": {"p": {"enum": given}}}}));
            let spec = &tool["function"]["parameters"]["properties"]["p"];
            assert_eq!(spec.get("enum"), choices.as_ref(), "{given}");
        }

        let params = json!({"x": true, "y": 1.0, "z": null, "l": ["a", {"b": null}], "n": "it"});
        let params = params.as_object().unwrap();
        let args = json!({"a": "$x-$y$z $q", "b": ["$x"], "c": "$l", "d": "$n/page", "e": 5});
        let filled = json!({"a": "True-1.0$z $q", "b": ["$x"], "c": "['a', {'b': None}]", "d": "it/page", "e": 5});
        assert_eq!(render_args(&args, params), filled, "arguments");
        let each = |from: &Value, bind: Value| {
            let args = json!({"t": "$app $True $item $n"});
            let step = json!({"verb": "v", "args": args, "expand_from": from, "bind_as": bind});
            // Steps that are no objects are passed over, but keep their place.
            let steps = expand(&[json!("junk"), step], params)?;
            Ok(steps.into_iter().map(Value::Object).collect::<Vec<_>>())
        };
        for (case, from, bind, expected) in [
            (
                "named",
                json!("l"),
                json!("app"),
                Ok(vec!["a $True $item it", "{'b': None} $True $item it"]),
            ),
            (
                "unnamed",
                json!("l"),
                json!(null),
                Ok(vec!["$app $True a it", "$app $True {'b': None} it"]),
            ),
            (
                "no name can be `true`",
                json!("l"),
                json!(true),
                Ok(vec!["$app $True $item it"; 2]),
            ),
            (
                "a parameter that is no list",
                json!("n"),
                json!(null),
                Ok(vec![]),
            ),
            ("no such parameter", json!("none"), json!(["x"]), Ok(vec![])),
            (
                "from a list",
                json!(["l"]),
                json!(null),
                Err((1, "expand_from must name a parameter")),
            ),
            (
                "from an object",
                json!({"l": 1}),
                json!(null),
                Err((1, "expand_from must name a parameter")),
            ),
            (
                "bound to a list",
                json!("l"),
                json!(["x"]),
                Err((1, "bind_as must be a name")),
            ),
        ] {
            let step =
                |text: &str| json!({"verb": "v", "args": {"t": text}, "_expanded_from": from});
            let expected = expected.map(|texts| texts.into_iter().map(step).collect::<Vec<_>>());
            assert_eq!(each(&from, bind), expected, "{case}");
        }

        // A run is signed over the text that is stored.
        let nul = json!({"p": "a\0b"});
        for (session, stored) in [
            (Some("s\0"), json!({"session": "s\u{fffd}"})),
            (Some(""), json!({})),
            (None, json!({})),
        ] {
            let signed = signed_fields(&app(&[]), &json!(7), nul.as_object().unwrap(), session);
            let mut expected =
                json!({"started_at": "time::now()", "skill": 7, "params": {"p": "a\u{fffd}b"}});
            let fields = expected.as_object_mut().unwrap();
            fields.extend(stored.as_object().unwrap().clone());
            assert_eq!(signed, expected, "{session:?}");
        }

        let (long, cut) = (
            format!("{} b", "a".repeat(59)),
            format!("{}-", "a".repeat(59)),
        );
        for (query, expected) in [
            ("  Zxq!! Vwk__Mtp  ", "zxq-vwk-mtp"),
            ("", "skill"),
            ("é@#$%", "skill"),
            (&long, &cut),
            (&"q".repeat(200), &"q".repeat(60)),
            ("İx", "i-x"),
        ] {
            assert_eq!(slug(query), expected, "{query}");
        }
        let history = [
            json!({"tool": "b", "args": {"k": "é", "n": [1, 2.0, null]}}),
            json!("x"),
            json!({"tool": "a"}),
            json!({"args": 0}),
            json!({"tool": null}),
        ];
        let text = skill_md("it's a \"Zxq\" é\n x", "ans", &history, Some(""));
        let (head, rest) = text.split_once("\nts: ").unwrap();
        assert!(
            head.starts_with("---\nname: skill-") && head.ends_with("-it-s-a-zxq-x"),
            "{head}"
        );
        assert_eq!(rest.split_once('\n').unwrap().1, "source: episodic\nsession: unknown\nverbs_used: [a, b]\ngoal: 'it\\'s a \"Zxq\" é\\n x'\n---\n# Goal\nit's a \"Zxq\" é\n x\n\n# Workflow\n1. `b` with args {\"k\": \"\\u00e9\", \"n\": [1, 2.0, null]}\n2. `a` with args {}\n3. `?` with args {}\n4. `None` with args {}\n\n# Outcome\nans\n\n# Re-use\nThis run is recorded as episodic memory; semantic-recall via the knowledge table surfaces it when a similar query lands. Treat as prior work, NOT fresh ground truth.\n");

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("a/b");
        let folder = ("MIOS_SKILLS_EPISODIC_DIR", dir.to_str().unwrap());
        let on = app(&[folder]);
        let off = app(&[folder, ("MIOS_SKILLS_EPISODIC_ENABLED", "No")]);
        let names = || -> Vec<_> {
            let files = std::fs::read_dir(&dir).into_iter().flatten().flatten();
            files
                .map(|file| file.file_name().into_string().unwrap())
                .collect()
        };
        for (case, app, volatile, query, answer) in [
            ("switched off", &off, false, "q", "a"),
            ("no query", &on, false, " ", "a"),
            ("no answer", &on, false, "q", " "),
            (
                "facts of the moment",
                &on,
                true,
                "current reports",
                "headline",
            ),
        ] {
            ctx::scope(async {
                ctx::set(TurnVolatile(volatile));
                write_skill_md_fire(app, query, answer, &[], None);
            })
            .await;
            assert!(!dir.exists(), "{case}");
        }
        let call = json!({"tool": "render_it", "args": {"artifact": "output-1"}});
        for (query, history, session, ending, parts) in [
            (
                "qwzx vptm",
                vec![call],
                Some("s:1"),
                "-qwzx-vptm.md",
                [
                    "session: s:1\n",
                    "# Goal\nqwzx vptm\n",
                    "verbs_used: [render_it]\n",
                    "1. `render_it` with args {\"artifact\": \"output-1\"}\n",
                    "# Outcome\nresult\n",
                ],
            ),
            (
                "plain",
                vec![],
                None,
                "-plain.md",
                [
                    "session: unknown\n",
                    "# Goal\nplain\n",
                    "verbs_used: []\n",
                    "(answer produced without explicit tool calls)\n",
                    "# Outcome\nresult\n",
                ],
            ),
        ] {
            write_skill_md_fire(&on, query, "result", &history, session);
            let files: Vec<_> = names()
                .into_iter()
                .filter(|name| name.ends_with(ending))
                .collect();
            assert_eq!(files.len(), 1, "{query}: {files:?}");
            let text = std::fs::read_to_string(dir.join(&files[0])).unwrap();
            for part in parts {
                assert!(text.contains(part), "{query}: {part} is not in {text}");
            }
        }
        assert_eq!(names().len(), 2);
        // A directory that cannot be used is only logged. An empty variable would count as unset, which is the
        // machine's own directory; a quoted one is an empty name.
        let file = dir.join(&names()[0]);
        for bad in ["\"\"", file.to_str().unwrap()] {
            write_skill_md_fire(&app(&[(folder.0, bad)]), "stray", "a", &[], None);
        }
        let mut here = std::fs::read_dir(".").unwrap().flatten();
        assert!(!here.any(|f| f.file_name().to_string_lossy().ends_with("-stray.md")));
    }

    type Seen = Arc<Mutex<Vec<String>>>;

    /// An SQL endpoint that knows a few skills and one tool call, and keeps every statement it gets.
    async fn endpoint(State(seen): State<Seen>, sql: String) -> axum::Json<Value> {
        let sql = sql.split_once("; ").unwrap().1.to_owned();
        let skill = |body: Value| json!({"id": "skill:1", "status": "promoted", "body": body});
        let result = if sql.contains("ORDER BY name") {
            json!([{"name": "a"}, 3])
        } else if sql.contains("FROM skill WHERE") {
            match sql.split('"').nth(1).unwrap_or("") {
                "pipeline" => json!([skill(json!({"steps": [
                    {"verb": "lookup", "args": {"query": "$topic"}},
                    {"verb": "record", "args": {"query": "$topic", "rank": 2}}]}))]),
                "fallback" => json!([skill(json!({"mode": "try-each",
                    "steps": [{"verb": "first"}, {"verb": "second"}]}))]),
                "exhausted" => json!([skill(
                    json!({"mode": "try-each", "steps": [{"verb": "first"}]})
                )]),
                "stops" => json!([skill(
                    json!({"steps": [{"verb": "first"}, {"verb": "second"}]})
                )]),
                "throws" => json!([skill(json!({"steps": [{"verb": "throw"}]}))]),
                "missing" => {
                    json!([skill(
                        json!({"steps": [{"verb": "lookup", "args": {"q": "$need"}}]})
                    )])
                }
                "draft" => json!([{"id": "skill:2", "status": "candidate"}]),
                "empty" => json!([skill(json!({"steps": []}))]),
                "bad-body" => json!([skill(json!("text"))]),
                "bad-steps" => json!([skill(json!({"steps": "text"}))]),
                "junk-steps" => json!([skill(json!({"steps": ["bad", 123]}))]),
                "no-verb" => json!([skill(json!({"steps": [{"args": {}}]}))]),
                "separator-verb" => json!([skill(json!({"steps": [{"verb": "\u{1f} "}]}))]),
                "list-from" => json!([skill(json!({"steps": [
                    {"verb": "noop", "expand_from": ["l"]}, {"verb": "second"}]}))]),
                "bad-args" => json!([skill(json!({"steps": [{"verb": "noop", "args": "text"}]}))]),
                // A blank name is refused even when the database holds it.
                "   " => json!([skill(json!({"steps": [{"verb": "second"}]}))]),
                _ => json!([]),
            }
        } else if sql.starts_with("CREATE skill_invocation") && !sql.contains("unrecorded") {
            json!([{"id": "skill_invocation:9"}])
        } else if sql.contains("FROM tool_call") {
            json!([{"id": "tool_call:5"}])
        } else {
            json!([])
        };
        seen.lock().unwrap().push(sql);
        axum::Json(json!([{"status": "OK"}, {"status": "OK", "result": result}]))
    }

    /// Apart from the others because it needs a real PostgreSQL.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_run_is_one_signed_row_with_its_tool_calls() {
        let database = Database::with_schema("skill_run").await;
        let (keys, _) = keyed_app();
        let app = database.app(
            "[security.redact]\ntables = ['skill_invocation']",
            &[("MIOS_PASSPORT_KEY_DIR", keys.path().to_str().unwrap())],
        );
        let params = json!({"cmd": "psql password=x", "n": 1});
        let skill = json!("skill:1");
        let run = Invocation::open(&app, &skill, params.as_object().unwrap(), Some("s1")).await;
        assert_eq!(run.id, format!("skill_invocation:pg#{}", run.row.unwrap()));
        let all = "SELECT id, skill, session_id, params, success, passport, started_at IS NOT NULL AS started, \
                   ended_at IS NOT NULL AS ended FROM skill_invocation ORDER BY id";
        let row = database.rows(all).await.remove(0);
        let stored = json!({"cmd": "psql password=[REDACTED_SECRET]", "n": 1});
        let mut expected = json!({"id": run.row, "skill": "skill:1", "session_id": "s1", "params": stored,
            "success": null, "passport": row["passport"], "started": true, "ended": false});
        assert_eq!(row, expected);
        let signed =
            json!({"started_at": "time::now()", "skill": skill, "params": stored, "session": "s1"});
        let checked = passport_verify(&app, &row["passport"], Some(("skill_invocation", &signed)));
        assert_eq!(checked, (true, "ok".into()));

        // A step that is tried again keeps one edge.
        let edges = "SELECT invocation_id, tool_call_id, step_index FROM skill_tool_call";
        for step in [2, 3] {
            run.attribute(&app, &json!("tool_call:9"), step).await;
            let edge = json!({"invocation_id": run.row, "tool_call_id": "tool_call:9", "step_index": step});
            assert_eq!(database.rows(edges).await, [edge], "step {step}");
        }
        run.close(&app, true).await;
        (expected["success"], expected["ended"]) = (json!(true), json!(true));
        assert_eq!(database.rows(all).await, [expected]);

        // A run opened while the database was away has no row; its outcome still gets one.
        let away = database.app(
            "",
            &[
                ("MIOS_PORTS_PGVECTOR", "1"),
                ("MIOS_DB_URL", "http://127.0.0.1:1"),
            ],
        );
        for (at, success) in [(1, false), (2, true)] {
            let run = Invocation::open(&away, &skill, &Map::new(), None).await;
            assert!(
                run.row.is_none() && run.id.starts_with("skill_invocation:pg-"),
                "{success}: {}",
                run.id
            );
            run.close(&app, success).await;
            database
                .until("SELECT count(*) FROM skill_invocation", at + 1)
                .await;
            let row = database.rows(all).await.remove(at as usize);
            let found = json!([row["skill"], row["success"], row["session_id"]]);
            assert_eq!(found, json!(["skill:1", success, null]), "{success}");
        }
    }

    #[tokio::test]
    async fn skills_run_their_steps_and_leave_a_record() {
        let seen = Seen::default();
        let routes = axum::Router::new()
            .route("/sql", post(endpoint))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let _server = ctx::spawn_owned(async move { axum::serve(listener, routes).await });
        let app = app(&[
            ("MIOS_DB_URL", &url),
            ("MIOS_PGVECTOR_ENABLE", "false"),
            ("MIOS_PASSPORT_ENABLE", "false"),
        ]);
        let calls = Arc::new(Mutex::new(0));
        let counted = calls.clone();
        let tool = move |verb: String, args: Value| -> BoxFuture<'_, Result<Value, String>> {
            *counted.lock().unwrap() += 1;
            let done = |output: String| {
                Ok(json!({"success": true, "exit_code": 0, "output": output, "stderr": ""}))
            };
            let answer = match verb.as_str() {
                "lookup" => done(format!("found:{}", py::str(&args["query"]))),
                "first" => Ok(json!({"success": false, "exit_code": 1, "stderr": "try again"})),
                "throw" => Err("bad number".into()),
                _ => done("é".repeat(401)),
            };
            Box::pin(async move { answer })
        };
        let step = |step: i64, verb: &str, args: Value, code: i64, output: &str, stderr: &str| {
            json!({"step": step, "verb": verb, "args": args, "success": code == 0,
                "exit_code": code, "output": output, "stderr": stderr, "tainted": false,
                "taint_reason": "", "firewall_blocked": false, "hitl_blocked": false})
        };
        let long = "é".repeat(400);
        let first = step(0, "first", json!({}), 1, "", "try again");
        let failed = "step 0 (first): exit=1 stderr=try again";

        let topic = json!({"topic": "router"});
        assert_eq!(
            run(&app, "pipeline", &topic, Some("s1"), &tool).await,
            json!({"success": true, "skill": "pipeline", "steps": [
                step(0, "lookup", json!({"query": "router"}), 0, "found:router", ""),
                step(1, "record", json!({"query": "router", "rank": 2}), 0, &long, ""),
            ], "failures": [], "aborted": false})
        );
        let events = || {
            let seen = seen.lock().unwrap();
            let kept = seen.iter().filter(|sql| !sql.starts_with("CREATE event"));
            kept.cloned().collect::<Vec<_>>()
        };
        let sql = events();
        assert_eq!(sql.len(), 8, "{sql:#?}");
        assert!(sql[1].starts_with("CREATE skill_invocation SET started_at = time::now(), skill = skill:1, params = {\"topic\": \"router\"}, session = s1"));
        assert!(sql[2].contains("WHERE session = s1") && sql[2].contains("tool = \"lookup\""));
        assert_eq!(
            sql[3],
            "RELATE skill_invocation:9->emitted->tool_call:5 SET step_index = 0;"
        );
        assert_eq!(
            sql[6..],
            [
                "UPDATE skill_invocation:9 SET ended_at = time::now(), success = true;",
                "UPDATE skill:1 SET last_used_at = time::now();"
            ]
        );

        run(&app, "pipeline", &topic, Some("1; DROP"), &tool).await;
        let odd = events().split_off(sql.len());
        assert!(odd[1].contains(", session = \"1; DROP\""), "{odd:?}");
        assert!(
            odd[2].contains("WHERE session = \"1; DROP\" AND"),
            "{odd:?}"
        );

        let none = json!({});
        let second = step(1, "second", json!({}), 0, &long, "");
        let before = *calls.lock().unwrap();
        for (name, expected) in [
            (
                "fallback",
                json!({"success": true, "skill": "fallback", "steps": [&first, second], "failures": [failed],
                    "aborted": false, "winning_step": 1, "mode": "try-each"}),
            ),
            (
                "exhausted",
                json!({"success": false, "skill": "exhausted", "steps": [&first], "failures": [failed],
                    "aborted": true, "mode": "try-each"}),
            ),
            (
                "stops",
                json!({"success": false, "skill": "stops", "steps": [&first], "failures": [failed],
                    "aborted": true}),
            ),
            (
                "throws",
                json!({"success": false, "skill": "throws", "error": "bad number", "steps": [],
                    "failures": ["step 0 (throw): bad number"], "aborted": true}),
            ),
        ] {
            assert_eq!(
                run(&app, name, &none, None, &tool).await,
                expected,
                "{name}"
            );
        }
        assert!(events().last().unwrap().ends_with("success = false;"));
        assert_eq!(*calls.lock().unwrap(), before + 5);

        // None of these reaches a tool.
        let refused = |name: &str, error: &str, failures: Value| json!({"success": false, "skill": name, "error": error, "steps": [], "failures": failures});
        let malformed = |name: &str, verb: &str, why: &str| {
            json!({"success": false, "skill": name, "error": "malformed_step", "failures": [why], "aborted": true,
                "steps": [{"step": 0, "verb": verb, "success": false, "error": "malformed_step"}]})
        };
        let no_verb = "step 0: missing or invalid verb";
        let long_number = json!({"topic": [1e20]});
        for (name, expected) in [
            (
                "missing",
                json!({"success": false, "skill": "missing", "steps": [{"step": 0, "verb": "lookup",
                    "success": false, "error": "missing_params", "leftover": ["$need"]}],
                    "failures": ["step 0 (lookup): missing params ['$need']"], "aborted": true}),
            ),
            (
                "draft",
                json!({"success": false, "skill": "draft", "error": "not_promoted",
                    "status": "candidate", "steps": [], "failures": []}),
            ),
            ("unknown", refused("unknown", "not_found", json!([]))),
            ("   ", refused("   ", "not_found", json!([]))),
            ("empty", refused("empty", "empty_body", json!([]))),
            // With the whole number that this float once was.
            (
                "pipeline",
                refused("pipeline", "inexact_number", json!([INEXACT])),
            ),
            (
                "bad-body",
                refused(
                    "bad-body",
                    "malformed_body",
                    json!(["skill body must be a mapping"]),
                ),
            ),
            (
                "bad-steps",
                refused(
                    "bad-steps",
                    "malformed_body",
                    json!(["skill body.steps must be a list"]),
                ),
            ),
            (
                "junk-steps",
                refused("junk-steps", "empty_body", json!(["no executable steps"])),
            ),
            ("no-verb", malformed("no-verb", "", no_verb)),
            ("separator-verb", malformed("separator-verb", "", no_verb)),
            (
                "list-from",
                malformed(
                    "list-from",
                    "noop",
                    "step 0 (noop): expand_from must name a parameter",
                ),
            ),
            (
                "bad-args",
                malformed("bad-args", "noop", "step 0 (noop): args must be a mapping"),
            ),
        ] {
            let given = if name == "pipeline" {
                &long_number
            } else {
                &none
            };
            assert_eq!(
                run(&app, name, given, None, &tool).await,
                expected,
                "{name}"
            );
        }
        let off = self::app(&[("MIOS_SKILLS_ENABLE", "0"), ("MIOS_DB_URL", &url)]);
        let disabled = refused(
            "pipeline",
            "skills_disabled",
            json!(["skills disabled via MIOS_SKILLS_ENABLE"]),
        );
        assert_eq!(execute_skill(&off, "pipeline", &none, None).await, disabled);
        assert_eq!(*calls.lock().unwrap(), before + 5);

        // An endpoint that does not return the new record: the run still has a name, under which the rest is written.
        let (skill, params) = (json!("skill:abc"), json!({"x": "unrecorded"}));
        let run = Invocation::open(&app, &skill, params.as_object().unwrap(), None).await;
        let id = run.id.clone();
        assert!(
            run.row.is_none() && id.starts_with("skill_invocation:pg-"),
            "{id}"
        );
        let start = events().len();
        run.attribute(&app, &Value::Null, 0).await;
        run.attribute(&app, &json!("tool_call:1"), 3).await;
        run.close(&app, true).await;
        assert_eq!(
            events()[start..],
            [
                format!("RELATE {id}->emitted->tool_call:1 SET step_index = 3;"),
                format!("UPDATE {id} SET ended_at = time::now(), success = true;"),
            ]
        );

        assert_eq!(
            skill_list(&app, "all", Some("mi\"ned"), 5).await,
            [json!({"name": "a"})],
            "listed skills"
        );
        let sql = events().pop().unwrap();
        assert!(sql.ends_with(r#"FROM skill WHERE source = "mi\"ned" ORDER BY name LIMIT 5;"#));
    }
}
