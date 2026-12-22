// AI-hint: Checked reads of [ports] and [security.secret_keys] from a merged mios.toml; a mistyped value is an error, never a default.
// AI-related: usr/lib/mios/mios_tools/config.py, usr/lib/mios/mios_tools/models.py, usr/share/mios/mios.toml
use crate::support::{at, Outcome};
use std::collections::BTreeMap;
use toml::{Table, Value};

/// Library only: the database tools call the two functions below.
pub const TOOLS: &[crate::Tool] = &[];

/// Every port key of `[ports]`; empty when the table is absent or empty.
pub fn typed_ports(data: &Value) -> Outcome<BTreeMap<String, u16>> {
    let Some(mut table) = section(data, "ports")? else {
        return Ok(BTreeMap::new());
    };
    // The resolver also derives ports from a quoted stack_id.
    let stack_id = table.remove("stack_id").and_then(|id| match id {
        Value::String(text) => text.trim().parse::<i64>().ok(),
        other => other.as_integer(),
    });
    if stack_id.is_none_or(|id| id < 0) {
        return Err("[ports].stack_id must be an integer, 0 or more".into());
    }
    take(
        &mut table,
        "ports",
        "categories",
        "a table of tables",
        |v| rows(v, Value::is_table),
    )?;
    take(
        &mut table,
        "ports",
        "stale_fallbacks",
        "an array",
        Value::is_array,
    )?;
    take(&mut table, "ports", "unbound", STRINGS, strings)?;
    take(
        &mut table,
        "ports",
        "internal_pairs",
        "a table of strings",
        |v| rows(v, Value::is_str),
    )?;
    table
        .into_iter()
        .map(|(key, value)| {
            let port = value.as_integer().and_then(|port| port.try_into().ok());
            let port = port.ok_or_else(|| {
                format!("[ports].{key} must be an integer port 0..65535, got {value}")
            })?;
            Ok((key, port))
        })
        .collect()
}

/// `[security.secret_keys].keys` in written order; empty when absent.
pub fn secret_key_names(data: &Value) -> Outcome<Vec<String>> {
    let Some(mut table) = section(data, "security.secret_keys")? else {
        return Ok(Vec::new());
    };
    let keys = take(&mut table, "security.secret_keys", "keys", STRINGS, strings)?;
    let keys = keys.as_ref().and_then(Value::as_array);
    Ok(keys
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

const STRINGS: &str = "an array of strings";

fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|list| list.iter().all(Value::is_str))
}

fn rows(value: &Value, holds: fn(&Value) -> bool) -> bool {
    value
        .as_table()
        .is_some_and(|table| table.values().all(holds))
}

fn section(data: &Value, name: &str) -> Outcome<Option<Table>> {
    match at(data, name) {
        None => Ok(None),
        Some(Value::Table(table)) => Ok((!table.is_empty()).then(|| table.clone())),
        Some(_) => Err(format!("[{name}] must be a table").into()),
    }
}

/// Remove `key` and check it. Not serde: that would take a TOML date as a string.
fn take(
    table: &mut Table,
    name: &str,
    key: &str,
    want: &str,
    holds: fn(&Value) -> bool,
) -> Outcome<Option<Value>> {
    match table.remove(key) {
        Some(value) if !holds(&value) => Err(format!("[{name}].{key} must be {want}").into()),
        value => Ok(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        Value::Table(text.parse().unwrap())
    }

    #[test]
    fn shipped_ssot_reads_as_python_read_it() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let data = parse(&std::fs::read_to_string(path).unwrap());
        let ports = typed_ports(&data).unwrap();
        assert_eq!(
            i64::from(ports["pgvector"]),
            at(&data, "ports.pgvector").unwrap().as_integer().unwrap()
        );
        for own in ["stack_id", "categories", "unbound", "internal_pairs"] {
            assert!(!ports.contains_key(own), "{own} is not a port");
        }
        assert!(!secret_key_names(&data).unwrap().is_empty());
    }

    #[test]
    fn accepts_what_python_accepted() {
        for absent in ["", "ports={}"] {
            assert!(typed_ports(&parse(absent)).unwrap().is_empty());
        }
        assert!(typed_ports(&parse("ports={stack_id='3'}"))
            .unwrap()
            .is_empty());
        let ports = typed_ports(&parse(
            "[ports]\nstack_id=0\npgvector=8600\nz=0\nm=65535\nunbound=['a']\nstale_fallbacks=[1,'a']\n\
             [ports.categories.x]\na=1\n[ports.internal_pairs]\na='b'",
        ));
        let want = [("m", 65535), ("pgvector", 8600), ("z", 0)];
        assert_eq!(ports.unwrap(), want.map(|(k, v)| (k.to_owned(), v)).into());
        for absent in ["", "security=1", "security={secret_keys={a=1}}"] {
            assert!(secret_key_names(&parse(absent)).unwrap().is_empty());
        }
        let keys = parse("security={secret_keys={keys=['B','A'],n=1}}");
        assert_eq!(secret_key_names(&keys).unwrap(), ["B", "A"]);
    }

    #[test]
    fn refuses_what_python_refused() {
        assert!(typed_ports(&parse("ports=5")).is_err());
        assert!(typed_ports(&parse("[ports]\npgvector=8600")).is_err());
        for bad in ["-1", "2.5", "'x'", "'-1'", "[]"] {
            assert!(typed_ports(&parse(&format!("[ports]\nstack_id={bad}"))).is_err());
        }
        for bad in [
            "p='1'",
            "p=70000",
            "p=-1",
            "p=true",
            "p=1.0",
            "p={a=1}",
            "unbound='a'",
            "unbound=[1]",
            "unbound=[1979-05-27]",
            "internal_pairs={a=1979-05-27}",
            "internal_pairs={a=1}",
            "categories={a=1}",
            "stale_fallbacks={}",
        ] {
            let error = typed_ports(&parse(&format!("[ports]\nstack_id=0\n{bad}")));
            let key = bad.split('=').next().unwrap();
            assert!(
                error
                    .unwrap_err()
                    .to_string()
                    .contains(&format!("[ports].{key}")),
                "{bad}"
            );
        }
        for bad in [
            "3",
            "{keys='x'}",
            "{keys=[1]}",
            "{keys={}}",
            "{keys=[1979-05-27]}",
        ] {
            assert!(
                secret_key_names(&parse(&format!("security={{secret_keys={bad}}}"))).is_err(),
                "{bad}"
            );
        }
    }
}
