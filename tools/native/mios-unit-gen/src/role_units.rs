// AI-hint: One [units.*].roles source for both the role .target Wants= and the role->unit map role-apply reads.
// AI-related: usr/libexec/mios/role-apply, usr/share/mios/mios.toml, usr/share/mios/role-units.json
// AI-functions: role_members, with_derived_wants, render_role_units
//! `[units."<unit>"].roles = ["desktop", ...]` names the blade archetypes a unit belongs to.
//! `mios-<role>.target` gets those units merged into its `Wants=` (explicit ones stay, first),
//! and `usr/share/mios/role-units.json` carries the same membership as `{role: [unit, ...]}`.

use crate::UnitGenError;
use std::collections::BTreeMap;
use toml::Value;

pub const ROLE_UNITS_JSON: &str = "usr/share/mios/role-units.json";

/// role -> member units, from `[units.*].roles` alone (sorted, deduplicated).
pub fn role_members(doc: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Some(units) = doc.get("units").and_then(Value::as_table) else {
        return out;
    };
    for (unit, body) in units {
        let Some(roles) = body.get("roles").and_then(Value::as_array) else {
            continue;
        };
        for role in roles.iter().filter_map(Value::as_str) {
            out.entry(role.to_owned()).or_default().push(unit.clone());
        }
    }
    for members in out.values_mut() {
        members.sort();
        members.dedup();
    }
    out
}

/// The SSOT text with each `mios-<role>.target` `[Unit] Wants=` extended by its role members.
/// Text without any `roles` field comes back untouched.
pub fn with_derived_wants(ssot_toml: &str) -> Result<String, UnitGenError> {
    let mut doc: Value = toml::from_str(ssot_toml)?;
    let members = role_members(&doc);
    if members.is_empty() {
        return Ok(ssot_toml.to_owned());
    }
    for (role, units) in &members {
        let target = format!("mios-{role}.target");
        let Some(unit_sec) = doc
            .get_mut("units")
            .and_then(|u| u.get_mut(&target))
            .and_then(|t| t.get_mut("Unit"))
            .and_then(Value::as_table_mut)
        else {
            continue;
        };
        let mut wants: Vec<String> = match unit_sec.get("Wants") {
            Some(Value::String(s)) => s.split_whitespace().map(str::to_owned).collect(),
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        for u in units {
            if !wants.contains(u) {
                wants.push(u.clone());
            }
        }
        unit_sec.insert("Wants".into(), Value::String(wants.join(" ")));
    }
    toml::to_string(&doc).map_err(|e| UnitGenError::GoldenMaster(e.to_string()))
}

/// `usr/share/mios/role-units.json`: pretty JSON, trailing newline.
pub fn render_role_units(ssot_toml: &str) -> Result<String, UnitGenError> {
    let doc: Value = toml::from_str(ssot_toml)?;
    let map = role_members(&doc);
    Ok(
        serde_json::to_string_pretty(&map)
            .map_err(|e| UnitGenError::GoldenMaster(e.to_string()))?
            + "\n",
    )
}
