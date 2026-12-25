// AI-hint: Skills of the datastore: reads them, shows them as function tools, runs their steps with a record of each run, and writes finished answers down as episodic skill files.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/skills.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs, src/mios-rs/mios-agent-pipe/src/federation/http_caps.rs
use crate::{
    app::App,
    ctx, db,
    dbwrite::{db_write, pg_mirror, Create},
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
                py::dumps(&json!(verb))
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
            sql += &format!(", session = {session}");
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

    #[test]
    fn a_skill_becomes_a_strict_function_tool() {
        let tool = skill_to_openai_tool(&json!({"name": "rich é!", "body": {"params": {
            "u": {"type": "string", "description": "URL"},
            "d": {"enum": ["a"], "desc": "w", "type": ["string", "null"]},
            "l": {"type": "array", "items": {"type": "integer"}},
            "x": 3,
        }}}));
        let expected = r#"{"type":"function","function":{"name":"mios_skill__rich___","description":"MiOS skill rich é!","strict":true,"parameters":{"type":"object","properties":{"u":{"type":"string","description":"URL"},"d":{"type":["string","null"],"description":"w","enum":["a"]},"l":{"type":"array","description":"value for $l","items":{"type":"integer"}},"x":{"type":"string","description":"value for $x"}},"required":["u","d","l","x"],"additionalProperties":false}},"x-mios-skill":"rich é!"}"#;
        assert_eq!(tool, serde_json::from_str::<Value>(expected).unwrap());
        let listed = skill_to_openai_tool(&json!({"body": {"params": ["u", 1, "u"]}}));
        assert_eq!(
            listed["function"]["parameters"]["required"],
            json!(["u", "1", "u"])
        );
        for (given, choices) in [
            (json!("ab"), json!(["a", "b"])),
            (json!({"x": 1, "y": 2}), json!(["x", "y"])),
            (json!(null), Value::Null),
            (json!(5), Value::Null),
        ] {
            let tool = skill_to_openai_tool(&json!({"body": {"params": {"p": {"enum": given}}}}));
            let spec = &tool["function"]["parameters"]["properties"]["p"];
            assert_eq!(spec["enum"], choices);
            assert_eq!(spec.get("enum").is_some(), choices.is_array());
        }
        for body in [json!("not a dict"), json!({"params": "oops"})] {
            let tool = skill_to_openai_tool(&json!({"name": "bad", "body": body}));
            assert_eq!(tool["function"]["parameters"]["required"], json!([]));
        }
    }

    #[test]
    fn parameters_fill_the_arguments_and_repeat_steps() {
        let params = json!({"x": true, "y": 1.0, "z": null, "l": ["a", {"b": null}], "n": "it"});
        let args = json!({"a": "$x-$y$z $q", "b": ["$x"], "c": "$l", "d": "$n"});
        assert_eq!(
            render_args(&args, params.as_object().unwrap()),
            json!({"a": "True-1.0$z $q", "b": ["$x"], "c": "['a', {'b': None}]", "d": "it"})
        );
        let steps = [
            json!({"verb": "v", "args": {"t": "$app $n"}, "expand_from": "l", "bind_as": "app"}),
            json!({"verb": "none", "expand_from": "n"}),
            json!("junk"),
        ];
        let params = params.as_object().unwrap();
        let steps = json!(expand(&steps, params).unwrap());
        assert_eq!(steps.as_array().unwrap().len(), 2);
        assert_eq!(steps[0]["args"], json!({"t": "a it"}));
        assert_eq!(steps[1]["args"], json!({"t": "{'b': None} it"}));
        assert_eq!(steps[0].get("bind_as"), None);

        let each = |from: Value, bind: Value| {
            let args = json!({"t": "$True $item"});
            let step = json!({"verb": "v", "args": args, "expand_from": from, "bind_as": bind});
            expand(&[json!("junk"), step], params).map(|steps| steps.len())
        };
        assert_eq!(each(json!("l"), json!(null)), Ok(2));
        for from in [json!(["l"]), json!({"l": 1})] {
            let refused = Err((1, "expand_from must name a parameter"));
            assert_eq!(each(from, json!(null)), refused);
        }
        let refused = Err((1, "bind_as must be a name"));
        assert_eq!(each(json!("l"), json!(["x"])), refused);
        assert_eq!(each(json!("none"), json!(["x"])), Ok(0));
        let step = json!({"args": {"t": "$True $item"}, "expand_from": "l", "bind_as": true});
        let unfilled = json!(expand(&[step], params).unwrap());
        assert_eq!(unfilled[0]["args"], json!({"t": "$True $item"}));
    }

    #[test]
    fn a_run_is_signed_over_the_text_that_is_stored() {
        let app = App::for_test("", &[]);
        let params = json!({"p": "a\0b"});
        let params = params.as_object().unwrap();
        assert_eq!(
            signed_fields(&app, &json!(7), params, Some("s\0")),
            json!({"started_at": "time::now()", "skill": 7, "params": {"p": "a\u{fffd}b"}, "session": "s\u{fffd}"})
        );
        assert!(signed_fields(&app, &json!(7), params, Some(""))
            .get("session")
            .is_none());
    }

    #[test]
    fn slugs_are_file_names() {
        let long = format!("{} b", "a".repeat(59));
        for (query, expected) in [
            ("  Zxq!! Vwk__Mtp  ", "zxq-vwk-mtp"),
            ("é@#", "skill"),
            (&long, &format!("{}-", "a".repeat(59))),
            ("İx", "i-x"),
        ] {
            assert_eq!(slug(query), expected);
        }
    }

    #[test]
    fn a_skill_file_reads_as_the_python_wrote_it() {
        let history = [
            json!({"tool": "b", "args": {"k": "é", "n": [1, 2.0, null]}}),
            json!("x"),
            json!({"tool": "a"}),
            json!({"args": 0}),
            json!({"tool": null}),
        ];
        let text = skill_md("it's a \"Zxq\" é\n x", "ans", &history, Some(""));
        let (head, rest) = text.split_once("\nts: ").unwrap();
        let (_, rest) = rest.split_once('\n').unwrap();
        assert!(head.starts_with("---\nname: skill-") && head.ends_with("-it-s-a-zxq-x"));
        assert_eq!(rest, "source: episodic\nsession: unknown\nverbs_used: [a, b]\ngoal: 'it\\'s a \"Zxq\" é\\n x'\n---\n# Goal\nit's a \"Zxq\" é\n x\n\n# Workflow\n1. `b` with args {\"k\": \"\\u00e9\", \"n\": [1, 2.0, null]}\n2. `a` with args {}\n3. `?` with args {}\n4. `None` with args {}\n\n# Outcome\nans\n\n# Re-use\nThis run is recorded as episodic memory; semantic-recall via the knowledge table surfaces it when a similar query lands. Treat as prior work, NOT fresh ground truth.\n");
    }

    #[tokio::test]
    async fn only_lasting_answers_become_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("a/b");
        let dir_text = dir.to_str().unwrap();
        let on = app(&[("MIOS_SKILLS_EPISODIC_DIR", dir_text)]);
        let off = app(&[
            ("MIOS_SKILLS_EPISODIC_DIR", dir_text),
            ("MIOS_SKILLS_EPISODIC_ENABLED", "No"),
        ]);
        write_skill_md_fire(&off, "q", "a", &[], None);
        write_skill_md_fire(&on, " ", "a", &[], None);
        ctx::scope(async {
            ctx::set(TurnVolatile(true));
            write_skill_md_fire(&on, "q", "a", &[], None);
        })
        .await;
        assert!(!dir.exists());
        write_skill_md_fire(&on, "qwzx vptm", "result", &[], Some("s:1"));
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        let name = files[0].file_name().into_string().unwrap();
        assert!(name.ends_with("-qwzx-vptm.md"), "{name}");
        let text = std::fs::read_to_string(files[0].path()).unwrap();
        assert!(text.contains("session: s:1\n") && text.contains("# Outcome\nresult\n"));
        // A directory that cannot be used is only logged.
        let file = files[0].path();
        // An empty variable would count as unset, which is the machine's own directory; a quoted one is an empty name.
        for bad in ["\"\"", file.to_str().unwrap()] {
            let bad = app(&[("MIOS_SKILLS_EPISODIC_DIR", bad)]);
            write_skill_md_fire(&bad, "stray", "a", &[], None);
        }
        let here = std::fs::read_dir(".").unwrap().flatten();
        assert!(!here
            .into_iter()
            .any(|f| f.file_name().to_string_lossy().ends_with("-stray.md")));
    }

    #[tokio::test]
    async fn disabled_skills_and_blank_names_are_refused() {
        let off = app(&[("MIOS_SKILLS_ENABLE", "0")]);
        assert_eq!(
            execute_skill(&off, "x", &json!({}), None).await,
            json!({"success": false, "skill": "x", "error": "skills_disabled", "steps": [],
                "failures": ["skills disabled via MIOS_SKILLS_ENABLE"]})
        );
        assert_eq!(
            execute_skill(&app(&[]), "  ", &json!({}), None).await,
            json!({"success": false, "skill": "  ", "error": "not_found", "steps": [], "failures": []})
        );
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
                _ => json!([]),
            }
        } else if sql.starts_with("CREATE skill_invocation") {
            json!([{"id": "skill_invocation:9"}])
        } else if sql.contains("FROM tool_call") {
            json!([{"id": "tool_call:5"}])
        } else {
            json!([])
        };
        seen.lock().unwrap().push(sql);
        axum::Json(json!([{"status": "OK"}, {"status": "OK", "result": result}]))
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_run_with_a_secret_is_signed_as_it_is_stored() {
        let database = Database::with_schema("skill_run").await;
        let (keys, _) = keyed_app();
        let app = database.app(
            "[security.redact]\ntables = ['skill_invocation']",
            &[("MIOS_PASSPORT_KEY_DIR", keys.path().to_str().unwrap())],
        );
        let params = json!({"cmd": "psql password=x", "n": 1});
        let skill = json!("skill:1");
        Invocation::open(&app, &skill, params.as_object().unwrap(), Some("s1")).await;
        let rows = database.rows("SELECT params, passport FROM skill_invocation");
        let row = rows.await.remove(0);
        assert_eq!(row["params"]["cmd"], "psql password=[REDACTED_SECRET]");
        let stored = json!({"started_at": "time::now()", "skill": skill, "params": row["params"],
                            "session": "s1"});
        let signed = Some(("skill_invocation", &stored));
        let checked = passport_verify(&app, &row["passport"], signed);
        assert_eq!(checked, (true, "ok".into()));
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

        let none = json!({});
        let second = step(1, "second", json!({}), 0, &long, "");
        assert_eq!(
            run(&app, "fallback", &none, None, &tool).await,
            json!({"success": true, "skill": "fallback", "steps": [first, second],
                "failures": [failed], "aborted": false, "winning_step": 1, "mode": "try-each"})
        );
        assert_eq!(
            run(&app, "exhausted", &none, None, &tool).await,
            json!({"success": false, "skill": "exhausted", "steps": [first],
                "failures": [failed], "aborted": true, "mode": "try-each"})
        );
        assert_eq!(
            run(&app, "stops", &none, None, &tool).await,
            json!({"success": false, "skill": "stops", "steps": [first],
                "failures": [failed], "aborted": true})
        );
        let thrown = run(&app, "throws", &none, None, &tool).await;
        assert_eq!(
            (&thrown["success"], &thrown["error"]),
            (&json!(false), &json!("bad number"))
        );
        assert!(events().last().unwrap().ends_with("success = false;"));

        let before = *calls.lock().unwrap();
        assert_eq!(
            run(&app, "missing", &none, None, &tool).await,
            json!({"success": false, "skill": "missing", "steps": [{"step": 0, "verb": "lookup",
                "success": false, "error": "missing_params", "leftover": ["$need"]}],
                "failures": ["step 0 (lookup): missing params ['$need']"], "aborted": true})
        );
        assert_eq!(
            run(&app, "draft", &none, None, &tool).await,
            json!({"success": false, "skill": "draft", "error": "not_promoted",
                "status": "candidate", "steps": [], "failures": []})
        );
        for (name, error) in [
            ("unknown", "not_found"),
            ("empty", "empty_body"),
            ("bad-body", "malformed_body"),
            ("bad-steps", "malformed_body"),
            ("junk-steps", "empty_body"),
            ("no-verb", "malformed_step"),
            ("separator-verb", "malformed_step"),
            ("list-from", "malformed_step"),
            ("bad-args", "malformed_step"),
        ] {
            let got = run(&app, name, &none, None, &tool).await;
            assert_eq!(
                (&got["success"], &got["error"]),
                (&json!(false), &json!(error)),
                "{name}"
            );
        }
        assert_eq!(*calls.lock().unwrap(), before);

        assert_eq!(
            skill_list(&app, "all", Some("mi\"ned"), 5).await,
            [json!({"name": "a"})]
        );
        let sql = events().pop().unwrap();
        assert!(sql.ends_with(r#"FROM skill WHERE source = "mi\"ned" ORDER BY name LIMIT 5;"#));
    }
}
