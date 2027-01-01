// AI-hint: Runs a named workflow file of typed steps, each an allowlisted command or a verb, in order or in parallel groups.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/conductor.py, usr/share/mios/conductor
mod yaml;

use std::{
    collections::{BTreeMap, HashSet},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock},
    time::Duration,
};

use futures_util::future::{join_all, BoxFuture};
use minijinja::{
    value::{Enumerator, Object},
    AutoEscape, Environment, ErrorKind, UndefinedBehavior,
};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::{
    access::sandbox,
    app::{App, Part},
    ctx, dispatch,
    kernel::config,
    py, warning,
};

static SAFE_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").ok());

/// What the conductor reads once and keeps for the life of the server.
struct Conductor {
    dir: PathBuf,
    /// Seconds one command may run; 0 or less is no limit.
    step_timeout: f64,
    /// Absolute paths a step may run.
    commands: HashSet<String>,
}

impl Part for Conductor {
    fn build(app: &App) -> Self {
        let table = config::toml_section(app, "orchestration");
        let commands = table["conductor_allowed_exec_commands"].as_array();
        Conductor {
            dir: "/usr/share/mios/conductor".into(),
            step_timeout: config::cfg_num(
                app,
                &table,
                "MIOS_CONDUCTOR_STEP_TIMEOUT",
                "conductor_step_timeout",
                300.0,
            ),
            commands: commands
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|path| path.starts_with('/'))
                .map(str::to_owned)
                .collect(),
        }
    }
}

enum Step {
    Exec(Vec<String>),
    Verb(String, Value),
}

