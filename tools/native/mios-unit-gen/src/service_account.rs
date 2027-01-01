// AI-hint: Binds generated User=/Group= to the [services.<name>] uid/gid table, the identity source shared with sysusers.d.
// AI-related: usr/share/mios/mios.toml
//! `[units.<n>.Service] service_account = "<services key>"` renders `User=` and
//! `Group=` from `[services.<key>]` (user, gid). A unit that also spells `User=`,
//! `Group=` or a uid itself, or whose `${MIOS_SERVICES_<KEY>_UID:-N}` default
//! disagrees with the table, fails the render, so the gate fails.

use crate::UnitGenError;
use toml::Value;

const TABLES: [(&str, &str); 3] = [
    ("units", "Service"),
    ("user_units", "Service"),
    ("containers", "Container"),
];

fn fail(m: String) -> UnitGenError {
    UnitGenError::GoldenMaster(m)
}

/// `${MIOS_SERVICES_PGVECTOR_UID:-826}` -> ("pgvector", "uid", Some(826)).
fn placeholder(v: &str) -> Option<(String, &'static str, Option<i64>)> {
    let inner = v.strip_prefix("${MIOS_SERVICES_")?.strip_suffix('}')?;
    let (head, default) = match inner.split_once(":-") {
        Some((h, d)) => (h, d.parse::<i64>().ok()),
        None => (inner, None),
    };
    let (key, kind) = if let Some(k) = head.strip_suffix("_UID") {
        (k, "uid")
    } else {
        (head.strip_suffix("_GID")?, "gid")
    };
    Some((key.to_lowercase(), kind, default))
}

/// Returns the SSOT text with every `service_account` expanded; the input
/// unchanged when no unit uses one. Errors name the unit and the mismatch.
pub fn bind(ssot: &str) -> Result<String, UnitGenError> {
    let mut doc: Value = toml::from_str(ssot)?;
    let services = doc
        .get("services")
        .cloned()
        .unwrap_or(Value::Table(Default::default()));
    let by_uid: Vec<(String, i64)> = services
        .as_table()
        .map(|t| {
            t.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.get("uid")?.as_integer()?)))
                .collect()
        })
        .unwrap_or_default();
    let mut changed = false;
    for (table, section) in TABLES {
        let Some(units) = doc.get_mut(table).and_then(Value::as_table_mut) else {
            continue;
        };
        for (name, unit) in units.iter_mut() {
            let Some(sec) = unit.get_mut(section).and_then(Value::as_table_mut) else {
                continue;
            };
            let account = sec.remove("service_account");
            if let Some(acct) = &account {
                changed = true;
                let key = acct.as_str().ok_or_else(|| {
                    fail(format!("{table}.{name}: service_account must be a string"))
                })?;
                let svc = services.get(key).ok_or_else(|| {
                    fail(format!(
                        "{table}.{name}: service_account `{key}` is not in [services.*]"
                    ))
                })?;
                let user = svc.get("user").and_then(Value::as_str);
                let uid = svc.get("uid").and_then(Value::as_integer);
                let gid = svc.get("gid").and_then(Value::as_integer);
                let (Some(user), Some(uid), Some(gid)) = (user, uid, gid) else {
                    return Err(fail(format!(
                        "{table}.{name}: [services.{key}] needs user, uid and gid"
                    )));
                };
                for k in ["User", "Group"] {
                    if sec.contains_key(k) {
                        return Err(fail(format!(
                            "{table}.{name}: {k}= is declared next to service_account `{key}`; identity comes from [services.{key}] only"
                        )));
                    }
                }
                // Services take the sysusers names; Quadlet containers take ids.
                if section == "Service" {
                    sec.insert("User".into(), Value::String(user.into()));
                    sec.insert("Group".into(), Value::String(user.into()));
                } else {
                    sec.insert("User".into(), Value::String(uid.to_string()));
                    sec.insert("Group".into(), Value::String(gid.to_string()));
                }
            }
            if account.is_some() {
                continue;
            }
            for k in ["User", "Group"] {
                let Some(v) = sec.get(k).and_then(Value::as_str) else {
                    continue;
                };
                if let Some((key, kind, default)) = placeholder(v) {
                    let want = services
                        .get(&key)
                        .and_then(|s| s.get(kind))
                        .and_then(Value::as_integer);
                    match (want, default) {
                        (None, _) => {
                            return Err(fail(format!("{table}.{name}: {k}={v} names [services.{key}].{kind}, which is not declared")))
                        }
                        (Some(w), Some(d)) if w != d => {
                            return Err(fail(format!("{table}.{name}: {k}={v} default {d} disagrees with [services.{key}].{kind}={w}")))
                        }
                        _ => {}
                    }
                } else if let Ok(n) = v.parse::<i64>() {
                    if let Some((key, _)) = by_uid.iter().find(|(_, u)| *u == n) {
                        return Err(fail(format!("{table}.{name}: {k}={v} re-declares the uid of [services.{key}]; use service_account = \"{key}\"")));
                    }
                }
            }
        }
    }
    if !changed {
        return Ok(ssot.to_string());
    }
    toml::to_string(&doc).map_err(|e| fail(e.to_string()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_unit_takes_its_identity_from_the_services_table_only() {
        let account = "service_account = \"pgvector\"";
        for (service, renders) in [
            (
                account.to_string(),
                Ok("User=mios-pgvector\nGroup=mios-pgvector\n"),
            ),
            (
                "User = \"${MIOS_SERVICES_PGVECTOR_UID:-826}\"".into(),
                Ok("User="),
            ),
            ("service_account = \"nope\"".into(), Err("not in [services")),
            (
                format!("{account}\nUser = \"mios-pgvector\""),
                Err("identity comes from"),
            ),
            (
                "User = \"${MIOS_SERVICES_PGVECTOR_UID:-999}\"".into(),
                Err("disagrees"),
            ),
            ("User = \"826\"".into(), Err("re-declares")),
        ] {
            let ssot = format!(
                "[services.pgvector]\nuser = \"mios-pgvector\"\nuid = 826\ngid = 826\n[units.\"x.service\".Service]\n{service}\nExecStart = \"/bin/true\"\n"
            );
            match (crate::project_units(&ssot), renders) {
                (Ok(units), Ok(want)) => {
                    let unit = &units["x.service"];
                    assert!(
                        unit.contains(want) && !unit.contains("service_account"),
                        "{unit}"
                    );
                }
                (Err(why), Err(want)) => assert!(why.to_string().contains(want), "{why}"),
                (got, want) => panic!("{service}: {got:?}, expected {want:?}"),
            }
        }
    }
}
