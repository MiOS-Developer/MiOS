// AI-hint: Writes mios.toml from the configuration tables of the MiOS database: to stdout, as an atomic replacement of a file (--output), or as a comparison with one (--check).
// AI-related: usr/libexec/mios/materialize-config-toml.py, usr/libexec/mios/seed-db-config.py, usr/share/mios/postgres/schema-init.sql
use super::{check_template_registry::Query, seed_db_config::Log};
use crate::{
    shared::mios_db_login,
    support::{at, float_repr, Outcome},
};
use mios_resolver::{layers, merge, names::canonical_name, palette, ports};
use postgres::{Client, IsolationLevel, NoTls};
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs, io,
    io::Write,
    os::unix::fs::{fchown, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("materialize-config-toml.py", main)];

pub type Table = Map<String, Value>;

const USAGE: &str = "usage: materialize-config-toml.py [-h] [--layer LAYER] [--merged]
                                  [--output PATH | --check PATH]
";
const HELP: &str = "
Materialize mios.toml configuration from PostgreSQL SSOT tables.

options:
  -h, --help     show this help message and exit
  --layer LAYER  Specific layer to materialize (0/vendor, 1/host, 2/user, 3/machine).
  --merged       Materialize merged configuration across all layers (default).
  --output PATH  Atomically replace PATH with the database content. Never falls back to the
                 files: exits 2 and leaves PATH untouched when the database is unreachable.
  --check PATH   Exit 1 when PATH differs from the database content, naming each differing
                 key (values withheld); exits 2 when the database is unreachable.
";
const LOG: &str = "[materialize-config-toml]";
const FAILED: i32 = 1;
const DEGRADED: i32 = 2;

/// [packages.dev_overlay].sections when neither the database nor the vendor file has one.
const DEV_OVERLAY_SECTIONS: &str = "base security utils build-toolchain containers cockpit storage virt gpu-mesa gpu-nvidia gpu-amd-compute gpu-intel-compute gnome-flatpak-runtime ai sbom-tools self-build network-discovery updater cockpit-plugins-build k3s-selinux-build uki docgen";

/// An error with its causes: the database driver's own text is only "db error".
fn reason(error: &(dyn Error + Send + Sync + 'static)) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(inner) = cause {
        text = format!("{text}: {inner}");
        cause = inner.source();
    }
    text
}

fn sorted(table: &Table) -> Vec<(&String, &Value)> {
    let mut rows: Vec<_> = table.iter().collect();
    rows.sort_by_key(|row| row.0);
    rows
}

/// Python's bool(value).
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(on) => *on,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(rows) => !rows.is_empty(),
    }
}

/// The table at `key`, made when there is none.
fn table<'a>(parent: &'a mut Table, key: &str) -> &'a mut Table {
    let slot = parent.entry(key).or_insert(Value::Null);
    if !slot.is_object() {
        *slot = json!({});
    }
    match slot {
        Value::Object(found) => found,
        _ => unreachable!("made a table above"),
    }
}

/// The mios.toml overlay rule: tables merge, and an empty string never hides a value below it.
fn overlay(below: &mut Table, key: String, value: Value) {
    match (below.get_mut(&key), value) {
        (Some(Value::Object(old)), Value::Object(new)) => {
            for (key, value) in new {
                overlay(old, key, value);
            }
        }
        (Some(old), Value::String(new)) if new.is_empty() && !old.is_null() => {}
        (_, value) => {
            below.insert(key, value);
        }
    }
}

// ---- TOML text ----

fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c < ' ' || c == '\u{7f}' => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out + "\""
}

fn key_text(key: &str) -> String {
    let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !key.is_empty() && key.chars().all(bare) {
        key.into()
    } else {
        quote(key)
    }
}

fn value_text(value: &Value) -> Outcome<String> {
    Ok(match value {
        Value::Null => return Err("a list holds a null, which has no TOML form".into()),
        Value::Bool(_) => value.to_string(),
        Value::Number(number) => match number.as_f64().filter(|_| number.is_f64()) {
            Some(float) => float_repr(float),
            None => number.to_string(),
        },
        Value::String(text) => quote(text),
        Value::Array(rows) => {
            let rows: Outcome<Vec<_>> = rows.iter().map(value_text).collect();
            format!("[{}]", rows?.join(", "))
        }
        Value::Object(rows) => {
            let rows: Outcome<Vec<_>> = sorted(rows)
                .into_iter()
                .map(|(key, value)| Ok(format!("{} = {}", key_text(key), value_text(value)?)))
                .collect();
            format!("{{{}}}", rows?.join(", "))
        }
    })
}

fn emit_table(out: &mut String, name: &str, rows: &Table) -> Outcome<()> {
    let (tables, plain): (Vec<_>, Vec<_>) =
        sorted(rows).into_iter().partition(|row| row.1.is_object());
    if !plain.is_empty() || tables.is_empty() {
        out.push_str(&format!("[{name}]\n"));
        for (key, value) in plain {
            out.push_str(&format!("{} = {}\n", key_text(key), value_text(value)?));
        }
        out.push('\n');
    }
    for (key, value) in tables {
        if let Value::Object(rows) = value {
            emit_table(out, &format!("{name}.{}", key_text(key)), rows)?;
        }
    }
    Ok(())
}

/// The tables of `config` as TOML: those in `order` first, the rest by name, keys sorted.
fn emit(config: &Table, order: &[String]) -> Outcome<String> {
    let mut scopes = sorted(config);
    let place = |name: &String| order.iter().position(|known| known == name);
    scopes.sort_by_key(|row| place(row.0).unwrap_or(usize::MAX));
    let mut out = String::new();
    for (name, value) in scopes {
        if let Value::Object(rows) = value {
            emit_table(&mut out, &key_text(name), rows)?;
        }
    }
    Ok(out.trim_end().to_owned() + "\n")
}

/// TOML has no null: a key that holds one is left out.
fn drop_nulls(value: &mut Value) {
    match value {
        Value::Array(rows) => rows.iter_mut().for_each(drop_nulls),
        Value::Object(rows) => {
            rows.retain(|_, value| !value.is_null());
            rows.values_mut().for_each(drop_nulls);
        }
        _ => {}
    }
}

