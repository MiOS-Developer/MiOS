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
    use serde_json::json;

    fn cmd(template: &str, args: Value) -> Option<String> {
        let app = App::for_test("", &[("SET", "'a b'"), ("BLANK", "")]);
        render(&app, &json!({"t": {"x": ["alias"]}}), "t", template, &args)
    }

    #[test]
    fn every_placeholder_form_renders_as_the_python_did() {
        for (template, args, line) in [
            (
                "echo {x}",
                json!({"x": "hello world"}),
                "echo 'hello world'",
            ),
            ("echo {x} end", json!({}), "echo '' end"),
            ("echo {x!}", json!({"alias": 7}), "echo 7"),
            ("echo {x=fall back}", json!({}), "echo 'fall back'"),
            ("echo {x=}", json!({"x": null}), "echo ''"),
            ("echo {x=no}", json!({"x": true}), "echo True"),
            ("echo {x=$SET:no}", json!({}), "echo 'a b'"),
            ("echo {x=$BLANK:no}", json!({}), "echo ''"),
            ("echo {x=$UNSET:$HOME}", json!({}), "echo '$HOME'"),
            (
                "cmd{x? -f } z",
                json!({"x": ["a", "b c"]}),
                "cmd -f a 'b c' z",
            ),
            ("cmd{x?}", json!({"x": "v"}), "cmd v"),
            ("cmd{x?-f}{y*}", json!({"x": " "}), "cmd"),
            (
                "cmd{x*}",
                json!({"x": ["a", null, "", 1.5]}),
                "cmd a None '' 1.5",
            ),
            (
                "a {1x} ${} {x-y} {x}",
                json!({"x": "v"}),
                "a {1x} ${} {x-y} v",
            ),
        ] {
            assert_eq!(cmd(template, args).as_deref(), Some(line), "{template}");
        }
        assert_eq!(cmd("echo {x!}", json!({"x": "  "})), None);
        assert_eq!(cmd("{x*} ", json!({})), None);
        assert_eq!(cmd("echo {x}", json!("text")), None);
        assert_eq!(
            template_to_cmd(&App::for_test("", &[]), "t", "", &json!({})),
            None
        );
    }

    #[test]
    fn a_shell_reads_every_value_back_as_one_word() {
        let bad = [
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
        let line = cmd("printf '%s\\0' {x} {y=}", json!({"x": bad})).unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", &line])
            .output()
            .unwrap();
        let words = String::from_utf8(out.stdout).unwrap();
        let mut expected = bad.to_vec();
        expected.push("");
        assert_eq!(words.split_terminator('\0').collect::<Vec<_>>(), expected);
    }
}
