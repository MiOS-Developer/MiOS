// AI-hint: Expands `base = "<name>"` on a `[units.<file>]` table from `[unit_bases.<name>.<Section>]`, so oneshot families share After=/Condition=/sandbox directives once.
// AI-related: usr/share/mios/mios.toml, lib.rs
//! Shared unit bases. A unit's own value wins over its base; `base` is removed
//! before rendering, so output is byte-identical to the fully spelled unit.
use toml::Value;

/// Returns `ssot` unchanged when no unit names a base.
pub fn expand(ssot: &str) -> Result<String, toml::de::Error> {
    if !ssot.contains("unit_bases") {
        return Ok(ssot.to_string());
    }
    let mut doc: Value = toml::from_str(ssot)?;
    let bases = doc
        .get("unit_bases")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    if let Some(units) = doc.get_mut("units").and_then(|v| v.as_table_mut()) {
        for (_, unit) in units.iter_mut() {
            let Some(ut) = unit.as_table_mut() else {
                continue;
            };
            let Some(Value::String(name)) = ut.remove("base") else {
                continue;
            };
            let Some(base) = bases.get(&name).and_then(|v| v.as_table()) else {
                return Err(serde::de::Error::custom(format!(
                    "unknown unit base `{name}`"
                )));
            };
            for (sec, kv) in base {
                let Some(kv) = kv.as_table() else { continue };
                let dst = ut
                    .entry(sec.clone())
                    .or_insert_with(|| Value::Table(Default::default()));
                if let Some(dst) = dst.as_table_mut() {
                    // Canonical order: the unit's Description/Documentation,
                    // then the base's keys, then the unit's remaining keys.
                    let own = std::mem::take(dst);
                    let lead =
                        |k: &str| k == "Description" || k == "Documentation" || k == "comment";
                    for (k, v) in own.iter().filter(|(k, _)| lead(k)) {
                        dst.insert(k.clone(), v.clone());
                    }
                    for (k, v) in kv {
                        if !own.contains_key(k) {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                    for (k, v) in own.iter().filter(|(k, _)| !lead(k)) {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            }
        }
    }
    // [unit_bases] stays: unit_base::apply resolves `extends` from it later.
    toml::to_string(&doc).map_err(serde::de::Error::custom)
}
