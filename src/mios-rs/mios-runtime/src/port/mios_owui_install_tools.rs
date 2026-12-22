// AI-hint: Installs the MiOS verbs tool in the web UI with specs derived from mios.toml, then sets the web UI's agent-pipe provider type and native MCP connection.
// AI-related: usr/share/mios/owui/tools/mios_verbs.py, usr/libexec/mios/mios-hermes-firstboot, usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py, src/mios-rs/mios-runtime/src/shared/mios_owui_accounts.rs
use crate::{
    shared::{mios_agent_helpers::admin_user_id, mios_credentials, mios_owui_accounts},
    support::{at, config, http, run, standard_flags, Json, Outcome, Reply},
};
use mios_resolver::runtime;
use regex::Regex;
use std::{
    collections::HashMap, fmt::Write as _, fs, io::Write as _, path::Path, sync::LazyLock,
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[(PROGRAM, main)];

const PROGRAM: &str = "mios-owui-install-tools";
const USAGE: &str = "[--provider-plan|--provider-only|--native-mcp-plan|--native-mcp-only]";
const DB: &str = "/var/lib/mios/open-webui/webui.db";
const SOURCE: &str = "/usr/share/mios/owui/tools/mios_verbs.py";
const ID: &str = "mios_verbs";
const NAME: &str = "MiOS Verbs";
const META: &str = r#"{"description": "MiOS shell verbs exposed as native tool_calls.", "manifest": {"title": "MiOS Verbs", "author": "MiOS", "version": "1.0.0"}}"#;
const NOW: &str = "CAST(strftime('%s','now') AS INTEGER)";

/// Runs one statement per input line, as the sqlite3 shell does, where the host has no such shell.
const PYTHON_SHELL: &str = r#"import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
for line in sys.stdin:
    for row in c.execute(line):
        print("" if row[0] is None else row[0])"#;

fn main(args: &[String]) -> i32 {
    let doc = format!(
        "{PROGRAM} {USAGE}\n\nRegisters the MiOS verbs with Open WebUI, then sets its MiOS AI provider and native MCP \
         connection.\nThe --native-mcp-plan output holds private settings: send it to a private file."
    );
    if let Some(code) = standard_flags(PROGRAM, &doc, args) {
        return code;
    }
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["--provider-plan"] => configure_provider(false),
        ["--provider-only"] => configure_provider(true),
        ["--native-mcp-plan"] => configure_native_mcp(false),
        ["--native-mcp-only"] => configure_native_mcp(true),
        [] => {
            let steps = [
                install_local_tools,
                || configure_provider(true),
                || configure_native_mcp(true),
            ];
            steps
                .iter()
                .map(|step| step())
                .find(|code| *code != 0)
                .unwrap_or(0)
        }
        _ => {
            log(&format!("usage: {PROGRAM} {USAGE}"));
            2
        }
    }
}

fn log(line: &str) {
    let _ = writeln!(std::io::stdout(), "  [{PROGRAM}] {line}");
}

// ---------------------------------------------------------------- the verbs tool in the web UI's database

fn install_local_tools() -> i32 {
    for (path, why) in [
        (DB, "skipping (OWUI hasn't bootstrapped)"),
        (SOURCE, "nothing to install"),
    ] {
        if !Path::new(path).is_file() {
            log(&format!("{path} not present -- {why}"));
            return 0;
        }
    }
    let install = || {
        install(
            &through_any_client,
            &fs::read_to_string(SOURCE)?
                .replace("\r\n", "\n")
                .replace('\r', "\n"),
            &targets()?,
            &config()?,
        )
    };
    install().unwrap_or_else(|error| {
        log(&format!("{error} -- aborting"));
        1
    })
}

/// The model row the web UI serves, its backend, and the names earlier releases used.
fn targets() -> Outcome<Vec<String>> {
    let mut ids = vec![
        runtime::require("MIOS_OWUI_MODEL_ID")?,
        runtime::require("MIOS_AI_AGENT_MODEL")?,
    ];
    ids.extend(["mios-agent", "MiOS-Agent", "mios_agent.mios-agent"].map(String::from));
    Ok(unique(ids))
}

fn unique<T: PartialEq>(rows: Vec<T>) -> Vec<T> {
    let mut kept = Vec::new();
    for row in rows {
        if !kept.contains(&row) {
            kept.push(row);
        }
    }
    kept
}

/// Runs a script of one statement per line and returns the first column of each row.
type Sql<'a> = &'a dyn Fn(&str) -> Outcome<Vec<String>>;

fn through_any_client(script: &str) -> Outcome<Vec<String>> {
    let shell = "sqlite3 -batch -bail -init /dev/null -cmd";
    let shell: Vec<_> = shell.split(' ').chain([".timeout 5000", DB]).collect();
    let python = ["python3", "-I", "-c", PYTHON_SHELL, DB];
    let container = "podman exec -i mios-open-webui python3 -I -c";
    let inside = [PYTHON_SHELL, "/app/backend/data/webui.db"];
    let container: Vec<_> = container.split(' ').chain(inside).collect();
    query(&shell, script)
        .or_else(|| query(&python, script))
        .or_else(|| query(&container, script))
        .unwrap_or_else(|| Err("none of sqlite3, python3 and podman is installed".into()))
}

/// None when the program is not installed.
fn query(argv: &[&str], script: &str) -> Option<Outcome<Vec<String>>> {
    let done = match run(argv, Some(script.as_bytes()), None) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => return Some(Err(error.into())),
        Ok(done) => done,
    };
    Some(if done.code == 0 {
        String::from_utf8(done.stdout)
            .map(|out| out.lines().map(String::from).collect())
            .map_err(Into::into)
    } else {
        let error = String::from_utf8_lossy(&done.stderr);
        let last = error.trim().lines().last().unwrap_or("no message");
        Err(format!("database: {last}").into())
    })
}

/// A text value for SQL. Hex keeps any content inside its one line and its own literal.
fn sql_text(value: &str) -> String {
    let mut out = String::from("CAST(X'");
    for byte in value.bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out + "' AS TEXT)"
}

fn install(sql: Sql, source: &str, targets: &[String], config: &Value) -> Outcome<i32> {
    let columns = sql("SELECT name FROM pragma_table_info('tool');\n")?;
    let has = |need: &str| columns.iter().any(|column| column == need);
    if !has("content") || !has("specs") {
        return Err(format!("tool table schema unexpected ({columns:?})").into());
    }
    attach(sql, targets)?;
    let (specs, dispatch) = derive_specs(config, source);
    if specs.is_empty() {
        // Installing nothing would silently strip every MiOS tool.
        log("mios.toml [ai.tool_catalogue] / [owui.verbs_tool] derived no tools -- keeping the installed row");
        return Ok(1);
    }
    let (content, specs) = (
        with_dispatch_map(source, &dispatch),
        Json::List(specs).dumps(false, true),
    );
    let size = content.chars().count();
    let (id, new_content, new_specs, meta) = (
        sql_text(ID),
        sql_text(&content),
        sql_text(&specs),
        sql_text(META),
    );
    let installed = sql(&format!(
        "SELECT json_array(coalesce(content,''), coalesce(specs,'')) FROM tool WHERE id={id};\n"
    ))?;
    if let Some(row) = installed.first() {
        let old: (String, String) = serde_json::from_str(row)?;
        if old == (content, specs) {
            log(&format!("{ID} already current ({size} chars) -- no change"));
            return Ok(0);
        }
        sql(&format!("UPDATE tool SET content={new_content}, specs={new_specs}, meta={meta}, updated_at={NOW} WHERE id={id};\n"))?;
        log(&format!("updated {ID} ({size} chars)"));
        return Ok(0);
    }
    let admin = admin_user_id(|query| Ok(sql(&format!("{query};\n"))?.into_iter().next()))?;
    let Some(user) = admin.filter(|user| !user.is_empty()) else {
        log("no admin user found yet -- run mios-owui-bootstrap-admin first");
        return Ok(0);
    };
    let (owner, name) = (sql_text(&user), sql_text(NAME));
    sql(&format!("INSERT INTO tool (id, user_id, name, content, specs, meta, created_at, updated_at) VALUES ({id}, {owner}, {name}, {new_content}, {new_specs}, {meta}, {NOW}, {NOW});\n"))?;
    let short: String = user.chars().take(8).collect();
    log(&format!(
        "created {ID} ({size} chars, attributed to admin {short}...)"
    ));
    Ok(0)
}