fn parse(text: &str) -> Outcome<Table> {
    // This parser skips a byte order mark, but the Python readers of the file refuse one.
    if text.starts_with('\u{feff}') {
        return Err("the file starts with a byte order mark".into());
    }
    // The parser's full message quotes the line, which can hold a credential.
    let read: toml::Table = toml::from_str(text).map_err(|error| {
        let start = error.span().map_or(0, |span| span.start);
        let line = text.bytes().take(start).filter(|b| *b == b'\n').count() + 1;
        format!("{} (at line {line})", error.message().replace('\n', ", "))
    })?;
    as_json(read.into())
}

// ---- the files ----

/// The files merged lowest first, their tables in written order. One that is broken or unreadable
/// is left out.
fn read_files(paths: &[PathBuf]) -> toml::Value {
    let mut merged = toml::Value::Table(toml::Table::new());
    for path in paths {
        let text = fs::read_to_string(path).unwrap_or_default();
        if let Ok(layer) = text.parse::<toml::Table>() {
            let mut layer = toml::Value::Table(layer);
            merge::normalize_mons_layer(&mut layer);
            merge::deep_merge(&mut merged, layer);
        }
    }
    merged
}

fn as_json(config: toml::Value) -> Outcome<Table> {
    Ok(serde_json::from_value(serde_json::to_value(config)?)?)
}

type Vendor = (Vec<String>, Table);

/// The shipped file and its fragments, with the names of its tables by their first header, which can be
/// that of a sub-table (the parser would put such a table where its own header is).
fn vendor() -> Outcome<Vendor> {
    let (file, fragments, ..) = layers::resolve_tier_dirs(None);
    let mut paths = vec![file];
    paths.extend(layers::fragments(&fragments));
    let merged = read_files(&paths);
    let header = Regex::new(r"(?m)^[ \t]*\[\[?[ \t]*([A-Za-z0-9_-]+)[ \t]*[.\]]")?;
    let mut order = Vec::new();
    for text in paths
        .iter()
        .filter_map(|path| fs::read_to_string(path).ok())
    {
        order.extend(header.captures_iter(&text).map(|name| name[1].to_owned()));
    }
    order.extend(
        merged
            .as_table()
            .into_iter()
            .flat_map(|t| t.keys().cloned()),
    );
    let mut seen = BTreeSet::new();
    order.retain(|name| seen.insert(name.clone()));
    Ok((order, as_json(merged)?))
}

/// Each setting in [settings_page].fixed as `trusted`, the files only root writes, has it: a person's own
/// file cannot change it. The shared resolver has no such rule.
fn keep_fixed(merged: &mut toml::Value, trusted: &toml::Value) {
    let names = at(trusted, "settings_page.fixed").and_then(toml::Value::as_array);
    let names = names.into_iter().flatten().filter_map(toml::Value::as_str);
    for name in ["settings_page"].into_iter().chain(names) {
        let want = at(trusted, name);
        let (parents, leaf) = name.rsplit_once('.').unwrap_or(("", name));
        let mut node = merged.as_table_mut();
        for part in parents.split('.').filter(|part| !part.is_empty()) {
            node = node.and_then(|table| {
                if want.is_some() && !table.get(part).is_some_and(toml::Value::is_table) {
                    table.insert(part.into(), toml::Value::Table(toml::Table::new()));
                }
                table.get_mut(part)?.as_table_mut()
            });
        }
        match (node, want) {
            (Some(table), Some(want)) => drop(table.insert(leaf.into(), want.clone())),
            (Some(table), None) => drop(table.remove(leaf)),
            (None, _) => {}
        }
    }
}

fn from_files(layer: Option<i64>) -> Outcome<String> {
    let (order, shipped) = vendor()?;
    let (_, _, host, _, user, _) = layers::resolve_tier_dirs(None);
    let mut config = match layer {
        Some(0) => shipped,
        Some(1) if host.is_file() => as_json(read_files(&[host]))?,
        Some(2) if user.is_file() => as_json(read_files(&[user]))?,
        _ => {
            let mut merged = read_files(&layers::resolve_layer_paths(None));
            palette::apply_named(&mut merged);
            let mut trusted = read_files(&layers::resolve_layer_paths_below_user(None));
            palette::apply_named(&mut trusted);
            ports::derive_ports(&mut trusted);
            keep_fixed(&mut merged, &trusted);
            ports::derive_ports(&mut merged);
            as_json(merged)?
        }
    };
    config.values_mut().for_each(drop_nulls);
    emit(&config, &order)
}

// ---- the database ----

