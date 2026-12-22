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
    fn the_own_name_wins_then_the_first_alias_with_a_value() {
        let synonyms = json!({"v": {"mode": ["m", "type"]}});
        let get = |args: Value| lookup(&synonyms, "v", "mode", &args);
        assert_eq!(get(json!({"type": "c", "m": "b", "mode": "a"})), "a");
        assert_eq!(get(json!({"mode": " \x1f", "m": [], "type": 1.0})), "1.0");
        assert_eq!(get(json!({"mode": null, "m": [1, ""]})), json!([1, ""]));
        assert_eq!(get(json!({"mode": false})), "False");
        assert_eq!(get(json!({"other": "x"})), "");
        assert_eq!(lookup(&synonyms, "w", "mode", &json!({"m": "b"})), "");
    }

    #[test]
    fn a_value_outside_the_enum_is_refused_in_the_python_words() {
        let verbs = json!({"v": {"params": {"n": {"type": "integer"},
            "mode": {"enum": ["foo", "it's", 2]}, "note": "free"}}});
        let synonyms = json!({"v": {"mode": ["m"]}});
        let check = |tool: &str, args: Value| refusal(&verbs, &synonyms, tool, &args);
        assert_eq!(
            check("v", json!({"m": "baz"})).unwrap(),
            "verb 'v' arg 'mode'='baz' is not allowed (mios.toml [verbs.v.params.mode].enum). \
             Re-issue with one of: ['foo', \"it's\", '2']."
        );
        // A list is never one of the allowed values, even when each element is.
        assert!(check("v", json!({"mode": ["foo"]}))
            .unwrap()
            .contains("'mode'=['foo'] is not"));
        for fine in [
            json!({"mode": 2}),
            json!({"mode": ""}),
            json!({"n": 9}),
            json!({}),
            json!([1]),
        ] {
            assert_eq!(check("v", fine.clone()), None, "{fine}");
        }
        assert_eq!(check("unknown", json!({"mode": "baz"})), None);
    }
}