/// Adds the tool to every model row of `targets` that lacks it, all or none.
fn attach(sql: Sql, targets: &[String]) -> Outcome<()> {
    let select = |id: &String| {
        let id = sql_text(id);
        format!("SELECT json_array(id, coalesce(meta,'')) FROM model WHERE id={id};\n")
    };
    let (mut changes, mut attached) = (String::new(), Vec::new());
    for row in sql(&targets.iter().map(select).collect::<String>())? {
        let (id, text): (String, String) = serde_json::from_str(&row)?;
        // Text that is not JSON starts over; JSON that would not survive the way back is refused.
        let mut meta = match Json::parse(&text) {
            Ok(_) => Json::parse_exact(&text).map_err(|e| format!("model row '{id}': {e}"))?,
            Err(_) => Json::Dict(Vec::new()),
        };
        if !matches!(meta, Json::Dict(_)) {
            return Err(format!("model row '{id}': meta is not an object").into());
        }
        let ids = tool_ids(&meta).map_err(|e| format!("model row '{id}': {e}"))?;
        if ids.contains(&s(ID)) {
            continue;
        }
        put(&mut meta, "toolIds", with_id(ids, ID));
        let (meta, key) = (sql_text(&meta.dumps(false, true)), sql_text(&id));
        let _ = writeln!(
            changes,
            "UPDATE model SET meta={meta}, updated_at={NOW} WHERE id={key};"
        );
        attached.push(id);
    }
    if !attached.is_empty() {
        sql(&format!("BEGIN IMMEDIATE;\n{changes}COMMIT;\n"))?;
    }
    for id in attached {
        log(&format!("attached {ID} to model row '{id}'"));
    }
    Ok(())
}

/// A model's tools under the current key, else under the one earlier releases used.
fn tool_ids(meta: &Json) -> Try<Vec<Json>> {
    for key in ["toolIds", "tool_ids"] {
        match meta.get(key) {
            None | Some(Json::Null) => {}
            Some(Json::List(ids)) if ids.is_empty() => {}
            Some(Json::List(ids)) => return Ok(ids.clone()),
            Some(_) => return Err(format!("{key} is not a list")),
        }
    }
    Ok(Vec::new())
}

fn with_id(mut ids: Vec<Json>, id: &str) -> Json {
    ids.push(s(id));
    Json::List(unique(ids))
}

// ---------------------------------------------------------------- the specs, derived from mios.toml

/// The trimmed text at `dotted`; "" for none.
fn text<'a>(table: &'a Value, dotted: &str) -> &'a str {
    at(table, dotted)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