/// Reads the text of a jsonb column with every float exact: serde_json as built here can miss a float of
/// 16 or 17 digits by one unit in the last place, which --check would report as drift. A float goes
/// through the parser as a string marked with a NUL, which jsonb text never holds. A whole number that
/// TOML's 64 bits cannot hold becomes a float.
fn json_reader() -> Outcome<impl Fn(Option<String>) -> Outcome<Value>> {
    fn unmark(value: &mut Value) {
        match value {
            Value::Array(rows) => rows.iter_mut().for_each(unmark),
            Value::Object(rows) => rows.values_mut().for_each(unmark),
            Value::String(text) => {
                if let Some(Ok(float)) = text.strip_prefix('\0').map(str::parse::<f64>) {
                    *value = float.into();
                }
            }
            Value::Number(number) if !number.is_i64() => *value = json!(number.as_f64()),
            _ => {}
        }
    }
    let token = Regex::new(r#""(?:[^"\\]|\\.)*"|-?[0-9]+\.[0-9]+"#)?;
    Ok(move |text: Option<String>| {
        let text = text.unwrap_or_else(|| "null".into());
        let marked = token.replace_all(&text, |found: &Captures| match &found[0] {
            string if string.starts_with('"') => string.to_owned(),
            float => format!("\"\\u0000{float}\""),
        });
        let mut value = serde_json::from_str(&marked)?;
        unmark(&mut value);
        Ok(value)
    })
}

/// Decode text that holds JSON once more: older rows hold a list as a JSON string.
fn decode(value: Value, read: impl Fn(Option<String>) -> Outcome<Value>) -> Value {
    match value {
        Value::String(text) => read(Some(text.clone())).unwrap_or(Value::String(text)),
        value => value,
    }
}

/// The columns the seeder derives from one [verbs.<name>] table. A column that still equals this was
/// not edited in the database, so the table as it was written stands.
fn verb_columns(entry: &Table, defaults: &Table) -> Value {
    let get = |key: &str| entry.get(key).or_else(|| defaults.get(key));
    let filled = |key: &str| get(key).filter(|value| truthy(value));
    let text = |key: &str, default: &str| match get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => default.into(),
    };
    let number = |key: &str| {
        let value = get(key).unwrap_or(&Value::Null);
        value
            .as_i64()
            .or(value.as_f64().map(|float| float as i64))
            .unwrap_or(0)
    };
    json!({
        "sig": text("sig", ""),
        "desc": text("desc", ""),
        "tier": text("tier", "common"),
        "permission": text("permission", "read"),
        "cmd": get("cmd").filter(|cmd| !cmd.is_null()).map(|_| text("cmd", "")),
        "params": filled("params").unwrap_or(&json!({})),
        "section": get("section"),
        "examples": get("examples"),
        "model_name": get("model_name"),
        "hidden": filled("hidden").is_some(),
        "aliases": filled("hidden_aliases").or(get("aliases")),
        "conflict_group": get("conflict_group"),
        "parallel_limit": number("parallel_limit"),
        "max_result_chars": number("max_result_chars"),
    })
}

/// A [verbs.<name>] table from the verb row alone: what differs from the defaults.
fn verb_from_row(mut row: Table, defaults: &Table) -> Table {
    let differs =
        |key: &str, value: &Value, usual: Value| value != defaults.get(key).unwrap_or(&usual);
    row.retain(|key, value| match key.as_str() {
        "cmd" => !value.is_null(),
        "tier" => truthy(value) && differs(key, value, "common".into()),
        "permission" => truthy(value) && differs(key, value, "read".into()),
        "hidden" => differs(key, value, false.into()),
        "parallel_limit" | "max_result_chars" => differs(key, value, 0.into()),
        _ => truthy(value),
    });
    if let Some(aliases) = row.remove("aliases") {
        row.insert("hidden_aliases".into(), aliases);
    }
    row
}

/// The table as written, with every column that was edited in the database laid over it.
fn verb_from_base(row: Table, base: &Table, defaults: &Table) -> Table {
    let seeded = verb_columns(base, defaults);
    let mut out = base.clone();
    for (column, value) in row {
        if seeded.get(&column) == Some(&value) {
            continue;
        }
        let plain = base.contains_key("aliases") && !base.contains_key("hidden_aliases");
        if column == "aliases" && !truthy(&value) {
            out.remove("aliases");
            out.remove("hidden_aliases");
        } else if column == "aliases" && !plain {
            out.insert("hidden_aliases".into(), value);
        } else if value.is_null() {
            out.remove(&column);
        } else {
            out.insert(column, value);
        }
    }
    out
}

/// The rows of one table by column name; None when it cannot be read and `strict` is off.
fn read_rows(
    query: Query,
    strict: bool,
    read: impl Fn(Option<String>) -> Outcome<Value>,
    sql: &str,
) -> Outcome<Option<Vec<Table>>> {
    let texts = match query(sql) {
        Err(error) if !strict => {
            eprintln!("{LOG} WARNING: Could not read a table: {}", reason(&*error));
            return Ok(None);
        }
        texts => texts?,
    };
    let rows = texts
        .into_iter()
        .map(|text| match read(Some(text))? {
            Value::Object(row) => Ok(row),
            _ => Err("a row is not an object".into()),
        })
        .collect::<Outcome<_>>()?;
    Ok(Some(rows))
}

/// The text of a column that holds a name.
fn name_in(row: &Table, column: &str) -> Outcome<String> {
    let text = row.get(column).and_then(Value::as_str);
    Ok(text.ok_or_else(|| format!("{column} is null"))?.to_owned())
}

/// A text column that is neither NULL nor empty.
fn filled(row: &Table, column: &str) -> Option<String> {
    let text = row.get(column).and_then(Value::as_str);
    text.filter(|text| !text.is_empty()).map(str::to_owned)
}

