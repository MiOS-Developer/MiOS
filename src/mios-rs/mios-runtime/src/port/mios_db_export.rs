// AI-hint: Exports the config_kv rows as a stamped mios.toml or names how a file drifted from them, answers directory lookups from the database index, and starts the boot-diff review.
// AI-related: usr/libexec/mios/mios-db-export, usr/libexec/mios/mios-diff-audit, usr/libexec/mios/mios-directory-lookup, usr/libexec/mios/ux/diff_auditor.py, automation/98-drift-checks.sh
//! The export is a projection of the rows: the same rows always give the same bytes, a value TOML
//! cannot hold is refused, a credential is never written, and messages name key paths, never values.
use crate::{
    shared::mios_db_login,
    support::{self, Json},
};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    os::unix::process::CommandExt,
    process::Command,
    sync::mpsc,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-db-export", db_export),
    ("mios-diff-audit", diff_audit),
    ("mios-directory-lookup", directory_lookup),
];

/// The values of the options and positional words named in `spec` ("--name=" takes a value), by
/// argparse's rules: `--name=value`, unique prefixes, and `--` before plain words.
fn parse(args: &[String], spec: &[&'static str]) -> Result<HashMap<&'static str, String>, String> {
    let named = |arg: &str| -> Vec<&'static str> {
        let name = arg.split('=').next().unwrap_or(arg);
        let hit = |option: &&&str| {
            (name == "-h" && **option == "--help") || (name.len() > 2 && option.starts_with(name))
        };
        spec.iter().filter(hit).copied().collect()
    };
    let is_word = |arg: &str| {
        !arg.starts_with('-')
            || arg.len() == 1
            || arg[1..].chars().all(|c| c.is_ascii_digit() || c == '.')
            || (arg.contains(' ') && named(arg).is_empty())
    };
    let mut positional = spec.iter().filter(|name| !name.starts_with('-'));
    let (mut found, mut extra) = (HashMap::new(), Vec::new());
    let (mut rest, mut only_words) = (args.iter().peekable(), false);
    while let Some(arg) = rest.next() {
        if only_words || is_word(arg) {
            match positional.next() {
                Some(name) => drop(found.insert(*name, arg.clone())),
                None => extra.push(arg.as_str()),
            }
            continue;
        }
        if arg == "--" {
            only_words = true;
            continue;
        }
        let inline = arg.split_once('=').map(|pair| pair.1.to_owned());
        match named(arg)[..] {
            [] => extra.push(arg),
            [option] => {
                let name = option.trim_end_matches('=');
                let value = match (option.ends_with('='), inline) {
                    (true, inline) => inline
                        .or_else(|| rest.next_if(|next| is_word(next)).cloned())
                        .ok_or(format!("argument {name}: expected one argument"))?,
                    (false, None) => String::new(),
                    (false, Some(value)) => {
                        return Err(format!(
                            "argument {name}: ignored explicit argument '{value}'"
                        ))
                    }
                };
                found.insert(name, value);
                if name == "--help" {
                    return Ok(found);
                }
            }
            _ => return Err(format!("ambiguous option: {arg}")),
        }
    }
    if extra.is_empty() {
        Ok(found)
    } else {
        Err(format!("unrecognized arguments: {}", extra.join(" ")))
    }
}

fn integer(name: &str, text: &str) -> Result<i64, String> {
    let number = text.trim().parse();
    number.map_err(|_| format!("argument {name}: invalid int value: '{text}'"))
}

// ---- mios-db-export

const ERROR: i32 = 2;
const SECRET: i32 = 3;
const NO_SOURCE: i32 = 4;
const EXPORT_USAGE: &str = "\
usage: mios-db-export export --out PATH (--fixture FILE | --pg) [--layer N]
       mios-db-export check --file PATH (--fixture FILE | --pg) [--layer N]
";
const EXPORT_HELP: &str = "
export writes the generated mios.toml to PATH; check compares PATH with the rows.
--pg reads config_kv; --fixture reads a JSON list of [scope, key, value, layer].
Exit codes: 0 ok; 1 drift; 2 usage, unreadable input or refused export;
3 a credential would be exported; 4 no row source available.";
const HEADER: &str = "\
# AI-hint: Generated export of PostgreSQL config_kv; edit the DB and regenerate with mios-db-export.
# AI-doc: usr/share/doc/mios/reference/everything-db-driven.md
# AI-related: usr/lib/mios/mios_db_config.py, usr/share/mios/postgres/schema-init.sql
# GENERATED FILE -- DO NOT EDIT. Source of truth: PostgreSQL config_kv (DB-SSOT).
# Change the database and regenerate; a hand edit is detected as drift and overwritten.
";
const STAMP: &str = "# mios-db-ssot-export:";
/// A credential whatever its key is called. `${VAR}` as a URL's password only refers to one.
const CREDENTIAL: &str = r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|\bgh[pousr]_[A-Za-z0-9]{36,}\b|\bgithub_pat_[A-Za-z0-9_]{40,}\b|(?i:[a-z][a-z0-9+.-]*://[^\s/:@$]+:(?:[^\s/@$][^\s/@]*|\$(?:[^\s/@{][^\s/@]*)?)@)";

/// Exit code and message.
type Refused = (i32, String);
type Row = (i64, String, String, Json);
type Tree = Vec<(String, Json)>;

fn refuse(error: impl std::fmt::Display) -> Refused {
    (ERROR, error.to_string())
}

fn db_export(args: &[String]) -> i32 {
    let spec = |path| ["--help", path, "--fixture=", "--pg", "--layer="];
    let wanted = match args.first().map(String::as_str) {
        Some("export") => parse(&args[1..], &spec("--out=")),
        Some("check") => parse(&args[1..], &spec("--file=")),
        Some(word) if !word.starts_with('-') => Err(format!("invalid command: '{word}'")),
        _ => parse(args, &["--help"]),
    };
    let wanted = wanted.and_then(|found| {
        if found.contains_key("--help") {
            return Ok(None);
        }
        let path = found.get("--out").or_else(|| found.get("--file"));
        let path = path.ok_or("a command and its --out or --file are required")?;
        if found.contains_key("--fixture") == found.contains_key("--pg") {
            return Err("exactly one of --fixture and --pg is required".into());
        }
        let layer = found.get("--layer").map(|text| integer("--layer", text));
        let fixture = found.get("--fixture").filter(|file| !file.is_empty());
        Ok(Some((path.clone(), fixture.cloned(), layer.transpose()?)))
    });
    let (path, fixture, layer) = match wanted {
        Ok(Some(wanted)) => wanted,
        Ok(None) => {
            support::quiet_pipe();
            println!("{EXPORT_USAGE}{EXPORT_HELP}");
            return 0;
        }
        Err(message) => {
            eprintln!("{EXPORT_USAGE}mios-db-export: error: {message}");
            return ERROR;
        }
    };
    let rows = match fixture {
        Some(file) => {
            fs::read_to_string(&file).map_err(|e| refuse(format!("cannot read rows: {file}: {e}")))
        }
        None => database_text(),
    };
    support::quiet_pipe();
    let done = rows.and_then(|text| {
        let (tree, text) = export(rows_of(&text)?, layer)?;
        if args[0] == "export" {
            save(&path, &text)?;
            println!("mios-db-export: wrote {path}");
            return Ok(None);
        }
        let file = fs::read_to_string(&path).map_err(|e| refuse(format!("{path}: {e}")))?;
        // An export checked out with other line endings is still the same export.
        let file = file.replace("\r\n", "\n").replace('\r', "\n");
        let drift = check(&tree, &text, &file)?;
        if drift.is_none() {
            println!("mios-db-export: in sync");
        }
        Ok(drift)
    });
    match done {
        Ok(None) => 0,
        Ok(Some(drift)) => {
            for line in drift {
                eprintln!("mios-db-export: {line}");
            }
            1
        }
        Err((code, message)) => {
            eprintln!("mios-db-export: {message}");
            code
        }
    }
}

fn save(path: &str, text: &str) -> Result<(), Refused> {
    let partial = format!("{path}.tmp");
    fs::write(&partial, text)
        .and_then(|()| fs::rename(&partial, path))
        .map_err(|error| refuse(format!("{path}: {error}")))
}

fn rows_of(text: &str) -> Result<Vec<Row>, Refused> {
    let unreadable = |why: &str| refuse(format!("cannot read rows: {why}"));
    let shape = || unreadable("not a list of [scope, key, value, layer], layer an integer");
    let Json::List(rows) = read_json(text).ok_or_else(|| unreadable("not valid JSON"))? else {
        return Err(shape());
    };
    rows.into_iter()
        .map(|row| {
            let Json::List(row) = row else {
                return Err(shape());
            };
            let (scope, key, value, layer) = match <[Json; 4]>::try_from(row) {
                Ok([Json::Str(scope), Json::Str(key), value, layer]) => (scope, key, value, layer),
                _ => return Err(shape()),
            };
            match layer {
                Json::Int(layer) => Ok((layer, scope, key, value)),
                Json::Null => Ok((0, scope, key, value)),
                _ => Err(shape()),
            }
        })
        .collect()
}

/// The rows as `--fixture` holds them.
fn database_text() -> Result<String, Refused> {
    let login = mios_db_login::login().map_err(refuse)?;
    let mut config: postgres::Config = mios_db_login::url(&login).parse().map_err(refuse)?;
    let limit = Duration::from_secs(5);
    config.connect_timeout(limit);
    let absent = |why: &str| (NO_SOURCE, format!("no row source: {why}"));
    // The driver's own limit ends with the TCP connection; a server that then stays silent must not hang the gate.
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || send.send(config.connect(postgres::NoTls)).is_ok());
    let Ok(Ok(mut client)) = receive.recv_timeout(limit) else {
        return Err(absent("database unreachable"));
    };
    let query = "SELECT coalesce(json_agg(json_build_array(scope, key, value, layer)), '[]')::text FROM config_kv";
    client
        .query_one(query, &[])
        .and_then(|row| row.try_get(0))
        .map_err(|error| match error.as_db_error() {
            // Out of resources, busy, shutting down or a failed disk: the server is away, the query is right.
            Some(error)
                if !["08", "40", "53", "55", "57", "58"]
                    .iter()
                    .any(|class| error.code().code().starts_with(class)) =>
            {
                refuse(format!("cannot read rows: {}", error.message()))
            }
            _ => absent("database connection lost"),
        })
}

/// JSON with exact numbers. The parser rounds long decimals and makes large integers floats, so
/// every string goes through it as "s…" and every number as "n…". A number without an i64 or
/// finite f64 form comes back infinite, which the export refuses.
fn read_json(text: &str) -> Option<Json> {
    fn plain(value: Json) -> Option<Json> {
        Some(match value {
            Json::Str(text) => match text.strip_prefix('n') {
                Some(number) => {
                    serde_json::from_str::<serde::de::IgnoredAny>(number).ok()?;
                    match number.parse() {
                        Ok(whole) => Json::Int(whole),
                        Err(_) if number.contains(['.', 'e', 'E']) => {
                            Json::Float(number.parse().ok()?)
                        }
                        Err(_) => Json::Float(f64::INFINITY),
                    }
                }
                None => Json::Str(text.strip_prefix('s')?.into()),
            },
            Json::List(rows) => Json::List(rows.into_iter().map(plain).collect::<Option<_>>()?),
            Json::Dict(rows) => Json::Dict(
                rows.into_iter()
                    .map(|(key, value)| Some((key.strip_prefix('s')?.into(), plain(value)?)))
                    .collect::<Option<_>>()?,
            ),
            value => value,
        })
    }
    let token = Regex::new(r#""(?:[^"\\]|\\.)*"|-?[0-9][0-9.eE+-]*"#).ok()?;
    let tagged = token.replace_all(text, |found: &regex::Captures| {
        match found[0].strip_prefix('"') {
            Some(rest) => format!("\"s{rest}"),
            None => format!("\"n{}\"", &found[0]),
        }
    });
    plain(Json::parse(&tagged).ok()?)
}

/// The tree the rows describe and its file, proven to read back as that tree.
fn export(mut rows: Vec<Row>, layer: Option<i64>) -> Result<(Json, String), Refused> {
    rows.sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
    for pair in rows.windows(2) {
        let (row, next) = (&pair[0], &pair[1]);
        if (row.0, &row.1, &row.2) == (next.0, &next.1, &next.2) {
            return Err(refuse(format!(
                "duplicate config_kv row for '{}'.'{}' at layer {}",
                row.1, row.2, row.0
            )));
        }
    }
    let mut tree = Tree::new();
    for (level, scope, key, value) in rows {
        if layer.is_none_or(|only| only == level) {
            merge(&mut tree, vec![(scope, Json::Dict(vec![(key, value)]))]);
        }
    }
    let tree = Json::Dict(tree);
    let leaves = count_leaves(&tree, "").map_err(refuse)?;
    let leaked = secrets(&tree)?;
    if !leaked.is_empty() {
        return Err((
            SECRET,
            format!("refused, credential leaves in rows: {}", leaked.join(", ")),
        ));
    }
    let digest = digest(&tree);
    let mut text = format!("{HEADER}{STAMP} schema=1 sha256={digest} leaves={leaves}\n");
    if let Json::Dict(scopes) = &tree {
        for (scope, table) in sorted(scopes) {
            write_table(&mut text, &toml_key(scope), table);
        }
    }
    match text
        .parse()
        .map(|read| from_toml(&toml::Value::Table(read)))
    {
        Ok(read) if self::digest(&read) == digest => Ok((tree, text)),
        _ => Err(refuse(
            "export does not round-trip to the database projection",
        )),
    }
}

/// The overlay rule: tables merge, anything else replaces, and "" never hides a value below it.
fn merge(below: &mut Tree, above: Tree) {
    for (key, value) in above {
        match (below.iter_mut().find(|row| row.0 == key), value) {
            (None, value) => below.push((key, value)),
            (Some((_, Json::Dict(old))), Json::Dict(new)) => merge(old, new),
            (Some((_, old)), Json::Str(new)) if new.is_empty() && *old != Json::Null => {}
            (Some((_, old)), value) => *old = value,
        }
    }
}

/// How many leaves `value` has, or why TOML cannot hold it.
fn count_leaves(value: &Json, path: &str) -> Result<usize, String> {
    match value {
        Json::Dict(rows) => rows
            .iter()
            .map(|(key, value)| count_leaves(value, &below(path, key)))
            .sum(),
        Json::List(rows) => {
            for (index, value) in rows.iter().enumerate() {
                count_leaves(value, &format!("{path}[{index}]"))?;
            }
            Ok(1)
        }
        Json::Null => Err(format!("{path}: JSON null has no TOML form")),
        Json::Float(number) if !number.is_finite() => {
            Err(format!("{path}: number outside the TOML range"))
        }
        _ => Ok(1),
    }
}

fn below(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.into()
    } else {
        format!("{path}.{key}")
    }
}

/// The leaves whose MIOS_ name is listed in [security.secret_keys], or whose value is a credential.
/// Without a usable list nothing is known to be safe, so that is a refusal too.
fn secrets(tree: &Json) -> Result<Vec<String>, Refused> {
    let policy = tree.get("security").and_then(|s| s.get("secret_keys"));
    let keys: HashSet<&str> = match policy.and_then(|policy| policy.get("keys")) {
        Some(Json::List(keys)) => keys.iter().filter_map(Json::as_str).collect(),
        _ => HashSet::new(),
    };
    let least = match policy.and_then(|policy| policy.get("min_keys")) {
        Some(Json::Int(least)) => (*least).max(1),
        _ => 1,
    };
    if (keys.len() as i64) < least {
        return Err((
            SECRET,
            format!(
                "refused, secret policy has {} key(s), fewer than the required {least}",
                keys.len()
            ),
        ));
    }
    fn holds(value: &Json, credential: &Regex) -> bool {
        match value {
            Json::Str(text) => credential.is_match(text),
            Json::List(rows) => rows.iter().any(|value| holds(value, credential)),
            Json::Dict(rows) => rows.iter().any(|row| holds(&row.1, credential)),
            _ => false,
        }
    }
    fn walk(
        value: &Json,
        path: &str,
        is_secret: &dyn Fn(&str, &Json) -> bool,
        out: &mut Vec<String>,
    ) {
        if is_secret(path, value) {
            out.push(path.into());
        } else if let Json::Dict(rows) = value {
            for (key, value) in rows {
                walk(value, &below(path, key), is_secret, out);
            }
        }
    }
    let credential = Regex::new(CREDENTIAL).map_err(refuse)?;
    let is_secret = |path: &str, value: &Json| {
        let mut name = path.to_uppercase().replace(
            |c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
            "_",
        );
        if !name.starts_with("MIOS_") {
            name.insert_str(0, "MIOS_");
        }
        keys.contains(name.as_str())
            || (!matches!(value, Json::Dict(_)) && holds(value, &credential))
    };
    let mut found = Vec::new();
    walk(tree, "", &is_secret, &mut found);
    found.sort_unstable();
    found.dedup();
    Ok(found)
}

fn digest(tree: &Json) -> String {
    format!("{:x}", Sha256::digest(tree.compact(true, true)))
}

fn sorted(rows: &Tree) -> Vec<&(String, Json)> {
    let mut rows: Vec<_> = rows.iter().collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

fn write_table(out: &mut String, name: &str, table: &Json) {
    let Json::Dict(rows) = table else { return };
    let (tables, plain): (Vec<_>, Vec<_>) = sorted(rows)
        .into_iter()
        .partition(|row| matches!(row.1, Json::Dict(_)));
    if !plain.is_empty() || tables.is_empty() {
        out.push_str(&format!("\n[{name}]\n"));
    }
    for (key, value) in plain {
        out.push_str(&format!("{} = {}\n", toml_key(key), toml_value(value)));
    }
    for (key, table) in tables {
        write_table(out, &format!("{name}.{}", toml_key(key)), table);
    }
}

fn toml_key(key: &str) -> String {
    let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !key.is_empty() && key.chars().all(bare) {
        key.into()
    } else {
        toml_string(key)
    }
}

fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' | '"' => out.extend(['\\', c]),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c.is_ascii_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out + "\""
}

fn toml_value(value: &Json) -> String {
    match value {
        Json::Str(text) => toml_string(text),
        Json::List(rows) => {
            let rows: Vec<_> = rows.iter().map(toml_value).collect();
            format!("[{}]", rows.join(", "))
        }
        Json::Dict(rows) => {
            let pair =
                |row: &(String, Json)| format!("{} = {}", toml_key(&row.0), toml_value(&row.1));
            let rows: Vec<_> = sorted(rows).into_iter().map(pair).collect();
            format!("{{{}}}", rows.join(", "))
        }
        scalar => scalar.dumps(false, true),
    }
}

fn from_toml(value: &toml::Value) -> Json {
    match value {
        toml::Value::String(text) => Json::Str(text.clone()),
        toml::Value::Integer(number) => Json::Int(*number),
        toml::Value::Float(number) => Json::Float(*number),
        toml::Value::Boolean(flag) => Json::Bool(*flag),
        // Only a file written by hand has one, and no row equals it.
        toml::Value::Datetime(time) => Json::Str(format!("<datetime:{time}>")),
        toml::Value::Array(rows) => Json::List(rows.iter().map(from_toml).collect()),
        toml::Value::Table(rows) => Json::Dict(
            rows.iter()
                .map(|(key, value)| (key.clone(), from_toml(value)))
                .collect(),
        ),
    }
}

/// None when `file` is what the rows export to now, else what is wrong with it.
fn check(tree: &Json, expected: &str, file: &str) -> Result<Option<Vec<String>>, Refused> {
    let drift = |status: &str| Ok(Some(vec![format!("DRIFT {status}")]));
    let Ok(read) = file.parse().map(toml::Value::Table) else {
        return drift("invalid: not valid TOML");
    };
    let read = from_toml(&read);
    let stamps: Vec<_> = file.lines().filter(|l| l.starts_with(STAMP)).collect();
    let form =
        Regex::new(r" schema=([0-9]+) sha256=([0-9a-f]{64}) leaves=[0-9]+$").map_err(refuse)?;
    let status = match stamps[..] {
        [] => "unmanaged: no export stamp; not a generated file".into(),
        [stamp] => match form.captures(stamp) {
            Some(stamp) if stamp[1] != *"1" => {
                format!("invalid: unknown export schema {}", &stamp[1])
            }
            Some(_) if file == expected => return Ok(None),
            Some(stamp) if stamp[2] != digest(&read) => {
                "divergent: content does not match its own stamp (edited after generation)".into()
            }
            Some(stamp) if stamp[2] != digest(tree) => {
                "stale: export predates the current database rows".into()
            }
            Some(_) => {
                "divergent: content matches the database but the bytes are not the canonical export"
                    .into()
            }
            None => return drift("invalid: malformed export stamp"),
        },
        _ => return drift("invalid: more than one export stamp"),
    };
    let (mut rows, mut found) = (BTreeMap::new(), BTreeMap::new());
    leaves(tree, "", &mut rows);
    leaves(&read, "", &mut found);
    let named = |label: &str, path: &String| format!("  {label}: {path}");
    let mut lines = vec![format!("DRIFT {status}")];
    lines.extend(
        found
            .keys()
            .filter(|p| !rows.contains_key(*p))
            .map(|p| named("added", p)),
    );
    lines.extend(
        rows.keys()
            .filter(|p| !found.contains_key(*p))
            .map(|p| named("removed", p)),
    );
    let changed =
        |(path, value): &(&String, &String)| found.get(*path).is_some_and(|v| v != *value);
    lines.extend(
        rows.iter()
            .filter(changed)
            .map(|(p, _)| named("changed", p)),
    );
    Ok(Some(lines))
}

/// Path to JSON text of every leaf; an empty table counts as one.
fn leaves(value: &Json, path: &str, out: &mut BTreeMap<String, String>) {
    match value {
        Json::Dict(rows) if !rows.is_empty() => {
            for (key, value) in rows {
                leaves(value, &below(path, key), out);
            }
        }
        value => drop(out.insert(path.into(), value.compact(true, true))),
    }
}

// ---- mios-diff-audit

fn diff_audit(args: &[String]) -> i32 {
    let rest = match args.split_first() {
        Some((word, rest)) if word == "audit" => rest,
        Some((word, _)) if !word.starts_with('-') => {
            eprintln!("mios diff: unknown subcommand '{word}' (available: audit)");
            return 2;
        }
        _ => args,
    };
    if let Some((_, review)) = crate::find("diff_auditor.py") {
        return review(rest);
    }
    let script = std::env::current_exe().map(|exe| exe.with_file_name("ux/diff_auditor.py"));
    let error = match script {
        Ok(script) => Command::new(script).args(rest).exec(),
        Err(error) => error,
    };
    eprintln!("mios diff audit: diff auditor engine is unavailable: {error}");
    127
}

// ---- mios-directory-lookup

const LOOKUP_USAGE: &str = "\
usage: mios-directory-lookup [-h] [--root ROOT] [--ext EXT] [--kind {file,dir,symlink}]
                             [--limit LIMIT] [--json] query
";
const LOOKUP_HELP: &str = "
  query          Substring (case-insensitive).
  --root ROOT    Filter to one root label.
  --ext EXT      File-extension filter (.md, .toml, ...).
  --kind KIND    Filter by entry kind.
  --limit LIMIT  Most hits to print.
  --json         Print a JSON envelope.";

fn directory_lookup(args: &[String]) -> i32 {
    let setting = |name: &str, default: i64| match std::env::var(name) {
        Ok(text) => integer(name, &text),
        Err(_) => Ok(default),
    };
    let sizes = || -> Result<_, String> {
        Ok((
            setting("MIOS_DIRECTORY_LOOKUP_LIMIT", 20)?,
            setting("MIOS_DIRECTORY_LOOKUP_SUMMARY_CHARS", 100)?,
            setting("MIOS_DIRECTORY_LOOKUP_OUT_CAP", 5800)?,
        ))
    };
    let (limit, summary_chars, cap) = match sizes() {
        Ok(sizes) => sizes,
        Err(message) => {
            eprintln!("mios-directory-lookup: {message}");
            return 1;
        }
    };
    let spec = [
        "query", "--help", "--root=", "--ext=", "--kind=", "--limit=", "--json",
    ];
    let wanted = parse(args, &spec).and_then(|found| {
        let limit = found
            .get("--limit")
            .map_or(Ok(limit), |text| integer("--limit", text))?;
        let kind = found.get("--kind").map_or("", String::as_str);
        if found.contains_key("--help") {
            return Ok((found, limit));
        }
        if !["", "file", "dir", "symlink"].contains(&kind) {
            return Err(format!("argument --kind: invalid choice: '{kind}'"));
        }
        if !found.contains_key("query") {
            return Err("the following arguments are required: query".into());
        }
        Ok((found, limit))
    });
    let (found, limit) = match wanted {
        Ok(wanted) => wanted,
        Err(message) => {
            eprintln!("{LOOKUP_USAGE}mios-directory-lookup: error: {message}");
            return 2;
        }
    };
    if found.contains_key("--help") {
        support::quiet_pipe();
        println!("{LOOKUP_USAGE}{LOOKUP_HELP}");
        return 0;
    }
    let given = |name: &str| found.get(name).map_or("", String::as_str);
    let (query, root, ext, kind) = (
        given("query"),
        given("--root"),
        given("--ext"),
        given("--kind"),
    );
    let wanted = query.trim().to_lowercase();
    let mut hits = if wanted.is_empty() {
        Vec::new()
    } else {
        rank(entries(&wanted, root, ext, kind, limit), &wanted)
    };
    hits.truncate(cut(hits.len(), limit));
    // Only now: until the database command is done, a pipe it closes early must stay an ordinary error.
    support::quiet_pipe();
    if !found.contains_key("--json") {
        println!("query: '{query}'  hits: {}", hits.len());
        for (index, hit) in hits.iter().enumerate() {
            let size = match hit.get("size") {
                Some(Json::Int(size)) => *size,
                _ => 0,
            };
            let or_unknown = |name| {
                Some(text(hit, name))
                    .filter(|t| !t.is_empty())
                    .unwrap_or("?")
            };
            let (kind, path) = (or_unknown("kind"), or_unknown("path"));
            println!("  {:>2}. [{kind:5} {size:>10}] {path}", index + 1);
            let summary: String = text(hit, "summary").trim().chars().take(100).collect();
            if !summary.is_empty() {
                println!("        {summary}");
            }
        }
        return 0;
    }
    println!(
        "{}",
        envelope([query, root, ext, kind], &hits, summary_chars, cap)
    );
    0
}

/// The end of Python's `[:end]` in a list of `length`.
fn cut(length: usize, end: i64) -> usize {
    let size = end.unsigned_abs() as usize;
    if end < 0 {
        length.saturating_sub(size)
    } else {
        length.min(size)
    }
}

fn text<'a>(entry: &'a Json, name: &str) -> &'a str {
    entry.get(name).and_then(Json::as_str).unwrap_or_default()
}