/// The texts of the list at `dotted`.
fn texts<'a>(table: &'a Value, dotted: &str) -> impl Iterator<Item = &'a str> {
    let rows = at(table, dotted)
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    rows.filter_map(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Every [ai.tool_catalogue] verb plus [owui.verbs_tool].extra_verbs, minus owned_elsewhere. A verb the Tools class
/// implements keeps its method name and the parameters that method takes; any other gets its model-facing name and a
/// place in the returned name -> verb map, which the installed copy dispatches through agent-pipe.
fn derive_specs(config: &Value, source: &str) -> (Vec<Json>, Json) {
    let none = Value::Table(toml::Table::new());
    let verbs = config.get("verbs").unwrap_or(&none);
    let owui = at(config, "owui.verbs_tool").unwrap_or(&none);
    let catalogue = at(config, "ai.tool_catalogue").unwrap_or(&none);
    let mut keys = Vec::new();
    if catalogue.get("enable").and_then(Value::as_bool) != Some(false) {
        let categories = texts(catalogue, "categories").filter_map(|name| catalogue.get(name));
        keys.extend(categories.flat_map(|category| texts(category, "verbs")));
    }
    keys.extend(texts(owui, "extra_verbs"));
    let owned: Vec<_> = texts(owui, "owned_elsewhere").collect();
    let methods = methods(source).unwrap_or_default();
    let (mut specs, mut dispatch, mut seen) = (Vec::new(), Vec::new(), Vec::new());
    for key in unique(keys) {
        let Some(verb) = verbs.get(key) else { continue };
        let facing = Some(text(verb, "model_name"))
            .filter(|name| !name.is_empty())
            .unwrap_or(key);
        let name = if methods.contains_key(key) {
            key
        } else {
            facing
        };
        if owned.contains(&key) || owned.contains(&facing) || seen.contains(&name) {
            continue;
        }
        seen.push(name);
        let described = verb
            .get("params")
            .and_then(Value::as_table)
            .into_iter()
            .flatten();
        let mut params: Vec<_> = described.filter(|(_, param)| param.is_table()).collect();
        let required: Vec<&str> = match methods.get(name) {
            Some(takes) => {
                params.retain(|(param, _)| takes.iter().any(|(name, _)| name == *param));
                takes
                    .iter()
                    .filter(|(_, required)| *required)
                    .map(|(name, _)| name.as_str())
                    .collect()
            }
            None => {
                let entry = dict([("verb", s(key)), ("doc", s(text(verb, "desc")))]);
                dispatch.push((name.to_owned(), entry));
                // "a, b=1?, c?" requires a.
                let sig = text(verb, "sig").split(',').map(str::trim);
                sig.filter(|p| !p.is_empty() && !p.ends_with('?') && !p.contains('='))
                    .collect()
            }
        };
        let required = required
            .into_iter()
            .filter(|name| params.iter().any(|(param, _)| param == name));
        let required = Json::List(required.map(s).collect());
        let schemas = params
            .iter()
            .map(|(name, param)| ((*name).clone(), schema(param)));
        let parameters = [
            ("type", s("object")),
            ("properties", Json::Dict(schemas.collect())),
            ("required", required),
        ];
        specs.push(dict([
            ("name", s(name)),
            ("description", s(text(verb, "desc"))),
            ("parameters", dict(parameters)),
        ]));
    }
    (specs, Json::Dict(dispatch))
}

fn schema(param: &Value) -> Json {
    let given = |key: &str| {
        let value = param.get(key).map(from_toml);
        value.filter(|value| {
            ![s(""), Json::List(Vec::new()), Json::Dict(Vec::new())].contains(value)
        })
    };
    let kind = param.get("type").map_or_else(|| s("string"), from_toml);
    let array = kind == s("array");
    let mut rows = vec![("type", kind)];
    rows.extend(given("desc").map(|text| ("description", text)));
    rows.extend(given("enum").map(|values| ("enum", values)));
    rows.extend(
        param
            .get("default")
            .map(|value| ("default", from_toml(value))),
    );
    if array {
        rows.push((
            "items",
            given("items").unwrap_or_else(|| dict([("type", s("string"))])),
        ));
    }
    dict(rows)
}

fn from_toml(value: &Value) -> Json {
    match value {
        Value::String(text) => s(text),
        Value::Integer(number) => Json::Int(*number),
        Value::Float(number) => Json::Float(*number),
        Value::Boolean(flag) => Json::Bool(*flag),
        Value::Datetime(time) => Json::Str(time.to_string()),
        Value::Array(rows) => Json::List(rows.iter().map(from_toml).collect()),
        Value::Table(rows) => Json::Dict(
            rows.iter()
                .map(|(key, value)| (key.clone(), from_toml(value)))
                .collect(),
        ),
    }
}

/// The public methods of the top-level class Tools: each parameter after self that Open WebUI does not fill in itself,
/// and whether it is required. None for source whose strings or brackets do not close.
fn methods(source: &str) -> Option<HashMap<String, Vec<(String, bool)>>> {
    let word = |text: &str| -> String {
        text.trim_start()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect()
    };
    let source = logical_lines(source)?;
    let lines = source.lines().filter(|line| !line.trim().is_empty());
    let mut lines = lines.skip_while(|line| {
        line.strip_prefix("class ")
            .is_none_or(|rest| word(rest) != "Tools")
    });
    lines.next();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let body: Vec<_> = lines.take_while(|line| indent(line) > 0).collect();
    let mut found = HashMap::new();
    for line in body.iter().filter(|line| indent(line) == indent(body[0])) {
        let line = line.trim_start();
        let line = line.strip_prefix("async ").map_or(line, str::trim_start);
        let Some((head, rest)) = line
            .strip_prefix("def ")
            .and_then(|def| def.split_once('('))
        else {
            continue;
        };
        if head.starts_with('_') {
            continue;
        }
        let (mut depth, mut params) = (0, vec![String::new()]);
        for c in rest.chars() {
            match c {
                ')' if depth == 0 => break,
                ',' if depth == 0 => {
                    params.push(String::new());
                    continue;
                }
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
            params.last_mut()?.push(c);
        }
        let mut by_name = params[0].trim_start().starts_with('*');
        let mut takes = Vec::new();
        for param in params[1..]
            .iter()
            .map(|param| param.trim())
            .filter(|param| !param.is_empty())
        {
            if param.starts_with('*') {
                by_name = true;
            } else if !param.starts_with("__") {
                takes.push((word(param), !by_name && !param.contains('=')));
            }
        }
        found.insert(word(head), takes);
    }
    Some(found)
}

/// Python source without comments and string contents, one statement to a line.
fn logical_lines(source: &str) -> Option<String> {
    let (mut out, mut depth, mut rest) = (String::new(), 0, source);
    while let Some(c) = rest.chars().next() {
        let mut used = c.len_utf8();
        match c {
            '#' => used = rest.find('\n').unwrap_or(rest.len()),
            '\\' => used += rest[1..].chars().next()?.len_utf8(),
            '\n' if depth > 0 => out.push(' '),
            '"' | '\'' => {
                let triple = [c; 3].iter().collect::<String>();
                let end = if rest.starts_with(&triple) {
                    &triple
                } else {
                    &triple[..1]
                };
                used = end.len();
                while !rest[used..].starts_with(end) {
                    let next = rest[used..].chars().next()?;
                    if next == '\n' && end.len() == 1 {
                        return None;
                    }
                    used += next.len_utf8();
                    if next == '\\' {
                        used += rest[used..].chars().next()?.len_utf8();
                    }
                }
                used += end.len();
                out.push('"');
            }
            _ => {
                depth += i32::from("([{".contains(c)) - i32::from(")]}".contains(c));
                out.push(c);
            }
        }
        rest = &rest[used..];
    }
    (depth == 0).then_some(out)
}

/// The installed tool source: the vendor file plus the generated name -> verb map.
fn with_dispatch_map(source: &str, dispatch: &Json) -> String {
    format!(
        "{}\n\n\n# --- generated by {PROGRAM} from mios.toml [ai.tool_catalogue] and [owui.verbs_tool]; never edit ---\n\
         _CATALOGUE_DISPATCH = {}\n",
        source.trim_end_matches('\n'),
        literal(dispatch)
    )
}

/// What str.isprintable() refuses.
fn unprintable(c: char) -> bool {
    static CLASS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"[\p{C}\p{Z}&&[^ ]]").ok());
    let class = || {
        CLASS
            .as_ref()
            .is_some_and(|class| class.is_match(c.encode_utf8(&mut [0; 4])))
    };
    c.is_control() || !c.is_ascii() && class()
}

/// Python source for a dict of texts, as repr() writes it: another text would rewrite every current install.
fn literal(value: &Json) -> String {
    if let Json::Dict(rows) = value {
        let rows = rows
            .iter()
            .map(|(key, value)| format!("{}: {}", literal(&s(key)), literal(value)));
        return format!("{{{}}}", rows.collect::<Vec<_>>().join(", "));
    }
    let text = value.as_str().unwrap_or_default();
    let mark = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(mark);
    for c in text.chars() {
        let _ = match (c, c as u32) {
            ('\n', _) => write!(out, "\\n"),
            ('\r', _) => write!(out, "\\r"),
            ('\t', _) => write!(out, "\\t"),
            _ if c == '\\' || c == mark => write!(out, "\\{c}"),
            _ if !unprintable(c) => write!(out, "{c}"),
            (_, code @ ..=0xff) => write!(out, "\\x{code:02x}"),
            (_, code @ ..=0xffff) => write!(out, "\\u{code:04x}"),
            (_, code) => write!(out, "\\U{code:08x}"),
        };
    }
    out.push(mark);
    out
}

// ---------------------------------------------------------------- the web UI's settings, through its API

/// A failure told in words of this file only: what the web UI or the credential store said may hold a secret.
type Try<T> = Result<T, String>;

fn refuse<T>(why: &str) -> Try<T> {
    Err(why.into())
}

fn exit_code(done: Try<()>, line: impl FnOnce(String) -> String) -> i32 {
    match done {
        Ok(()) => 0,
        Err(why) => {
            log(&line(why));
            1
        }
    }
}

fn s(text: &str) -> Json {
    Json::Str(text.into())
}

fn dict<'a>(rows: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

/// Sets `key`, in its old place when it has one.
fn put(table: &mut Json, key: &str, value: Json) {
    if let Json::Dict(rows) = table {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.into(), value)),
        }
    }
}

/// The object at `key`, a new one when there is none.
fn object(table: &Json, key: &str) -> Try<Json> {
    match table.get(key) {
        None | Some(Json::Null) => Ok(Json::Dict(Vec::new())),
        Some(found @ Json::Dict(_)) => Ok(found.clone()),
        Some(_) => Err(format!("invalid {key}")),
    }
}

