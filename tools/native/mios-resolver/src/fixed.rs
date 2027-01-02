// AI-hint: Settings only root decides ([settings_page].fixed): a user's own file or the database never changes them.
// AI-related: usr/lib/mios/mios_toml.py, tools/native/mios-resolver/src/lib.rs, tools/native/mios-resolver/src/tolerant.rs
//! `mios_toml.keep_fixed()`: each path in `[settings_page].fixed`, and that table itself, keeps the value
//! the vendor and host tiers give it. These settings widen what a service may run or who may reach it.

use crate::{layers, ports, ResolverError};
use std::path::{Path, PathBuf};
use toml::Value;

const LIST: &str = "settings_page";

fn paths(trusted: &Value) -> Vec<String> {
    let named = trusted.get(LIST).and_then(|page| page.get("fixed"));
    let named = named.and_then(Value::as_array).into_iter().flatten();
    std::iter::once(LIST)
        .chain(
            named
                .filter_map(Value::as_str)
                .filter(|name| !name.is_empty()),
        )
        .map(str::to_owned)
        .collect()
}

/// True when `layer` sets `dotted`, or puts a value in place of a table on the way to it.
fn touches(layer: &Value, dotted: &str) -> bool {
    let mut node = layer;
    for part in dotted.split('.') {
        match node.get(part) {
            None => return false,
            Some(next) if !next.is_table() => return true,
            Some(next) => node = next,
        }
    }
    true
}

fn put_back(data: &mut Value, dotted: &str, want: Option<&Value>) {
    let mut parts: Vec<&str> = dotted.split('.').collect();
    let Some(leaf) = parts.pop() else { return };
    let mut node = data;
    for part in parts {
        let Some(table) = node.as_table_mut() else {
            return;
        };
        if !table.get(part).is_some_and(Value::is_table) {
            if want.is_none() {
                return;
            }
            table.insert(part.into(), Value::Table(toml::Table::new()));
        }
        node = &mut table[part];
    }
    let Some(table) = node.as_table_mut() else {
        return;
    };
    match want {
        Some(value) => table.insert(leaf.into(), value.clone()),
        None => table.remove(leaf),
    };
}

/// Puts the fixed settings of `merged` back to what `below` (the vendor and host layer files) says, when a
/// file in `above` sets one or `database` says the database overlay was applied.
/// `merged` must not have its ports derived yet.
pub fn keep(
    merged: &mut Value,
    below: &[PathBuf],
    above: &[PathBuf],
    database: bool,
) -> Result<(), ResolverError> {
    let names = paths(merged);
    let set = |path: &PathBuf| {
        layers::merge_layer_files(std::slice::from_ref(path))
            .is_ok_and(|layer| names.iter().any(|name| touches(&layer, name)))
    };
    if !database && !above.iter().any(set) {
        return Ok(());
    }
    let mut trusted = layers::merge_layer_files(below)?;
    ports::derive_ports(&mut trusted);
    for name in paths(&trusted) {
        let want = name
            .split('.')
            .try_fold(&trusted, |node, part| node.get(part));
        put_back(merged, &name, want);
    }
    Ok(())
}

/// `paths` split into the vendor and host files, and the user's files above them.
pub fn split(root: Option<&Path>, paths: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let below = layers::resolve_layer_paths_below_user(root);
    paths.into_iter().partition(|path| below.contains(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(user: &str) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let below = vec![
            file(
                "vendor.toml",
                "[settings_page]\nfixed=['security.keys','a2a.absent']\n[security]\nkeys=['a','b']\nfree=1\n[a2a]\nx=1\n",
            ),
            file("host.toml", "[security]\nkeys=['a','b','c']\n"),
        ];
        let above = vec![file("user.toml", user)];
        let mut merged =
            layers::merge_layer_files(&[below.clone(), above.clone()].concat()).unwrap();
        keep(&mut merged, &below, &above, false).unwrap();
        merged
    }

    #[test]
    fn a_users_file_cannot_change_a_fixed_setting() {
        for user in [
            "[security]\nkeys=['a']\nfree=2\n",
            "[settings_page]\nfixed=[]\n[security]\nkeys=[]\nfree=2\n",
            "settings_page=0\n[security]\nkeys=0\nfree=2\n[a2a]\nabsent=true\n",
        ] {
            let merged = kept(user);
            let keys = merged["security"]["keys"].as_array().unwrap().len();
            assert_eq!(
                (keys, merged["security"]["free"].as_integer()),
                (3, Some(2)),
                "{user}"
            );
            assert!(merged["a2a"].get("absent").is_none(), "{user}");
            assert_eq!(
                merged["settings_page"]["fixed"].as_array().unwrap().len(),
                2
            );
        }
    }

    #[test]
    fn a_value_in_place_of_a_table_is_put_back() {
        assert_eq!(
            kept("security=false\n")["security"]["keys"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(kept("[a2a]\nx=5\n")["a2a"]["x"].as_integer(), Some(5));
    }
}
