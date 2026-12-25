// AI-hint: The settings history in the database (VECTOR-05): lists config_event rows and takes config_kv back to an earlier event or time. A rollback is itself recorded; settings whose old value was a secret are redacted in the history, so they are skipped, never restored.
// AI-related: usr/share/mios/postgres/schema-init.sql, src/mios-rs/mios-runtime/src/port/materialize_config_toml.rs, src/mios-rs/mios-runtime/src/port/seed_db_config.rs
use super::materialize_config_toml::connect;
use crate::{shared::mios_db_login, support::Outcome};
use postgres::Client;
use serde_json::Value;
use std::collections::BTreeMap;

pub const TOOLS: &[crate::Tool] = &[("config-history.py", main)];

const USAGE: &str = "Usage:
  config-history.py list [--limit N]
  config-history.py rollback (--to-event ID | --at TIMESTAMP) [--apply]
Without --apply the rollback is a dry run that prints the plan. After --apply, re-run
materialize-config-toml.py to refresh the mios.toml export.";
const REDACTED: &str = "[REDACTED_SECRET]";

#[derive(Debug, PartialEq)]
enum Asked {
    Help,
    List(i64),
    Rollback { to: To, apply: bool },
}
#[derive(Debug, PartialEq)]
enum To {
    Event(i64),
    Time(String),
}

fn asked(args: &[String]) -> Result<Asked, String> {
    let mut args = args.iter().flat_map(|arg| match arg.split_once('=') {
        Some((name, value)) if name.starts_with("--") => vec![name, value],
        _ => vec![arg.as_str()],
    });
    let command = args.next();
    let (mut limit, mut to, mut apply) = (20, None, false);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        let whole = |text: &str| {
            let number: Result<i64, _> = text.parse();
            number.map_err(|_| format!("{arg}: not a whole number: {text}"))
        };
        match (command, arg) {
            (_, "-h" | "--help") => return Ok(Asked::Help),
            (Some("list"), "--limit") => limit = whole(value()?)?,
            (Some("rollback"), "--to-event" | "--at") if to.is_some() => {
                return Err("--to-event and --at do not go together".into())
            }
            (Some("rollback"), "--to-event") => to = Some(To::Event(whole(value()?)?)),
            (Some("rollback"), "--at") => to = Some(To::Time(value()?.into())),
            (Some("rollback"), "--apply") => apply = true,
            _ => return Err(format!("unknown argument: {arg}")),
        }
    }
    match (command, to) {
        (Some("-h" | "--help"), _) => Ok(Asked::Help),
        (Some("list"), _) => Ok(Asked::List(limit)),
        (Some("rollback"), Some(to)) => Ok(Asked::Rollback { to, apply }),
        (Some("rollback"), None) => Err("rollback needs --to-event or --at".into()),
        _ => Err("say list or rollback".into()),
    }
}

/// One recorded change of a setting: its values are JSON text, or None where it did not exist.
struct Event {
    key: String,
    old: Option<String>,
}

type Setting = (String, String);

#[derive(Default)]
struct Plan {
    /// Each setting with the value it had, or None when it did not exist then.
    restore: BTreeMap<Setting, Option<String>>,
    skipped: Vec<Setting>,
}

fn redacted(value: &Value) -> bool {
    match value {
        Value::String(text) => text == REDACTED || text.ends_with(&format!("={REDACTED}")),
        Value::Array(rows) => rows.iter().any(redacted),
        Value::Object(rows) => rows.values().any(redacted),
        _ => false,
    }
}

/// What undoes `later`, the events after the target, oldest first: a setting's first one holds the value it had.
fn plan(later: Vec<Event>) -> Outcome<Plan> {
    let mut plan = Plan::default();
    for event in later {
        // The history names a setting "scope.key", and a scope has no dot.
        let (scope, key) = event.key.split_once('.').unwrap_or((&event.key, ""));
        let setting = (scope.to_owned(), key.to_owned());
        if plan.restore.contains_key(&setting) || plan.skipped.contains(&setting) {
            continue;
        }
        let old = event.old.filter(|text| text != "null");
        let parsed: Option<Value> = old.as_deref().map(serde_json::from_str).transpose()?;
        if parsed.as_ref().is_some_and(redacted) {
            plan.skipped.push(setting);
        } else {
            plan.restore.insert(setting, old);
        }
    }
    Ok(plan)
}

fn list(client: &mut Client, limit: i64) -> Outcome<()> {
    let sql = "SELECT concat_ws(E'\\t', id, ts, scope, key, coalesce(source, 'None')) FROM config_event ORDER BY id DESC LIMIT $1";
    for row in client.query(sql, &[&limit])? {
        println!("{}", row.try_get::<_, String>(0)?);
    }
    Ok(())
}