/// Equal whatever the order of the keys, and 1 is 1.0: the web UI may store either for the other.
fn same(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Int(whole), Json::Float(number)) | (Json::Float(number), Json::Int(whole)) => {
            *whole as f64 == *number
        }
        (Json::List(a), Json::List(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Json::Dict(rows), Json::Dict(others)) => {
            let held = |(key, value): &(String, Json)| b.get(key).is_some_and(|b| same(value, b));
            rows.len() == others.len() && rows.iter().all(held)
        }
        _ => a == b,
    }
}

fn field<'a>(table: &'a Json, key: &str) -> &'a Json {
    table.get(key).unwrap_or(&Json::Null)
}

/// The text at `key`; "" for none.
fn text_in<'a>(table: &'a Json, key: &str) -> &'a str {
    field(table, key).as_str().unwrap_or_default()
}

fn setting(name: &str) -> Try<String> {
    runtime::require(name).map_err(|_| format!("{name} does not resolve from mios.toml"))
}

fn send(base: &str, path: &str, token: &str, form: Option<&Json>) -> Try<Reply> {
    let bearer = format!("Bearer {token}");
    let mut headers = vec![("Content-Type", "application/json")];
    if !token.is_empty() {
        headers.push(("Authorization", &bearer));
    }
    let method = if form.is_some() { "POST" } else { "GET" };
    let url = format!("{}{path}", base.trim_end_matches('/'));
    let body = form.map(|form| form.dumps(false, true));
    let body = body.as_ref().map(String::as_bytes);
    http(method, &url, &headers, body, Duration::from_secs(20)).map_err(|_| "no connection".into())
}

fn api(base: &str, path: &str, token: &str, form: Option<&Json>) -> Try<Json> {
    let reply = send(base, path, token, form)?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP {}", reply.status));
    }
    // Most answers are changed and sent back, so one that Json cannot hold unchanged is refused.
    let answer = std::str::from_utf8(&reply.body)
        .ok()
        .and_then(|text| Json::parse_exact(text).ok());
    answer.ok_or_else(|| "an unreadable answer".into())
}

/// Scheme, host, port and path of a plain HTTP address: no credentials, query or fragment.
fn address(url: &str) -> Option<(String, String, Option<u16>, String)> {
    let uri: ureq::http::Uri = url.trim().parse().ok()?;
    let scheme = uri
        .scheme_str()
        .filter(|scheme| ["http", "https"].contains(scheme))?;
    let host = uri.host()?.trim_matches(['[', ']']).to_lowercase();
    let authority = uri.authority()?.as_str();
    // A port that is no port number is an invalid address, not one without a port.
    let odd_port = uri.port_u16().is_none() && authority.trim_end_matches(':') != uri.host()?;
    let plain =
        !host.is_empty() && !odd_port && !authority.contains('@') && !url.contains(['?', '#']);
    let path = uri.path().trim_end_matches('/');
    plain.then(|| {
        (
            scheme.into(),
            host,
            uri.port_u16().filter(|port| *port != 0),
            path.into(),
        )
    })
}

fn is_loopback(host: &str) -> bool {
    ["localhost", "127.0.0.1", "::1"].contains(&host)
}

/// What makes two addresses the same agent-pipe: the web UI's container and this host name it differently.
fn provider_identity(url: &str) -> Option<(String, String, u16)> {
    let (scheme, mut host, port, path) = address(url)?;
    if is_loopback(&host) || host == "host.containers.internal" {
        host = "loopback".into();
    }
    let port = port.unwrap_or(if scheme == "https" { 443 } else { 80 });
    (path == "/v1").then_some((scheme, host, port))
}

fn operator_session() -> Try<(String, Json)> {
    let mut why = String::from("no administrator session");
    let with_password = || -> Try<(String, Json)> {
        let base = setting("MIOS_URLS_OPEN_WEBUI")?;
        let unavailable = "existing Open WebUI credential unavailable";
        let data = mios_credentials::operator_load()
            .map_err(|_| unavailable)?
            .data;
        let password = mios_credentials::surface_password("owui", &data)
            .map_err(|_| unavailable)?
            .value;
        let email = at(&data, "identity.email")
            .and_then(Value::as_str)
            .ok_or(unavailable)?;
        if password.is_empty() || password == mios_credentials::RANDOM_OPT_IN {
            return refuse(unavailable);
        }
        let form = dict([("email", s(email)), ("password", s(&password))]);
        let session = api(&base, "/api/v1/auths/signin", "", Some(&form))?;
        Ok((base, session))
    };
    let signed_in = mios_owui_accounts::admin_session(|| {
        with_password().map_err(|error| {
            why.clone_from(&error);
            error.into()
        })
    });
    let (base, session) = signed_in.map_err(|_| why)?;
    let empty = |key: &str| text_in(&session, key).is_empty();
    if text_in(&session, "role") != "admin" || empty("token") || empty("id") {
        return refuse("configuration requires the existing administrator");
    }
    Ok((base, session))
}

// ---------------------------------------------------------------- the agent-pipe provider

/// The API type and address mios.toml wants; None when it names no type.
fn provider_settings(config: &Value) -> Try<Option<(String, String)>> {
    let kind = match at(config, "owui.api_type") {
        None => return Ok(None),
        Some(Value::String(kind)) if ["responses", "chat_completions"].contains(&kind.as_str()) => {
            kind
        }
        Some(_) => return refuse("Open WebUI API type must be responses or chat_completions"),
    };
    let endpoint = setting("MIOS_AI_ENDPOINT")?;
    provider_identity(&endpoint).ok_or("invalid agent-pipe provider URL")?;
    Ok(Some((kind.clone(), endpoint)))
}

/// The provider's index and key, and the web UI's whole provider configuration with that one field set.
fn plan_provider<'a>(config: &'a Json, kind: &str, url: &str) -> Try<(usize, &'a str, Json)> {
    let texts = |key: &str| match config.get(key) {
        Some(Json::List(rows)) => rows.iter().map(Json::as_str).collect::<Option<Vec<_>>>(),
        _ => None,
    };
    let (Some(urls), Some(keys), Some(Json::Dict(configs)), Some(Json::Null | Json::Bool(_))) = (
        texts("OPENAI_API_BASE_URLS"),
        texts("OPENAI_API_KEYS"),
        config.get("OPENAI_API_CONFIGS"),
        config.get("ENABLE_OPENAI_API"),
    ) else {
        return refuse("invalid Open WebUI provider settings");
    };
    let indexed = |(key, value): &(String, Json)| {
        (0..urls.len()).any(|index| *key == index.to_string()) && matches!(value, Json::Dict(_))
    };
    if keys.len() != urls.len() || !configs.iter().all(indexed) {
        return refuse("invalid indexed Open WebUI provider settings");
    }
    let wanted = provider_identity(url);
    let matches: Vec<_> = (0..urls.len())
        .filter(|i| provider_identity(urls[*i]) == wanted)
        .collect();
    let (&[index], true) = (&matches[..], wanted.is_some()) else {
        return refuse("canonical agent-pipe provider is missing or duplicated");
    };
    let (mut after, mut all) = (config.clone(), Json::Dict(configs.clone()));
    let mut own = object(&all, &index.to_string())?;
    put(&mut own, "api_type", s(kind));
    put(&mut all, &index.to_string(), own);
    put(&mut after, "OPENAI_API_CONFIGS", all);
    Ok((index, keys[index], after))
}