/// Checks one step's fields: nothing unknown, nothing converted, and only what its action uses.
fn read_step(raw: &Value) -> Result<Step, String> {
    let fields = raw
        .as_object()
        .ok_or("Input should be a valid dictionary or instance of StepSpec")?;
    let text = |key: &str, least: usize| -> Result<Option<&str>, String> {
        let Some(value) = fields.get(key) else {
            return Ok(None);
        };
        let text = value.as_str().ok_or("Input should be a valid string")?;
        if text.len() < least {
            return Err("String should have at least 1 character".into());
        }
        if py::len(text) > 128 {
            return Err("String should have at most 128 characters".into());
        }
        Ok(Some(text))
    };
    text("name", 1)?.ok_or("Field required")?;
    let exec = match fields.get("action").ok_or("Field required")?.as_str() {
        Some("exec") => true,
        Some("verb") => false,
        _ => return Err("Input should be 'exec' or 'verb'".into()),
    };
    let argv: Vec<String> = match fields.get("argv") {
        None => Vec::new(),
        Some(Value::Array(rows)) if rows.len() > 64 => {
            return Err(format!(
                "List should have at most 64 items after validation, not {}",
                rows.len()
            ))
        }
        Some(Value::Array(rows)) => rows
            .iter()
            .map(|row| row.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or("Input should be a valid string")?,
        Some(_) => return Err("Input should be a valid list".into()),
    };
    let verb = text("verb", 0)?.unwrap_or("");
    let args = match fields.get("args") {
        None => json!({}),
        Some(args @ Value::Object(_)) => args.clone(),
        Some(_) => return Err("Input should be a valid dictionary".into()),
    };
    let known = ["name", "action", "argv", "verb", "args"];
    if !fields.keys().all(|key| known.contains(&key.as_str())) {
        return Err("Extra inputs are not permitted".into());
    }
    if exec {
        if argv.is_empty() {
            return Err("Value error, exec action requires a non-empty argv".into());
        }
        if argv.iter().any(|argument| argument.contains('\0')) {
            return Err("Value error, argv entries must not contain NUL characters".into());
        }
        if !verb.is_empty() {
            return Err("Value error, exec action must not define verb".into());
        }
        return Ok(Step::Exec(argv));
    }
    if verb.is_empty() {
        return Err("Value error, verb action requires a verb".into());
    }
    if !argv.is_empty() {
        return Err("Value error, verb action must not define argv".into());
    }
    Ok(Step::Verb(verb.to_owned(), args))
}

fn failed(error: impl Into<String>) -> Value {
    json!({"success": false, "output": "", "error": error.into()})
}

async fn run_exec(app: &Arc<App>, argv: &[String]) -> Value {
    let conductor = app.part::<Conductor>();
    let Some((program, arguments)) = argv.split_first() else {
        return failed("exec action requires a non-empty argv");
    };
    if !conductor.commands.contains(program) {
        let program = py::repr_str(program);
        return failed(format!("command {program} is not allowlisted"));
    }
    let child = tokio::process::Command::new(program)
        .args(arguments)
        .env_clear()
        .envs(sandbox::sanitize_child_env(app.env()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let child = match child {
        Ok(child) => child,
        Err(why) => return failed(format!("cannot start {}: {why}", py::repr_str(program))),
    };
    let budget = conductor.step_timeout;
    let limit = Duration::try_from_secs_f64(budget).unwrap_or(Duration::MAX);
    let work = child.wait_with_output();
    let ended = if budget > 0.0 {
        match tokio::time::timeout(limit, work).await {
            Ok(ended) => ended,
            Err(_) => {
                let budget = py::str(&json!(budget));
                return failed(format!("step exceeded the {budget}s budget and was killed"));
            }
        }
    } else {
        work.await
    };
    match ended {
        Ok(ended) => json!({
            "success": ended.status.success(),
            "output": String::from_utf8_lossy(&ended.stdout),
            "error": sandbox::redact_secret_text(&String::from_utf8_lossy(&ended.stderr)),
            "returncode": ended.status.code().or(ended.status.signal().map(|signal| -signal)),
        }),
        Err(why) => failed(format!("lost {}: {why}", py::repr_str(program))),
    }
}

async fn run_step(app: &Arc<App>, raw: &Value, session_id: Option<&str>) -> Value {
    let result = match read_step(raw) {
        Err(why) => failed(format!("invalid step: {why}")),
        Ok(Step::Exec(argv)) => run_exec(app, &argv).await,
        Ok(Step::Verb(verb, args)) => {
            match dispatch::dispatch_mios_verb(app, &verb, &args, session_id).await {
                Ok(result @ Value::Object(_)) => result,
                Ok(_) => failed("verb dispatcher returned an invalid result"),
                Err(why) => {
                    warning!("conductor step {} failed: {why}", py::repr(&raw["name"]));
                    failed(why)
                }
            }
        }
    };
    let name = raw.get("name").cloned().unwrap_or(Value::Null);
    json!({"step": name, "result": result})
}

fn succeeded(row: &Value) -> bool {
    py::truthy(&row["result"]["success"])
}

fn truthy_or(step: &Value, key: &str, default: bool) -> bool {
    step.get(key).map_or(default, py::truthy)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&#39;")
        .replace('"', "&#34;")
}

/// A mapping whose keys keep the order they were given in.
#[derive(Debug)]
struct Ordered(Vec<(minijinja::Value, minijinja::Value)>);

impl Object for Ordered {
    fn get_value(self: &Arc<Self>, key: &minijinja::Value) -> Option<minijinja::Value> {
        let found = self.0.iter().find(|(own, _)| own == key)?;
        Some(found.1.clone())
    }
    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.0.iter().map(|(key, _)| key.clone()).collect())
    }
}

fn template_value(value: &Value) -> minijinja::Value {
    match value {
        Value::Object(rows) => {
            let rows = rows
                .iter()
                .map(|(key, value)| (key.into(), template_value(value)));
            minijinja::Value::from_object(Ordered(rows.collect()))
        }
        Value::Array(rows) => rows.iter().map(template_value).collect::<Vec<_>>().into(),
        other => minijinja::Value::from_serialize(other),
    }
}

/// A template value as Python prints it, escaped unless it was marked safe. What an `if` without an
/// `else` leaves out is empty.
fn shown(value: &minijinja::Value) -> Result<String, minijinja::Error> {
    if value.is_undefined() {
        return Ok(String::new());
    }
    let text = match serde_json::to_value(value) {
        Ok(Value::Null) if !value.is_none() => {
            let why = "a number is not finite";
            return Err(minijinja::Error::new(ErrorKind::InvalidOperation, why));
        }
        Ok(value) => py::str(&value),
        Err(_) => value.to_string(),
    };
    Ok(if value.is_safe() { text } else { escape(&text) })
}

/// JSON as the Python filter writes it: keys sorted, and nothing that HTML would read as markup.
fn to_json(value: &minijinja::Value) -> Result<minijinja::Value, minijinja::Error> {
    let mut value = serde_json::to_value(value)
        .map_err(|why| minijinja::Error::new(ErrorKind::BadSerialization, why.to_string()))?;
    value.sort_all_objects();
    let text = py::dumps(&value)
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\'', "\\u0027");
    Ok(minijinja::Value::from_safe_string(text))
}

