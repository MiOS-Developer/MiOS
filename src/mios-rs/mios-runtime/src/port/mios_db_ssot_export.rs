// AI-hint: Projects config_kv rows into the stamped, secret-free mios.toml export and classifies how a file drifts from them.
// AI-related: usr/libexec/mios/mios-db-export, src/mios-rs/mios-runtime/src/port/mios_db_export.rs, usr/share/mios/postgres/schema-init.sql
//! The database rows are the source of truth and mios.toml is generated from them: the same row
//! set always gives the same bytes, parsing them gives back every value with its type, and
//! nothing here puts a value into an error or a report, only key paths.
use crate::support::{float_repr, Json};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

/// A library for mios-db-export; it has no program of its own.
pub const TOOLS: &[crate::Tool] = &[];

const SCHEMA_VERSION: u64 = 1;
const STAMP_PREFIX: &str = "# mios-db-ssot-export:";
pub const HEADER: &str = "\
# AI-hint: Generated export of PostgreSQL config_kv; edit the DB and regenerate with mios-db-export.
# AI-doc: usr/share/doc/mios/reference/everything-db-driven.md
# AI-related: usr/lib/mios/mios_db_config.py, usr/share/mios/postgres/schema-init.sql
# GENERATED FILE -- DO NOT EDIT. Source of truth: PostgreSQL config_kv (DB-SSOT).
# Change the database and regenerate; a hand edit is detected as drift and overwritten.
";
/// Credential-shaped values, whatever their key is called. `${VAR}` in the password slot of a
/// URL refers to a secret and is not one.
const SECRET_VALUES: &str = r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|\bgh[pousr]_[A-Za-z0-9]{36,}\b|\bgithub_pat_[A-Za-z0-9_]{40,}\b|(?i:[a-z][a-z0-9+.-]*://[^\s/:@$]+:(?:[^\s/@$][^\s/@]*|\$(?:[^\s/@{][^\s/@]*)?)@)";

#[derive(Debug, PartialEq)]
pub enum ExportError {
    /// The rows are malformed or hold a value TOML cannot carry.
    Refused(String),
    /// A credential would be exported, or nothing says what is secret.
    SecretLeak(String),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (Self::Refused(why) | Self::SecretLeak(why)) = self;
        f.write_str(why)
    }
}

impl std::error::Error for ExportError {}

fn refuse<T>(why: impl Into<String>) -> Result<T, ExportError> {
    Err(ExportError::Refused(why.into()))
}

