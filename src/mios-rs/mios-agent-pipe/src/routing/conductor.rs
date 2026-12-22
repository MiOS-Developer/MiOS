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

    const SMOKE: &str = include_str!("../../../../../usr/share/mios/conductor/test-workflow.yaml");

    fn workflows(files: &[(&str, &str)], timeout: f64) -> (Arc<App>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(format!("{name}.yaml")), text).unwrap();
        }
        let app = App::for_test("", &[("PLAIN", "kept"), ("GH_TOKEN", "conductor-secret")]);
        app.preset(Conductor {
            dir: dir.path().to_owned(),
            step_timeout: timeout,
            commands: ["/usr/bin/printf", "/bin/sh", "/missing"]
                .map(str::to_owned)
                .into(),
        });
        (app, dir)
    }

    async fn run(app: &Arc<App>, name: &str, params: Value) -> Value {
        execute_conductor_workflow(app, name, &params, None).await
    }

    #[test]
    fn settings_come_from_the_environment_then_the_orchestration_table() {
        let table = "[orchestration]\nconductor_step_timeout = 7\nconductor_allowed_exec_commands = [\"/a\", \"b\", 3]";
        let part = App::for_test(table, &[]).part::<Conductor>();
        assert_eq!(
            (part.step_timeout, &part.commands),
            (7.0, &HashSet::from(["/a".into()]))
        );
        let part =
            App::for_test(table, &[("MIOS_CONDUCTOR_STEP_TIMEOUT", "2.5")]).part::<Conductor>();
        assert_eq!(part.step_timeout, 2.5);
        let part = App::for_test("", &[]).part::<Conductor>();
        assert_eq!((part.step_timeout, part.commands.len()), (300.0, 0));
    }

    #[test]
    fn steps_take_only_the_fields_their_action_uses() {
        let long = "x".repeat(129);
        for (raw, why) in [
            (
                json!(3),
                "Input should be a valid dictionary or instance of StepSpec",
            ),
            (json!({}), "Field required"),
            (
                json!({"name": ""}),
                "String should have at least 1 character",
            ),
            (
                json!({"name": long, "action": "exec"}),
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
        ] {
            assert_eq!(read_step(&raw).err().as_deref(), Some(why), "{raw}");
        }
        let verb = json!({"name": "a", "action": "verb", "verb": "v", "args": {"k": 1}});
        assert!(
            matches!(read_step(&verb), Ok(Step::Verb(v, args)) if v == "v" && args == json!({"k": 1}))
        );
    }

    #[test]
    fn templates_render_and_escape_as_jinja_does() {
        let params = json!({"a": "/x/<b>&\"'", "b": true, "n": null, "f": 1.0, "l": ["p", "q'"], "d": {"k": 1}, "o": {"z": 1, "a": "é"}});
        let params = params.as_object().unwrap();
        for (source, want) in [
            ("{{a}}\n", "/x/&lt;b&gt;&amp;&#34;&#39;"),
            ("{{a|safe}}", "/x/<b>&\"'"),
            ("{{a|e}}", "/x/&lt;b&gt;&amp;&#34;&#39;"),
            (
                "{{b}} {{n}} {{f}} {{l}} {{d.k}}",
                "True None 1.0 [&#39;p&#39;, &#34;q&#39;&#34;] 1",
            ),
            (
                "{% if zz is defined %}1{% endif %}{% for x in l %}{{x}},{% endfor %}",
                "p,q&#39;,",
            ),
            (
                "{{l|join('-')}} {{a|upper}} {{zz|default('q')}}",
                "p-q&#39; /X/&lt;B&gt;&amp;&#34;&#39; q",
            ),
            ("{% set q = a %}{{q}}", "/x/&lt;b&gt;&amp;&#34;&#39;"),
            (
                "{% for k in o %}{{k}}{{',' if not loop.last}}{% endfor %}",
                "z,a",
            ),
            (
                "{{o|tojson}} {{a|tojson}}",
                r#"{"a": "\u00e9", "z": 1} "/x/\u003cb\u003e\u0026\"\u0027""#,
            ),
        ] {
            assert_eq!(render(source, params).as_deref(), Ok(want), "{source}");
        }
        for source in [
            "{{zz}}",
            "{{d.zz}}",
            "{% include 'x' %}",
            "{{ d.__class__ }}",
            "{{ 1 / 0 }}",
            "{% if %}",
        ] {
            assert!(render(source, params).is_err(), "{source}");
        }
    }

    #[tokio::test]
    async fn unusable_workflows_are_refused() {
        let (app, dir) = workflows(
            &[
                ("flat", "a: 1"),
                ("asks", "steps: [{{ what }}]"),
                ("group", "steps:\n- parallel: true\n  steps: 3"),
            ],
            5.0,
        );
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link.yaml")).unwrap();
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
            let result = run(&app, name, params).await;
            assert_eq!(
                (&result["success"], &result["results"]),
                (&json!(false), &json!([]))
            );
            assert!(result["error"].as_str().unwrap().contains(why), "{result}");
        }
    }

    #[tokio::test]
    async fn the_shipped_workflow_runs_its_steps_and_groups() {
        let (app, _dir) = workflows(&[("test-workflow", SMOKE)], 5.0);
        let done = |step: &str, output: &str| json!({"step": step, "result": {"success": true, "output": output, "error": "", "returncode": 0}});
        assert_eq!(
            run(&app, "test-workflow", json!({})).await,
            json!({"success": true, "workflow": "test-workflow", "results": [done("step1", "step 1\n"), done("step2a", "step 2a\n"), done("step2b", "step 2b\n")]})
        );
    }

    #[tokio::test]
    async fn failures_stop_a_workflow_unless_a_step_allows_them() {
        let steps = r#"
steps:
- {name: marked, action: exec, argv: [/usr/bin/printf], fail_fast: false}
- {name: literal, action: exec, argv: [/usr/bin/printf, "%s", "left;right {{ word }}"]}
- parallel: true
  steps:
  - {name: absent, action: exec, argv: [/missing]}
  - {name: denied, action: exec, argv: [/usr/bin/id]}
- name: shell
  action: exec
  argv: [/bin/sh, -c, 'printf "$PLAIN$GH_TOKEN"; echo "Authorization: Bearer conductor-secret" >&2; kill -9 $$']
- {name: never, action: exec, argv: [/usr/bin/printf, x]}
"#;
        let (app, _dir) = workflows(&[("w", steps)], 5.0);
        let result = run(&app, "w", json!({"word": "a"})).await;
        let rows = result["results"].as_array().unwrap();
        let names: Vec<_> = rows
            .iter()
            .map(|row| row["step"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["marked", "literal", "absent", "denied", "shell"]);
        assert_eq!(result["success"], json!(false));
        assert_eq!(
            rows[0]["result"]["error"],
            json!("invalid step: Extra inputs are not permitted")
        );
        assert_eq!(rows[1]["result"]["output"], json!("left;right a"));
        assert_eq!(
            rows[3]["result"]["error"],
            json!("command '/usr/bin/id' is not allowlisted")
        );
        let shell = &rows[4]["result"];
        assert_eq!(
            (&shell["output"], &shell["returncode"]),
            (&json!("kept"), &json!(-9))
        );
        assert!(!shell["error"]
            .as_str()
            .unwrap()
            .contains("conductor-secret"));
    }

    #[tokio::test]
    async fn a_step_over_its_budget_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("late");
        let steps = format!(
            "steps: [{{name: slow, action: exec, argv: [/bin/sh, -c, 'sleep 1; : > {}']}}]",
            mark.display()
        );
        let (app, _dir) = workflows(&[("w", &steps)], 0.2);
        let result = run(&app, "w", json!({})).await;
        assert_eq!(
            result["results"][0]["result"]["error"],
            json!("step exceeded the 0.2s budget and was killed")
        );
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!mark.exists());
    }
}