/// The index entries that match, or none when the database does not answer.
fn entries(wanted: &str, root: &str, ext: &str, kind: &str, limit: i64) -> Vec<Json> {
    let mut params = vec![Json::Str(wanted.into())];
    let mut sql = String::from(
        "SELECT COALESCE(json_agg(row_to_json(t)), '[]') FROM (SELECT path, parent, basename, kind, \
         size, mtime, ext, summary, root_label FROM directory_entry WHERE \
         (strpos(lower(basename), $1) > 0 OR strpos(lower(path), $1) > 0)",
    );
    let dot = if ext.is_empty() || ext.starts_with('.') {
        ""
    } else {
        "."
    };
    let ext = format!("{dot}{ext}").to_lowercase();
    for (column, value) in [("root_label", root), ("ext", &ext), ("kind", kind)] {
        if !value.is_empty() {
            params.push(Json::Str(value.into()));
            sql.push_str(&format!(" AND {column} = ${}", params.len()));
        }
    }
    sql.push_str(&format!(" LIMIT {}) t;", limit.saturating_mul(3)));
    let request = Json::Dict(vec![
        ("sql".into(), Json::Str(sql)),
        ("params".into(), Json::List(params)),
    ]);
    let program = std::env::var("MIOS_DIRECTORY_LOOKUP_DB")
        .unwrap_or_else(|_| "/usr/libexec/mios/mios-db".into());
    let answer = || -> support::Outcome<Json> {
        let input = request.dumps(false, true);
        let limit = Duration::from_secs(15);
        let done = support::run(
            &[&program, "--pg-json"],
            Some(input.as_bytes()),
            Some(limit),
        )?;
        if done.code != 0 {
            let why: String = String::from_utf8_lossy(&done.stderr)
                .chars()
                .take(200)
                .collect();
            return Err(format!("rc={}: {why}", done.code).into());
        }
        match String::from_utf8(done.stdout)?.trim() {
            "" => Ok(Json::List(Vec::new())),
            rows => Json::parse(rows),
        }
    };
    match answer() {
        Ok(Json::List(rows)) => return rows,
        Ok(_) => {}
        Err(error) if std::env::var("MIOS_LOOKUP_DEBUG").is_ok_and(|on| !on.is_empty()) => {
            eprintln!("pg lookup: {error}");
        }
        Err(_) => {}
    }
    Vec::new()
}