fn rollback(client: &mut Client, to: To, apply: bool) -> Outcome<()> {
    let mut tx = client.transaction()?;
    let target = match to {
        To::Event(id) => id,
        To::Time(at) => {
            let sql =
                "SELECT coalesce(max(id), 0) FROM config_event WHERE ts <= $1::text::timestamptz";
            tx.query_one(sql, &[&at])?.try_get(0)?
        }
    };
    let sql = "SELECT key, old_value::text FROM config_event WHERE id > $1 AND scope = 'config_kv' ORDER BY id";
    let mut later = Vec::new();
    for row in tx.query(sql, &[&target])? {
        later.push(Event {
            key: row.try_get(0)?,
            old: row.try_get(1)?,
        });
    }
    let plan = plan(later)?;
    if apply {
        for ((scope, key), value) in &plan.restore {
            match value {
                None => tx.execute(
                    "DELETE FROM config_kv WHERE scope = $1 AND key = $2 AND layer = 0",
                    &[scope, key],
                )?,
                Some(value) => tx.execute(
                    "INSERT INTO config_kv (scope, key, value, layer) VALUES ($1, $2, $3::text::jsonb, 0) ON CONFLICT (scope, key, layer) DO UPDATE SET value = EXCLUDED.value",
                    &[scope, key, value],
                )?,
            };
        }
        tx.commit()?;
    }
    let done = if apply {
        "restored"
    } else {
        "would be restored (dry run)"
    };
    let (count, skipped) = (plan.restore.len(), plan.skipped.len());
    println!("rollback to event {target}: {count} key(s) {done}; {skipped} redacted skipped");
    for ((scope, key), value) in &plan.restore {
        let step = if value.is_some() { "set" } else { "delete" };
        println!("  {step} {scope}.{key}");
    }
    Ok(())
}

fn main(args: &[String]) -> i32 {
    crate::support::quiet_pipe();
    let asked = match asked(args) {
        Ok(asked) => asked,
        Err(error) => {
            eprintln!("{USAGE}\nconfig-history.py: error: {error}");
            return 2;
        }
    };
    let done = match asked {
        Asked::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Asked::List(limit) => database().and_then(|mut db| list(&mut db, limit)),
        Asked::Rollback { to, apply } => database().and_then(|mut db| rollback(&mut db, to, apply)),
    };
    if let Err(error) = &done {
        let detail = std::error::Error::source(&**error);
        let detail = detail.map(|more| format!(": {more}")).unwrap_or_default();
        eprintln!("config-history.py: {error}{detail}");
    }
    i32::from(done.is_err())
}

fn database() -> Outcome<Client> {
    connect(&mios_db_login::login()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    type State = BTreeMap<Setting, Value>;
    fn event(key: &str, old: &Value) -> Event {
        let old = (!old.is_null()).then(|| old.to_string());
        Event {
            key: key.into(),
            old,
        }
    }
    /// The settings after these events: what the database records, replayed.
    fn replay(events: &[(&str, Value, Value)]) -> State {
        let mut state = State::new();
        for (key, _, new) in events {
            let (scope, key) = key.split_once('.').unwrap();
            let setting = (scope.into(), key.into());
            if new.is_null() {
                state.remove(&setting);
            } else {
                state.insert(setting, new.clone());
            }
        }
        state
    }

    #[test]
    fn a_rollback_brings_back_every_earlier_state_but_no_secret() {
        let events = [
            ("ports.web", json!(null), json!(80)),
            ("ports.web", json!(80), json!(8080)),
            ("ports.ssh", json!(null), json!(22)),
            ("ports.web", json!(8080), json!(9090)),
            ("ports.ssh", json!(22), json!(null)),
            ("a.b.c", json!(null), json!(1.10)),
        ];
        let back = |target: usize| {
            let later = events[target..].iter();
            let undo = plan(later.map(|(key, old, _)| event(key, old)).collect()).unwrap();
            assert!(undo.skipped.is_empty());
            let mut state = replay(&events);
            for (setting, value) in undo.restore {
                match value {
                    Some(value) => state.insert(setting, serde_json::from_str(&value).unwrap()),
                    None => state.remove(&setting),
                };
            }
            state
        };
        for target in 0..=events.len() {
            assert_eq!(back(target), replay(&events[..target]), "event {target}");
        }
        assert_ne!(back(2), replay(&events));

        let secret = format!("MIOS_TOKEN={REDACTED}");
        let undo = plan(vec![
            event("portal.password", &json!(REDACTED)),
            event("auth.token", &json!({"env": ["x", secret]})),
            event("ports.web", &json!(80)),
            event("portal.password", &json!("a later value")),
        ])
        .unwrap();
        let named = |scope: &str, key: &str| (scope.to_owned(), key.to_owned());
        assert_eq!(
            undo.skipped,
            [named("portal", "password"), named("auth", "token")]
        );
        let web = named("ports", "web");
        assert_eq!(undo.restore, BTreeMap::from([(web, Some("80".into()))]));
    }

    #[test]
    fn arguments_are_read() {
        let read = |line: &str| {
            let args: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
            asked(&args)
        };
        let back = |to, apply| Ok(Asked::Rollback { to, apply });
        assert_eq!(read("list"), Ok(Asked::List(20)));
        assert_eq!(read("list --limit=3"), Ok(Asked::List(3)));
        assert_eq!(read("rollback --to-event 7"), back(To::Event(7), false));
        let time = To::Time("2026-12-25".into());
        assert_eq!(read("rollback --at 2026-12-25 --apply"), back(time, true));
        assert_eq!(read("rollback -h"), Ok(Asked::Help));
        for wrong in [
            "",
            "undo",
            "list --apply",
            "rollback",
            "rollback --apply",
            "rollback --to-event x",
            "rollback --to-event 1 --at 2",
            "rollback --at",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }
}