/// Refuses a missing Responses route: an empty input is answered with an error before any inference.
fn verify_responses_backend(endpoint: &str, key: &str) -> Try<()> {
    let empty = [
        ("input", Json::List(Vec::new())),
        ("stream", Json::Bool(false)),
        ("store", Json::Bool(false)),
    ];
    let reply = send(endpoint, "/responses", key, Some(&dict(empty)))?;
    let detail = Json::parse(&String::from_utf8_lossy(&reply.body)).unwrap_or(Json::Null);
    let error = field(&detail, "error");
    if reply.status == 400
        && text_in(error, "type") == "invalid_request_error"
        && text_in(error, "param") == "input"
    {
        return Ok(());
    }
    refuse("canonical provider Responses route is unavailable")
}

/// A receipt without any credential.
fn reconcile_provider(base: &str, token: &str, kind: &str, url: &str, apply: bool) -> Try<Json> {
    let read = || api(base, "/openai/config", token, None);
    let config = read()?;
    let (index, key, after) = plan_provider(&config, kind, url)?;
    let changed = !same(&config, &after);
    if apply {
        if kind == "responses" {
            verify_responses_backend(url, key)?;
        }
        if changed {
            // The API takes only the whole configuration: never over someone else's edit.
            if !same(&read()?, &config) {
                return refuse("provider settings changed concurrently");
            }
            api(base, "/openai/config/update", token, Some(&after))?;
        }
        if !same(&read()?, &after) {
            return refuse("provider settings verification failed");
        }
    }
    Ok(dict([
        ("provider_index", Json::Int(index as i64)),
        ("api_type", s(kind)),
        ("changed", Json::Bool(changed)),
        ("verified", Json::Bool(apply)),
    ]))
}

fn configure_provider(apply: bool) -> i32 {
    let configure = || -> Try<()> {
        let config = config().map_err(|_| "mios.toml is unreadable")?;
        let Some((kind, url)) = provider_settings(&config)? else {
            log("Open WebUI provider API type is unmanaged");
            return Ok(());
        };
        let (base, session) = operator_session()?;
        let receipt = reconcile_provider(&base, text_in(&session, "token"), &kind, &url, apply)?;
        let _ = writeln!(std::io::stdout(), "{}", receipt.dumps(false, true));
        Ok(())
    };
    exit_code(configure(), |why| {
        format!("provider API reconciliation failed ({why})")
    })
}

// ---------------------------------------------------------------- the native MCP connection

struct Native {
    id: String,
    name: String,
    description: String,
    url: String,
    model_id: String,
}

fn native_settings(config: &Value) -> Try<Option<Native>> {
    let Some(table) =
        at(config, "owui.native_mcp").filter(|t| t.as_table().is_some_and(|t| !t.is_empty()))
    else {
        return Ok(None);
    };
    match table.get("enabled") {
        Some(Value::Boolean(true)) => {}
        Some(Value::Boolean(false)) => return Ok(None),
        _ => return refuse("native MCP enable must be a boolean"),
    }
    let given = |key: &str| {
        let value = table
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty());
        value
            .map(String::from)
            .ok_or("native MCP settings are incomplete")
    };
    let (id, name, description) = (given("id")?, given("name")?, given("description")?);
    given("url")?;
    if id.len() > 24
        || !id.starts_with(|c: char| c.is_ascii_lowercase())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return refuse("native MCP ID must be a short provider-safe identifier");
    }
    let (url, model_id) = (
        setting("MIOS_OWUI_NATIVE_MCP_URL")?,
        setting("MIOS_OWUI_MODEL_ID")?,
    );
    match address(&url) {
        Some((scheme, host, Some(_), path))
            if scheme == "http" && is_loopback(&host) && path == "/mcp" => {}
        _ => return refuse("native unauthenticated MCP must use its loopback HTTP endpoint"),
    }
    Ok(Some(Native {
        id,
        name,
        description,
        url,
        model_id,
    }))
}

struct Plan {
    tool_id: String,
    connections: Vec<Json>,
    model: Json,
}

/// The managed connection and the model's attachment to it; every other connection and setting stays.
fn plan_native_mcp(connections: &[Json], model: &Json, owner: &str, wanted: &Native) -> Try<Plan> {
    if !connections.iter().all(|item| matches!(item, Json::Dict(_)))
        || owner.is_empty()
        || text_in(model, "id") != wanted.model_id
        || text_in(model, "name").is_empty()
    {
        return refuse("invalid connection/model identity");
    }
    let mut result = connections.to_vec();
    let mut found = None;
    for (index, item) in connections.iter().enumerate() {
        if text_in(&object(item, "info")?, "id") == wanted.id && found.replace(index).is_some() {
            return refuse("duplicate native MCP connection IDs");
        }
    }
    let index = match found {
        Some(index) if text_in(&result[index], "type") != "mcp" => {
            return refuse("native MCP ID belongs to a different connection type");
        }
        Some(index) => index,
        None => {
            result.push(Json::Dict(Vec::new()));
            connections.len()
        }
    };
    let connection = &mut result[index];
    for (key, value) in [
        ("url", s(&wanted.url)),
        ("path", s("")),
        ("type", s("mcp")),
        ("auth_type", s("none")),
        ("key", s("")),
        ("forward_cookies", Json::Bool(false)),
    ] {
        put(connection, key, value);
    }
    let mut config = object(connection, "config")?;
    put(&mut config, "enable", Json::Bool(true));
    if config.get("access_grants").is_none() {
        // Without a policy of its own, only the operator may use it.
        let grant = [
            ("principal_type", s("user")),
            ("principal_id", s(owner)),
            ("permission", s("read")),
        ];
        put(&mut config, "access_grants", Json::List(vec![dict(grant)]));
    }
    put(connection, "config", config);
    let mut info = object(connection, "info")?;
    for (key, value) in [
        ("id", &wanted.id),
        ("name", &wanted.name),
        ("description", &wanted.description),
    ] {
        put(&mut info, key, s(value));
    }
    put(connection, "info", info);

    let (Some(Json::Dict(_)), Some(Json::Dict(_))) = (model.get("meta"), model.get("params"))
    else {
        return refuse("canonical model settings are incomplete");
    };
    let keys = ["id", "name", "base_model_id", "meta", "params", "is_active"];
    let mut form = dict(
        keys.iter()
            .filter_map(|key| Some((*key, model.get(key)?.clone()))),
    );
    let mut meta = object(model, "meta")?;
    let ids = tool_ids(&meta)?;
    if ids.iter().any(|id| id.as_str().is_none()) {
        return refuse("invalid model tool IDs");
    }
    let tool_id = format!("server:mcp:{}", wanted.id);
    put(&mut meta, "toolIds", with_id(ids, &tool_id));
    put(&mut form, "meta", meta);
    Ok(Plan {
        tool_id,
        connections: result,
        model: form,
    })
}