/// The mios.toml document held by the database. config_kv carries every table as written, lowest layer
/// first; `verb`, `domain_verb` and `package_set` are the authority for what they hold and go over it.
/// With `vendor`, what the database lacks comes from that file and an unreadable table is skipped;
/// without it, only the database is read and any failure is an error.
pub fn from_database(query: Query, layer: Option<i64>, vendor: Option<Table>) -> Outcome<Table> {
    let strict = vendor.is_none();
    let vendor = vendor.unwrap_or_default();
    let (mut config, mut written, mut defaults) = (Table::new(), Table::new(), Table::new());
    let read = json_reader()?;
    let of_layer = layer.map_or_else(String::new, |rank| format!("WHERE layer = {rank} "));
    let sql =
        format!("SELECT scope, key, value FROM config_kv {of_layer}ORDER BY layer, scope, key");
    for mut row in read_rows(query, true, &read, &sql)?.unwrap_or_default() {
        let (scope, key) = (name_in(&row, "scope")?, name_in(&row, "key")?);
        let value = row.remove("value").unwrap_or_default();
        if scope != "verbs" {
            overlay(table(&mut config, &scope), key, value);
        } else if key != "_defaults" {
            overlay(&mut written, key, value);
        } else if let Value::Object(rows) = decode(value, &read) {
            for (key, value) in rows {
                overlay(&mut defaults, key, value);
            }
        }
    }

    let mut packages = match config.remove("packages") {
        Some(Value::Object(packages)) => packages,
        _ => Table::new(),
    };
    let sql = format!(
        "SELECT name, pkgs, enable, base_image_ref FROM package_set {of_layer}ORDER BY layer, name"
    );
    for mut row in read_rows(query, strict, &read, &sql)?.unwrap_or_default() {
        let name = name_in(&row, "name")?;
        let pkgs = decode(row.remove("pkgs").unwrap_or_default(), &read);
        let pkgs = Some(pkgs).filter(Value::is_array).unwrap_or(json!([]));
        let was_written = packages.get(&name).is_some_and(Value::is_object);
        let entry = table(&mut packages, &name);
        // The seeder records an absent `enable` as true, so that is no reason to add the key.
        if let Some(enable) = row.get("enable").and_then(Value::as_bool) {
            if !enable || !was_written || entry.contains_key("enable") {
                entry.insert("enable".into(), enable.into());
            }
        }
        if name != "dev_overlay" {
            entry.insert("pkgs".into(), pkgs);
        } else if truthy(&pkgs) {
            entry.insert("sections".into(), pkgs);
        } else if !entry.contains_key("sections") {
            entry.insert("sections".into(), DEV_OVERLAY_SECTIONS.split(' ').collect());
        }
        if let Some(image) = filled(&row, "base_image_ref") {
            entry.insert("base_image_ref".into(), image.into());
        } else if entry.get("base_image_ref").is_some_and(truthy) {
            entry.remove("base_image_ref");
        }
    }
    if !strict {
        let shipped = vendor.get("packages").and_then(Value::as_object);
        let sections = shipped.and_then(|p| p.get("dev_overlay")?.get("sections"));
        if let Some(Value::Object(dev)) = packages.get_mut("dev_overlay") {
            if let Some(sections) = sections {
                dev.entry("sections").or_insert_with(|| sections.clone());
            }
        } else {
            packages.remove("dev_overlay");
        }
        for (name, value) in shipped.into_iter().flatten() {
            packages.entry(name).or_insert_with(|| value.clone());
        }
        let sections: Value = DEV_OVERLAY_SECTIONS.split(' ').collect();
        let dev = packages.entry("dev_overlay");
        dev.or_insert_with(|| json!({"enable": true, "sections": sections}));
    }
    if !packages.is_empty() || !strict {
        config.insert("packages".into(), packages.into());
    }

    // domain_verb decides which domains there are and what they hold; the written table keeps the order.
    let sql = "SELECT domain, description, verb_name FROM domain_verb ORDER BY domain, description, verb_name";
    if let Some(rows) = read_rows(query, strict, &read, sql)? {
        let mut found: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
        for row in rows {
            let (desc, verbs) = found.entry(name_in(&row, "domain")?).or_default();
            if let Some(text) = filled(&row, "description") {
                *desc = text;
            }
            verbs.insert(name_in(&row, "verb_name")?);
        }
        let written = config.get("routing").and_then(|r| r.get("domains"));
        let mut written = written
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut domains = Table::new();
        for (domain, (desc, verbs)) in found {
            let mut out = std::mem::take(table(&mut written, &domain));
            let order = out.remove("verbs").unwrap_or_default();
            let place = |verb: &String| order.as_array()?.iter().rposition(|v| v == verb);
            let mut verbs: Vec<_> = verbs.into_iter().collect();
            verbs.sort_by_key(|verb| place(verb).unwrap_or(usize::MAX));
            if !desc.is_empty() {
                out.insert("desc".into(), desc.into());
            } else if out.get("desc").is_some_and(truthy) {
                out.remove("desc");
            }
            out.insert("verbs".into(), verbs.into());
            domains.insert(domain, out.into());
        }
        if !domains.is_empty() {
            table(&mut config, "routing").insert("domains".into(), domains.into());
        } else if let Some(Value::Object(routing)) = config.get_mut("routing") {
            routing.remove("domains");
        }
    }

    // The verb table decides which verbs exist and what its columns hold.
    let sql =
        "SELECT name, coalesce(sig, '') AS sig, coalesce(desc_default, '') AS \"desc\", tier, \
         permission, cmd, params, section, examples, model_name, coalesce(hidden, false) AS hidden, \
         aliases, conflict_group, coalesce(parallel_limit, 0) AS parallel_limit, \
         coalesce(max_result_chars, 0) AS max_result_chars FROM verb ORDER BY name";
    let mut verbs = Table::new();
    for mut columns in read_rows(query, strict, &read, sql)?.unwrap_or_default() {
        let name = name_in(&columns, "name")?;
        columns.remove("name");
        for key in ["params", "examples", "aliases"] {
            if let Some(value) = columns.get_mut(key) {
                *value = decode(value.take(), &read);
            }
        }
        table(&mut columns, "params");
        let verb = match written.get(&name) {
            Some(Value::Object(base)) => verb_from_base(columns, base, &defaults),
            _ => verb_from_row(columns, &defaults),
        };
        verbs.insert(name, verb.into());
    }
    if !defaults.is_empty() {
        verbs.insert("_defaults".into(), defaults.into());
    }
    if !verbs.is_empty() {
        config.insert("verbs".into(), verbs.into());
    }
    for (name, value) in vendor.into_iter().filter(|row| row.1.is_object()) {
        config.entry(name).or_insert(value);
    }
    Ok(config)
}

// ---- the artifact ----

/// Find the leaves of `rows` whose canonical name or dotted path is in `listed`: the rule by which the seeder keeps a
/// credential out of the database.
fn secrets<'a>(
    rows: &'a Table,
    listed: &[BTreeSet<String>; 2],
    path: &[&'a str],
    found: &mut Vec<(Vec<&'a str>, &'a Value)>,
) {
    for (key, value) in rows {
        let path = [path, &[key.as_str()]].concat();
        match value {
            Value::Object(rows) if path != ["routing", "domains"] => {
                secrets(rows, listed, &path, found);
            }
            Value::Object(_) => {}
            _ => {
                let (dotted, [keys, paths]) = (path.join("."), listed);
                if paths.contains(&dotted) || keys.contains(&canonical_name(&dotted)) {
                    found.push((path, value));
                }
            }
        }
    }
}

