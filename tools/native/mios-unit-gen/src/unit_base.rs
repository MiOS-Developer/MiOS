// AI-hint: Shared unit bases for mios-unit-gen: `[unit_bases.<name>.<Section>]` holds the directives a family of units shares; a unit opts in with `extends = "<name>"`.
// AI-related: tools/native/mios-unit-gen/src/lib.rs, usr/share/mios/mios.toml [unit_bases.gpu-detector]
//! A unit that names a base inherits its directives:
//! * a directive whose value is the literal `"@base"` takes the base's value in place
//!   (the rendered line keeps its position, so output stays byte-identical);
//! * a base directive the unit does not mention is appended at the end of that section,
//!   so a key added to the base reaches every unit that extends it;
//! * any other value in the unit overrides the base.

use std::collections::BTreeMap;

pub const INHERIT: &str = "@base";

fn name_of(key: &str) -> &str {
    key.split_once('#').map_or(key, |(n, _)| n)
}

fn is_comment(key: &str) -> bool {
    key == "comment"
        || key
            .strip_prefix("comment_")
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
}

/// Resolve `extends` for every unit in `units` against `bases` (the `[unit_bases]` table).
pub fn apply(
    units: &mut BTreeMap<String, toml::Value>,
    bases: Option<&toml::Value>,
) -> Result<(), String> {
    for (unit, val) in units.iter_mut() {
        let Some(table) = val.as_table_mut() else {
            continue;
        };
        let Some(ext) = table.remove("extends") else {
            check_no_inherit(unit, table)?;
            continue;
        };
        let name = ext
            .as_str()
            .ok_or_else(|| format!("{unit}: extends must be a string"))?;
        let base = bases
            .and_then(|b| b.get(name))
            .and_then(|b| b.as_table())
            .ok_or_else(|| format!("{unit}: extends unknown unit base '{name}'"))?;
        for (sec, bsec) in base {
            let Some(bsec) = bsec.as_table() else {
                continue;
            };
            let entry = table
                .entry(sec.clone())
                .or_insert_with(|| toml::Value::Table(Default::default()));
            let usec = entry
                .as_table_mut()
                .ok_or_else(|| format!("{unit}: [{sec}] is not a table"))?;
            for (k, v) in usec.iter_mut() {
                if v.as_str() == Some(INHERIT) {
                    *v = bsec
                        .get(k)
                        .ok_or_else(|| {
                            format!("{unit}: [{sec}] {k}=\"@base\" but base '{name}' has no {k}")
                        })?
                        .clone();
                }
            }
            let have: Vec<String> = usec.keys().map(|k| name_of(k).to_string()).collect();
            for (k, v) in bsec {
                if !is_comment(k) && !have.iter().any(|h| h == name_of(k)) {
                    usec.insert(k.clone(), v.clone());
                }
            }
        }
        check_no_inherit(unit, table)?;
    }
    Ok(())
}

fn check_no_inherit(unit: &str, table: &toml::map::Map<String, toml::Value>) -> Result<(), String> {
    for (sec, s) in table {
        if let Some(s) = s.as_table() {
            for (k, v) in s {
                if v.as_str() == Some(INHERIT) {
                    return Err(format!(
                        "{unit}: [{sec}] {k}=\"@base\" without a matching base"
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &str) -> Result<BTreeMap<String, toml::Value>, String> {
        let doc: toml::Value = toml::from_str(s).unwrap();
        let mut u: BTreeMap<String, toml::Value> = doc["units"]
            .as_table()
            .unwrap()
            .clone()
            .into_iter()
            .collect();
        apply(&mut u, doc.get("unit_bases"))?;
        Ok(u)
    }

    #[test]
    fn inherits_in_place_and_appends() {
        let u = run("[unit_bases.b.Service]\nType='oneshot'\nNoNewPrivileges=true\n[units.\"a.service\"]\nextends='b'\n[units.\"a.service\".Service]\nType='@base'\nExecStart='/x'\n").unwrap();
        let s = u["a.service"]["Service"].as_table().unwrap();
        assert_eq!(
            s.keys().collect::<Vec<_>>(),
            ["Type", "ExecStart", "NoNewPrivileges"]
        );
        assert_eq!(s["Type"].as_str(), Some("oneshot"));
    }

    #[test]
    fn rejects_unknown_base_and_dangling_marker() {
        assert!(run("[units.\"a.service\"]\nextends='nope'\n").is_err());
        assert!(run("[units.\"a.service\".Service]\nType='@base'\n").is_err());
    }
}
