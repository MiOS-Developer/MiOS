// AI-hint: Projects the verb catalog into the committed tools manifest and the agent card into the served OASF agent manifest.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, usr/libexec/mios/mios-ai-manifest-gen
use crate::{app::App, kernel::config::env_str, py};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
};

pub(super) type Table = Map<String, Value>;

/// `value or {}`, an error when that is not a table.
pub(super) fn table<'a>(value: &'a Value, what: &str) -> Result<&'a Table, String> {
    static EMPTY: LazyLock<Table> = LazyLock::new(Table::new);
    match value {
        Value::Object(rows) => Ok(rows),
        other if !py::truthy(other) => Ok(&EMPTY),
        _ => Err(format!("{what} is not a table")),
    }
}

/// `str(spec.get(key, default))`
pub(super) fn text(spec: &Table, key: &str, default: &str) -> String {
    spec.get(key).map_or_else(|| default.to_owned(), py::str)
}

pub(super) fn read_toml(path: &str) -> Result<Value, String> {
    let body = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    // The error's own text would quote the offending line, which may hold a password.
    let data: toml::Value = toml::from_str(&body).map_err(|e| {
        let at = e.span().and_then(|span| body.get(..span.start));
        let line = at.map_or(1, |before| before.matches('\n').count() + 1);
        format!("{path}: line {line}: {}", e.message())
    })?;
    Ok(py::from_toml(&data))
}

/// The `[verbs.*]` entries with a `section`; the others are the configurator's buttons.
pub(super) fn sectioned_verbs(data: &Value) -> Value {
    data["verbs"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, spec)| spec.get("section").is_some())
        .map(|(name, spec)| (name.clone(), spec.clone()))
        .collect::<Table>()
        .into()
}

/// `{name: spec}` of the `[verbs.*]` entries that have a `section`; an unreadable or invalid file is an error.
pub fn load_verbs_from_toml(_app: &Arc<App>, toml_path: &str) -> Result<Value, String> {
    read_toml(toml_path).map(|data| sectioned_verbs(&data))
}

/// The committed tools manifest (version "v1") for a `{name: spec}` verb catalog, in a stable order.
pub fn project_verb_catalog(catalog: &Value) -> Value {
    let verbs: BTreeMap<_, _> = catalog.as_object().into_iter().flatten().collect();
    let data: Vec<Value> = verbs
        .into_iter()
        .filter_map(|(name, spec)| Some(verb_entry(name, table(spec, name).ok()?)))
        .collect();
    json!({
        "object": "mios.verb.catalog",
        "version": "v1",
        "registry_kind": "verb-catalog",
        "generated": true,
        "source": "/usr/share/mios/mios.toml#[verbs.*]",
        "count": data.len(),
        "data": data,
    })
}

fn verb_entry(name: &str, spec: &Table) -> Value {
    let stripped = |key: &str| {
        let value = spec.get(key).map(py::str_or_empty).unwrap_or_default();
        value.trim().to_owned()
    };
    let mut entry = json!({
        "name": name,
        "model_name": stripped("model_name"),
        "section": text(spec, "section", "Misc"),
        "sig": text(spec, "sig", ""),
        "description": text(spec, "desc", ""),
        "tier": text(spec, "tier", "common"),
        "permission": text(spec, "permission", "read"),
        "hidden": spec.get("hidden").is_some_and(py::truthy),
    });
    let group = stripped("conflict_group");
    if !group.is_empty() {
        entry["conflict_group"] = group.into();
    }
    if let Some(limit) = spec.get("parallel_limit").and_then(py::int) {
        if limit >= 1 {
            entry["parallel_limit"] = limit.into();
        }
    }
    entry
}

/// One line per difference between two tools manifests; empty when they agree.
pub fn diff_manifest(generated: &Value, committed: &Value) -> Vec<String> {
    if !committed.is_object() {
        return vec!["committed manifest missing or unparseable".into()];
    }
    fn by_name(manifest: &Value) -> BTreeMap<String, &Value> {
        let entries = manifest["data"].as_array().into_iter().flatten();
        entries
            .filter(|entry| py::truthy(&entry["name"]))
            .map(|entry| (py::str(&entry["name"]), entry))
            .collect()
    }
    let (ours, theirs) = (by_name(generated), by_name(committed));
    let mut diffs = Vec::new();
    for name in ours.keys().filter(|name| !theirs.contains_key(*name)) {
        diffs.push(format!(
            "+ verb '{name}' in SSOT but not in committed manifest"
        ));
    }
    for name in theirs.keys().filter(|name| !ours.contains_key(*name)) {
        diffs.push(format!(
            "- verb '{name}' in committed manifest but not in SSOT"
        ));
    }
    for (name, entry) in &ours {
        if theirs.get(name).is_some_and(|other| other != entry) {
            diffs.push(format!("~ verb '{name}' changed (regenerate the manifest)"));
        }
    }
    if committed["registry_kind"] != "verb-catalog" {
        diffs.push("committed manifest registry_kind != 'verb-catalog'".into());
    }
    diffs
}

