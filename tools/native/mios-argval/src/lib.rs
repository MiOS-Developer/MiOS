// AI-hint: Native port of mios_argval.py: reject verb args outside the SSOT [verbs.<tool>.params.<arg>].enum, byte-identical to the Python message.
// AI-related: usr/lib/mios/agent-pipe/mios_argval.py, usr/share/mios/mios.toml
//! Pure core operates on `serde_json::Value` (catalog, synonyms, args) so the
//! Python shim passes JSON text across the boundary. Python `repr`/`str` of the
//! JSON-shaped values is reproduced in [`py_repr`] / [`py_str`].
use serde_json::Value;

mod pyrepr;
pub use pyrepr::{py_repr, py_str};

#[cfg(feature = "python")]
mod pymod;

fn nonempty(v: &Value) -> Option<Value> {
    match v {
        Value::Null => None,
        Value::Array(a) => (!a.is_empty()).then(|| v.clone()),
        _ => {
            let s = py_str(v);
            (!s.trim().is_empty()).then(|| Value::String(s))
        }
    }
}

/// `_arg_with_synonyms`: canonical name first, then declared aliases; `Value::String("")` when none.
pub fn arg_with_synonyms(synonyms: &Value, tool: &str, canonical: &str, args: &Value) -> Value {
    let Some(map) = args.as_object() else {
        return Value::String(String::new());
    };
    if let Some(v) = map.get(canonical).and_then(nonempty) {
        return v;
    }
    if let Some(aliases) = synonyms
        .get(tool)
        .and_then(|t| t.get(canonical))
        .and_then(Value::as_array)
    {
        for alias in aliases {
            if let Some(v) = alias.as_str().and_then(|a| map.get(a)).and_then(nonempty) {
                return v;
            }
        }
    }
    Value::String(String::new())
}

/// `_validate_enum_args`: `None` when every supplied arg is allowed, else the reject message.
pub fn validate_enum_args(
    catalog: &Value,
    synonyms: &Value,
    tool: &str,
    args: &Value,
) -> Option<String> {
    if args.as_object().is_none_or(|m| m.is_empty()) {
        return None;
    }
    let params = catalog.get(tool)?.get("params")?.as_object()?;
    for (argname, argcfg) in params {
        let Some(enum_) = argcfg.get("enum").and_then(Value::as_array) else {
            continue;
        };
        if enum_.is_empty() {
            continue;
        }
        let val = arg_with_synonyms(synonyms, tool, argname, args);
        if val == Value::String(String::new()) {
            continue;
        }
        let allowed: Vec<String> = enum_.iter().map(py_str).collect();
        let ok = matches!(&val, Value::String(s) if allowed.contains(s));
        if !ok {
            let list = allowed
                .iter()
                .map(|a| py_repr(&Value::String(a.clone())))
                .collect::<Vec<_>>()
                .join(", ");
            return Some(format!(
                "verb {} arg {}={} is not allowed (mios.toml [verbs.{}.params.{}].enum). Re-issue with one of: [{}].",
                py_repr(&Value::String(tool.into())),
                py_repr(&Value::String(argname.clone())),
                py_repr(&val),
                tool,
                argname,
                list
            ));
        }
    }
    None
}