/// Best first: the whole name, then its start, then any part of it; of equals, the one in fewer folders.
fn rank(mut entries: Vec<Json>, wanted: &str) -> Vec<Json> {
    entries.sort_by_cached_key(|entry| {
        let name = text(entry, "basename").to_lowercase();
        let mut score = match name.find(wanted) {
            Some(0) if name == wanted => 1000,
            Some(0) => 500,
            Some(_) => 200,
            None => 0,
        };
        if format!(" {name} ").contains(&format!(" {wanted} ")) {
            score += 100;
        }
        text(entry, "path").matches('/').count() as i64 - score
    });
    entries
}

/// The --json answer, with the last hits left out until it fits in `cap` characters.
fn envelope(asked: [&str; 4], hits: &[Json], summary_chars: i64, cap: i64) -> String {
    let [query, root, ext, kind] = asked.map(|text| Json::Str(text.into()));
    let filters = vec![
        ("root".into(), root),
        ("ext".into(), ext),
        ("kind".into(), kind),
    ];
    let mut rows: Vec<Json> = hits
        .iter()
        .map(|hit| {
            let names = ["path", "basename", "kind", "size", "ext", "root_label"];
            let copy = |name: &str| (name.into(), hit.get(name).cloned().unwrap_or(Json::Null));
            let mut row: Tree = names.into_iter().map(copy).collect();
            let summary = text(hit, "summary").trim();
            let kept = cut(summary.chars().count(), summary_chars);
            row.push((
                "summary".into(),
                Json::Str(summary.chars().take(kept).collect()),
            ));
            Json::Dict(row)
        })
        .collect();
    let mut answer = vec![
        ("ok".into(), Json::Bool(true)),
        ("query".into(), query),
        ("filters".into(), Json::Dict(filters)),
        ("hits".into(), Json::List(rows.clone())),
    ];
    loop {
        let line = Json::Dict(answer.clone()).dumps(false, true);
        if line.len() as i64 <= cap || rows.pop().is_none() {
            return line;
        }
        answer.truncate(3);
        answer.push(("hits".into(), Json::List(rows.clone())));
        answer.push(("truncated".into(), Json::Bool(true)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROWS: &str = r#"[["security","secret_keys",{"keys":["MIOS_AI_KEY"],"min_keys":1},0],
        ["ai","n",{"b":1,"a":[1,2.5,{"z":true,"é k":"x\"\\\n\u0001"}],"e":{}},0],
        ["ai","n",{"b":2,"c":{"q r":-1e-7}},1],["ai","t",0.30000000000000004,0],
        ["ai","m","keep",0],["ai","m","",1]]"#;
    /// What the Python wrote for ROWS.
    const FILE: &str = r#"# AI-hint: Generated export of PostgreSQL config_kv; edit the DB and regenerate with mios-db-export.
# AI-doc: usr/share/doc/mios/reference/everything-db-driven.md
# AI-related: usr/lib/mios/mios_db_config.py, usr/share/mios/postgres/schema-init.sql
# GENERATED FILE -- DO NOT EDIT. Source of truth: PostgreSQL config_kv (DB-SSOT).
# Change the database and regenerate; a hand edit is detected as drift and overwritten.
# mios-db-ssot-export: schema=1 sha256=f601a0bcce6f1d8dbdfa1319858b96aa33a9d2e249e0f8b574db735949efec36 leaves=7

[ai]
m = "keep"
t = 0.30000000000000004

[ai.n]
a = [1, 2.5, {z = true, "é k" = "x\"\\\n\u0001"}]
b = 2

[ai.n.c]
"q r" = -1e-07

[ai.n.e]

[security.secret_keys]
keys = ["MIOS_AI_KEY"]
min_keys = 1
"#;

    fn exported(text: &str) -> Result<(Json, String), Refused> {
        export(rows_of(text)?, None)
    }

    #[test]
    fn rows_export_to_the_python_file_or_are_refused_and_drift_is_named() {
        let more = |row: &str| ROWS.replacen('[', &format!("[{row},"), 1);
        let short_list = ROWS.replace("\"min_keys\":1", "\"min_keys\":2");
        for (rows, code, named) in [
            ("{}", ERROR, "not a list"),
            ("[", ERROR, "not valid JSON"),
            (r#"[["a","b",01,0]]"#, ERROR, "not valid JSON"),
            (r#"[["a","b",1,true]]"#, ERROR, "not a list"),
            (r#"[["a","b",1,0]]"#, SECRET, "policy has 0 key(s)"),
            (&short_list, SECRET, "policy has 1 key(s)"),
            (&more(r#"["x","y",[1,null],0]"#), ERROR, "x.y[1]"),
            (&more(r#"["x","y",9223372036854775808,0]"#), ERROR, "x.y"),
            (&more(r#"["ai","t",1,null]"#), ERROR, "'ai'.'t'"),
            (&more(r#"["ai","key",{"v":"hunter2"},0]"#), SECRET, "ai.key"),
            (
                &more(r#"["x","u",["HTTP://bob:hunter2@h"],0]"#),
                SECRET,
                "x.u",
            ),
            (&more(r#"["x","u","s://b:$hunter2@h",0]"#), SECRET, "x.u"),
            (&more(r#"["","","s://b:hunter2@h",0]"#), SECRET, "refused"),
        ] {
            let (got, message) = exported(rows).unwrap_err();
            assert_eq!(got, code, "{rows}");
            assert!(message.contains(named), "{message}");
            assert!(!message.contains("hunter2"), "{message}");
        }
        let reference = ROWS.replace("keep", "s://b:${PASS}@h");
        assert!(exported(&reference).is_ok());

        assert_eq!(exported(ROWS).unwrap().1, FILE);
        let edited = FILE.replace("keep", "edited");
        let newer = ROWS.replace("keep", "newer");
        for (rows, file, drift) in [
            (ROWS, FILE, None),
            (ROWS, &edited, Some("DRIFT divergent: content does not match its own stamp (edited after generation)\n  changed: ai.m")),
            (ROWS, "[ai]\nm = \"keep\"\nz = 2020-01-01\n", Some("DRIFT unmanaged: no export stamp; not a generated file\n  added: ai.z\n  removed: ai.n.a\n  removed: ai.n.b\n  removed: ai.n.c.q r\n  removed: ai.n.e\n  removed: ai.t\n  removed: security.secret_keys.keys\n  removed: security.secret_keys.min_keys")),
            (ROWS, "[a", Some("DRIFT invalid: not valid TOML")),
            (&newer, FILE, Some("DRIFT stale: export predates the current database rows\n  changed: ai.m")),
        ] {
            let (tree, text) = exported(rows).unwrap();
            let found = check(&tree, &text, file).unwrap();
            assert_eq!(found.map(|lines| lines.join("\n")).as_deref(), drift);
        }

        // Saving replaces the file and leaves nothing else.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("out").display().to_string();
        for text in ["a text longer than the next", "short"] {
            save(&path, text).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
        assert_eq!(save(&format!("{path}/below"), FILE).unwrap_err().0, ERROR);
    }

    #[test]
    fn arguments_follow_argparse_and_lookup_hits_are_ranked_and_capped() {
        let words = |line: &str| -> Vec<String> { line.split('|').map(String::from).collect() };
        let spec = ["query", "--limit=", "--file=", "--fixture=", "--json"];
        let one = "argument --limit: expected one argument";
        let flag = "argument --json: ignored explicit argument '1'";
        for (line, want) in [
            (
                "--js|--lim=3|--file|-|-5",
                Ok("--file=- --json= --limit=3 query=-5"),
            ),
            ("--|-x", Ok("query=-x")),
            ("--fi|x", Err("ambiguous option: --fi")),
            ("--limit|--json", Err(one)),
            ("--json=1", Err(flag)),
            ("--other", Err("unrecognized arguments: --other")),
            ("a|b", Err("unrecognized arguments: b")),
        ] {
            let got = parse(&words(line), &spec).map(|found| {
                let mut found: Vec<_> = found.iter().map(|(k, v)| format!("{k}={v}")).collect();
                found.sort_unstable();
                found.join(" ")
            });
            let got = got.as_deref().map_err(String::as_str);
            assert_eq!(got, want, "{line}");
        }
        assert_eq!(diff_audit(&words("approve")), 2);

        let Json::List(found) = Json::parse(
            r#"[{"path":"/m/k","basename":"k"},{"path":"/a/xm","basename":"xm"},
            {"path":"/a/b/m","basename":"M"},{"path":"/m.d","basename":"m.d"},
            {"path":"/m","basename":"m","size":7,"summary":" é23456","parent":"/"}]"#,
        )
        .unwrap() else {
            panic!()
        };
        let hits = rank(found, "m");
        let paths: Vec<_> = hits.iter().map(|hit| text(hit, "path")).collect();
        assert_eq!(paths, ["/m", "/a/b/m", "/m.d", "/a/xm", "/m/k"]);
        assert_eq!(
            envelope(["M", "", "", ""], &hits, 3, 250),
            r#"{"ok": true, "query": "M", "filters": {"root": "", "ext": "", "kind": ""}, "hits": [{"path": "/m", "basename": "m", "kind": null, "size": 7, "ext": null, "root_label": null, "summary": "\u00e923"}], "truncated": true}"#
        );
        assert_eq!((cut(5, 2), cut(5, -2), cut(1, 9), cut(1, -9)), (2, 3, 1, 0));
    }
}