/// The spellings the manifest's boolean fields accept.
fn boolean(value: Option<&Value>, what: &str) -> Result<bool, String> {
    let known = match value {
        None => Some(false),
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(0.0) => Some(false),
            Some(1.0) => Some(true),
            _ => None,
        },
        Some(Value::String(s)) => match s.to_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
            _ => None,
        },
        Some(_) => None,
    };
    known.ok_or_else(|| format!("agent card: {what} is not a boolean"))
}

/// A string or null.
fn optional_text(spec: &Table, key: &str) -> Result<Value, String> {
    match spec.get(key) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(value @ Value::String(_)) => Ok(value.clone()),
        Some(_) => Err(format!("agent card: {key} is not text")),
    }
}

fn list(value: Option<&Value>, what: &str) -> Result<Vec<Value>, String> {
    match value {
        Some(Value::Array(rows)) => Ok(rows.clone()),
        Some(other) if py::truthy(other) => Err(format!("agent card: {what} is not a list")),
        _ => Ok(Vec::new()),
    }
}

fn feature(skill: &Value) -> Result<Value, String> {
    let skill = skill
        .as_object()
        .ok_or("agent card: a skill is not a table")?;
    let field = |key: &str| skill.get(key).cloned().unwrap_or_default();
    let modes = |key: &str| {
        skill
            .get(key)
            .filter(|m| py::truthy(m))
            .cloned()
            .unwrap_or(json!([]))
    };
    let tags = list(skill.get("tags"), "a skill's tags")?;
    Ok(json!({
        "name": field("id"),
        "display_name": field("name"),
        "description": field("description"),
        "category": tags.first().cloned().unwrap_or_else(|| "general".into()),
        "tags": tags,
        "input_modes": modes("inputModes"),
        "output_modes": modes("outputModes"),
    }))
}

fn resource(name: &str, spec: &Table) -> Option<Value> {
    (text(spec, "tier", "").to_lowercase() != "rare").then(|| {
        json!({
            "name": name,
            "kind": "tool",
            "section": spec.get("section"),
            "description": spec.get("desc"),
            "permission": spec.get("permission").cloned().unwrap_or_else(|| "read".into()),
        })
    })
}

