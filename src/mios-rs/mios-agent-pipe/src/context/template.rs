// AI-hint: Renders a verb's command template from mios.toml into the shell line the broker runs, quoting every value.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/template.py
use crate::{
    app::App, argval, kernel::config::env_str, py, routing::verbcatalog::VerbCatalog, warning,
};
use regex::Regex;
use serde_json::Value;
use std::sync::{Arc, LazyLock};

/// `{arg}`, `{arg!}` required, `{arg*}` and `{arg?FLAG}` left out when empty, `{arg=default}`.
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{([a-zA-Z_]\w*)(?:(=|\?|!|\*)([^}]*))?\}")
        .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
});

/// None when the template is empty, a required `{arg!}` is missing or the line comes out blank.
pub fn template_to_cmd(app: &Arc<App>, tool: &str, template: &str, args: &Value) -> Option<String> {
    if template.is_empty() {
        return None;
    }
    render(
        app,
        &app.part::<VerbCatalog>().verb_arg_synonyms,
        tool,
        template,
        args,
    )
}

fn render(app: &App, synonyms: &Value, tool: &str, template: &str, args: &Value) -> Option<String> {
    let mut line = String::new();
    let mut done = 0;
    for found in PLACEHOLDER.captures_iter(template) {
        if !args.is_object() {
            warning!("verb template render failed for {tool}: the arguments are not an object");
            return None;
        }
        let part = |n: usize| found.get(n).map_or("", |m| m.as_str());
        let (whole, op, rest) = (found.get(0)?, part(2), part(3));
        line.push_str(&template[done..whole.start()]);
        done = whole.end();
        let value = argval::lookup(synonyms, tool, part(1), args);
        match (op, value == "") {
            ("!", true) => return None,
            ("*" | "?", true) => {}
            ("=", true) => line.push_str(&quote(&match rest.strip_prefix('$') {
                Some(variable) => {
                    let (name, fallback) = variable.split_once(':').unwrap_or((variable, ""));
                    env_str(app, name, fallback)
                }
                None => rest.to_owned(),
            })),
            ("*" | "?", false) => {
                let flag = if op == "?" { argval::strip(rest) } else { "" };
                for word in [flag, &quoted(&value)] {
                    if !word.is_empty() {
                        line.push(' ');
                        line.push_str(word);
                    }
                }
            }
            _ => line.push_str(&quoted(&value)),
        }
    }
    line.push_str(&template[done..]);
    Some(argval::strip(&line).to_owned()).filter(|line| !line.is_empty())
}

/// A list becomes one shell word per element.
fn quoted(value: &Value) -> String {
    match value {
        Value::Array(rows) => {
            let words: Vec<String> = rows.iter().map(|v| quote(&py::str(v))).collect();
            words.join(" ")
        }
        value => quote(&py::str(value)),
    }
}