/// A scope or key inside an error, as Python's repr shows it, so a control character never
/// reaches a terminal.
fn quoted(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote || c == '\\' => out.extend(['\\', c]),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `SELECT scope, key, value::text, layer`
pub type RawRow = (String, String, Option<String>, Option<i64>);
/// Scope, key, value, layer.
pub type Row = (String, String, Json, i64);

/// How a file relates to the rows.
#[derive(Debug, Default, PartialEq)]
pub struct DriftReport {
    /// in_sync, stale (an untouched export of older rows), divergent (edited since),
    /// unmanaged (no stamp) or invalid.
    pub status: &'static str,
    pub detail: String,
    /// In the file only, in the rows only, and in both with different values.
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

impl DriftReport {
    pub fn ok(&self) -> bool {
        self.status == "in_sync"
    }
}

/// A value that is not JSON is an error: taking it for a bare string would change its type.
pub fn decode_rows(rows: impl IntoIterator<Item = RawRow>) -> Result<Vec<Row>, ExportError> {
    rows.into_iter()
        .map(|(scope, key, text, layer)| {
            let value = match text.as_deref().map(exact_json) {
                None => Json::Null,
                Some(Ok(value)) => value,
                Some(Err(why)) => {
                    let (scope, key) = (quoted(&scope), quoted(&key));
                    return refuse(format!("config_kv value for {scope}.{key} {why}"));
                }
            };
            Ok((scope, key, value, layer.unwrap_or(0)))
        })
        .collect()
}

/// serde_json may round a float's last digit and turns a large integer into a float, so numbers
/// go through it as tagged strings and are read here.
fn exact_json(text: &str) -> Result<Json, &'static str> {
    const INVALID: &str = "is not valid JSON";
    serde_json::from_str::<serde::de::IgnoredAny>(text).map_err(|_| INVALID)?;
    let (mut tagged, mut quoted, mut escaped) = (String::new(), false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if !quoted && (c == '-' || c.is_ascii_digit()) {
            tagged.push_str("\"n");
            tagged.push(c);
            while let Some(c) =
                chars.next_if(|c| matches!(c, '0'..='9' | '.' | 'e' | 'E' | '+' | '-'))
            {
                tagged.push(c);
            }
            tagged.push('"');
            continue;
        }
        tagged.push(c);
        if c == '"' && !escaped {
            quoted = !quoted;
            if quoted {
                tagged.push('s');
            }
        }
        escaped = quoted && c == '\\' && !escaped;
    }
    untag(Json::parse_exact(&tagged).map_err(|_| INVALID)?)
        .ok_or("holds a number outside the TOML range")
}

fn untag(value: Json) -> Option<Json> {
    Some(match value {
        Json::Str(text) => match text.strip_prefix('n') {
            Some(number) if number.contains(['.', 'e', 'E']) => {
                Json::Float(number.parse().ok().filter(|n: &f64| n.is_finite())?)
            }
            Some(number) => Json::Int(number.parse().ok()?),
            None => Json::Str(text[1..].to_owned()),
        },
        Json::List(items) => Json::List(items.into_iter().map(untag).collect::<Option<_>>()?),
        Json::Dict(rows) => Json::Dict(
            rows.into_iter()
                .map(|(key, value)| Some((key[1..].to_owned(), untag(value)?)))
                .collect::<Option<_>>()?,
        ),
        other => other,
    })
}

/// The overlay rule: tables merge, anything else replaces, and an empty string never overrides
/// a value below it.
fn merge(into: &mut Vec<(String, Json)>, key: &str, value: &Json) {
    match (into.iter_mut().find(|row| row.0 == key), value) {
        (None, _) => into.push((key.to_owned(), value.clone())),
        (Some((_, Json::Dict(below))), Json::Dict(rows)) => {
            for (key, value) in rows {
                merge(below, key, value);
            }
        }
        (Some((_, below)), Json::Str(text)) if text.is_empty() && *below != Json::Null => {}
        (Some((_, below)), _) => *below = value.clone(),
    }
}

/// The `{scope: {key: value}}` tree, lower layers first. Two rows for one (layer, scope, key) are
/// refused, so arrival order never picks a winner.
fn project(rows: &[Row], layer: Option<i64>) -> Result<Json, ExportError> {
    let mut ordered = BTreeMap::new();
    for (scope, key, value, at) in rows {
        if ordered.insert((at, scope, key), value).is_some() {
            let (scope, key) = (quoted(scope), quoted(key));
            return refuse(format!(
                "duplicate config_kv row for {scope}.{key} at layer {at}"
            ));
        }
    }
    let mut tree = Vec::new();
    for ((at, scope, key), value) in ordered {
        if layer.is_none_or(|only| only == *at) {
            let row = Json::Dict(vec![(key.clone(), value.clone())]);
            merge(&mut tree, scope, &row);
        }
    }
    Ok(Json::Dict(tree))
}

fn join(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

/// The leaf count; an array is one leaf. JSON null has no TOML form.
fn count_leaves(value: &Json, path: &str) -> Result<usize, ExportError> {
    match value {
        Json::Null => refuse(format!("{path}: JSON null has no TOML form")),
        Json::Dict(rows) => rows
            .iter()
            .map(|(key, value)| count_leaves(value, &join(path, key)))
            .sum(),
        Json::List(items) => {
            for (index, item) in items.iter().enumerate() {
                count_leaves(item, &format!("{path}[{index}]"))?;
            }
            Ok(1)
        }
        _ => Ok(1),
    }
}

fn digest(tree: &Json) -> String {
    format!("{:x}", Sha256::digest(tree.compact(true, true)))
}

fn basic_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c.is_ascii_control() => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out + "\""
}

fn toml_key(key: &str) -> String {
    let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !key.is_empty() && key.chars().all(bare) {
        key.to_owned()
    } else {
        basic_string(key)
    }
}

fn sorted(rows: &[(String, Json)]) -> Vec<&(String, Json)> {
    let mut rows: Vec<_> = rows.iter().collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

fn toml_value(value: &Json) -> String {
    match value {
        Json::Float(number) => float_repr(*number),
        Json::Str(text) => basic_string(text),
        Json::List(items) => {
            let items: Vec<_> = items.iter().map(toml_value).collect();
            format!("[{}]", items.join(", "))
        }
        Json::Dict(rows) => {
            let rows: Vec<_> = sorted(rows)
                .into_iter()
                .map(|(key, value)| format!("{} = {}", toml_key(key), toml_value(value)))
                .collect();
            format!("{{{}}}", rows.join(", "))
        }
        plain => plain.compact(false, true),
    }
}

fn emit_table(out: &mut String, header: &str, rows: &[(String, Json)]) {
    let (tables, plain): (Vec<_>, Vec<_>) = sorted(rows)
        .into_iter()
        .partition(|row| matches!(row.1, Json::Dict(_)));
    if !header.is_empty() && (!plain.is_empty() || tables.is_empty()) {
        let _ = writeln!(out, "\n[{header}]");
        for (key, value) in plain {
            let _ = writeln!(out, "{} = {}", toml_key(key), toml_value(value));
        }
    }
    for (key, value) in tables {
        if let Json::Dict(rows) = value {
            emit_table(out, &join(header, &toml_key(key)), rows);
        }
    }
}

/// The MIOS_* name seed-db-config gives a dotted leaf when it keeps credentials out of config_kv.
fn env_name(dotted: &str) -> String {
    let allowed = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    let name = dotted.to_uppercase().replace(|c| !allowed(c), "_");
    if name.starts_with("MIOS_") {
        name
    } else {
        format!("MIOS_{name}")
    }
}

/// Leaves named by the rows' own [security.secret_keys] or holding a credential-shaped value.
/// Without a usable list nothing is known to be safe, so that is an error.
fn secret_paths(tree: &Json) -> Result<BTreeSet<String>, ExportError> {
    let policy = tree.get("security").and_then(|t| t.get("secret_keys"));
    let keys: BTreeSet<&str> = match policy.and_then(|p| p.get("keys")) {
        Some(Json::List(keys)) => keys.iter().filter_map(Json::as_str).collect(),
        _ => BTreeSet::new(),
    };
    let floor = match policy.and_then(|p| p.get("min_keys")) {
        Some(Json::Int(least)) => (*least).max(1),
        _ => 1,
    };
    if (keys.len() as i64) < floor {
        return Err(ExportError::SecretLeak(format!(
            "secret policy has {} key(s), fewer than the required {floor}; \
             refusing to export without knowing what is secret",
            keys.len()
        )));
    }
    let shape = Regex::new(SECRET_VALUES).map_err(|e| ExportError::Refused(e.to_string()))?;
    let mut found = BTreeSet::new();
    find_secrets(tree, "", &keys, &shape, &mut found);
    Ok(found)
}

fn find_secrets(
    tree: &Json,
    prefix: &str,
    keys: &BTreeSet<&str>,
    shape: &Regex,
    found: &mut BTreeSet<String>,
) {
    let Json::Dict(rows) = tree else { return };
    for (key, value) in rows {
        let path = join(prefix, key);
        if keys.contains(env_name(&path).as_str()) {
            found.insert(path);
        } else if matches!(value, Json::Dict(_)) {
            find_secrets(value, &path, keys, shape, found);
        } else if holds_secret(value, shape) {
            found.insert(path);
        }
    }
}

fn holds_secret(value: &Json, shape: &Regex) -> bool {
    match value {
        Json::Str(text) => shape.is_match(text),
        Json::List(items) => items.iter().any(|item| holds_secret(item, shape)),
        Json::Dict(rows) => rows.iter().any(|row| holds_secret(&row.1, shape)),
        _ => false,
    }
}

fn load(text: &str) -> Option<Json> {
    fn convert(value: toml::Value) -> Json {
        match value {
            toml::Value::String(text) => Json::Str(text),
            toml::Value::Integer(number) => Json::Int(number),
            toml::Value::Float(number) => Json::Float(number),
            toml::Value::Boolean(flag) => Json::Bool(flag),
            // Only a hand-written file has dates.
            toml::Value::Datetime(when) => Json::Str(format!("<datetime:{when}>")),
            toml::Value::Array(items) => Json::List(items.into_iter().map(convert).collect()),
            toml::Value::Table(rows) => {
                Json::Dict(rows.into_iter().map(|(k, v)| (k, convert(v))).collect())
            }
        }
    }
    toml::from_str(text).ok().map(convert)
}

/// The generated mios.toml text of `rows`, or of one `layer` of them, parsed back and compared
/// with the rows before it is returned.
pub fn export(rows: &[Row], layer: Option<i64>) -> Result<String, ExportError> {
    let tree = project(rows, layer)?;
    let leaves = count_leaves(&tree, "")?;
    let leaked = secret_paths(&tree)?;
    if !leaked.is_empty() {
        let paths: Vec<_> = leaked.into_iter().collect();
        return Err(ExportError::SecretLeak(format!(
            "config_kv holds credential leaves that must not be exported: {}",
            paths.join(", ")
        )));
    }
    let sum = digest(&tree);
    let mut text =
        format!("{HEADER}{STAMP_PREFIX} schema={SCHEMA_VERSION} sha256={sum} leaves={leaves}\n");
    if let Json::Dict(scopes) = &tree {
        emit_table(&mut text, "", scopes);
    }
    if load(&text).is_none_or(|back| digest(&back) != sum) {
        return refuse("export does not round-trip to the database projection");
    }
    Ok(text)
}

/// The schema and digest on the one stamp line, or None without a stamp.
fn parse_stamp(text: &str) -> Result<Option<(u64, &str)>, &'static str> {
    let mut stamps = text.lines().filter_map(|l| l.strip_prefix(STAMP_PREFIX));
    let Some(stamp) = stamps.next() else {
        return Ok(None);
    };
    if stamps.next().is_some() {
        return Err("more than one export stamp");
    }
    let number = |text: &str| -> Option<u64> {
        let digits = text.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| text.parse().ok()).flatten()
    };
    let read = || {
        let (schema, rest) = stamp.strip_prefix(" schema=")?.split_once(" sha256=")?;
        let (sum, leaves) = rest.split_once(" leaves=")?;
        number(leaves)?;
        let hex = sum.len() == 64 && sum.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        Some((number(schema)?, hex.then_some(sum)?))
    };
    read().map(Some).ok_or("malformed export stamp")
}

