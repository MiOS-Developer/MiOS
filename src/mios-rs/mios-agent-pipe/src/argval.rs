// AI-hint: Looks up a verb's arguments by name or synonym and checks them against the values mios.toml allows.
// AI-related: usr/lib/mios/agent-pipe/mios_argval.py
use crate::{app::App, py, routing::verbcatalog::VerbCatalog};
use serde_json::Value;
use std::sync::Arc;

/// The first non-empty value under the argument's own name or a synonym: a list as it is, anything else as a string; `""` when none.
pub fn arg_with_synonyms(app: &Arc<App>, tool: &str, canonical: &str, args: &Value) -> Value {
    lookup(
        &app.part::<VerbCatalog>().verb_arg_synonyms,
        tool,
        canonical,
        args,
    )
}

/// `arg_with_synonyms` for a caller that holds the synonyms already.
pub(crate) fn lookup(synonyms: &Value, tool: &str, canonical: &str, args: &Value) -> Value {
    let aliases = synonyms[tool][canonical].as_array().into_iter().flatten();
    std::iter::once(canonical)
        .chain(aliases.filter_map(Value::as_str))
        .find_map(|name| match args.get(name)? {
            Value::Null => None,
            Value::Array(rows) if rows.is_empty() => None,
            list @ Value::Array(_) => Some(list.clone()),
            value => Some(py::str(value))
                .filter(|s| !strip(s).is_empty())
                .map(Value::from),
        })
        .unwrap_or_else(|| "".into())
}

/// `text.strip()`, which also takes the four separator controls for space.
pub(crate) fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// The refusal text when an argument is outside its declared `enum`.
pub fn validate_enum_args(app: &Arc<App>, tool: &str, args: &Value) -> Option<String> {
    let catalog = app.part::<VerbCatalog>();
    refusal(&catalog.verbs, &catalog.verb_arg_synonyms, tool, args)
}

fn refusal(verbs: &Value, synonyms: &Value, tool: &str, args: &Value) -> Option<String> {
    args.as_object().filter(|args| !args.is_empty())?;
    for (name, spec) in verbs[tool]["params"].as_object()? {
        let Some(allowed) = spec["enum"].as_array().filter(|rows| !rows.is_empty()) else {
            continue;
        };
        let value = lookup(synonyms, tool, name, args);
        let allowed: Vec<Value> = allowed.iter().map(|v| py::str(v).into()).collect();
        if value != "" && !allowed.contains(&value) {
            return Some(format!(
                "verb {} arg {}={} is not allowed (mios.toml [verbs.{tool}.params.{name}].enum). \
                 Re-issue with one of: {}.",
                py::repr_str(tool),
                py::repr_str(name),
                py::repr(&value),
                py::repr(&allowed.into())
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn values_are_found_and_refused_in_the_python_words() {
        let verbs = json!({
            "v": {"params": {
                "n": {"type": "integer"},
                "mode": {"enum": ["foo", "it's", 2]},
                "level": {"enum": ["1", "2"]},
                "note": "free",
            }},
            "net": {"params": {"proto": {"enum": ["tcp", "udp"]}}},
        });
        let synonyms = json!({"v": {"mode": ["m", "type"]}});
        for (tool, args, found) in [
            ("v", json!({"type": "c", "m": "b", "mode": "a"}), json!("a")),
            ("v", json!({"m": "bar"}), json!("bar")),
            ("v", json!({"type": "foo"}), json!("foo")),
            (
                "v",
                json!({"mode": " \x1f", "m": [], "type": 1.0}),
                json!("1.0"),
            ),
            ("v", json!({"mode": null, "m": [1, ""]}), json!([1, ""])),
            ("v", json!({"mode": false}), json!("False")),
            ("v", json!({"other": "x"}), json!("")),
            ("w", json!({"m": "b"}), json!("")),
        ] {
            assert_eq!(
                lookup(&synonyms, tool, "mode", &args),
                found,
                "{tool} {args}"
            );
        }

        let refused = |arg: &str, allowed: &str| {
            let (tool, name) = if arg.starts_with("'proto'") {
                ("net", "proto")
            } else {
                ("v", arg.split('\'').nth(1).unwrap())
            };
            Some(format!(
                "verb '{tool}' arg {arg} is not allowed (mios.toml [verbs.{tool}.params.{name}].enum). \
                 Re-issue with one of: {allowed}."
            ))
        };
        let modes = r#"['foo', "it's", '2']"#;
        for (tool, args, refusal) in [
            (
                "v",
                json!({"mode": "restart"}),
                refused("'mode'='restart'", modes),
            ),
            ("v", json!({"m": "baz"}), refused("'mode'='baz'", modes)),
            ("v", json!({"type": "baz"}), refused("'mode'='baz'", modes)),
            (
                "v",
                json!({"mode": "it's ok"}),
                refused("'mode'=\"it's ok\"", modes),
            ),
            // A list is never one of the allowed values, even when each element is.
            (
                "v",
                json!({"mode": ["foo"]}),
                refused("'mode'=['foo']", modes),
            ),
            (
                "v",
                json!({"mode": ["foo", "x"]}),
                refused("'mode'=['foo', 'x']", modes),
            ),
            (
                "v",
                json!({"level": 3}),
                refused("'level'='3'", "['1', '2']"),
            ),
            (
                "v",
                json!({"level": true}),
                refused("'level'='True'", "['1', '2']"),
            ),
            (
                "net",
                json!({"proto": "icmp\n"}),
                refused(r"'proto'='icmp\n'", "['tcp', 'udp']"),
            ),
            ("net", json!({"proto": "tcp"}), None),
            ("net", json!({"proto": "  "}), None),
            ("v", json!({"mode": "foo"}), None),
            ("v", json!({"mode": 2}), None),
            ("v", json!({"mode": ""}), None),
            ("v", json!({"n": 9}), None),
            ("v", json!({"note": "whatever"}), None),
            ("v", json!({}), None),
            ("v", json!([1]), None),
            ("unknown", json!({"mode": "baz"}), None),
        ] {
            assert_eq!(
                super::refusal(&verbs, &synonyms, tool, &args),
                refusal,
                "{tool} {args}"
            );
        }
    }
}