fn render(source: &str, params: &Map<String, Value>) -> Result<String, String> {
    let mut environment = Environment::new();
    environment.set_undefined_behavior(UndefinedBehavior::Strict);
    environment.set_auto_escape_callback(|_| AutoEscape::Html);
    environment.set_formatter(|out, _, value| out.write_str(&shown(value)?).map_err(Into::into));
    for name in ["e", "escape"] {
        environment.add_filter(name, |value: &minijinja::Value| {
            shown(value).map(minijinja::Value::from_safe_string)
        });
    }
    environment.add_filter("tojson", to_json);
    let params: BTreeMap<&str, minijinja::Value> = params
        .iter()
        .map(|(key, value)| (key.as_str(), template_value(value)))
        .collect();
    environment
        .render_str(source, params)
        .map_err(|why| why.to_string())
}

/// The workflow's file; a name or link that leads out of the workflow directory is refused.
fn workflow_path(dir: &Path, workflow: &str) -> Result<Option<PathBuf>, String> {
    let name = workflow.trim();
    if !SAFE_NAME.as_ref().is_some_and(|safe| safe.is_match(name)) {
        let name = py::repr_str(workflow);
        return Err(format!("invalid workflow name: {name}"));
    }
    let found = (dir.canonicalize(), dir.join(format!("{name}.yaml")));
    let (Ok(root), Ok(path)) = (found.0, found.1.canonicalize()) else {
        return Ok(None);
    };
    if !path.starts_with(root) {
        let (name, dir) = (py::repr_str(name), dir.display());
        return Err(format!("workflow {name} resolves outside {dir}"));
    }
    Ok(Some(path))
}

/// The steps of the workflow file rendered with `params`.
fn read_workflow(dir: &Path, workflow: &str, params: &Value) -> Result<Vec<Value>, String> {
    let path =
        workflow_path(dir, workflow)?.ok_or_else(|| format!("Workflow {workflow} not found."))?;
    let source = std::fs::read_to_string(path).map_err(|why| why.to_string())?;
    let empty = Map::new();
    let params = match params {
        Value::Object(params) => params,
        other if !py::truthy(other) => &empty,
        _ => return Err("workflow parameters must be a mapping".into()),
    };
    match yaml::load(&render(&source, params)?)?.get_mut("steps") {
        Some(Value::Array(steps)) => Ok(std::mem::take(steps)),
        _ => Err("workflow steps must be a list".into()),
    }
}

/// Runs the steps into `results`; Ok tells whether all of them succeeded.
async fn run_steps(
    app: &Arc<App>,
    steps: &[Value],
    session_id: Option<&str>,
    results: &mut Vec<Value>,
) -> Result<bool, String> {
    let mut all_ok = true;
    for step in steps {
        let (rows, stops) = if truthy_or(step, "parallel", false) {
            let Some(group) = step.get("steps").and_then(Value::as_array) else {
                return Err("parallel steps must be a list".into());
            };
            let runs = group
                .iter()
                .map(|step| ctx::scope(run_step(app, step, session_id)));
            (join_all(runs).await, truthy_or(step, "fail_fast", false))
        } else {
            (
                vec![run_step(app, step, session_id).await],
                truthy_or(step, "fail_fast", true),
            )
        };
        let ok = rows.iter().all(succeeded);
        results.extend(rows);
        all_ok &= ok;
        if !ok && stops {
            break;
        }
    }
    Ok(all_ok)
}