/// Dotted path to canonical JSON of each non-table leaf and empty table.
fn leaves(tree: &Json, prefix: &str, out: &mut BTreeMap<String, String>) {
    match tree {
        Json::Dict(rows) if !rows.is_empty() => {
            for (key, value) in rows {
                leaves(value, &join(prefix, key), out);
            }
        }
        leaf => {
            out.insert(prefix.to_owned(), leaf.compact(true, true));
        }
    }
}

/// Classify `text` against what `rows` export to now.
pub fn check_export(
    rows: &[Row],
    text: &str,
    layer: Option<i64>,
) -> Result<DriftReport, ExportError> {
    let expected = export(rows, layer)?;
    let report = |status, detail: &str| DriftReport {
        status,
        detail: detail.to_owned(),
        ..Default::default()
    };
    let Some(file) = load(text) else {
        return Ok(report("invalid", "not valid TOML"));
    };
    let stamp = match parse_stamp(text) {
        Ok(stamp) => stamp,
        Err(why) => return Ok(report("invalid", why)),
    };
    if text == expected {
        return Ok(report("in_sync", ""));
    }
    // Read back like the file, so two leaves that share a dotted path resolve alike in both.
    let tree = load(&expected).unwrap_or(Json::Null);
    let found = match stamp {
        None => report("unmanaged", "no export stamp; not a generated file"),
        Some((schema, _)) if schema != SCHEMA_VERSION => {
            report("invalid", &format!("unknown export schema {schema}"))
        }
        Some((_, sum)) if digest(&file) != sum => report(
            "divergent",
            "content does not match its own stamp (edited after generation)",
        ),
        Some((_, sum)) if digest(&tree) != sum => {
            report("stale", "export predates the current database rows")
        }
        Some(_) => report(
            "divergent",
            "content matches the database but the bytes are not the canonical export",
        ),
    };
    let (mut in_rows, mut in_file) = (BTreeMap::new(), BTreeMap::new());
    leaves(&tree, "", &mut in_rows);
    leaves(&file, "", &mut in_file);
    let missing = |from: &BTreeMap<String, String>, other: &BTreeMap<String, String>| {
        from.keys()
            .filter(|path| !other.contains_key(*path))
            .cloned()
            .collect()
    };
    Ok(DriftReport {
        added: missing(&in_file, &in_rows),
        removed: missing(&in_rows, &in_file),
        changed: in_rows
            .iter()
            .filter(|(path, value)| in_file.get(*path).is_some_and(|other| other != *value))
            .map(|(path, _)| path.clone())
            .collect(),
        ..found
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from the Python this replaces, for `base()`.
    const EXPORTED: &str = r##"# AI-hint: Generated export of PostgreSQL config_kv; edit the DB and regenerate with mios-db-export.
# AI-doc: usr/share/doc/mios/reference/everything-db-driven.md
# AI-related: usr/lib/mios/mios_db_config.py, usr/share/mios/postgres/schema-init.sql
# GENERATED FILE -- DO NOT EDIT. Source of truth: PostgreSQL config_kv (DB-SSOT).
# Change the database and regenerate; a hand edit is detected as drift and overwritten.
# mios-db-ssot-export: schema=1 sha256=2a66cdceaa7a5af21a83ee48809de983aa18ff078f8ca57c89dedee38c17bbff leaves=8

[agent.pipe]
fanout = 3

[agent.pipe.none]

[agent.pipe.router]
lane = "light"

[host]
"odd key.x" = "x]\n[evil]\n\"q\" \\ \u0001"

[security.secret_keys]
keys = ["MIOS_IDENTITY_OWNER_PASSWORD"]
min_keys = 1

[settings]
dims = [80, 1.0, true, {a = "café", b = 1e+16}]
motd = "hi"

[theme]
accent = "#00bbee"
"##;

    fn rows(rows: &[(&str, &str, &str, i64)]) -> Result<Vec<Row>, ExportError> {
        decode_rows(rows.iter().map(|(scope, key, text, layer)| {
            let (scope, key) = (scope.to_string(), key.to_string());
            (scope, key, Some(text.to_string()), Some(*layer))
        }))
    }

    fn base(extra: &[(&str, &str, &str, i64)]) -> Result<Vec<Row>, ExportError> {
        let mut all = vec![
            ("theme", "accent", r##""#00bbee""##, 2),
            ("theme", "accent", r##""#ff00aa""##, 0),
            ("settings", "motd", r#""""#, 2),
            ("settings", "motd", r#""hi""#, 0),
            (
                "settings",
                "dims",
                r#"[80, 1.0, true, {"b": 1e16, "a": "caf\u00e9"}]"#,
                0,
            ),
            ("host", "odd key.x", r#""x]\n[evil]\n\"q\" \\ \u0001""#, 0),
            (
                "agent",
                "pipe",
                r#"{"router": {"lane": "light"}, "fanout": 3, "none": {}}"#,
                0,
            ),
            (
                "security",
                "secret_keys",
                r#"{"keys": ["MIOS_IDENTITY_OWNER_PASSWORD"], "min_keys": 1}"#,
                0,
            ),
        ];
        all.extend(extra);
        rows(&all)
    }

    #[test]
    fn rows_export_to_one_text_and_drift_from_it_is_classified() {
        let mut stored = base(&[]).unwrap();
        assert_eq!(export(&stored, None).unwrap(), EXPORTED);
        stored.reverse();
        assert_eq!(export(&stored, None).unwrap(), EXPORTED, "reversed rows");
        let vendor = export(&stored, Some(0)).unwrap();
        assert!(vendor.contains("accent = \"#ff00aa\""));

        let token = format!(r#"[{{"k": "ghp_{}"}}]"#, "a".repeat(36));
        let address = |password: &str| format!(r#""{}admin:{password}@db/mios""#, "postgres://");
        for (scope, key, text) in [
            ("identity", "owner_password", r#""hunter2""#),
            ("forge", "leak", token.as_str()),
            ("forge", "leak", r#""-----BEGIN OPENSSH PRIVATE KEY-----""#),
            ("forge", "leak", &address("hunter2")),
            ("forge", "leak", &address("$x")),
        ] {
            let got = export(&base(&[(scope, key, text, 0)]).unwrap(), None);
            let why = format!(
                "config_kv holds credential leaves that must not be exported: {scope}.{key}"
            );
            assert_eq!(got, Err(ExportError::SecretLeak(why)), "{text}");
        }
        let reference = address("${PGPASSWORD}");
        assert!(export(&base(&[("forge", "url", &reference, 0)]).unwrap(), None).is_ok());
        for policy in ["{}", r#"{"keys": ["A"], "min_keys": 2}"#] {
            let only = rows(&[("security", "secret_keys", policy, 0)]).unwrap();
            let got = export(&only, None);
            assert!(matches!(got, Err(ExportError::SecretLeak(_))), "{policy}");
        }

        // Values without an exact TOML form are refused; the others keep every digit.
        for text in [
            "nope",
            "NaN",
            "1e999",
            "9223372036854775808",
            r#""\ud800""#,
            "01",
            "",
        ] {
            assert!(rows(&[("s", "k", text, 0)]).is_err(), "{text}");
        }
        assert_eq!(exact_json("-0"), Ok(Json::Int(0)));
        assert_eq!(
            exact_json(r#"{"n\"1": [9223372036854775807, 2.2250738585072011e-308, "n1"]}"#),
            Ok(Json::Dict(vec![(
                "n\"1".into(),
                Json::List(vec![
                    Json::Int(i64::MAX),
                    Json::Float("2.2250738585072011e-308".parse().unwrap()),
                    Json::Str("n1".into()),
                ])
            )]))
        );
        let null = export(&base(&[("s", "k", r#"{"a": [null]}"#, 0)]).unwrap(), None);
        assert_eq!(null, refuse("s.k.a[0]: JSON null has no TOML form"));
        let twice = export(&base(&[("theme", "accent", "1", 0)]).unwrap(), None);
        let why = "duplicate config_kv row for 'theme'.'accent' at layer 0";
        assert_eq!(twice, refuse(why));
        let odd = decode_rows([("s'".into(), "k\n\u{1b}".into(), Some("x".into()), None)]);
        let why = r#"config_kv value for "s'".'k\n\x1b' is not valid JSON"#;
        assert_eq!(odd, refuse(why));

        assert!(check_export(&stored, EXPORTED, None).unwrap().ok());
        for (text, status) in [
            (EXPORTED.replace("light", "heavy"), "divergent"),
            (format!("{EXPORTED}\n"), "divergent"),
            ("[theme]\naccent = 1\n".into(), "unmanaged"),
            ("{{{".into(), "invalid"),
            (EXPORTED.replace("schema=1", "schema=x"), "invalid"),
            (EXPORTED.replace("schema=1", "schema=2"), "invalid"),
            (format!("{EXPORTED}{STAMP_PREFIX} x\n"), "invalid"),
        ] {
            let report = check_export(&stored, &text, None).unwrap();
            assert_eq!(report.status, status, "{text}");
        }
        let moved = base(&[("theme", "accent", "7", 3), ("new", "key", "1", 0)]).unwrap();
        let expected = DriftReport {
            status: "stale",
            detail: "export predates the current database rows".into(),
            added: vec![],
            removed: vec!["new.key".into()],
            changed: vec!["theme.accent".into()],
        };
        assert_eq!(check_export(&moved, EXPORTED, None).unwrap(), expected);
        // `a.b` and `a` = {b} are two leaves with one dotted path; neither has changed.
        let shared = base(&[("s", "a.b", "1", 1), ("s", "a", r#"{"b": 2}"#, 0)]).unwrap();
        let text = export(&shared, None).unwrap() + "\n";
        let report = check_export(&shared, &text, None).unwrap();
        assert_eq!((report.status, report.changed), ("divergent", vec![]));
    }
}
