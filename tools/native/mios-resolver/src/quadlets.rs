// AI-hint: Resolve effective Quadlet enablement from the general [quadlets.enable] map and service-backed remote lanes.
// AI-related: tools/native/mios-gen/src/pod_quadlets.rs, tools/native/mios-bake-plan/src/main.rs, usr/share/mios/mios.toml [remote.selkies]
use std::collections::BTreeMap;

/// Return effective Quadlet gates, with an explicit remote lane gate taking precedence.
///
/// The Selkies lane uses its service stem as the container Quadlet name.
/// Selkies also treats `mode = "off"` as a hard disable.
pub fn enabled_map(doc: &toml::Value) -> BTreeMap<String, bool> {
    let mut enabled = BTreeMap::new();
    if let Some(table) = doc
        .get("quadlets")
        .and_then(|v| v.get("enable"))
        .and_then(toml::Value::as_table)
    {
        for (name, value) in table {
            if let Some(value) = value.as_bool() {
                enabled.insert(name.clone(), value);
            }
        }
    }

    if let Some(selkies) = doc
        .get("remote")
        .and_then(|v| v.get("selkies"))
        .and_then(toml::Value::as_table)
    {
        if let (Some(gate), Some(unit)) = (
            selkies.get("enabled").and_then(toml::Value::as_bool),
            selkies.get("unit").and_then(toml::Value::as_str),
        ) {
            if let Some(container) = unit.strip_suffix(".service") {
                if !container.is_empty() {
                    let mode = selkies
                        .get("mode")
                        .and_then(toml::Value::as_str)
                        .unwrap_or("auto");
                    enabled.insert(container.to_string(), gate && mode != "off");
                }
            }
        }
    }

    enabled
}