/// `shlex.quote(text)`
fn quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::compact::testing::Server,
        memory::pg::testing::Database,
        routing::run_template::{capture_run_template, load_run_templates},
    };
    use serde_json::json;

    #[test]
    fn every_placeholder_form_renders_and_every_value_stays_one_word() {
        let app = App::for_test("", &[("SET", "'a b'"), ("BLANK", "")]);
        let cmd = |template: &str, args: &Value| {
            render(&app, &json!({"t": {"x": ["alias"]}}), "t", template, args)
        };
        #[rustfmt::skip]
        let cases = [
            ("echo {x}", json!({"x": "hello world"}), Some("echo 'hello world'")),
            ("echo {x}", json!({"x": "foo bar"}), Some("echo 'foo bar'")),
            ("echo {x}", json!({"x": "`whoami`"}), Some("echo '`whoami`'")),
            ("echo {x}", json!({"x": "line1\nline2"}), Some("echo 'line1\nline2'")),
            ("echo {x} end", json!({}), Some("echo '' end")),
            ("echo {x}", json!("text"), None),
            ("cmd --files {x}", json!({"x": ["file1.txt", "file2.txt"]}),
                Some("cmd --files file1.txt file2.txt")),
            ("a {1x} ${} {x-y} {x}", json!({"x": "v"}), Some("a {1x} ${} {x-y} v")),
            ("echo {x!}", json!({"x": "hello"}), Some("echo hello")),
            ("echo {x!}", json!({"alias": 7}), Some("echo 7")),
            ("echo {x!}", json!({"x": "  "}), None),
            ("echo {x!}", json!({"x": ""}), None),
            ("echo {x!}", json!({}), None),
            ("echo {x=fall back}", json!({}), Some("echo 'fall back'")),
            ("echo {x=fallback}", json!({}), Some("echo fallback")),
            ("echo {x=$UNSET:fallback}", json!({}), Some("echo fallback")),
            ("echo {x=fallback}", json!({"x": "hello"}), Some("echo hello")),
            ("echo {x=}", json!({"x": null}), Some("echo ''")),
            ("echo {x=no}", json!({"x": true}), Some("echo True")),
            ("echo {x=$SET:no}", json!({}), Some("echo 'a b'")),
            ("echo {x=$SET:no}", json!({"x": "$HOME"}), Some("echo '$HOME'")),
            ("echo {x=$BLANK:no}", json!({}), Some("echo ''")),
            ("echo {x=$UNSET:$HOME}", json!({}), Some("echo '$HOME'")),
            ("cmd{x?-f}", json!({"x": "value"}), Some("cmd -f value")),
            ("cmd{x? -f } z", json!({"x": ["a", "b c"]}), Some("cmd -f a 'b c' z")),
            ("cmd{x?}", json!({"x": "v"}), Some("cmd v")),
            ("cmd{x?-f}{y*}", json!({"x": " "}), Some("cmd")),
            ("cmd{x*}", json!({"x": "single"}), Some("cmd single")),
            ("cmd{x*}", json!({"x": ["a", null, "", 1.5]}), Some("cmd a None '' 1.5")),
            ("cmd{x*}", json!({"x": ["a", "b", "c"]}), Some("cmd a b c")),
            ("cmd{x*}", json!({}), Some("cmd")),
            ("cmd{x?-f}", json!({}), Some("cmd")),
            ("{x*} ", json!({}), None),
            ("cmd {req!} {opt?-f} {dflt=val} {splat*}",
                json!({"req": "r_val", "opt": "o_val", "splat": ["s1", "s2"]}),
                Some("cmd r_val  -f o_val val  s1 s2")),
        ];
        for (template, args, line) in cases {
            let label = format!("{template} with {args}");
            assert_eq!(cmd(template, &args).as_deref(), line, "{label}");
        }
        assert_eq!(template_to_cmd(&app, "t", "", &json!({})), None, "empty");

        // What a shell reads back.
        let mut words = vec![
            "$(id)",
            ";rm -rf /",
            "`id`",
            "a\nb",
            "it's \"q\"",
            "\\",
            "*",
            "~",
            "\u{e9}",
        ];
        let line = cmd("printf '%s\\0' {x} {y=}", &json!({"x": words})).unwrap();
        let shell = std::process::Command::new("sh")
            .args(["-c", &line])
            .output();
        let read = String::from_utf8(shell.unwrap().stdout).unwrap();
        words.push("");
        assert_eq!(read.split_terminator('\0').collect::<Vec<_>>(), words);
    }

    /// The stored run templates: their Python tests stand with those of the command templates.
    #[tokio::test]
    async fn run_templates_are_stored_by_shape_and_read_newest_first() {
        const LOAD: &str = "SELECT intent, intent_key, dag, class, ts FROM run_template WHERE \
             intent_key IS NOT NULL AND intent_key <> '' ORDER BY ts DESC LIMIT 500;";
        let start = |status: u16| {
            Server::start(move |_, sql| {
                let count = if sql.contains("SELECT") { 40 } else { 0 };
                let rows: Vec<Value> = (0..count)
                    .map(|i| json!({"intent": format!("turn {i}"), "dag": {"nodes": [{"id": 1}]}}))
                    .collect();
                (status, json!([{ "result": rows }]).to_string())
            })
        };
        let app = |toml: &str, server: &Server| {
            let env = [("MIOS_PGVECTOR_ENABLE", "0"), ("MIOS_DB_URL", &server.url)];
            App::for_test(toml, &env)
        };
        let server = start(200).await;
        let stored = app("", &server);
        let search = |id: u8| json!({"id": id, "tool": "web_search"});
        let after = |id: u8, tool: &str, on: u8| json!({"id": id, "tool": tool, "deps": [on]});
        #[rustfmt::skip]
        let plans = [
            ("two steps", json!([search(1), after(2, "summarize", 1)]), "5f2bda5d60380027"),
            ("other ids and order", json!([after(9, "summarize", 8), search(8)]), "5f2bda5d60380027"),
            ("no edge", json!([search(1), {"id": 2, "tool": "summarize"}]), "a5c708bf5f0146ff"),
            ("another tool", json!([search(1), after(2, "open_url", 1)]), "d01c6938133532dd"),
            ("in a session", json!([search(1)]), "711b59ad53d2d09e"),
            ("no intent", json!([{"id": 1, "tool": "x"}]), "58b790975a43e593"),
        ];
        for (label, nodes, class) in plans {
            let mut dag = json!({"summary": label, "nodes": nodes});
            let (intent, key) = match label {
                "no intent" => ("", ""),
                _ => (
                    "search the web for the latest linux kernel CVEs and summarise the top three",
                    "7ab9c6f6115a49fc",
                ),
            };
            if !intent.is_empty() {
                dag["intent"] = intent.into();
            }
            let session = (label == "in a session").then_some("sess1");
            capture_run_template(&stored, &dag, session);
            let summary = format!("summary = \"{label}\"");
            let sql = server.until("/sql", &summary).await;
            for part in [
                format!("CREATE run_template SET ts = time::now(), class = \"{class}\", "),
                format!(" intent = \"{intent}\", intent_key = \"{key}\""),
            ] {
                assert!(sql.contains(&part), "{label}: {part} is not in {sql}");
            }
            let linked = sql.ends_with(", session = sess1;");
            assert_eq!(linked, session.is_some(), "{label}: {sql}");
        }
        let writes = server.asked("/sql").len();
        let empty = json!({"summary": "s", "nodes": []});
        capture_run_template(&stored, &empty, Some("sess1"));
        for (limit, count) in [(7, 7), (0, 40)] {
            let rows = load_run_templates(&stored, limit).await;
            assert_eq!(rows.len(), count, "limit {limit}");
            assert_eq!(rows[0]["intent"], "turn 0", "limit {limit}");
        }
        let sent = server.asked("/sql");
        // Only the two reads followed: a plan without nodes was not stored.
        assert_eq!(sent.len(), writes + 2);
        for sql in &sent[writes..] {
            assert_eq!(sql.split_once("; ").unwrap().1, LOAD);
        }

        let failing = start(500).await;
        let rows = load_run_templates(&app("", &failing), 5).await;
        assert!(rows.is_empty(), "a failed read");
        assert_eq!(failing.asked("/sql").len(), 1);

        let unused = start(200).await;
        let off = app("[run_template]\nenable = false\n", &unused);
        let dag = json!({"summary": "s", "nodes": [search(1)]});
        capture_run_template(&off, &dag, Some("s"));
        assert!(load_run_templates(&off, 5).await.is_empty());
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(unused.asked("/sql").is_empty(), "switched off");
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn run_templates_keep_their_session_in_postgres() {
        let database = Database::with_schema("run_template").await;
        let app = database.app("", &[]);
        for (summary, session) in [("in a session", Some("sess1")), ("alone", None)] {
            let dag = json!({"summary": summary, "intent": "a turn", "nodes": [{"id": 1}]});
            capture_run_template(&app, &dag, session);
            let of = format!("FROM run_template WHERE summary = '{summary}'");
            database.until(&format!("SELECT count(*) {of}"), 1).await;
            let rows = database.rows(&format!("SELECT session_id {of}")).await;
            assert_eq!(rows, [json!({"session_id": session})], "{summary}");
        }
        assert_eq!(load_run_templates(&app, 5).await.len(), 2);
    }
}