/// The plan with the settings before it, or, once applied, None.
fn reconcile_native_mcp(
    base: &str,
    token: &str,
    owner: &str,
    wanted: &Native,
    apply: bool,
) -> Try<Option<Json>> {
    let servers = "/api/v1/configs/tool_servers";
    let read = || match api(base, servers, token, None)?.get("TOOL_SERVER_CONNECTIONS") {
        Some(Json::List(rows)) => Ok(rows.clone()),
        Some(Json::Null) => Ok(Vec::new()),
        _ => refuse("invalid tool connections"),
    };
    let model_path = format!("/api/v1/models/model?id={}", percent(&wanted.model_id));
    let read_model = || api(base, &model_path, token, None);
    let (connections, model) = (read()?, read_model()?);
    let plan = plan_native_mcp(&connections, &model, owner, wanted)?;
    let (before, after) = (
        Json::List(connections),
        Json::List(plan.connections.clone()),
    );
    if !apply {
        return Ok(Some(dict([
            ("connection_id", s(&wanted.id)),
            ("tool_id", s(&plan.tool_id)),
            ("connection_before", before),
            ("connection_after", after),
            ("model_before", model),
            ("model_after", plan.model),
        ])));
    }
    if !same(&before, &after) {
        if !same(&Json::List(read()?), &before) {
            return refuse("tool connections changed concurrently");
        }
        api(
            base,
            servers,
            token,
            Some(&dict([("TOOL_SERVER_CONNECTIONS", after)])),
        )?;
    }
    let specs = format!("/api/v1/tools/id/{}/specs", percent(&plan.tool_id));
    match api(base, &specs, token, None)?.get("specs") {
        Some(Json::List(specs)) if !specs.is_empty() => {}
        _ => return refuse("Open WebUI could not discover native MCP tools"),
    }
    let holds = |found: &Json, wanted: &Json| match wanted {
        Json::Dict(rows) => rows
            .iter()
            .all(|(key, value)| same(field(found, key), value)),
        _ => false,
    };
    if !same(field(&plan.model, "meta"), field(&model, "meta")) {
        let mut unchanged = plan.model.clone();
        put(&mut unchanged, "meta", field(&model, "meta").clone());
        if !holds(&read_model()?, &unchanged) {
            return refuse("model settings changed concurrently");
        }
        api(
            base,
            "/api/v1/models/model/update",
            token,
            Some(&plan.model),
        )?;
    }
    // The API may add optional fields; what was there or asked for must survive.
    let actual = read()?;
    if actual.len() != plan.connections.len()
        || !plan
            .connections
            .iter()
            .zip(&actual)
            .all(|(wanted, found)| holds(found, wanted))
    {
        return refuse("tool connection verification failed");
    }
    if !holds(&read_model()?, &plan.model) {
        return refuse("model verification failed");
    }
    Ok(None)
}