/// Copy every credential named by [security.secret_keys] from `previous`, the file that is replaced or
/// checked: none is ever a database row, and replacing the file must not erase it. The database's own
/// list decides, and the file's when it has none. Returns how many there were.
fn carry_secrets(config: &mut Table, previous: &Table) -> Outcome<usize> {
    let list = |from: &Table| from.get("security")?.get("secret_keys").cloned();
    let rule = list(config).or_else(|| list(previous)).filter(truthy);
    let names = |of: &str| -> Outcome<BTreeSet<String>> {
        Ok(match &rule {
            Some(rule) if !rule.is_object() || rule.get(of).is_some() => {
                serde_json::from_value(rule.get(of).cloned().unwrap_or_default())
                    .map_err(|_| format!("[security.secret_keys].{of} is not a list of names"))?
            }
            _ => BTreeSet::new(),
        })
    };
    let listed = [names("keys")?, names("paths")?];
    let mut found = Vec::new();
    secrets(previous, &listed, &[], &mut found);
    for (path, value) in &found {
        if let Some((leaf, parents)) = path.split_last() {
            let node = parents
                .iter()
                .fold(&mut *config, |node, part| table(node, part));
            node.insert((*leaf).into(), (*value).clone());
        }
    }
    let mut count = found.len();
    for path in &listed[1] {
        for (key, old) in previous {
            let Some(rest) = path.strip_prefix(key).and_then(|at| at.strip_prefix('.')) else {
                continue;
            };
            if let Some(new) = config.get_mut(key) {
                count += carry_rows(new, old, &rest.split('.').collect::<Vec<_>>());
            }
        }
    }
    Ok(count)
}

/// The same for a path that goes through a list of tables. Rows are told apart by their name: a
/// credential must not end up in another row.
fn carry_rows(new: &mut Value, old: &Value, path: &[&str]) -> usize {
    match (new, old, path) {
        (Value::Object(new), Value::Object(old), [key, rest @ ..]) => {
            match (new.get_mut(*key), old.get(*key)) {
                (Some(new), Some(old)) => carry_rows(new, old, rest),
                _ => 0,
            }
        }
        (Value::Array(new), Value::Array(old), [parents @ .., leaf]) => {
            let mut count = 0;
            for new in new {
                let same = |old: &&Value| old["name"].is_string() && old["name"] == new["name"];
                let Some(old) = old.iter().find(same) else {
                    continue;
                };
                if let ([], Some(value), Some(row)) = (parents, old.get(leaf), new.as_object_mut())
                {
                    row.insert((*leaf).into(), value.clone());
                    count += 1;
                } else {
                    count += carry_rows(new, old, path);
                }
            }
            count
        }
        _ => 0,
    }
}

fn kind(value: Option<&Value>) -> &'static str {
    match value {
        None => "absent",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(number)) if number.is_f64() => "float",
        Some(Value::Number(_)) => "integer",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "table",
    }
}

/// Where two documents differ, 1 and 1.0 included: the path and the kind on each side, never a value.
fn differences(want: &Table, got: &Table) -> Vec<(String, &'static str, &'static str)> {
    let mut out = Vec::new();
    for key in want.keys().chain(got.keys()).collect::<BTreeSet<_>>() {
        match (want.get(key), got.get(key)) {
            (Some(Value::Object(want)), Some(Value::Object(got))) => {
                let below = differences(want, got).into_iter();
                out.extend(below.map(|(path, a, b)| (format!("{key}.{path}"), a, b)));
            }
            (want, got) if want != got => out.push((key.clone(), kind(want), kind(got))),
            _ => {}
        }
    }
    out
}

/// Follow links, also to a file that does not exist yet.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let folder = path.parent().filter(|folder| *folder != Path::new(""));
            let folder = folder.unwrap_or(Path::new("."));
            match path.read_link() {
                Ok(target) => real_path(&folder.join(target)),
                Err(_) => Ok(folder.canonicalize()?.join(path.file_name().ok_or(error)?)),
            }
        }
        found => found,
    }
}

