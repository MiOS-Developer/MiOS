// AI-hint: Installs the MiOS verbs tool in the web UI with specs derived from mios.toml, then sets the web UI's agent-pipe provider type and native MCP connection.
// AI-related: usr/share/mios/owui/tools/mios_verbs.py, usr/libexec/mios/mios-hermes-firstboot, usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py, src/mios-rs/mios-runtime/src/shared/mios_owui_accounts.rs
use crate::{
    shared::{
        mios_agent_helpers::admin_user_id,
        mios_credentials, mios_owui_accounts,
        sqlite::{first, Sqlite},
    },
    support::{at, config, http, standard_flags, Json, Outcome, Reply},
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
    // Queries go through `write` too: `read` cannot undo what a web UI that died in a write left behind.
    let db = Sqlite {
        path: Path::new(DB),
        wait: Duration::from_secs(5),
        limit: None,
    };
    let install = || {
        install(
            &db,
            &fs::read_to_string(SOURCE)?
                .replace("\r\n", "\n")
                .replace('\r', "\n"),
            &targets(|name| Ok(runtime::require(name)?))?,
            &config()?,
        )
    };
    install().unwrap_or_else(|error| {
        log(&format!("{error} -- aborting"));
        1
    })
}

/// The model row the web UI serves, its backend, and the names earlier releases used.
fn targets(setting: impl Fn(&str) -> Outcome<String>) -> Outcome<Vec<String>> {
    let mut ids = vec![
        setting("MIOS_OWUI_MODEL_ID")?,
        setting("MIOS_AI_AGENT_MODEL")?,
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

/// A text value for SQL. Hex carries a NUL too, which would end a quoted literal.
pub(super) fn sql_text(value: &str) -> String {
    let mut out = String::from("CAST(X'");
    for byte in value.bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out + "' AS TEXT)"
}

/// `values`, the row's id first, of each row of `from`. `Sqlite` turns bytes that are no UTF-8 into U+FFFD, so a
/// real one comes escaped and a bare one is refused: writing it back would lose the bytes.
pub(super) fn json_rows<T: serde::de::DeserializeOwned>(
    db: &Sqlite,
    values: &str,
    from: &str,
) -> Outcome<Vec<T>> {
    let row = |row: &String| {
        if row.contains('\u{fffd}') {
            let cells: Vec<serde_json::Value> = serde_json::from_str(row)?;
            return Err(format!("row {} is not UTF-8", cells[0]).into());
        }
        Ok(serde_json::from_str(row)?)
    };
    let script =
        format!(r"SELECT replace(json_array({values}), char(65533), '\ufffd') FROM {from}");
    first(&db.write(&script)?).iter().map(row).collect()
}

/// The oldest admin, whose id may be of any type.
pub(super) fn admin(db: &Sqlite) -> Outcome<Option<String>> {
    let found = admin_user_id(|query| {
        let rows: Vec<[String; 1]> = json_rows(db, "coalesce(id||'','')", &format!("({query})"))?;
        Ok(rows.into_iter().next().map(|[id]| id))
    })?;
    Ok(found.filter(|user| !user.is_empty()))
}

fn install(db: &Sqlite, source: &str, targets: &[String], config: &Value) -> Outcome<i32> {
    let columns = first(&db.write("SELECT name FROM pragma_table_info('tool')")?);
    let has = |need: &str| columns.iter().any(|column| column == need);
    if !has("content") || !has("specs") {
        return Err(format!("tool table schema unexpected ({columns:?})").into());
    }
    attach(db, targets)?;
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
    let installed: Vec<(String, String, String)> = json_rows(
        db,
        "id, coalesce(content,''), coalesce(specs,'')",
        &format!("tool WHERE id={id}"),
    )?;
    if let Some((_, old_content, old_specs)) = installed.first() {
        if *old_content == content && *old_specs == specs {
            log(&format!("{ID} already current ({size} chars) -- no change"));
            return Ok(0);
        }
        db.write(&format!("UPDATE tool SET content={new_content}, specs={new_specs}, meta={meta}, updated_at={NOW} WHERE id={id}"))?;
        log(&format!("updated {ID} ({size} chars)"));
        return Ok(0);
    }
    let Some(user) = admin(db)? else {
        log("no admin user found yet -- run mios-owui-bootstrap-admin first");
        return Ok(0);
    };
    let (owner, name) = (sql_text(&user), sql_text(NAME));
    db.write(&format!("INSERT INTO tool (id, user_id, name, content, specs, meta, created_at, updated_at) VALUES ({id}, {owner}, {name}, {new_content}, {new_specs}, {meta}, {NOW}, {NOW})"))?;
    let short: String = user.chars().take(8).collect();
    log(&format!(
        "created {ID} ({size} chars, attributed to admin {short}...)"
    ));
    Ok(0)
}

/// Adds the tool to every model row of `targets` that lacks it, all or none.
fn attach(db: &Sqlite, targets: &[String]) -> Outcome<()> {
    let mut rows: Vec<(String, String)> = Vec::new();
    for id in targets {
        let from = format!("model WHERE id={}", sql_text(id));
        rows.extend(json_rows(db, "id, coalesce(meta,'')", &from)?);
    }
    let (mut changes, mut attached) = (String::new(), Vec::new());
    for (id, text) in rows {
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
        db.write(&format!("BEGIN IMMEDIATE;\n{changes}COMMIT;"))?;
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
pub(crate) fn derive_specs(config: &Value, source: &str) -> (Vec<Json>, Json) {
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

    fn on(path: &Path) -> Sqlite<'_> {
        Sqlite {
            path,
            wait: Duration::from_millis(100),
            limit: None,
        }
    }

    /// The first column of every row, making the database when there is none.
    fn ran(path: &Path, script: &str) -> Outcome<Vec<String>> {
        Ok(first(&on(path).create(script)?))
    }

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

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    /// The specs and the dispatch map are what the Python made of the same source and settings.
    #[test]
    fn installs_the_verbs_tool_derived_from_the_catalogue() {
        let config: Value = CONFIG.parse().unwrap();
        let (specs, dispatch) = derive_specs(&config, PYTHON);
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
            .into_iter()
            .all(unprintable));
        for broken in ["x = 'open", "f(", "'''"] {
            assert!(methods(broken).is_none(), "{broken}");
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.db");
        let sql = |script: &str| ran(&path, script);
        let ids = ["mios-ai", "it's", "absent"].map(String::from);
        let run = |source: &str| install(&on(&path), source, &ids, &config);
        sql("CREATE TABLE tool (id TEXT);\n").unwrap();
        let odd = run("").unwrap_err().to_string();
        assert_eq!(odd, r#"tool table schema unexpected (["id"])"#);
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
        sql("UPDATE model SET meta=CAST(X'7b2261223a22ff227d' AS TEXT) WHERE id='it''s';").unwrap();
        let error = run(PYTHON).unwrap_err().to_string();
        assert_eq!(error, r#"row "it's" is not UTF-8"#);
        assert_eq!(metas()[0], before[0]);
        sql("UPDATE model SET meta='not json' WHERE id='it''s';\n").unwrap();
        let empty = Value::Table(toml::Table::new());
        assert_eq!(install(&on(&path), PYTHON, &ids, &empty).unwrap(), 1);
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
        let size = with_dispatch_map(PYTHON, &dispatch).chars().count();
        assert_eq!(tool(), [format!(r#"["0123456789","MiOS Verbs",{size},4]"#)]);
        sql("UPDATE tool SET updated_at=5, meta='kept';\n").unwrap();
        let old = || sql("SELECT meta FROM tool WHERE updated_at=5;\n").unwrap();
        run(PYTHON).unwrap();
        assert_eq!(old(), ["kept"], "a current install is left alone");
        run(&PYTHON.replace("return 1", "return 2")).unwrap();
        assert!(old().is_empty());

        sql("PRAGMA journal_mode=WAL; UPDATE model SET meta='{}' WHERE id='mios-ai';").unwrap();
        let web_ui = rusqlite::Connection::open(&path).unwrap();
        web_ui
            .execute_batch("BEGIN IMMEDIATE; UPDATE model SET updated_at=7 WHERE id='mios-ai';")
            .unwrap();
        let error = run(PYTHON).unwrap_err().to_string();
        assert_eq!(error, "database is locked");
        web_ui.execute_batch("COMMIT;").unwrap();
        run(PYTHON).unwrap();
        assert_eq!(metas()[0], r#"{"toolIds": ["mios_verbs"]}"#);
        drop(web_ui);
        fs::write(&path, "no database at all, only text").unwrap();
        let error = run(PYTHON).unwrap_err().to_string();
        assert_eq!(error, "file is not a database");
        assert_eq!(json(META).dumps(false, true), META);
    }

    const MODEL: &str = r#"{"id": "mios-ai", "name": "M", "meta": {"tool_ids": ["a", "a"]}, "params": {}, "updated_at": 3}"#;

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
    fn sets_only_the_agent_pipe_provider_and_the_native_connection() {
        for (a, b, equal) in [
            (
                r#"{"a": [1, {"b": 2.0}], "c": null}"#,
                r#"{"c": null, "a": [1.0, {"b": 2}]}"#,
                true,
            ),
            ("[1]", "[1, 1]", false),
            ("[1, 2]", "[2, 1]", false),
            (r#"{"a": null}"#, "{}", false),
            (r#"{"a": null}"#, r#"{"b": null}"#, false),
            ("1", "1.5", false),
            ("1", "\"1\"", false),
        ] {
            let both = [same(&json(a), &json(b)), same(&json(b), &json(a))];
            assert_eq!(both, [equal; 2], "{a} {b}");
        }
        let local = Some(("http".to_owned(), "loopback".to_owned(), 80));
        for (host, expected) in [
            ("localhost", &local),
            ("localhost:", &local),
            ("localhost:99999", &None),
            ("[::1]", &local),
        ] {
            let found = provider_identity(&format!("http://{host}/v1"));
            assert_eq!(&found, expected, "{host}");
        }

        // The provider's key and all provider configurations afterwards.
        let plan = |urls: &str, keys: &str, configs: &str| {
            let config = json(&format!(
                r#"{{"ENABLE_OPENAI_API": true, "OPENAI_API_BASE_URLS": {urls}, "OPENAI_API_KEYS": {keys}, "OPENAI_API_CONFIGS": {configs}}}"#
            ));
            let (_, key, after) = plan_provider(&config, "responses", "http://localhost:8700/v1")?;
            assert_eq!(after.get("OPENAI_API_KEYS"), Some(&json(keys)));
            let configs = field(&after, "OPENAI_API_CONFIGS").dumps(false, true);
            Try::Ok(format!("{key} {configs}"))
        };
        let two = r#"["https://peer.example/v1", "http://host.containers.internal:8700/v1/"]"#;
        let twice = r#"["http://localhost:8700/v1", "http://127.0.0.1:8700/v1"]"#;
        let (a, ab) = (r#"["a"]"#, r#"["a", "b"]"#);
        let not_one = Err("canonical agent-pipe provider is missing or duplicated");
        let not_indexed = Err("invalid indexed Open WebUI provider settings");
        let invalid = Err("invalid Open WebUI provider settings");
        for (urls, keys, configs, expected) in [
            (
                two,
                ab,
                r#"{"0": {"prefix_id": "p"}, "1": {"tags": [1]}}"#,
                Ok(r#"b {"0": {"prefix_id": "p"}, "1": {"tags": [1], "api_type": "responses"}}"#),
            ),
            (
                r#"["http://[::1]:8700/v1"]"#,
                a,
                "{}",
                Ok(r#"a {"0": {"api_type": "responses"}}"#),
            ),
            (r#"["https://localhost:8700/v1"]"#, a, "{}", not_one),
            (r#"["http://u:p@localhost:8700/v1"]"#, a, "{}", not_one),
            (twice, ab, "{}", not_one),
            (two, a, "{}", not_indexed),
            (two, r#"[null, "b"]"#, "{}", invalid),
            (two, ab, r#"{"2": {}}"#, not_indexed),
            (two, ab, r#"{"1": null}"#, not_indexed),
        ] {
            let got = plan(urls, keys, configs);
            let got = got.as_deref().map_err(String::as_str);
            assert_eq!(got, expected, "{urls} {keys} {configs}");
        }

        let native = Native {
            id: "mios_native".into(),
            name: "MiOS".into(),
            description: "Tools".into(),
            url: "http://127.0.0.1:8770/mcp".into(),
            model_id: "mios-ai".into(),
        };
        let twin = r#"{"type": "mcp", "info": {"id": "mios_native"}}"#;
        let twins = format!("[{twin}, {twin}]");
        let other_type = format!("[{}]", twin.replace("mcp", "openapi"));
        let duplicate = Err("duplicate native MCP connection IDs");
        let taken = Err("native MCP ID belongs to a different connection type");
        let no_identity = Err("invalid connection/model identity");
        let incomplete = Err("canonical model settings are incomplete");
        let bad_ids = Err("invalid model tool IDs");
        // The connections, one replacement in the model's text, and the connections afterwards.
        for (rows, from, to, expected) in [
            (
                r#"[{"info": {"id": "peer"}}, {"type": "mcp", "info": {"id": "mios_native", "x": 1}, "config": {"enable": false, "access_grants": []}}]"#,
                "",
                "",
                Ok(
                    r#"[{"info": {"id": "peer"}}, {"type": "mcp", "info": {"id": "mios_native", "x": 1, "name": "MiOS", "description": "Tools"}, "config": {"enable": true, "access_grants": []}, "url": "http://127.0.0.1:8770/mcp", "path": "", "auth_type": "none", "key": "", "forward_cookies": false}]"#,
                ),
            ),
            (
                "[]",
                "",
                "",
                Ok(
                    r#"[{"url": "http://127.0.0.1:8770/mcp", "path": "", "type": "mcp", "auth_type": "none", "key": "", "forward_cookies": false, "config": {"enable": true, "access_grants": [{"principal_type": "user", "principal_id": "me", "permission": "read"}]}, "info": {"id": "mios_native", "name": "MiOS", "description": "Tools"}}]"#,
                ),
            ),
            (&*twins, "", "", duplicate),
            (&*other_type, "", "", taken),
            ("[1]", "", "", no_identity),
            ("[]", "mios-ai", "other", no_identity),
            ("[]", r#""params": {}, "#, "", incomplete),
            ("[]", r#"["a", "a"]"#, "[42]", bad_ids),
        ] {
            let model = MODEL.replace(from, to);
            let Json::List(connections) = json(rows) else {
                unreachable!()
            };
            let got = plan_native_mcp(&connections, &json(&model), "me", &native).map(|plan| {
                assert_eq!(
                    plan.model.dumps(false, true),
                    r#"{"id": "mios-ai", "name": "M", "meta": {"tool_ids": ["a", "a"], "toolIds": ["a", "server:mcp:mios_native"]}, "params": {}}"#,
                    "{rows}"
                );
                Json::List(plan.connections).dumps(false, true)
            });
            let got = got.as_deref().map_err(String::as_str);
            assert_eq!(got, expected, "{rows} {model}");
        }

        // An edit made in between is not overwritten, and what the web UI says in an error is not repeated.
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
        for error in ["tool connections changed concurrently", "HTTP 503"] {
            let refused = reconcile_native_mcp(&base, "token", "me", &native, true);
            assert_eq!(refused.unwrap_err(), error);
        }
        let servers = "GET /api/v1/configs/tool_servers";
        let model = "GET /api/v1/models/model?id=mios-ai";
        assert_eq!(worker.join().unwrap(), [servers, model, servers, servers]);
    }

    /// The program against a loopback Open WebUI and agent-pipe, then the plans it makes and the catalogue it ships.
    #[test]
    fn from_test_owui_native_mcp() {
        use serde_json::{json, Value as Data};
        use std::sync::{Arc, Mutex};
        if let Ok(args) = std::env::var("OWUI_TEST_ARGS") {
            println!("\n=");
            let args: Vec<_> = args.split_whitespace().map(String::from).collect();
            std::process::exit(super::main(&args));
        }
        const SIGNIN: &str = "/api/v1/auths/signin";
        const RESPONSES: &str = "/v1/responses";
        const PROVIDERS: &str = "/openai/config";
        const PROVIDERS_UPDATE: &str = "/openai/config/update";
        const SERVERS: &str = "/api/v1/configs/tool_servers";
        const MODEL: &str = "/api/v1/models/model?id=mios-ai";
        const MODEL_UPDATE: &str = "/api/v1/models/model/update";
        const SPECS: &str = "/api/v1/tools/id/server%3Amcp%3Amios_native/specs";
        const MCP: &str = "http://127.0.0.1:8770/mcp";
        const SETTINGS: &str = r#"
identity = { username = "fixture", email = "fixture@example.invalid", default_password = "fixture-private-password" }
security.operator_tier = { values = [], toggles = [] }
[owui]
api_type = "responses"
[owui.native_mcp]
enabled = true
id = "mios_native"
name = "MiOS Native Systems"
description = "Native tools"
url = "set"
"#;
        let unmanaged = SETTINGS.split("api_type").next().unwrap();
        let model = json!({
            "id": "mios-ai", "name": "MiOS AI", "base_model_id": "mios-agent",
            "meta": {"toolIds": ["mios_verbs", "mios_computer_use"], "knowledge": [{"id": "private-doc"}],
                "capabilities": {"vision": true}, "custom": {"retain": true}},
            "params": {"function_calling": "native", "tool_approval_mode": "auto", "system": "operator prompt"},
            "is_active": true, "access_grants": [{"principal_id": "owner", "permission": "write"}], "updated_at": 123,
        });
        let changed = |from: &Data, changes: Data| {
            let mut to = from.clone();
            for (key, value) in changes.as_object().unwrap() {
                to[key] = value.clone();
            }
            to
        };

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let own = base.replace("127.0.0.1", "host.containers.internal") + "/v1/";
        let providers = json!({
            "ENABLE_OPENAI_API": true,
            "OPENAI_API_BASE_URLS": ["https://peer.example/v1", own],
            "OPENAI_API_KEYS": ["fixture-peer-private", "fixture-native-private"],
            "OPENAI_API_CONFIGS": {
                "0": {"api_type": "chat_completions", "prefix_id": "peer", "custom": {"keep": true}},
                "1": {"enable": true, "tags": ["local"], "model_ids": ["mios-ai"], "headers": {"X-Operator": "retained"}}},
        });
        // `next` holds one-time answers to a GET: path, status, body.
        let fresh = json!({
            "seen": [], "next": [], "role": "admin", "keeps": true, "providers": providers, "model": model,
            "probe": [400, {"error": {"type": "invalid_request_error", "param": "input"}}],
            "connections": [], "specs": [{"name": "mios_tmux_session_open"}],
        });
        let state = Arc::new(Mutex::new(fresh.clone()));
        let ui = Arc::clone(&state);
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let form: Data = serde_json::from_str(&body).unwrap_or_default();
                let (seen, path) = (request.headers().iter(), request.url().to_owned());
                let token = seen
                    .filter(|header| header.field.equiv("Authorization"))
                    .map(|header| header.value.to_string())
                    .collect::<String>();
                let mut ui = ui.lock().unwrap();
                let call = format!("{} {path}", request.method());
                ui["seen"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!([call, token, form]));
                let next = ui["next"].as_array_mut().unwrap();
                let once = next
                    .iter()
                    .position(|row| form.is_null() && row[0] == *path);
                let reply = if let Some(index) = once {
                    let row = next.remove(index);
                    json!([row[1], row[2]])
                } else {
                    match path.as_str() {
                        SIGNIN => {
                            json!([200, {"role": ui["role"], "token": "private-token", "id": "operator-id"}])
                        }
                        RESPONSES => ui["probe"].clone(),
                        PROVIDERS | PROVIDERS_UPDATE => {
                            if !form.is_null() && ui["keeps"] == true {
                                ui["providers"] = form;
                            }
                            json!([200, ui["providers"]])
                        }
                        SERVERS => {
                            if let Some(rows) = form["TOOL_SERVER_CONNECTIONS"].as_array() {
                                // The server adds its optional fields.
                                let rows = rows.iter().map(|row| match row.get("headers") {
                                    None => changed(row, json!({"headers": null})),
                                    Some(_) => row.clone(),
                                });
                                ui["connections"] = rows.collect();
                            }
                            json!([200, {"TOOL_SERVER_CONNECTIONS": ui["connections"]}])
                        }
                        SPECS => json!([200, {"specs": ui["specs"]}]),
                        MODEL => json!([200, ui["model"]]),
                        MODEL_UPDATE => {
                            ui["model"] = changed(&ui["model"], form);
                            json!([200, ui["model"]])
                        }
                        _ => json!([404, {}]),
                    }
                };
                drop(ui);
                let status = reply[0].as_u64().unwrap() as u16;
                let reply = tiny_http::Response::from_string(reply[1].to_string());
                request.respond(reply.with_status_code(status)).unwrap();
            }
        });

        // The exit code and what was printed, in a directory that stands for the root the credentials are read from. No
        // program is on PATH, so none can reach a real database.
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("usr/share/mios/mios.toml");
        let getent = root.path().join("bin/getent");
        for path in [&file, &getent] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        let account = format!("fixture:x:1000:1000::{}:/bin/sh", root.path().display());
        fs::write(&getent, format!("#!/bin/sh\necho '{account}'\n")).unwrap();
        fs::set_permissions(&getent, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let program = |args: &str, settings: &str, mcp: &str| {
            fs::write(&file, settings).unwrap();
            let (_, module) = module_path!().split_once("::").unwrap();
            let layers = [
                "VENDOR_TOML_D",
                "HOST_TOML",
                "HOST_TOML_D",
                "USER_TOML",
                "USER_TOML_D",
            ]
            .map(|name| (format!("MIOS_{name}"), root.path().join("absent")));
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    &format!("{module}::from_test_owui_native_mcp"),
                    "--exact",
                    "--nocapture",
                ])
                .env_clear()
                .envs(layers)
                .current_dir(&root)
                .env("PATH", "")
                .env("OWUI_TEST_ARGS", args)
                .env("MIOS_VENDOR_TOML", &file)
                .env("MIOS_AI_ENDPOINT", format!("{base}/v1"))
                .env("MIOS_URLS_OPEN_WEBUI", &base)
                .env("MIOS_OWUI_MODEL_ID", "mios-ai")
                .env("MIOS_OWUI_NATIVE_MCP_URL", mcp)
                .output()
                .unwrap();
            let said = String::from_utf8(done.stdout).unwrap();
            let errors = String::from_utf8(done.stderr).unwrap();
            assert!(
                !format!("{said}{errors}").contains("fixture-private"),
                "{args}: {said}{errors}"
            );
            let said = said.split_once("\n=\n").unwrap().1.to_owned();
            (done.status.code().unwrap(), said)
        };
        let set = |changes: Data| *state.lock().unwrap() = changed(&fresh, changes);
        let get = |key: &str| state.lock().unwrap()[key].clone();
        let calls = || -> Vec<String> {
            let seen = get("seen");
            let seen = seen.as_array().unwrap().iter();
            seen.map(|call| call[0].as_str().unwrap().into()).collect()
        };
        let read = |paths: &[&str]| -> Vec<String> {
            let signin = [format!("POST {SIGNIN}")].into_iter();
            signin
                .chain(paths.iter().map(|path| {
                    if path.contains(' ') {
                        path.to_string()
                    } else {
                        format!("GET {path}")
                    }
                }))
                .collect()
        };
        let posts = |path: &str| format!("POST {path}");
        let (probe, update) = (posts(RESPONSES), posts(PROVIDERS_UPDATE));

        // Refused before anything is asked of the web UI.
        let mcp_only = "--native-mcp-only";
        for endpoint in [
            "https://127.0.0.1:8770/mcp",
            "http://example.com:8770/mcp",
            "http://u:p@127.0.0.1:8770/mcp",
            "http://127.0.0.1:8770/other",
            "http://127.0.0.1/mcp",
            "http://127.0.0.1:8770/mcp?key=secret",
        ] {
            let (code, said) = program(mcp_only, SETTINGS, endpoint);
            assert_eq!(code, 1, "{endpoint}: {said}");
            assert!(
                said.contains("must use its loopback HTTP endpoint"),
                "{endpoint}: {said}"
            );
        }
        let kind = "must be responses or chat_completions";
        for (args, from, to, why) in [
            (
                mcp_only,
                r#""mios_native""#,
                r#""bad:name""#,
                "provider-safe identifier",
            ),
            (mcp_only, "true", r#""true""#, "must be a boolean"),
            (mcp_only, r#""MiOS Native Systems""#, r#""""#, "incomplete"),
            (mcp_only, "url = \"set\"\n", "", "incomplete"),
            ("--provider-only", r#""responses""#, "true", kind),
            ("--provider-only", r#""responses""#, r#""streaming""#, kind),
            (
                "--provider-only",
                r#""responses""#,
                r#""fixture-private-credential""#,
                kind,
            ),
            ("--provider-only", r#""responses""#, "[]", kind),
            ("--provider-only", r#""responses""#, "{}", kind),
            (
                "--provider-only",
                "fixture-private-password",
                "__random__",
                "credential unavailable",
            ),
        ] {
            let (code, said) = program(args, &SETTINGS.replace(from, to), MCP);
            assert_eq!(code, 1, "{from} -> {to}: {said}");
            assert!(said.contains(why), "{from} -> {to}: {said}");
        }
        // Unmanaged: nothing to do, and nobody is signed in.
        let (provider, native) = (
            "provider API type is unmanaged",
            "native MCP connection is unmanaged",
        );
        for (label, args, more, lines) in [
            ("no provider type", "--provider-only", "", &[provider][..]),
            (
                "another setting",
                "--provider-only",
                "model_id = 'mios-ai'",
                &[provider],
            ),
            ("no connection", mcp_only, "", &[native]),
            (
                "an empty connection",
                mcp_only,
                "native_mcp = {}",
                &[native],
            ),
            (
                "a disabled connection",
                mcp_only,
                "native_mcp.enabled = false",
                &[native],
            ),
            (
                "a regular install",
                "",
                "",
                &["webui.db not present", provider, native],
            ),
        ] {
            let (code, said) = program(args, &format!("{unmanaged}{more}\n"), MCP);
            assert_eq!(
                (code, said.lines().count()),
                (0, lines.len()),
                "{label}: {said}"
            );
            assert!(
                said.lines()
                    .zip(lines)
                    .all(|(line, want)| line.contains(want)),
                "{label}: {said}"
            );
        }
        assert_eq!(
            calls(),
            [""; 0],
            "a refused or unmanaged setting never authenticates"
        );

        // Plans write nothing.
        let (code, said) = program("--provider-plan", SETTINGS, MCP);
        assert_eq!((code, calls()), (0, read(&[PROVIDERS])), "{said}");
        assert_eq!(
            get("seen")[1],
            json!([format!("GET {PROVIDERS}"), "Bearer private-token", null])
        );
        let receipt = |changed: bool, verified: bool| json!({"provider_index": 1, "api_type": "responses", "changed": changed, "verified": verified});
        assert_eq!(
            serde_json::from_str::<Data>(&said).unwrap(),
            receipt(true, false)
        );
        assert!(!said.contains("private"), "{said}");
        set(json!({}));
        let (code, said) = program("--native-mcp-plan", SETTINGS, MCP);
        assert_eq!((code, calls()), (0, read(&[SERVERS, MODEL])), "{said}");
        let plan: Data = serde_json::from_str(&said).unwrap();
        let mut attached = model.clone();
        attached["meta"]["toolIds"] =
            json!(["mios_verbs", "mios_computer_use", "server:mcp:mios_native"]);
        for key in ["access_grants", "updated_at"] {
            attached.as_object_mut().unwrap().remove(key);
        }
        let connection = &plan["connection_after"][0];
        assert_eq!(plan["tool_id"], "server:mcp:mios_native");
        assert_eq!(
            (&plan["connection_before"], &plan["model_before"]),
            (&json!([]), &model)
        );
        assert_eq!(plan["model_after"], attached);
        assert_eq!(
            connection["config"]["access_grants"],
            json!([{"principal_type": "user", "principal_id": "operator-id", "permission": "read"}])
        );

        // The first apply writes and verifies, the second only verifies.
        let peer = json!({"type": "mcp", "url": "https://existing.example/mcp", "key": "fixture-private", "headers": null,
            "info": {"id": "peer"}, "config": {"enable": true, "access_grants": []}});
        set(json!({"connections": [peer]}));
        for _ in 0..2 {
            let (code, said) = program(mcp_only, SETTINGS, MCP);
            assert_eq!(code, 0, "{said}");
            assert!(said.contains("attachment verified"), "{said}");
        }
        let written: Vec<_> = calls()
            .into_iter()
            .filter(|call| call.starts_with("POST"))
            .collect();
        assert_eq!(written, [SIGNIN, SERVERS, MODEL_UPDATE, SIGNIN].map(posts));
        assert_eq!(
            get("connections"),
            json!([peer, changed(connection, json!({"headers": null}))])
        );
        let stored = get("model");
        for key in ["params", "access_grants"] {
            assert_eq!(stored[key], model[key], "{key}");
        }
        for call in get("seen").as_array().unwrap() {
            let token = if call[0] == *posts(SIGNIN) {
                ""
            } else {
                "Bearer private-token"
            };
            assert_eq!(call[1], token, "{call}");
        }
        set(json!({}));
        for first in [true, false] {
            let (code, said) = program("--provider-only", SETTINGS, MCP);
            assert_eq!(code, 0, "{said}");
            assert_eq!(
                serde_json::from_str::<Data>(&said).unwrap(),
                receipt(first, true)
            );
        }
        let mut expected = providers.clone();
        expected["OPENAI_API_CONFIGS"]["1"]["api_type"] = json!("responses");
        let empty_input = json!({"input": [], "stream": false, "store": false});
        let probed = json!([probe, "Bearer fixture-native-private", empty_input]);
        let written: Vec<_> = get("seen")
            .as_array()
            .unwrap()
            .iter()
            .filter(|call| [&probe, &update].iter().any(|path| call[0] == ***path))
            .cloned()
            .collect();
        assert_eq!(
            written,
            [
                probed.clone(),
                json!([update, "Bearer private-token", expected]),
                probed
            ]
        );

        // Refused on what the web UI or agent-pipe answers: the calls end there.
        let mut rekeyed = providers.clone();
        rekeyed["OPENAI_API_KEYS"][0] = json!("fixture-new-key");
        let mut asking = model.clone();
        asking["params"]["tool_approval_mode"] = json!("ask");
        let no_route = "Responses route is unavailable";
        let one = "--provider-only";
        for (label, args, changes, why, asked) in [
            (
                "connection edited meanwhile",
                mcp_only,
                json!({"next": [[SERVERS, 200, {"TOOL_SERVER_CONNECTIONS": []}], [SERVERS, 200, {"TOOL_SERVER_CONNECTIONS": [{"info": {"id": "new-peer"}}]}]]}),
                "connections changed concurrently",
                read(&[SERVERS, MODEL, SERVERS]),
            ),
            (
                "model edited meanwhile",
                mcp_only,
                json!({"connections": [connection], "next": [[MODEL, 200, model], [MODEL, 200, asking]]}),
                "model settings changed concurrently",
                read(&[SERVERS, MODEL, SPECS, MODEL]),
            ),
            (
                "no tools discovered",
                mcp_only,
                json!({"connections": [connection], "specs": []}),
                "could not discover",
                read(&[SERVERS, MODEL, SPECS]),
            ),
            (
                "provider edited meanwhile",
                one,
                json!({"next": [[PROVIDERS, 200, providers], [PROVIDERS, 200, rekeyed]]}),
                "provider settings changed concurrently",
                read(&[PROVIDERS, &probe, PROVIDERS]),
            ),
            (
                "update not kept",
                one,
                json!({"keeps": false}),
                "provider settings verification failed",
                read(&[PROVIDERS, &probe, PROVIDERS, &update, PROVIDERS]),
            ),
            (
                "route 404",
                one,
                json!({"probe": [404, {}]}),
                no_route,
                read(&[PROVIDERS, &probe]),
            ),
            (
                "route 405",
                one,
                json!({"probe": [405, {}]}),
                no_route,
                read(&[PROVIDERS, &probe]),
            ),
            (
                "route answers",
                one,
                json!({"probe": [200, {"output": []}]}),
                no_route,
                read(&[PROVIDERS, &probe]),
            ),
            (
                "another parameter refused",
                one,
                json!({"probe": [400, {"error": {"type": "invalid_request_error", "param": "other"}}]}),
                no_route,
                read(&[PROVIDERS, &probe]),
            ),
            (
                "private error text",
                one,
                json!({"next": [[PROVIDERS, 500, "fixture-private-credential"]]}),
                "HTTP 500",
                read(&[PROVIDERS]),
            ),
            (
                "not an administrator",
                one,
                json!({"role": "user"}),
                "requires the existing administrator",
                read(&[]),
            ),
        ] {
            set(changes);
            let (code, said) = program(args, SETTINGS, MCP);
            assert_eq!(code, 1, "{label}: {said}");
            assert!(said.contains(why), "{label}: {said}");
            assert_eq!(calls(), asked, "{label}");
            for call in get("seen")
                .as_array()
                .unwrap()
                .iter()
                .filter(|call| call[0] == *probe)
            {
                assert_eq!(call[2], empty_input, "{label}");
            }
        }
        let login =
            json!({"email": "fixture@example.invalid", "password": "fixture-private-password"});
        assert_eq!(get("seen"), json!([[posts(SIGNIN), "", login]]));

        // The connection plan.
        let ours = |value: &Data| Json::parse(&value.to_string()).unwrap();
        let theirs =
            |value: &Json| serde_json::from_str::<Data>(&value.dumps(false, true)).unwrap();
        let [id, name, description, url, model_id] = [
            "mios_native",
            "MiOS Native Systems",
            "Native tools",
            MCP,
            "mios-ai",
        ]
        .map(String::from);
        let wanted = Native {
            id,
            name,
            description,
            url,
            model_id,
        };
        let plan = |rows: &Data, model: &Data| {
            let Json::List(rows) = ours(rows) else {
                panic!("{rows}")
            };
            let plan = plan_native_mcp(&rows, &ours(model), "owner", &wanted)?;
            Try::Ok((theirs(&Json::List(plan.connections)), theirs(&plan.model)))
        };
        let grants =
            json!([{"principal_type": "group", "principal_id": "team", "permission": "read"}]);
        let existing = json!([{"type": "mcp", "info": {"id": "mios_native", "custom": 42},
            "config": {"enable": false, "function_name_filter_list": "mios_tmux_*", "access_grants": grants},
            "headers": {"X-Existing": "retained"}}]);
        let kept = &plan(&existing, &model).unwrap().0[0];
        assert_eq!(
            kept["config"],
            json!({"enable": true, "function_name_filter_list": "mios_tmux_*", "access_grants": grants})
        );
        assert_eq!(
            (&kept["info"]["custom"], &kept["headers"]),
            (&json!(42), &existing[0]["headers"])
        );
        let mut first = plan(&json!([]), &model).unwrap();
        first.1["is_active"] = json!(false);
        assert_eq!(
            plan(&first.0, &first.1).unwrap(),
            first,
            "attached twice, and hidden stays hidden"
        );
        for changes in [
            json!({"id": "legacy"}),
            json!({"name": null}),
            json!({"meta": null}),
            json!({"params": null}),
            json!({"meta": {"toolIds": "mios_verbs"}}),
            json!({"meta": {"toolIds": [42]}}),
        ] {
            assert!(
                plan(&json!([]), &changed(&model, changes.clone())).is_err(),
                "{changes}"
            );
        }

        // The provider plan.
        let url = format!("{base}/v1").replace("127.0.0.1", "localhost");
        let plan = |config: &Data| {
            let (index, _, after) = plan_provider(&ours(config), "responses", &url)
                .map(|(index, key, after)| (index, key.to_owned(), after))?;
            Try::Ok((index, theirs(&after)))
        };
        let turned = json!({"OPENAI_API_BASE_URLS": [own, "https://peer.example/v1"],
            "OPENAI_API_KEYS": ["fixture-native-private", "fixture-peer-private"], "OPENAI_API_CONFIGS": {}});
        let turned = changed(&providers, turned);
        let expected = changed(
            &turned,
            json!({"OPENAI_API_CONFIGS": {"0": {"api_type": "responses"}}}),
        );
        assert_eq!(
            plan(&turned).unwrap(),
            (0, expected),
            "matched by address, not by place"
        );
        for urls in [
            vec!["https://peer.example/v1"],
            vec![&url, &url],
            vec!["http://localhost:9/v1"],
            vec![&url.replace("http:", "https:")],
            vec![&url.replace("localhost", "u:p@localhost")],
        ] {
            let changes = json!({"OPENAI_API_BASE_URLS": urls, "OPENAI_API_KEYS": vec!["fixture"; urls.len()], "OPENAI_API_CONFIGS": {}});
            let why = plan(&changed(&providers, changes)).unwrap_err();
            assert!(why.contains("missing or duplicated"), "{urls:?}: {why}");
        }
        for changes in [
            json!({"OPENAI_API_KEYS": []}),
            json!({"OPENAI_API_KEYS": [null, "fixture"]}),
            json!({"OPENAI_API_CONFIGS": {"2": {}}}),
            json!({"OPENAI_API_CONFIGS": {"1": null}}),
            json!({"OPENAI_API_CONFIGS": []}),
            json!({"OPENAI_API_BASE_URLS": null}),
            json!({"ENABLE_OPENAI_API": 1}),
        ] {
            assert!(
                plan(&changed(&providers, changes.clone())).is_err(),
                "{changes}"
            );
        }
        for key in providers.as_object().unwrap().keys() {
            let mut without = providers.clone();
            without.as_object_mut().unwrap().remove(key);
            assert!(plan(&without).is_err(), "without {key}");
        }

        // The shipped catalogue: each tool is offered once and runs, by a method that takes its parameters or by agent-pipe.
        let shipped = |path: &str| {
            fs::read_to_string(format!("{}/../../../{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
        };
        let config: Value = shipped("usr/share/mios/mios.toml").parse().unwrap();
        let source = shipped("usr/share/mios/owui/tools/mios_verbs.py");
        assert_eq!(
            at(&config, "owui.native_mcp.enabled"),
            Some(&Value::Boolean(true)),
            "every machine connects its tools"
        );
        let (specs, dispatch) = derive_specs(&config, &source);
        let methods = methods(&source).unwrap();
        let name = |spec| text_in(spec, "name");
        let names: Vec<_> = specs.iter().map(name).collect();
        assert_eq!(unique(names.clone()), names);
        let owned: Vec<_> = texts(&config, "owui.verbs_tool.owned_elsewhere").collect();
        let lists = texts(&config, "ai.tool_catalogue.categories")
            .map(|name| format!("ai.tool_catalogue.{name}.verbs"))
            .chain(["owui.verbs_tool.extra_verbs".into()]);
        for key in lists.flat_map(|list| texts(&config, &list).collect::<Vec<_>>()) {
            let verb = at(&config, &format!("verbs.{key}")).unwrap_or_else(|| panic!("{key}"));
            let facing = match text(verb, "model_name") {
                "" => key,
                name => name,
            };
            if owned.contains(&key) || owned.contains(&facing) {
                assert!(!names.contains(&facing), "{key} is served by another tool");
            } else {
                assert!(names.contains(&key) || names.contains(&facing), "{key}");
            }
        }
        for name in "windows_desktop_type_text windows_desktop_press_key windows_desktop_click \
             windows_desktop_screenshot open_app list_windows create_file file_edit web_search open_url run_in_shell"
            .split(' ')
        {
            assert!(names.contains(&name), "{name}");
        }
        for spec in &specs {
            let spec = theirs(spec);
            let (name, parameters) = (spec["name"].as_str().unwrap(), &spec["parameters"]);
            let given = parameters["properties"].as_object().unwrap();
            let mut required = parameters["required"].as_array().unwrap().iter();
            assert!(
                required.all(|name| given.contains_key(name.as_str().unwrap())),
                "{name}"
            );
            let entry = dispatch.get(name);
            if let Some(takes) = methods.get(name) {
                assert!(entry.is_none(), "{name}");
                assert!(
                    given
                        .keys()
                        .all(|name| takes.iter().any(|row| row.0 == *name)),
                    "{name}"
                );
            } else {
                let entry = entry.unwrap_or_else(|| panic!("{name}"));
                assert!(
                    at(&config, &format!("verbs.{}", text_in(entry, "verb"))).is_some(),
                    "{name}"
                );
                assert!(
                    !text_in(entry, "doc").is_empty(),
                    "{name}: Open WebUI puts the name in place of an empty doc"
                );
            }
        }
        let typing = theirs(dispatch.get("windows_desktop_type_text").unwrap());
        assert_eq!(
            typing,
            json!({"verb": "pc_type", "doc": text(&config, "verbs.pc_type.desc")})
        );
        // "open spotify here": the model needs a place for "here", and a name that says it is only the name.
        let open_app = theirs(specs.iter().find(|spec| name(spec) == "open_app").unwrap());
        let parameters = &open_app["parameters"];
        assert_eq!(parameters["required"], json!(["name"]));
        let described = |name: &str| {
            parameters["properties"][name]["description"]
                .as_str()
                .unwrap_or_default()
        };
        for other in ["position", "monitor", "session"] {
            assert!(parameters["properties"].get(other).is_some(), "{other}");
            assert!(described("name").contains(other), "{other}");
        }
        assert!(described("session").contains("operator's own desktop"));
        // Exactly that list and map are installed.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.db");
        ran(
            &path,
            "CREATE TABLE user (id TEXT, role TEXT, created_at INTEGER); INSERT INTO user VALUES ('a','admin',1);
             CREATE TABLE model (id TEXT, meta JSON, updated_at INTEGER);
             CREATE TABLE tool (id TEXT, user_id TEXT, name TEXT, content TEXT, specs JSON, meta JSON, created_at INTEGER, updated_at INTEGER);",
        )
        .unwrap();
        assert_eq!(
            install(&on(&path), &source, &["mios-ai".into()], &config).unwrap(),
            0
        );
        let content = with_dispatch_map(&source, &dispatch);
        assert!(content.starts_with(source.trim_end_matches('\n')));
        assert!(content.contains(&format!("_CATALOGUE_DISPATCH = {}", literal(&dispatch))));
        assert_eq!(
            ran(&path, "SELECT content FROM tool; SELECT specs FROM tool;").unwrap(),
            [content, Json::List(specs).dumps(false, true)],
            "the installed row drifted from mios.toml"
        );
    }

    #[test]
    fn from_test_mios_owui_websearch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.db");
        let sql = |script: &str| ran(&path, script);
        let meta = |tools: &str| {
            format!(
                r#"{{"custom": 42, "toolIds": [{tools}], "knowledge": [{{"id": "private-collection"}}]}}"#
            )
        };
        let old = meta(r#""custom-tool""#);
        sql(&format!(
            "CREATE TABLE user (id TEXT, role TEXT, created_at INTEGER);
INSERT INTO user VALUES ('owner','admin',1);
CREATE TABLE model (id TEXT, meta JSON, params TEXT, updated_at INTEGER);
CREATE TABLE tool (id TEXT, user_id TEXT, name TEXT, content TEXT, specs JSON, meta JSON, created_at INTEGER, updated_at INTEGER);
INSERT INTO model VALUES ('mine','{old}','p',1), ('Legacy Name','{old}','p',1), ('unrelated','{old}','p',1);
"
        ))
        .unwrap();
        let ids = targets(|name| match name {
            "MIOS_OWUI_MODEL_ID" => Ok("mine".into()),
            "MIOS_AI_AGENT_MODEL" => Ok("Legacy Name".into()),
            _ => Err(name.into()),
        });
        let ids = ids.unwrap();
        for _ in 0..2 {
            assert_eq!(
                install(&on(&path), PYTHON, &ids, &CONFIG.parse().unwrap()).unwrap(),
                0
            );
        }
        let new = meta(r#""custom-tool", "mios_verbs""#);
        assert_eq!(
            sql("SELECT meta FROM model ORDER BY rowid;\n").unwrap(),
            [new.as_str(), &new, &old]
        );
        let kept = sql("SELECT group_concat(params,'') FROM model;\nSELECT count(*) FROM tool;\n");
        assert_eq!(kept.unwrap(), ["ppp", "1"]);
    }
}