fn percent(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
            out.push(byte.into());
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn configure_native_mcp(apply: bool) -> i32 {
    let configure = || -> Try<()> {
        let config = config().map_err(|_| "mios.toml is unreadable")?;
        let Some(wanted) = native_settings(&config)? else {
            log("native MCP connection is unmanaged");
            return Ok(());
        };
        let (base, session) = operator_session()?;
        let (token, owner) = (text_in(&session, "token"), text_in(&session, "id"));
        match reconcile_native_mcp(&base, token, owner, &wanted, apply)? {
            Some(plan) => {
                let _ = writeln!(std::io::stdout(), "{}", plan.pretty(2, false, true));
            }
            None => log("native MCP connection and canonical model attachment verified"),
        }
        Ok(())
    };
    exit_code(configure(), |why| {
        format!("native MCP reconciliation failed ({why}); no account credentials were changed")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PYTHON: &str = r##"# ' an open quote
X = '''class Tools:
    def no(self): pass'''


def helper(a): return "("


class ToolsBase:
    def no(self, a): ...


class Tools(object):  # the one
    """A class.
    def doc(self): it's text
    """
    class Valves:
        def inner(self, a): ...

    @staticmethod
    def shown(first, a: dict = {"x": (1, 2)}, b="a, b=')'", *, c: int, d=3, __user__=None): ...

    async def \
            plain(self, name: str,  # a comment, with (
                  __user__: dict, tail="it's \" # x", *rest, only, **more) -> str:
        def nested(x): ...
        return 'def no(self):'

    def _hidden(self, a): ...
    def bare(self): return 1


def after(self, x): ...
"##;
    const CONFIG: &str = r#"[ai.tool_catalogue]
categories = ["one", "gone", "two"]
one.verbs = [" plain ", "shown", "remote", "unknown"]
two.verbs = ["remote", "owned", "twin"]
[owui.verbs_tool]
extra_verbs = ["bare", "missing", "remote"]
owned_elsewhere = ["owned_name"]
[verbs.plain]
desc = " Plain. "
model_name = "ignored"
params.name = { type = "string", desc = "" }
params.other = { type = "string" }
params.only = { desc = "Only", enum = ["a", "b"], default = 1.0 }
[verbs.shown]
params.a = { type = "array" }
params.b = "not a table"
params.c = { type = "array", items = { type = "integer" }, default = [] }
[verbs.remote]
model_name = "far"
desc = "It's \"far\" \\ \u00a0\u200b\u0085\ufe0f\U000e0001 é"
sig = "a, b=1?, c?, d"
params.b = {}
params.a = { default = false }
[verbs.owned]
model_name = "owned_name"
[verbs.twin]
model_name = "far"
[verbs.bare]
desc = "It's"
"#;

    fn config() -> Value {
        CONFIG.parse().unwrap()
    }

    /// Both texts are what the Python made of the same source and settings.
    #[test]
    fn specs_and_dispatch_map_match_the_python() {
        let (specs, dispatch) = derive_specs(&config(), PYTHON);
        assert_eq!(
            Json::List(specs).dumps(false, true),
            r#"[{"name": "plain", "description": "Plain.", "parameters": {"type": "object", "properties": {"name": {"type": "string"}, "only": {"type": "string", "description": "Only", "enum": ["a", "b"], "default": 1.0}}, "required": ["name"]}}, {"name": "shown", "description": "", "parameters": {"type": "object", "properties": {"a": {"type": "array", "items": {"type": "string"}}, "c": {"type": "array", "default": [], "items": {"type": "integer"}}}, "required": []}}, {"name": "far", "description": "It's \"far\" \\ \u00a0\u200b\u0085\ufe0f\udb40\udc01 \u00e9", "parameters": {"type": "object", "properties": {"b": {"type": "string"}, "a": {"type": "string", "default": false}}, "required": ["a"]}}, {"name": "bare", "description": "It's", "parameters": {"type": "object", "properties": {}, "required": []}}]"#
        );
        assert_eq!(
            with_dispatch_map("x\n\n", &dispatch),
            "x\n\n\n# --- generated by mios-owui-install-tools from mios.toml [ai.tool_catalogue] and [owui.verbs_tool]; never edit ---\n_CATALOGUE_DISPATCH = {'far': {'verb': 'remote', 'doc': 'It\\'s \"far\" \\\\ \\xa0\\u200b\\x85\u{fe0f}\\U000e0001 é'}}\n"
        );
        let shown = &methods(PYTHON).unwrap()["shown"];
        assert_eq!(
            shown.iter().map(|row| row.0.as_str()).collect::<String>(),
            "abcd"
        );
        assert!(['\u{378}', '\u{2028}', '\u{e000}']
            .map(unprintable)
            .iter()
            .all(|c| *c));
        for broken in ["x = 'open", "f(", "'''"] {
            assert!(methods(broken).is_none(), "{broken}");
        }
    }

    #[test]
    fn it_attaches_then_installs_once_and_updates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.db");
        let argv = ["python3", "-I", "-c", PYTHON_SHELL, path.to_str().unwrap()];
        let sql = |script: &str| query(&argv, script).unwrap();
        let ids = ["mios-ai", "it's", "absent"].map(String::from);
        let run = |source: &str| install(&sql, source, &ids, &config());
        sql("CREATE TABLE tool (id TEXT);\n").unwrap();
        assert!(run("").is_err());
        sql(r#"DROP TABLE tool;
CREATE TABLE user (id TEXT, role TEXT, created_at INTEGER);
CREATE TABLE model (id TEXT, meta JSON, updated_at INTEGER);
CREATE TABLE tool (id TEXT, user_id TEXT, name TEXT, content TEXT, specs JSON, meta JSON, created_at INTEGER, updated_at INTEGER);
INSERT INTO model VALUES ('mios-ai','{"b": "é", "tool_ids": ["x", "x"]}',1), ('it''s','{"a": "\ud83d"}',1);
"#).unwrap();
        let metas = || sql("SELECT meta FROM model ORDER BY rowid;\n").unwrap();
        let before = metas();
        assert!(run(PYTHON).is_err(), "half an emoji would be lost");
        assert_eq!(metas(), before);
        sql("UPDATE model SET meta='not json' WHERE id='it''s';\n").unwrap();
        let empty = Value::Table(toml::Table::new());
        assert_eq!(install(&sql, PYTHON, &ids, &empty).unwrap(), 1);
        assert_eq!(
            metas(),
            [
                r#"{"b": "\u00e9", "tool_ids": ["x", "x"], "toolIds": ["x", "mios_verbs"]}"#,
                r#"{"toolIds": ["mios_verbs"]}"#
            ]
        );
        let tool = || {
            let columns = "user_id,name,length(content),json_array_length(specs)";
            sql(&format!("SELECT json_array({columns}) FROM tool;\n")).unwrap()
        };
        assert_eq!(run(PYTHON).unwrap(), 0);
        assert!(tool().is_empty(), "nobody to attribute it to yet");
        sql("INSERT INTO user VALUES ('younger','admin',9), ('0123456789','admin',2);\n").unwrap();
        run(PYTHON).unwrap();
        let content = with_dispatch_map(PYTHON, &derive_specs(&config(), PYTHON).1);
        let size = content.chars().count();
        assert_eq!(tool(), [format!(r#"["0123456789","MiOS Verbs",{size},4]"#)]);
        sql("UPDATE tool SET updated_at=5, meta='kept';\n").unwrap();
        let old = || sql("SELECT meta FROM tool WHERE updated_at=5;\n").unwrap();
        run(PYTHON).unwrap();
        assert_eq!(old(), ["kept"], "a current install is left alone");
        run(&PYTHON.replace("return 1", "return 2")).unwrap();
        assert!(old().is_empty());
        assert_eq!(json(META).dumps(false, true), META);
    }

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    /// What the repository's own mios.toml and tool source give, and that the install stores exactly that.
    #[test]
    fn the_vendor_catalogue_is_offered_and_installed() {
        let share = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios");
        let vendor: Value = fs::read_to_string(share.join("mios.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let source = fs::read_to_string(share.join("owui/tools/mios_verbs.py")).unwrap();
        let (specs, dispatch) = derive_specs(&vendor, &source);
        let names: Vec<&str> = specs.iter().map(|spec| text_in(spec, "name")).collect();
        assert_eq!(unique(names.clone()), names, "a spec name must appear once");
        let verbs = &vendor["verbs"];
        let owned: Vec<_> = texts(&vendor, "owui.verbs_tool.owned_elsewhere").collect();
        let categories = texts(&vendor, "ai.tool_catalogue.categories");
        let lists = categories.map(|name| format!("ai.tool_catalogue.{name}.verbs"));
        let lists: Vec<_> = lists
            .chain(["owui.verbs_tool.extra_verbs".into()])
            .collect();
        let keys: Vec<&str> = lists.iter().flat_map(|list| texts(&vendor, list)).collect();
        assert!(!keys.is_empty());
        for key in keys {
            let facing = match text(&verbs[key], "model_name") {
                "" => key,
                name => name,
            };
            if owned.contains(&key) || owned.contains(&facing) {
                assert!(!names.contains(&facing), "{key} is served by another tool");
            } else {
                assert!(
                    names.contains(&key) || names.contains(&facing),
                    "{key} ({facing})"
                );
            }
        }
        for need in [
            "windows_desktop_type_text",
            "windows_desktop_press_key",
            "windows_desktop_click",
            "windows_desktop_screenshot",
            "open_app",
            "list_windows",
            "create_file",
            "file_edit",
            "web_search",
            "open_url",
            "run_in_shell",
        ] {
            assert!(names.contains(&need), "{need}");
        }

        let methods = methods(&source).unwrap();
        for spec in &specs {
            let name = text_in(spec, "name");
            let parameters = field(spec, "parameters");
            let Json::Dict(props) = field(parameters, "properties") else {
                panic!("{name}: no properties")
            };
            let Json::List(required) = field(parameters, "required") else {
                panic!("{name}: no required list")
            };
            let has = |key: &Json| {
                props
                    .iter()
                    .any(|(name, _)| Some(name.as_str()) == key.as_str())
            };
            assert!(required.iter().all(has), "{name}");
            let sent = dispatch.get(name);
            if let Some(takes) = methods.get(name) {
                assert!(sent.is_none(), "{name} has a method and a dispatch verb");
                let taken = |(prop, _): &(String, Json)| takes.iter().any(|(name, _)| name == prop);
                assert!(
                    props.iter().all(taken),
                    "{name}: parameters the method does not take"
                );
            } else {
                let sent = sent.unwrap_or_else(|| panic!("{name}: no method and no dispatch verb"));
                assert!(verbs.get(text_in(sent, "verb")).is_some(), "{name}");
                assert!(
                    !text_in(sent, "doc").is_empty(),
                    "{name}: an empty doc becomes the name"
                );
            }
        }
        let typed = field(&dispatch, "windows_desktop_type_text");
        assert_eq!(text_in(typed, "verb"), "pc_type");
        assert_eq!(text_in(typed, "doc"), text(&verbs["pc_type"], "desc"));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.db");
        let argv = ["python3", "-I", "-c", PYTHON_SHELL, path.to_str().unwrap()];
        let sql = |script: &str| query(&argv, script).unwrap();
        sql("CREATE TABLE tool (id TEXT PRIMARY KEY, user_id TEXT, name TEXT, content TEXT, specs TEXT, meta TEXT, created_at INTEGER, updated_at INTEGER);
CREATE TABLE model (id TEXT PRIMARY KEY, meta TEXT, updated_at INTEGER);
CREATE TABLE user (id TEXT, role TEXT, created_at INTEGER);
INSERT INTO user VALUES ('admin-fixture', 'admin', 1);
INSERT INTO model VALUES ('mios-ai', '{}', 1);
").unwrap();
        assert_eq!(
            install(&sql, &source, &["mios-ai".into()], &vendor).unwrap(),
            0
        );
        let stored =
            sql("SELECT json_array(content, specs) FROM tool WHERE id='mios_verbs';\n").unwrap();
        let (content, stored): (String, String) = serde_json::from_str(&stored[0]).unwrap();
        assert_eq!(json(&stored), Json::List(specs));
        assert!(content.starts_with(source.trim_end_matches('\n')));
        assert!(content.contains(&format!("_CATALOGUE_DISPATCH = {}", literal(&dispatch))));
    }

    #[test]
    fn only_the_one_agent_pipe_provider_changes() {
        let plan = |urls: &str, keys: &str, configs: &str| {
            let config = json(&format!(
                r#"{{"ENABLE_OPENAI_API": true, "OPENAI_API_BASE_URLS": {urls}, "OPENAI_API_KEYS": {keys}, "OPENAI_API_CONFIGS": {configs}}}"#
            ));
            let (_, key, after) = plan_provider(&config, "responses", "http://localhost:8700/v1")?;
            assert_eq!(after.get("OPENAI_API_KEYS"), Some(&json(keys)));
            Try::Ok((
                key.to_owned(),
                field(&after, "OPENAI_API_CONFIGS").dumps(false, true),
            ))
        };
        let two = r#"["https://peer.example/v1", "http://host.containers.internal:8700/v1/"]"#;
        assert_eq!(
            plan(
                two,
                r#"["a", "b"]"#,
                r#"{"0": {"prefix_id": "p"}, "1": {"tags": [1]}}"#
            )
            .unwrap(),
            (
                "b".into(),
                r#"{"0": {"prefix_id": "p"}, "1": {"tags": [1], "api_type": "responses"}}"#.into()
            )
        );
        let six = plan(r#"["http://[::1]:8700/v1"]"#, r#"["a"]"#, "{}").unwrap();
        assert_eq!(six.1, r#"{"0": {"api_type": "responses"}}"#);
        for (urls, keys, configs) in [
            (r#"["https://localhost:8700/v1"]"#, r#"["a"]"#, "{}"),
            (r#"["http://u:p@localhost:8700/v1"]"#, r#"["a"]"#, "{}"),
            (
                r#"["http://localhost:8700/v1", "http://127.0.0.1:8700/v1"]"#,
                r#"["a", "b"]"#,
                "{}",
            ),
            (two, r#"["a"]"#, "{}"),
            (two, r#"[null, "b"]"#, "{}"),
            (two, r#"["a", "b"]"#, r#"{"2": {}}"#),
            (two, r#"["a", "b"]"#, r#"{"1": null}"#),
        ] {
            assert!(
                plan(urls, keys, configs).is_err(),
                "{urls} {keys} {configs}"
            );
        }
    }

    fn native() -> Native {
        let [id, name, description, url, model_id] = [
            "mios_native",
            "MiOS",
            "Tools",
            "http://127.0.0.1:8770/mcp",
            "mios-ai",
        ]
        .map(String::from);
        Native {
            id,
            name,
            description,
            url,
            model_id,
        }
    }

    const MODEL: &str = r#"{"id": "mios-ai", "name": "M", "meta": {"tool_ids": ["a", "a"]}, "params": {}, "updated_at": 3}"#;

    #[test]
    fn a_connection_keeps_its_policy_and_peers() {
        let plan = |rows: &str, model: &str| match json(rows) {
            Json::List(rows) => plan_native_mcp(&rows, &json(model), "me", &native()),
            _ => unreachable!(),
        };
        let done = plan(
            r#"[{"info": {"id": "peer"}}, {"type": "mcp", "info": {"id": "mios_native", "x": 1}, "config": {"enable": false, "access_grants": []}}]"#,
            MODEL,
        );
        let done = done.unwrap();
        assert_eq!(
            Json::List(done.connections).dumps(false, true),
            r#"[{"info": {"id": "peer"}}, {"type": "mcp", "info": {"id": "mios_native", "x": 1, "name": "MiOS", "description": "Tools"}, "config": {"enable": true, "access_grants": []}, "url": "http://127.0.0.1:8770/mcp", "path": "", "auth_type": "none", "key": "", "forward_cookies": false}]"#
        );
        assert_eq!(
            done.model.dumps(false, true),
            r#"{"id": "mios-ai", "name": "M", "meta": {"tool_ids": ["a", "a"], "toolIds": ["a", "server:mcp:mios_native"]}, "params": {}}"#
        );
        let new = plan("[]", MODEL).unwrap().connections;
        assert_eq!(
            field(&new[0], "config").dumps(false, true),
            r#"{"enable": true, "access_grants": [{"principal_type": "user", "principal_id": "me", "permission": "read"}]}"#
        );
        let twin = r#"{"type": "mcp", "info": {"id": "mios_native"}}"#;
        for (rows, model) in [
            (format!("[{twin}, {twin}]"), MODEL.to_owned()),
            (
                format!("[{}]", twin.replace("\"mcp\"", "\"openapi\"")),
                MODEL.to_owned(),
            ),
            ("[1]".into(), MODEL.to_owned()),
            ("[]".into(), MODEL.replace("mios-ai", "other")),
            ("[]".into(), MODEL.replace(r#""params": {}, "#, "")),
            ("[]".into(), MODEL.replace(r#"["a", "a"]"#, "[42]")),
        ] {
            assert!(plan(&rows, &model).is_err(), "{rows} {model}");
        }
    }

    #[test]
    fn numbers_compare_by_value_and_addresses_need_a_real_port() {
        let equal = |a: &str, b: &str| same(&json(a), &json(b));
        assert!(equal(
            r#"{"a": [1, {"b": 2.0}], "c": null}"#,
            r#"{"c": null, "a": [1.0, {"b": 2}]}"#
        ));
        for (a, b) in [
            ("[1]", "[1, 1]"),
            ("[1, 2]", "[2, 1]"),
            (r#"{"a": null}"#, "{}"),
            (r#"{"a": null}"#, r#"{"b": null}"#),
            ("1", "1.5"),
            ("1", "\"1\""),
        ] {
            assert!(!equal(a, b) && !equal(b, a), "{a} {b}");
        }
        let identity = |port: &str| provider_identity(&format!("http://localhost{port}/v1"));
        assert_eq!(identity("").unwrap().2, 80);
        assert_eq!(identity(":"), identity(""));
        assert_eq!(identity(":99999"), None);
        assert!(provider_identity("http://[::1]/v1").is_some());
    }

    /// An edit made in between is not overwritten, and what the web UI says in an error is not repeated.
    #[test]
    fn a_refusal_writes_nothing() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let peer = r#"{"TOOL_SERVER_CONNECTIONS": [{"info": {"id": "peer"}}]}"#;
        let none = r#"{"TOOL_SERVER_CONNECTIONS": null}"#;
        let answers = [(200, none), (200, MODEL), (200, peer), (503, "secret")];
        let worker = std::thread::spawn(move || {
            answers.map(|(status, body)| {
                let request = server.recv().unwrap();
                let seen = format!("{} {}", request.method(), request.url());
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
                seen
            })
        });
        let ask = || reconcile_native_mcp(&base, "token", "me", &native(), true).unwrap_err();
        assert_eq!(ask(), "tool connections changed concurrently");
        assert_eq!(ask(), "HTTP 503");
        let servers = "GET /api/v1/configs/tool_servers";
        let model = "GET /api/v1/models/model?id=mios-ai";
        assert_eq!(worker.join().unwrap(), [servers, model, servers, servers]);
    }
}