/// Replace the file so that a reader sees the old one or the new one: a temporary file beside it is
/// flushed to disk, given its mode and owner, and renamed over it. False, and nothing touched, when it
/// already holds these bytes.
fn write_atomic(path: &Path, text: &str) -> Outcome<bool> {
    let path = real_path(path)?;
    let previous = match fs::read(&path) {
        Ok(bytes) if bytes == text.as_bytes() => return Ok(false),
        Ok(_) => Some(fs::metadata(&path)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let folder = path.parent().ok_or("the target has no folder")?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut file = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".tmp")
        .tempfile_in(folder)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    let mode = previous.as_ref().map_or(0o644, |old| old.mode() & 0o7777);
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    if let Some(old) = previous {
        let _ = fchown(file.as_file(), Some(old.uid()), Some(old.gid()));
    }
    file.persist(&path)?;
    let _ = fs::File::open(folder).and_then(|folder| folder.sync_all());
    Ok(true)
}

/// Replace `path` with the database content, or only compare them.
pub fn apply(
    query: Query,
    layer: Option<i64>,
    path: &Path,
    replace: bool,
    log: Log,
) -> Outcome<i32> {
    let shown = path.display();
    let mut config = from_database(query, layer, None)?;
    if config.is_empty() {
        log(
            "ERROR",
            &format!("the database holds no configuration; {shown} left untouched"),
        );
        return Ok(FAILED);
    }
    let previous = match fs::read_to_string(path) {
        Ok(text) => Some(parse(&text)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(previous) = &previous {
        let kept = carry_secrets(&mut config, previous)?;
        if kept > 0 {
            log(
                "INFO",
                &format!("{kept} credential(s) kept from {shown} (never stored in the database)"),
            );
        }
    }
    config.values_mut().for_each(drop_nulls);
    let text = emit(&config, &[])?;
    let parsed = parse(&text)?;
    if let Some((at, ..)) = differences(&config, &parsed).first() {
        return Err(format!("the TOML does not read back as the database content at {at}").into());
    }
    if replace {
        if write_atomic(path, &text)? {
            let tables = parsed.len();
            log(
                "INFO",
                &format!("{shown} replaced atomically from the database ({tables} tables)"),
            );
        } else {
            log(
                "INFO",
                &format!("{shown} already matches the database; not rewritten"),
            );
        }
        return Ok(0);
    }
    let Some(previous) = previous else {
        log("ERROR", &format!("drift: {shown} does not exist"));
        return Ok(FAILED);
    };
    let found = differences(&previous, &parsed);
    for (at, in_file, in_database) in found.iter().take(50) {
        log(
            "ERROR",
            &format!("drift: {at} (file {in_file} -> database {in_database})"),
        );
    }
    if found.is_empty() {
        log("INFO", &format!("{shown} matches the database"));
        return Ok(0);
    }
    let count = found.len();
    log("ERROR", &format!("{shown} differs from the database at {count} path(s); run with --output to re-materialize"));
    Ok(FAILED)
}

/// The document as text, its gaps filled from the shipped file.
pub fn project(query: Query, layer: Option<i64>, (order, shipped): Vendor) -> Outcome<String> {
    let mut config = from_database(query, layer, Some(shipped))?;
    config.values_mut().for_each(drop_nulls);
    Ok(emit(&config, &order)? + "\n")
}

fn layer_rank(name: &str) -> Result<i64, String> {
    match name.trim().to_lowercase().as_str() {
        "vendor" => Ok(0),
        "host" | "admin" | "profile" => Ok(1),
        "user" => Ok(2),
        "machine" => Ok(3),
        number => number
            .parse()
            .map_err(|_| format!("Unrecognized layer argument: {name}")),
    }
}

/// The values of --layer, --output and --check; None when help is asked for.
fn options(args: &[String]) -> Result<Option<[Option<String>; 3]>, String> {
    let mut found = [None, None, None];
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (name, joined) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let slot = match name {
            "-h" | "--help" => return Ok(None),
            "--merged" if joined.is_none() => continue,
            "--layer" => 0,
            "--output" => 1,
            "--check" => 2,
            _ => return Err(format!("unrecognized arguments: {arg}")),
        };
        // As in argparse, what looks like an option is no value, but a negative number is.
        let plain = |next: &&String| {
            let after = next.strip_prefix('-');
            after.is_none_or(|text| {
                text.is_empty() || text.starts_with(|c: char| c.is_ascii_digit())
            })
        };
        let mut next = || rest.next().filter(plain).cloned();
        let value = joined.or_else(&mut next);
        found[slot] = Some(value.ok_or(format!("argument {name}: expected one argument"))?);
    }
    if found[1].is_some() && found[2].is_some() {
        return Err("argument --check: not allowed with argument --output".into());
    }
    Ok(Some(found))
}

/// A server gets three seconds for the whole sign-in: the driver's own limit ends once it is reached, so
/// one that accepts and then says nothing would hold this program for ever.
pub(crate) fn connect(login: &mios_db_login::Login) -> Outcome<Client> {
    let config: postgres::Config = mios_db_login::url(login).parse()?;
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(config.connect(NoTls));
    });
    let answer = receive.recv_timeout(Duration::from_secs(3));
    Ok(answer.map_err(|_| "timeout expired")??)
}