/// The OASF manifest as served (Python's `build_ai_manifest(...).served()`); an error when a field has the wrong type.
/// `cfg` is `[agntcy]`; the agent id and licence can be overridden by the environment.
#[allow(clippy::too_many_arguments)]
pub fn build_ai_manifest(
    app: &Arc<App>,
    card: &Value,
    verb_catalog: &Value,
    agent_count: usize,
    cfg: &Value,
    base: &str,
    mcp_port: i64,
    a2a_version: &str,
) -> Result<Value, String> {
    let setting = |key: &str, default: &str| {
        let value = py::str_or_empty(&cfg[key]);
        if value.is_empty() {
            default.to_owned()
        } else {
            value
        }
    };
    let card = card.as_object().ok_or("the agent card is not a table")?;
    let part = |key: &str| table(card.get(key).unwrap_or(&Value::Null), key);
    let verbs = table(verb_catalog, "the verb catalog")?;
    let (caps, provider, extension) = (part("capabilities")?, part("provider")?, part("x-mios")?);
    let oasf = setting("oasf_version", "0.7.0");
    let features = list(card.get("skills"), "skills")?
        .iter()
        .map(feature)
        .collect::<Result<Vec<_>, _>>()?;
    let resources: Vec<Value> = verbs
        .iter()
        .filter_map(|(name, spec)| resource(name, spec.as_object()?))
        .collect();
    Ok(json!({
        "$schema": format!("https://github.com/agntcy/oasf/blob/main/schema/v{oasf}/agent.json"),
        "oasf_version": oasf,
        "id": env_str(app, "MIOS_AGNTCY_AGENT_ID", &setting("agent_id", "agent.mios.local-mios")),
        "name": optional_text(card, "name")?,
        "description": optional_text(card, "description")?,
        "version": optional_text(card, "version")?,
        "vendor": setting("vendor", "MiOS"),
        "homepage": optional_text(provider, "url")?,
        "license": env_str(app, "MIOS_AGNTCY_LICENSE", &setting("license", "MIT")),
        "protocols": [
            {"name": "A2A", "version": a2a_version, "endpoints": {
                "agent_card": format!("{base}/.well-known/agent-card.json"),
                "task_rpc": format!("{base}/a2a"),
                "context": format!("{base}/a2a/contexts/{{contextId}}"),
                "peers": format!("{base}/v1/a2a/peers"),
                "skills": format!("{base}/v1/a2a/skills"),
                "dispatch": format!("{base}/v1/a2a/dispatch"),
            }},
            {"name": "MCP", "version": setting("mcp_protocol_version", "2025-06-18"),
             "transport": "streamable-http", "endpoints": {
                "server": format!("http://127.0.0.1:{mcp_port}/"),
                "clients": format!("{base}/v1/mcp/clients"),
                "tools": format!("{base}/v1/mcp/tools"),
                "dispatch": format!("{base}/v1/mcp/dispatch"),
            }},
            {"name": "OpenAI", "version": "v1", "endpoints": {
                "chat_completions": format!("{base}/v1/chat/completions"),
                "verbs": format!("{base}/v1/verbs"),
                "tool_search": format!("{base}/v1/tool-search"),
            }},
        ],
        "capabilities": {
            "streaming": boolean(caps.get("streaming"), "streaming")?,
            "tool_use": true,
            "shared_context": boolean(extension.get("contextSharing"), "contextSharing")?,
            "federated_discovery": true,
            "agent_to_agent_delegation": true,
            "push_notifications": boolean(caps.get("pushNotifications"), "pushNotifications")?,
        },
        "features": features,
        "resources": resources,
        "x-mios": {
            "source": "agent-pipe SSOT (mios.toml [agents.*] + [verbs.*])",
            "verb_catalog_size": verbs.len(),
            "agents_in_registry": agent_count,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERBS: &str = r#"
[verbs.zeta]
section = "Misc"
model_name = "  Zeta  "
sig = "zeta(x)"
desc = "the last verb"
tier = "rare"
permission = "write"
conflict_group = "  "
parallel_limit = "lots"

[verbs.alpha]
section = "Apps"
desc = "é first"
hidden = true
conflict_group = "os-control"
parallel_limit = 3

[verbs.button]
label = "a configurator button"
"#;

    const PROJECTED: &str = r#"{"object": "mios.verb.catalog", "version": "v1", "registry_kind": "verb-catalog", "generated": true, "source": "/usr/share/mios/mios.toml#[verbs.*]", "count": 2, "data": [{"name": "alpha", "model_name": "", "section": "Apps", "sig": "", "description": "\u00e9 first", "tier": "common", "permission": "read", "hidden": true, "conflict_group": "os-control", "parallel_limit": 3}, {"name": "zeta", "model_name": "Zeta", "section": "Misc", "sig": "zeta(x)", "description": "the last verb", "tier": "rare", "permission": "write", "hidden": false}]}"#;

    fn load(body: &str) -> Result<Value, String> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), body).unwrap();
        load_verbs_from_toml(&App::for_test("", &[]), file.path().to_str().unwrap())
    }

    /// The entry of a verb "v" with `[verbs.v]` as given, as the Python printed it.
    fn entry(spec: Value) -> String {
        let made = project_verb_catalog(&json!({ "v": spec }));
        py::dumps(&made["data"][0])
    }

    #[test]
    fn the_tools_manifest_is_projected_and_compared_as_in_python() {
        let absent = load_verbs_from_toml(&App::for_test("", &[]), "/no/such.toml");
        assert!(absent.unwrap_err().starts_with("/no/such.toml: "));
        let broken = load("[auth]\npassword = \"hunter2").unwrap_err();
        assert!(
            broken.contains("line 2") && !broken.contains("hunter2"),
            "{broken}"
        );
        for (toml, count, manifest) in [
            (VERBS, 2, Some(PROJECTED)),
            ("[other]\na = 1", 0, None),
            ("[verbs.a]\nlabel = 'x'\n[verbs.b]\nlabel = 'y'", 0, None),
        ] {
            let verbs = load(toml).unwrap();
            assert_eq!(verbs.as_object().unwrap().len(), count, "{toml}");
            if let Some(manifest) = manifest {
                assert_eq!(py::dumps(&project_verb_catalog(&verbs)), manifest);
            }
        }
        // A spec that is not a table is left out.
        for (catalog, names) in [
            (
                json!({"good": {"section": "Misc"}, "bad": "text"}),
                json!(["good"]),
            ),
            (json!({}), json!([])),
            (Value::Null, json!([])),
        ] {
            let made = project_verb_catalog(&catalog);
            let data = made["data"].as_array().unwrap();
            let found: Value = data.iter().map(|e| e["name"].clone()).collect();
            assert_eq!(
                (&made["count"], &found),
                (&json!(data.len()), &names),
                "{catalog}"
            );
        }
        let plain = r#"{"name": "v", "model_name": "", "section": "Misc", "sig": "", "description": "", "tier": "common", "permission": "read", "hidden": false}"#;
        let with = |more: &str| plain.replace('}', more);
        #[rustfmt::skip]
        let cases = [
            (Value::Null, plain.to_owned()),
            (json!({"section": "Misc"}), plain.to_owned()),
            (json!({"parallel_limit": 0}), plain.to_owned()),
            (json!({"parallel_limit": "lots"}), plain.to_owned()),
            (json!({"parallel_limit": 1}), with(r#", "parallel_limit": 1}"#)),
            (json!({"conflict_group": "   "}), plain.to_owned()),
            (json!({"model_name": "  Padded  "}), plain.replace(r#""model_name": """#, r#""model_name": "Padded""#)),
            (json!({"section": "Win", "desc": "launch", "tier": "core", "permission": "write", "model_name": "launch_windows_app", "conflict_group": "desktop_ui"}),
             r#"{"name": "v", "model_name": "launch_windows_app", "section": "Win", "sig": "", "description": "launch", "tier": "core", "permission": "write", "hidden": false, "conflict_group": "desktop_ui"}"#.into()),
        ];
        for (spec, expected) in cases {
            assert_eq!(entry(spec.clone()), expected, "{spec}");
        }

        let made = |catalog: Value| project_verb_catalog(&catalog);
        let but = |mut manifest: Value, changes: Value| {
            let changes = changes.as_object().unwrap().clone();
            manifest.as_object_mut().unwrap().extend(changes);
            manifest
        };
        let other = json!({"registry_kind": "hermes-build-tools"});
        let header = json!({"count": 999, "source": "somewhere/else", "version": "v9"});
        let (v, changed) = (
            json!({"v": {}}),
            "~ verb 'v' changed (regenerate the manifest)",
        );
        let wrong_kind = "committed manifest registry_kind != 'verb-catalog'";
        let missing = "committed manifest missing or unparseable";
        #[rustfmt::skip]
        let cases = [
            ("same", v.clone(), made(v.clone()), vec![]),
            ("header only", v.clone(), but(made(v.clone()), header), vec![]),
            ("other order", json!({"a": {}, "b": {}}), made(json!({"b": {}, "a": {}})), vec![]),
            ("every kind", json!({"a": {}, "b": {}, "c": {"parallel_limit": 2}}),
             but(made(json!({"b": {}, "c": {"parallel_limit": 5}, "d": {}})), other.clone()),
             vec!["+ verb 'a' in SSOT but not in committed manifest", "- verb 'd' in committed manifest but not in SSOT", "~ verb 'c' changed (regenerate the manifest)", wrong_kind]),
            ("added", json!({"v": {}, "w": {}}), made(v.clone()), vec!["+ verb 'w' in SSOT but not in committed manifest"]),
            ("removed", v.clone(), made(json!({"v": {}, "w": {}})), vec!["- verb 'w' in committed manifest but not in SSOT"]),
            ("permission", v.clone(), made(json!({"v": {"permission": "admin"}})), vec![changed]),
            ("group", json!({"v": {"conflict_group": "g1"}}), made(json!({"v": {"conflict_group": "g2"}})), vec![changed]),
            ("new group", v.clone(), made(json!({"v": {"conflict_group": "new"}})), vec![changed]),
            ("limit", json!({"v": {"parallel_limit": 2}}), made(json!({"v": {"parallel_limit": 5}})), vec![changed]),
            ("other registry", v.clone(), but(made(v.clone()), other), vec![wrong_kind]),
            ("empty", v.clone(), json!({}), vec!["+ verb 'v' in SSOT but not in committed manifest", wrong_kind]),
            ("none", v.clone(), Value::Null, vec![missing]),
            ("text", v, json!("garbage"), vec![missing]),
        ];
        for (label, ours, committed, expected) in cases {
            assert_eq!(diff_manifest(&made(ours), &committed), expected, "{label}");
        }
    }

    fn card() -> Value {
        json!({"name": "MiOS", "description": "d", "version": "1.2.3", "provider": {"url": "https://x"},
            "capabilities": {"streaming": "yes", "pushNotifications": 0}, "x-mios": {"contextSharing": true},
            "skills": [{"id": "s1", "name": "S1", "tags": ["t"], "inputModes": ["text"]}, {}]})
    }

    fn build(env: &[(&str, &str)], card: &Value, cfg: Value) -> Result<Value, String> {
        let verbs = json!({"b": {"section": "X", "desc": "db"}, "a": {"tier": "RARE"}, "n": 1});
        build_ai_manifest(
            &App::for_test("", env),
            card,
            &verbs,
            3,
            &cfg,
            "http://h:1",
            2,
            "1.0",
        )
    }

    const SERVED: &str = r#"{"$schema": "https://github.com/agntcy/oasf/blob/main/schema/v0.7.0/agent.json", "oasf_version": "0.7.0", "id": "agent.mios.local-mios", "name": "MiOS", "description": "d", "version": "1.2.3", "vendor": "MiOS", "homepage": "https://x", "license": "MIT", "protocols": [{"name": "A2A", "version": "1.0", "endpoints": {"agent_card": "http://h:1/.well-known/agent-card.json", "task_rpc": "http://h:1/a2a", "context": "http://h:1/a2a/contexts/{contextId}", "peers": "http://h:1/v1/a2a/peers", "skills": "http://h:1/v1/a2a/skills", "dispatch": "http://h:1/v1/a2a/dispatch"}}, {"name": "MCP", "version": "2025-06-18", "transport": "streamable-http", "endpoints": {"server": "http://127.0.0.1:2/", "clients": "http://h:1/v1/mcp/clients", "tools": "http://h:1/v1/mcp/tools", "dispatch": "http://h:1/v1/mcp/dispatch"}}, {"name": "OpenAI", "version": "v1", "endpoints": {"chat_completions": "http://h:1/v1/chat/completions", "verbs": "http://h:1/v1/verbs", "tool_search": "http://h:1/v1/tool-search"}}], "capabilities": {"streaming": true, "tool_use": true, "shared_context": true, "federated_discovery": true, "agent_to_agent_delegation": true, "push_notifications": false}, "features": [{"name": "s1", "display_name": "S1", "description": null, "category": "t", "tags": ["t"], "input_modes": ["text"], "output_modes": []}, {"name": null, "display_name": null, "description": null, "category": "general", "tags": [], "input_modes": [], "output_modes": []}], "resources": [{"name": "b", "kind": "tool", "section": "X", "description": "db", "permission": "read"}], "x-mios": {"source": "agent-pipe SSOT (mios.toml [agents.*] + [verbs.*])", "verb_catalog_size": 3, "agents_in_registry": 3}}"#;

    #[test]
    fn the_agent_manifest_is_served_as_in_python_or_refused() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        let shipped = py::from_toml(&text.parse::<toml::Table>().unwrap()["agntcy"]);
        for cfg in [shipped, json!(null), json!({}), json!("garbage")] {
            let served = build(&[], &card(), cfg.clone()).unwrap();
            assert_eq!(py::dumps(&served), SERVED, "{cfg}");
        }
        let cfg = json!({"oasf_version": "9.9", "mcp_protocol_version": "2030-01-01"});
        let made = build(&[], &card(), cfg).unwrap();
        for (at, value) in [
            (
                "/$schema",
                "https://github.com/agntcy/oasf/blob/main/schema/v9.9/agent.json",
            ),
            ("/oasf_version", "9.9"),
            ("/protocols/1/version", "2030-01-01"),
        ] {
            assert_eq!(
                made.pointer(at),
                Some(&json!(value)),
                "other versions: {at}"
            );
        }
        let cfg = json!({"vendor": "Other", "license": "Apache-2.0", "agent_id": "", "oasf_version": 1.5});
        let made = build(&[("MIOS_AGNTCY_LICENSE", "\"GPL\"")], &card(), cfg).unwrap();
        for (key, value) in [
            ("vendor", "Other"),
            ("license", "GPL"),
            ("id", "agent.mios.local-mios"),
            ("oasf_version", "1.5"),
        ] {
            assert_eq!(made[key], value, "{key}");
        }
        for (at, wrong, why) in [
            ("/name", json!(5), "agent card: name is not text"),
            ("/provider/url", json!([]), "agent card: url is not text"),
            (
                "/capabilities/streaming",
                json!(2),
                "agent card: streaming is not a boolean",
            ),
            (
                "/capabilities/streaming",
                json!(null),
                "agent card: streaming is not a boolean",
            ),
            ("/capabilities", json!("x"), "capabilities is not a table"),
            (
                "/skills/0",
                json!("x"),
                "agent card: a skill is not a table",
            ),
        ] {
            let mut card = card();
            *card.pointer_mut(at).unwrap() = wrong;
            assert_eq!(build(&[], &card, json!({})), Err(why.into()), "{at}");
        }
    }
}