/// `params` is the object the workflow template is rendered with (null counts as empty).
/// Failures are reported in the returned `{"success", "workflow", "results", "error"}` object.
pub fn execute_conductor_workflow<'a>(
    app: &'a Arc<App>,
    workflow_name: &'a str,
    params: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let mut results = Vec::new();
        let conductor = app.part::<Conductor>();
        let (name, given) = (workflow_name.to_owned(), params.clone());
        let read =
            tokio::task::spawn_blocking(move || read_workflow(&conductor.dir, &name, &given));
        let ended = match read.await {
            Ok(Ok(steps)) => run_steps(app, &steps, session_id, &mut results).await,
            Ok(Err(why)) => Err(why),
            Err(_) => Err("the workflow could not be read".into()),
        };
        match ended {
            Ok(success) => {
                json!({"success": success, "workflow": workflow_name, "results": results})
            }
            Err(why) => {
                let session = session_id.unwrap_or("None");
                let workflow = py::repr_str(workflow_name);
                warning!("conductor workflow {workflow} failed (session={session}): {why}");
                json!({"success": false, "workflow": workflow_name, "results": results, "error": why})
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    const SMOKE: &str = include_str!("../../../../../usr/share/mios/conductor/test-workflow.yaml");

    #[test]
    fn settings_steps_and_templates_are_read_as_in_python() {
        let table = "[orchestration]\nconductor_step_timeout = 7\nconductor_allowed_exec_commands = [\"/a\", \"b\", 3]";
        let env = [("MIOS_CONDUCTOR_STEP_TIMEOUT", "2.5")];
        for (toml, env, timeout, commands) in [
            (table, &[][..], 7.0, &["/a"][..]),
            (table, &env[..], 2.5, &["/a"][..]),
            ("", &[][..], 300.0, &[][..]),
        ] {
            let part = App::for_test(toml, env).part::<Conductor>();
            let commands = commands.iter().map(|c| c.to_string()).collect();
            assert_eq!(
                (part.step_timeout, &part.commands),
                (timeout, &commands),
                "{toml} {env:?}"
            );
        }

        for (fields, why) in [
            (json!({}), "Field required"),
            (json!({"name": "a"}), "Field required"),
            (
                json!({"name": ""}),
                "String should have at least 1 character",
            ),
            (
                json!({"name": "x".repeat(129), "action": "exec"}),
                "String should have at most 128 characters",
            ),
            (
                json!({"name": "a", "action": ["exec"]}),
                "Input should be 'exec' or 'verb'",
            ),
            (
                json!({"name": "a", "action": "exec", "cmd": "printf ok"}),
                "Extra inputs are not permitted",
            ),
            (
                json!({"name": "a", "action": "exec"}),
                "Value error, exec action requires a non-empty argv",
            ),
            (
                json!({"name": "a", "action": "exec", "argv": ["q", 3]}),
                "Input should be a valid string",
            ),
            (
                json!({"name": "a", "action": "exec", "argv": vec!["q"; 65]}),
                "List should have at most 64 items after validation, not 65",
            ),
            (
                json!({"name": "a", "action": "exec", "argv": ["q", "\0"]}),
                "Value error, argv entries must not contain NUL characters",
            ),
            (
                json!({"name": "a", "action": "exec", "argv": ["/usr/bin/printf", "bad\0arg"]}),
                "Value error, argv entries must not contain NUL characters",
            ),
            (
                json!({"name": "a", "action": "exec", "argv": ["q"], "verb": "v"}),
                "Value error, exec action must not define verb",
            ),
            (
                json!({"name": "a", "action": "verb"}),
                "Value error, verb action requires a verb",
            ),
            (
                json!({"name": "a", "action": "verb", "verb": "v", "argv": ["x"]}),
                "Value error, verb action must not define argv",
            ),
            (
                json!({"name": "a", "action": "verb", "verb": "v", "args": null}),
                "Input should be a valid dictionary",
            ),
            (
                json!(3),
                "Input should be a valid dictionary or instance of StepSpec",
            ),
        ] {
            assert_eq!(read_step(&fields).err().as_deref(), Some(why), "{fields}");
        }
        let verb = json!({"name": "a", "action": "verb", "verb": "v", "args": {"k": 1}});
        assert!(
            matches!(read_step(&verb), Ok(Step::Verb(v, args)) if v == "v" && args == json!({"k": 1}))
        );
        let argv = ["/usr/bin/printf", "%s", "left;right"];
        let exec = json!({"name": "a", "action": "exec", "argv": argv});
        assert!(matches!(read_step(&exec), Ok(Step::Exec(given)) if given == argv));

        let params = json!({"a": "/x/<b>&\"'", "b": true, "n": null, "f": 1.0, "l": ["p", "q'"], "d": {"k": 1}, "o": {"z": 1, "a": "é"}});
        let params = params.as_object().unwrap();
        for (source, want) in [
            ("{{a}}\n", Some("/x/&lt;b&gt;&amp;&#34;&#39;")),
            ("{{a|safe}}", Some("/x/<b>&\"'")),
            ("{{a|e}}", Some("/x/&lt;b&gt;&amp;&#34;&#39;")),
            (
                "{{b}} {{n}} {{f}} {{l}} {{d.k}}",
                Some("True None 1.0 [&#39;p&#39;, &#34;q&#39;&#34;] 1"),
            ),
            (
                "{% if zz is defined %}1{% endif %}{% for x in l %}{{x}},{% endfor %}",
                Some("p,q&#39;,"),
            ),
            (
                "{{l|join('-')}} {{a|upper}} {{zz|default('q')}}",
                Some("p-q&#39; /X/&lt;B&gt;&amp;&#34;&#39; q"),
            ),
            ("{% set q = a %}{{q}}", Some("/x/&lt;b&gt;&amp;&#34;&#39;")),
            (
                "{% for k in o %}{{k}}{{',' if not loop.last}}{% endfor %}",
                Some("z,a"),
            ),
            (
                "{{o|tojson}} {{a|tojson}}",
                Some(r#"{"a": "\u00e9", "z": 1} "/x/\u003cb\u003e\u0026\"\u0027""#),
            ),
            ("{{zz}}", None),
            ("{{d.zz}}", None),
            ("{% include 'x' %}", None),
            ("{{ d.__class__ }}", None),
            ("{{ 1 / 0 }}", None),
            ("{% if %}", None),
        ] {
            assert_eq!(render(source, params).ok().as_deref(), want, "{source}");
        }
    }

    #[tokio::test]
    async fn workflows_run_stop_and_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let late = dir.path().join("late");
        let slow = format!(
            "steps: [{{name: slow, action: exec, argv: [/bin/sh, -c, 'sleep 1; : > {}']}}]",
            late.display()
        );
        let mixed = r#"
steps:
- {name: marked, action: exec, argv: [/usr/bin/printf], fail_fast: false}
- {name: literal, action: exec, argv: [/usr/bin/printf, "%s", "left;right {{ word }}"]}
- parallel: true
  steps:
  - {name: absent, action: exec, argv: [/missing]}
  - {name: denied, action: exec, argv: [/usr/bin/id]}
- name: shell
  action: exec
  argv: [/bin/sh, -c, 'printf "$PLAIN$GH_TOKEN$MIOS_PORTAL_PASSWORD"; [ -e /proc/$$/fd/OPEN ] || printf " closed"; echo "Authorization: Bearer conductor-secret" >&2; kill -9 $$']
- {name: never, action: exec, argv: [/usr/bin/printf, x]}
"#;
        let fails = r#"
steps:
- {name: step1, action: exec, argv: [/usr/bin/printf, "step 1\n"]}
- name: parallel_group
  parallel: true
  fail_fast: true
  steps:
  - {name: step2a, action: exec, argv: [/usr/bin/printf, "step 2a\n"]}
  - {name: step2b_fail, action: exec, argv: [/bin/sh, -c, "exit 1"]}
- {name: step3_skipped, action: exec, argv: [/usr/bin/printf, "step 3\n"]}
"#;
        // A step inherits no file this process has open.
        let outside = tempfile::NamedTempFile::new().unwrap();
        let mixed = &mixed.replace("OPEN", &outside.as_file().as_raw_fd().to_string());
        for (name, text) in [
            ("flat", "a: 1"),
            ("asks", "steps: [{{ what }}]"),
            ("group", "steps:\n- parallel: true\n  steps: 3"),
            ("test-workflow", SMOKE),
            ("mixed", mixed),
            ("slow", &slow),
            ("fails", fails),
        ] {
            std::fs::write(dir.path().join(format!("{name}.yaml")), text).unwrap();
        }
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link.yaml")).unwrap();
        let conductor = |step_timeout| {
            let app = App::for_test(
                "",
                &[
                    ("PLAIN", "kept"),
                    ("GH_TOKEN", "conductor-secret"),
                    ("MIOS_PORTAL_PASSWORD", "conductor-secret"),
                ],
            );
            let commands = ["/usr/bin/printf", "/bin/sh", "/missing"];
            app.preset(Conductor {
                dir: dir.path().to_owned(),
                step_timeout,
                commands: commands.map(str::to_owned).into(),
            });
            app
        };
        let app = conductor(5.0);
        let run = |name, params| {
            let app = &app;
            async move { execute_conductor_workflow(app, name, &params, None).await }
        };

        for (name, params, why) in [
            ("../flat", json!({}), "invalid workflow name: '../flat'"),
            ("", json!({}), "invalid workflow name: ''"),
            ("none", json!({}), "Workflow none not found."),
            ("link", json!({}), "resolves outside"),
            ("flat", json!(null), "workflow steps must be a list"),
            ("flat", json!([1]), "parameters must be a mapping"),
            ("asks", json!({}), "undefined"),
            ("group", json!({}), "parallel steps must be a list"),
        ] {
            let result = run(name, params).await;
            assert_eq!(result["success"], json!(false), "{name} {result}");
            assert_eq!(result["results"], json!([]), "{name} {result}");
            let error = result["error"].as_str().unwrap();
            assert!(error.contains(why), "{name} {result}");
        }

        let done = |step: &str, output: &str| json!({"step": step, "result": {"success": true, "output": output, "error": "", "returncode": 0}});
        assert_eq!(
            run("test-workflow", json!({})).await,
            json!({"success": true, "workflow": "test-workflow", "results": [done("step1", "step 1\n"), done("step2a", "step 2a\n"), done("step2b", "step 2b\n")]})
        );

        // A failure stops a workflow unless the step allows it.
        let result = run("mixed", json!({"word": "a"})).await;
        let rows = result["results"].as_array().unwrap();
        let names: Vec<_> = rows.iter().map(|row| &row["step"]).collect();
        assert_eq!(names, ["marked", "literal", "absent", "denied", "shell"]);
        assert_eq!(result["success"], json!(false));
        assert_eq!(rows[1], done("literal", "left;right a"));
        for (row, key, value) in [
            (
                0,
                "error",
                json!("invalid step: Extra inputs are not permitted"),
            ),
            (
                3,
                "error",
                json!("command '/usr/bin/id' is not allowlisted"),
            ),
            (4, "output", json!("kept closed")),
            (4, "returncode", json!(-9)),
        ] {
            assert_eq!(rows[row]["result"][key], value, "{}", rows[row]);
        }
        let error = rows[4]["result"]["error"].as_str().unwrap();
        assert!(!error.contains("conductor-secret"), "{error}");
        assert!(error.contains("[REDACTED]"), "{error}");

        let failed = json!({"success": false, "output": "", "error": "", "returncode": 1});
        assert_eq!(
            run("fails", json!({})).await,
            json!({"success": false, "workflow": "fails", "results": [
                done("step1", "step 1\n"), done("step2a", "step 2a\n"), {"step": "step2b_fail", "result": failed}]}),
            "a group that fails fast ends the workflow"
        );

        // A step over its budget is killed.
        let result = execute_conductor_workflow(&conductor(0.2), "slow", &json!({}), None).await;
        assert_eq!(
            result["results"][0]["result"]["error"],
            json!("step exceeded the 0.2s budget and was killed")
        );
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!late.exists());
    }
}