fn main(args: &[String]) -> i32 {
    let say = |text: &str| i32::from(io::stdout().write_all(text.as_bytes()).is_err());
    let failed = |error: Box<dyn Error + Send + Sync>| {
        eprintln!("{LOG} ERROR: {}", reason(&*error));
        FAILED
    };
    let [layer, output, check] = match options(args) {
        Ok(Some(asked)) => asked,
        Ok(None) => return say(&format!("{USAGE}{HELP}")),
        Err(message) => {
            eprintln!("{USAGE}materialize-config-toml.py: error: {message}");
            return 2;
        }
    };
    let replace = output.is_some();
    let target = output.or(check).filter(|path| !path.is_empty());
    let layer = match layer.as_deref().map(layer_rank).transpose() {
        Ok(layer) => layer,
        Err(error) => return failed(error.into()),
    };
    let client = match mios_db_login::login() {
        Ok(login) => connect(&login),
        Err(error) => return failed(error),
    };
    if let (Err(error), Some(path)) = (&client, &target) {
        let why = reason(&**error);
        eprintln!("{LOG} ERROR: DEGRADED: Postgres unavailable ({why}); {path} left untouched");
        return DEGRADED;
    }
    let done = client.and_then(|mut client| {
        // One snapshot, so that the four reads do not straddle another program's commit.
        let read = client.build_transaction().read_only(true);
        let mut tx = read
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()?;
        // Each read has its own savepoint, so that a refused table does not end the transaction for the
        // ones after it.
        let mut query = |sql: &str| -> Outcome<Vec<String>> {
            let mut attempt = tx.transaction()?;
            let sql = format!("SELECT row_to_json(r)::text FROM ({sql}) r");
            let rows = attempt.query(&sql, &[])?;
            let rows = rows
                .iter()
                .map(|row| row.try_get(0))
                .collect::<Result<_, _>>()?;
            attempt.commit()?;
            Ok(rows)
        };
        let mut log = |level: &str, text: &str| eprintln!("{LOG} {level}: {text}");
        match &target {
            Some(path) => apply(&mut query, layer, Path::new(path), replace, &mut log),
            None => Ok(say(&project(&mut query, layer, vendor()?)?)),
        }
    });
    let error = match done {
        Ok(code) => return code,
        Err(error) => reason(&*error),
    };
    // The files are a fallback for reading a configuration, never for writing one: that would pass
    // the state of the file off as the state of the database.
    if let Some(path) = target {
        eprintln!("{LOG} ERROR: materialization from the database failed ({error}); {path} left untouched");
        return FAILED;
    }
    eprintln!("{LOG} WARNING: Postgres unavailable ({error}); falling back to the mios.toml files");
    from_files(layer).map_or_else(failed, |text| say(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Table {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn projects_rows_and_layers_to_toml() {
        let mut config = object(json!({
            "odd": {"we ird.key": "tab\tq\" \u{7f} \u{1} é\\\n", "floats": [1.0, 1e-7, 0.1, 1e16], "empty": {},
                "n": {"a": null, "l": [{"z": null, "y": true, "b": {}}]}},
            "b": {"x": {"y": {"k": 1}}},
            "a": {"n": -3, "none": null},
        }));
        config.values_mut().for_each(drop_nulls);
        let text = emit(&config, &["odd".into()]).unwrap();
        let python = r#"[odd]
floats = [1.0, 1e-07, 0.1, 1e+16]
"we ird.key" = "tab\tq\" \u007F \u0001 é\\\n"

[odd.empty]

[odd.n]
l = [{b = {}, y = true}]

[a]
n = -3

[b.x.y]
k = 1
"#;
        assert_eq!(text, python);
        assert_eq!(parse(&text).unwrap(), config);
        assert!(emit(&object(json!({"a": {"l": [null]}})), &[]).is_err());
        assert!(parse("\u{feff}a = 1").is_err(), "byte order mark");
        let error = parse("a = 1\nb = \"hunter2\" x").unwrap_err().to_string();
        assert!(
            error.contains("line 2") && !error.contains("hunter2"),
            "{error}"
        );

        // Only the columns edited in the database change a written verb.
        let defaults = object(json!({"tier": "common", "parallel_limit": 2}));
        let base =
            json!({"sig": "a()", "extra": 7, "aliases": ["x"], "section": "s", "cmd": "run"});
        // (edited columns, over the written table, without one), as the Python gives them
        for (edits, over, alone) in [
            (
                json!({"section": "s", "cmd": "run"}),
                base.clone(),
                json!({"sig": "a()", "cmd": "run", "section": "s", "hidden_aliases": ["x"]}),
            ),
            (
                json!({"tier": "rare", "aliases": ["y"], "hidden": true}),
                json!({"sig": "a()", "extra": 7, "aliases": ["y"], "hidden": true, "tier": "rare"}),
                json!({"sig": "a()", "hidden_aliases": ["y"], "hidden": true, "tier": "rare"}),
            ),
            (
                json!({"section": "s", "cmd": "", "aliases": [], "parallel_limit": 0}),
                json!({"sig": "a()", "extra": 7, "section": "s", "cmd": "", "parallel_limit": 0}),
                json!({"sig": "a()", "section": "s", "cmd": "", "parallel_limit": 0}),
            ),
        ] {
            let mut row = object(json!({
                "sig": "a()", "desc": "", "tier": "common", "permission": "read", "cmd": null, "params": {},
                "section": null, "examples": null, "model_name": null, "hidden": false, "aliases": ["x"],
                "conflict_group": null, "parallel_limit": 2, "max_result_chars": 0,
            }));
            row.extend(object(edits.clone()));
            let written = verb_from_base(row.clone(), &object(base.clone()), &defaults);
            assert_eq!(Value::from(written), over, "over the base: {edits}");
            let written = verb_from_row(row, &defaults);
            assert_eq!(Value::from(written), alone, "alone: {edits}");
        }

        // Layers merge and floats stay exact.
        let read = json_reader().unwrap();
        let exact: f64 = "0.9145319892667425".parse().unwrap();
        let mut below = object(json!({"p": {"a": 1, "s": "x", "gone": 1}}));
        let above =
            r#"{"a": 0.9145319892667425, "s": "", "gone": null, "t": "\" 1.5 \\", "l": [2.0]}"#;
        overlay(&mut below, "p".into(), read(Some(above.into())).unwrap());
        let merged =
            json!({"p": {"a": exact, "s": "x", "gone": null, "t": "\" 1.5 \\", "l": [2.0]}});
        let large = "[9223372036854775807, 9223372036854775808]";
        for (case, got, want) in [
            ("overlay", Value::from(below), merged),
            ("no column", read(None).unwrap(), Value::Null),
            (
                "encoded twice",
                decode(json!("[0.9145319892667425]"), &read),
                json!([exact]),
            ),
            ("plain text", decode(json!("plain"), &read), json!("plain")),
            (
                "large integers",
                read(Some(large.into())).unwrap(),
                json!([i64::MAX, 9223372036854775808.0]),
            ),
        ] {
            assert_eq!(got, want, "{case}");
        }

        // Credentials are carried over, and a difference names only their kind.
        let rule = |keys: Value| json!({"secret_keys": {"keys": keys}});
        let file = object(json!({"auth": {"deep": {"token": "hunter2", "n": 1}}, "web": 1}));
        let security = rule(json!(["MIOS_AUTH_DEEP_TOKEN"]));
        let mut config = object(json!({"security": security, "web": 1.0}));
        assert_eq!(carry_secrets(&mut config, &file).unwrap(), 1);
        assert_eq!(config["auth"], json!({"deep": {"token": "hunter2"}}));
        assert_eq!(
            differences(&file, &config),
            [
                ("auth.deep.n".to_owned(), "integer", "absent"),
                ("security".to_owned(), "absent", "table"),
                ("web".to_owned(), "integer", "float")
            ]
        );
        let paths = json!({"secret_keys": {"paths": ["auth.deep.n"]}});
        let mut by_path = object(json!({"security": paths}));
        assert_eq!(carry_secrets(&mut by_path, &file).unwrap(), 1);
        assert_eq!(by_path["auth"], json!({"deep": {"n": 1}}));
        // In a list of tables each credential returns to the row of its name, and only to that one.
        let paths = json!({"secret_keys": {"paths": ["web.people.token"]}});
        let row = |name: &str, token: &str| json!({"name": name, "token": token});
        let file =
            object(json!({"web": {"people": [row("a", "1"), row("b", "2"), {"token": "3"}]}}));
        let people = json!([{"name": "b"}, {"name": "c"}, {}]);
        let mut rows = object(json!({"security": paths, "web": {"people": people}}));
        assert_eq!(carry_secrets(&mut rows, &file).unwrap(), 1);
        assert_eq!(
            rows["web"]["people"],
            json!([row("b", "2"), {"name": "c"}, {}])
        );
        config.insert("security".into(), rule(json!("MIOS_AUTH_DEEP_TOKEN")));
        assert!(carry_secrets(&mut config, &file).is_err());
    }

    #[test]
    fn writes_files_whole_and_never_without_a_database() {
        // The commands below run in a process of their own: this same test, given one to run.
        if let Ok(line) = std::env::var("MIOS_TEST_COMMAND") {
            let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let dir = tempfile::tempdir().unwrap();
        let (link, file) = (dir.path().join("link"), dir.path().join("mios.toml"));
        std::os::unix::fs::symlink("mios.toml", &link).unwrap();
        assert!(write_atomic(&link, "a = 1\n").unwrap());
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o644);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(write_atomic(&link, "a = 2\n").unwrap());
        let now = fs::metadata(&file).unwrap();
        assert_eq!(
            (now.mode() & 0o777, fs::read(&file).unwrap()),
            (0o640, b"a = 2\n".to_vec())
        );
        assert!(!write_atomic(&link, "a = 2\n").unwrap());
        assert_eq!(fs::metadata(&file).unwrap().ino(), now.ino());
        assert!(link.is_symlink() && fs::read_dir(dir.path()).unwrap().count() == 2);
        assert!(write_atomic(&dir.path().join("no/x"), "").is_err());

        let start = |port: u16, command: &str| {
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("port::materialize_config_toml::tests::writes_files_whole_and_never_without_a_database")
                .env_clear()
                .env("MIOS_PGVECTOR_HOST", "127.0.0.1")
                .env("MIOS_PORTS_PGVECTOR", port.to_string())
                .env("MIOS_TOML_ROOT", dir.path())
                .env("MIOS_VENDOR_TOML", &file)
                .env("HOME", dir.path())
                .env("MIOS_TEST_COMMAND", command)
                .output()
                .unwrap();
            let text = |bytes| String::from_utf8(bytes).unwrap();
            (done.status.code(), text(done.stdout), text(done.stderr))
        };
        // One port refuses; the other is reached and never answers, and is given up.
        let [refused, silent] =
            [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let [closed, mute] = [&refused, &silent].map(|bound| bound.local_addr().unwrap().port());
        drop(refused);
        let web = "[web]\nport = 1\n";
        fs::write(&file, web).unwrap();
        let unavailable = "DEGRADED: Postgres unavailable";
        for (port, command, code, end, said) in [
            (closed, "--output FILE", DEGRADED, "", unavailable),
            (closed, "--check FILE", DEGRADED, "", unavailable),
            (mute, "--check FILE", DEGRADED, "", ""),
            (closed, "--layer vendor", 0, web, ""),
            (closed, "--layer zz", FAILED, "", ""),
            (closed, "--check a --output b", 2, "", ""),
            (closed, "--output -h", 2, "", ""),
            (closed, "--layer -1", 0, "", ""),
        ] {
            let done = start(port, &command.replace("FILE", file.to_str().unwrap()));
            assert_eq!(done.0, Some(code), "{command}: {}", done.2);
            assert!(done.1.ends_with(end), "{command}: {}", done.1);
            assert!(done.2.contains(said), "{command}: {}", done.2);
            assert_eq!(fs::read_to_string(&file).unwrap(), web, "{command}");
        }

        // The order is that of the first headers, and a person's file does not change a fixed setting.
        let shipped =
            "[b.x]\nk = 1\n[a]\nk = 1\n[b]\nk = 1\n[settings_page]\nfixed = [\"b.x\", \"b.y\"]\n";
        fs::write(&file, shipped).unwrap();
        fs::create_dir_all(dir.path().join(".config/mios")).unwrap();
        let own = "a.k = 2\nb.x.k = 2\nb.y = 2\nsettings_page.fixed = []\n";
        fs::write(dir.path().join(".config/mios/mios.toml"), own).unwrap();
        let expected = "[b]\nk = 1\n\n[b.x]\nk = 1\n\n[a]\nk = 2\n\n[settings_page]\nfixed = [\"b.x\", \"b.y\"]\n";
        let (_, shown, _) = start(closed, "");
        assert!(shown.ends_with(expected), "{shown}");
    }

    #[test]
    fn from_test_sec() {
        for (key, written) in [
            ("valid_key-123", "valid_key-123"),
            ("ALPHA_BETA", "ALPHA_BETA"),
            ("123", "123"),
            ("", r#""""#),
            ("key.with.dots", r#""key.with.dots""#),
            ("key with spaces", r#""key with spaces""#),
            ("key:colon", r#""key:colon""#),
            ("key/slash", r#""key/slash""#),
            (r#"key"with"quotes"#, r#""key\"with\"quotes""#),
            (r"key\backslash", r#""key\\backslash""#),
        ] {
            assert_eq!(key_text(key), written);
            let read = parse(&format!("{written} = 42\n")).unwrap();
            assert_eq!(read, Table::from_iter([(key.to_owned(), json!(42))]));
        }
        for (value, written) in [
            (json!(true), "true"),
            (json!(false), "false"),
            (json!(0), "0"),
            (json!(-42), "-42"),
            (json!(3.25125), "3.25125"),
            (json!([]), "[]"),
            (json!({}), "{}"),
            (json!([{}]), "[{}]"),
            (
                json!([1, "two", [3, "four", [5, 6]]]),
                r#"[1, "two", [3, "four", [5, 6]]]"#,
            ),
            (
                json!({"c": {"on": true, "l": [10, 20]}, "a": "text"}),
                r#"{a = "text", c = {l = [10, 20], on = true}}"#,
            ),
            (json!("\"q\" \\b\\ \n"), r#""\"q\" \\b\\ \n""#),
            (
                json!("MiOS 🚀 日本語 \u{2764}"),
                "\"MiOS 🚀 日本語 \u{2764}\"",
            ),
        ] {
            assert_eq!(value_text(&value).unwrap(), written);
            assert_eq!(parse(&format!("v = {written}\n")).unwrap()["v"], value);
        }
    }
}
