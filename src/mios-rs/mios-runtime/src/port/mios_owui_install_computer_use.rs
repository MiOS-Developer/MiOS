// AI-hint: Registers the computer-use tool in the web UI's database and attaches it to the MiOS model rows; a current install is left alone.
// AI-related: usr/share/mios/openwebui/tools/mios_computer_use.py, usr/libexec/mios/mios-hermes-firstboot, usr/libexec/mios/mios-db
use super::mios_owui_install_tools::{admin, json_rows, sql_text as text};
use crate::{
    shared::sqlite::{first, Sqlite},
    support::{Json, Outcome},
};
use mios_resolver::runtime;
use std::{collections::HashMap, fs, io::Write as _, path::Path, time::Duration};

pub const TOOLS: &[crate::Tool] = &[("mios-owui-install-computer-use", main)];

const DB: &str = "/var/lib/mios/open-webui/webui.db";
const SOURCE: &str = "/usr/share/mios/openwebui/tools/mios_computer_use.py";
const ID: &str = "mios_computer_use";
const NAME: &str = "MiOS Computer Use";
const META: &str = r#"{"description": "MiOS computer-use (desktop control + vision grounding + doc-gen) as native tool_calls.", "manifest": {"title": "MiOS Computer Use", "author": "MiOS", "version": "0.1.0"}}"#;
const NOW: &str = "CAST(strftime('%s','now') AS INTEGER)";

/// One entry per method of the Tools class in SOURCE. The web UI fails a whole chat on an entry
/// without `parameters`.
const SPECS: &str = r#"[
{"name": "cu_screenshot",
 "description": "Capture the desktop to a PNG (one-shot, read-only). Env-adaptive: local Wayland, WSLg, or a federated remote executor. Feed the PNG to cu_ground to locate a UI element before clicking.",
 "parameters": {"type": "object", "properties": {
   "path": {"type": "string", "description": "Output PNG path (e.g. /tmp/screen.png)."}},
  "required": ["path"]}},
{"name": "cu_ground",
 "description": "Locate a UI element by natural-language description -> {x,y,confidence}. Read-only. AT-SPI accessibility tree first, local vision model (qwen3-vl / UI-TARS) fallback. Pass x/y to cu_click.",
 "parameters": {"type": "object", "properties": {
   "query": {"type": "string", "description": "Description of the target (e.g. \"the OK button\")."}},
  "required": ["query"]}},
{"name": "cu_atspi_query",
 "description": "Semantic accessibility-tree lookup (role/name) -> screen coords, NO pixels/vision. Read-only. Faster + more reliable than cu_ground for standard widgets.",
 "parameters": {"type": "object", "properties": {
   "query": {"type": "string", "description": "Element role or name substring (e.g. \"Cancel\")."}},
  "required": ["query"]}},
{"name": "cu_window_list",
 "description": "List top-level windows on the desktop (read-only). Use to disambiguate / verify a window is presented before acting.",
 "parameters": {"type": "object", "properties": {}, "required": []}},
{"name": "cu_click",
 "description": "Click at pixel (x,y) on the desktop. WRITE action -- gated by the tool's WRITE_ACTIONS_ENABLED valve. Usually preceded by cu_ground / cu_atspi_query.",
 "parameters": {"type": "object", "properties": {
   "x": {"type": "integer", "description": "X pixel offset from top-left."},
   "y": {"type": "integer", "description": "Y pixel offset from top-left."},
   "button": {"type": "string", "enum": ["left", "right", "middle"], "default": "left", "description": "Mouse button."}},
  "required": ["x", "y"]}},
{"name": "cu_type",
 "description": "Type literal text into the focused surface. WRITE action -- gated. For editing FILES prefer the text-editor verbs; this is for live UI.",
 "parameters": {"type": "object", "properties": {
   "text": {"type": "string", "description": "The literal text to type."}},
  "required": ["text"]}},
{"name": "cu_key",
 "description": "Press a single key (Enter, Tab, Escape, F5, ...). WRITE action -- gated.",
 "parameters": {"type": "object", "properties": {
   "key": {"type": "string", "description": "Key name (Enter | Tab | Escape | F1..F12 | a char)."}},
  "required": ["key"]}},
{"name": "cu_key_combo",
 "description": "Press a modifier combo (Ctrl+S, Alt+Tab, Ctrl+Shift+T). WRITE action -- gated.",
 "parameters": {"type": "object", "properties": {
   "combo": {"type": "string", "description": "Combo string with + or - separators (e.g. \"Ctrl+S\")."}},
  "required": ["combo"]}},
{"name": "docgen_build",
 "description": "Author a NEW document from text you write, emitting a real office artifact (.docx/.pptx/.xlsx/.pdf/.html). Output format inferred from out_path extension. Write markdown (or CSV for .xlsx with from_fmt=csv); MiOS renders the binary via Pandoc / LibreOffice -- fully local, no cloud. For .pptx separate slides with a line of `---`.",
 "parameters": {"type": "object", "properties": {
   "out_path": {"type": "string", "description": "Destination path with target extension (e.g. /tmp/report.docx)."},
   "content": {"type": "string", "description": "Source content (markdown, or CSV rows for xlsx)."},
   "from_fmt": {"type": "string", "enum": ["markdown", "plain", "html", "csv"], "default": "markdown", "description": "Source format of content."}},
  "required": ["out_path", "content"]}},
{"name": "docgen_convert",
 "description": "Convert an EXISTING file to another format (.docx->.pdf, .md->.docx, .csv->.xlsx, .pptx->.pdf). Fully local via Pandoc / LibreOffice headless. Target format inferred from out_path extension.",
 "parameters": {"type": "object", "properties": {
   "in_path": {"type": "string", "description": "Source file path (must exist on the host)."},
   "out_path": {"type": "string", "description": "Destination path; its extension picks the format."}},
  "required": ["in_path", "out_path"]}}
]"#;

fn main(_: &[String]) -> i32 {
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
    let done = fs::read_to_string(SOURCE)
        .map_err(Into::into)
        .and_then(|content| install(&db, &content, targets));
    match done {
        Ok(lines) => {
            lines.iter().for_each(|line| log(line));
            0
        }
        Err(error) => {
            log(&format!("{error} -- aborting"));
            1
        }
    }
}

/// A closed stdout does not stop the installation.
fn log(line: &str) {
    let _ = writeln!(
        std::io::stdout(),
        "  [mios-owui-install-computer-use] {line}"
    );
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

/// Make every change in one transaction and return what to report.
fn install(
    db: &Sqlite,
    content: &str,
    targets: impl FnOnce() -> Outcome<Vec<String>>,
) -> Outcome<Vec<String>> {
    let columns = first(&db.write("SELECT name FROM pragma_table_info('tool')")?);
    if !["content", "specs"]
        .iter()
        .all(|need| columns.iter().any(|column| column == need))
    {
        return Err(format!("tool table schema unexpected ({columns:?})").into());
    }
    let (mut changes, mut report) = (String::new(), Vec::new());
    let targets = targets()?;
    let wanted: Vec<_> = targets.iter().map(|id| text(id)).collect();
    let rows: Vec<(String, String, u8)> = json_rows(
        db,
        "id, coalesce(meta,''), coalesce(json_valid(meta),0)",
        &format!("model WHERE id IN ({})", wanted.join(",")),
    )?;
    let models: HashMap<_, _> = rows
        .into_iter()
        .map(|(id, meta, valid)| (id, (meta, valid == 1)))
        .collect();
    for id in &targets {
        let Some((meta, valid)) = models.get(id) else {
            continue;
        };
        if let Some(meta) =
            attached(meta, *valid).map_err(|error| format!("model row '{id}': {error}"))?
        {
            changes += &format!(
                "UPDATE model SET meta={}, updated_at={NOW} WHERE id={};\n",
                text(&meta),
                text(id)
            );
            report.push(format!("attached {ID} to model row '{id}'"));
        }
    }

    let (specs, size) = (
        Json::parse(SPECS)?.dumps(false, true),
        content.chars().count(),
    );
    let (id, source, specs_sql, meta) = (text(ID), text(content), text(&specs), text(META));
    let installed: Vec<(String, String, String)> = json_rows(
        db,
        "id, coalesce(content,''), coalesce(specs,'')",
        &format!("tool WHERE id={id}"),
    )?;
    if let Some((_, old_content, old_specs)) = installed.first() {
        if *old_content == content && *old_specs == specs {
            report.push(format!("{ID} already current ({size} chars) -- no change"));
        } else {
            changes += &format!("UPDATE tool SET content={source}, specs={specs_sql}, meta={meta}, updated_at={NOW} WHERE id={id};\n");
            report.push(format!("updated {ID} ({size} chars)"));
        }
    } else if let Some(user) = admin(db)? {
        changes += &format!(
            "INSERT INTO tool (id, user_id, name, content, specs, meta, created_at, updated_at) VALUES ({id}, {}, {}, {source}, {specs_sql}, {meta}, {NOW}, {NOW});\n",
            text(&user),
            text(NAME)
        );
        let short: String = user.chars().take(8).collect();
        report.push(format!(
            "created {ID} ({size} chars, attributed to admin {short}...)"
        ));
    } else {
        report.push("no admin user found yet -- run mios-owui-bootstrap-admin first".into());
    }
    if !changes.is_empty() {
        db.write(&format!("BEGIN IMMEDIATE;\n{changes}COMMIT;"))?;
    }
    Ok(report)
}

/// `meta` with the tool added, or None when it is there already. Text that is not JSON starts over;
/// JSON of another shape is refused, and so is JSON (`valid` to SQLite) that this parser cannot hold,
/// such as half an emoji: starting over would erase the model's settings.
fn attached(meta: &str, valid: bool) -> Outcome<Option<String>> {
    let mut meta = match Json::parse(meta) {
        // Written back, so a value `Json` would change is refused.
        Ok(Json::Dict(_)) => match Json::parse_exact(meta)? {
            Json::Dict(rows) => rows,
            _ => Vec::new(),
        },
        Ok(_) => return Err("meta is not an object".into()),
        Err(error) if valid => return Err(format!("meta is unreadable: {error}").into()),
        Err(_) => Vec::new(),
    };
    let mut ids = Vec::new();
    for key in ["toolIds", "tool_ids"] {
        match meta.iter().find(|row| row.0 == key).map(|row| &row.1) {
            None | Some(Json::Null) => {}
            Some(Json::List(rows)) if rows.is_empty() => {}
            Some(Json::List(rows)) => {
                ids = rows.clone();
                break;
            }
            Some(_) => return Err(format!("{key} is not a list").into()),
        }
    }
    let tool = Json::Str(ID.into());
    if ids.contains(&tool) {
        return Ok(None);
    }
    ids.push(tool);
    let ids = Json::List(unique(ids));
    match meta.iter_mut().find(|row| row.0 == "toolIds") {
        Some(row) => row.1 = ids,
        None => meta.push(("toolIds".into(), ids)),
    }
    Ok(Some(Json::Dict(meta).dumps(false, true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLES: &str = "CREATE TABLE user (id TEXT, role TEXT, created_at INTEGER);
CREATE TABLE model (id TEXT, meta JSON, updated_at INTEGER);
CREATE TABLE tool (id TEXT, user_id TEXT, name TEXT, content TEXT, specs JSON, meta JSON, created_at INTEGER, updated_at INTEGER);
";

    fn at(path: &Path) -> Sqlite<'_> {
        Sqlite {
            path,
            wait: Duration::from_millis(100),
            limit: None,
        }
    }

    fn with_database(tables: &str, check: impl FnOnce(&Sqlite)) {
        let file = tempfile::NamedTempFile::new().unwrap();
        at(file.path()).write(tables).unwrap();
        check(&at(file.path()));
    }

    fn ids() -> Outcome<Vec<String>> {
        Ok(vec!["mios-ai".into(), "it's".into(), "absent".into()])
    }

    #[test]
    fn it_installs_once_then_updates() {
        with_database(TABLES, |db| {
            db.write("INSERT INTO model VALUES ('mios-ai','{\"b\": \"é\", \"tool_ids\": [\"x\", \"x\"]}',1), ('it''s','not json',1), ('other','{}',1);\n").unwrap();
            assert_eq!(
                install(db, "v1 é'\n.quit\n", ids).unwrap(),
                [
                    "attached mios_computer_use to model row 'mios-ai'",
                    "attached mios_computer_use to model row 'it's'",
                    "no admin user found yet -- run mios-owui-bootstrap-admin first"
                ]
            );
            assert_eq!(
                first(
                    &db.write("SELECT meta FROM model ORDER BY rowid;\n")
                        .unwrap()
                ),
                [
                    r#"{"b": "\u00e9", "tool_ids": ["x", "x"], "toolIds": ["x", "mios_computer_use"]}"#,
                    r#"{"toolIds": ["mios_computer_use"]}"#,
                    "{}"
                ]
            );
            db.write("INSERT INTO user VALUES ('younger-1','admin',9), ('0123456789','admin',2), ('u','user',1);\n").unwrap();
            assert_eq!(
                install(db, "v1 é'\n.quit\n", ids).unwrap(),
                ["created mios_computer_use (12 chars, attributed to admin 01234567...)"]
            );
            assert_eq!(
                install(db, "v1 é'\n.quit\n", ids).unwrap(),
                ["mios_computer_use already current (12 chars) -- no change"]
            );
            assert_eq!(
                install(db, "v2", ids).unwrap(),
                ["updated mios_computer_use (2 chars)"]
            );
            assert_eq!(
                first(&db.write("SELECT json_array(user_id,name,content,json_array_length(specs),updated_at>1) FROM tool;\n").unwrap()),
                [r#"["0123456789","MiOS Computer Use","v2",10,1]"#]
            );
        });
    }

    #[test]
    fn a_refusal_changes_nothing() {
        with_database("CREATE TABLE tool (id TEXT);\n", |db| {
            let error = install(db, "v1", ids).unwrap_err().to_string();
            assert_eq!(error, r#"tool table schema unexpected (["id"])"#);
        });
        with_database(TABLES, |db| {
            db.write("INSERT INTO model VALUES ('mios-ai','{}',1), ('it''s','[1]',1);\n")
                .unwrap();
            assert!(install(db, "v1", ids).is_err());
            assert_eq!(
                first(&db.write("SELECT meta FROM model;\n").unwrap()),
                ["{}", "[1]"]
            );
            let half = r#"{"a": "\ud83d"}"#;
            db.write(&format!("UPDATE model SET meta='{half}';\n"))
                .unwrap();
            assert!(install(db, "v1", ids).is_err());
            assert_eq!(
                first(&db.write("SELECT meta FROM model;\n").unwrap()),
                [half, half]
            );
        });
        with_database(TABLES, |db| {
            db.write("INSERT INTO model VALUES ('mios-ai',CAST(X'7b2261223a22ff227d' AS TEXT),1);")
                .unwrap();
            let error = install(db, "v1", ids).unwrap_err().to_string();
            assert_eq!(error, r#"row "mios-ai" is not UTF-8"#);
            let kept = db.write("SELECT hex(meta) FROM model;").unwrap();
            assert_eq!(first(&kept), ["7B2261223A22FF227D"]);
            db.write("DELETE FROM model; INSERT INTO tool(id, content) VALUES ('mios_computer_use',CAST(X'41ff' AS TEXT));")
                .unwrap();
            let error = install(db, "v1", ids).unwrap_err().to_string();
            assert_eq!(error, r#"row "mios_computer_use" is not UTF-8"#);
            let kept = db.write("SELECT hex(content) FROM tool;").unwrap();
            assert_eq!(first(&kept), ["41FF"]);
        });
    }

    #[test]
    fn a_real_replacement_character_a_nul_and_an_odd_admin_id_are_no_obstacle() {
        with_database(&TABLES.replace("user (id TEXT", "user (id"), |db| {
            db.write("INSERT INTO user VALUES (5e20,'admin',1); INSERT INTO model VALUES ('mios-ai','{\"a\": \"\u{fffd}\\\\\u{fffd}\"}',1), ('it''s','{\"a\": \"\u{fffd}\", \"toolIds\": [\"mios_computer_use\"]}',1);")
                .unwrap();
            let source = "x = \"a\0b\u{fffd}\"";
            assert_eq!(
                install(db, source, ids).unwrap(),
                [
                    "attached mios_computer_use to model row 'mios-ai'",
                    "created mios_computer_use (10 chars, attributed to admin 5.0e+20...)"
                ]
            );
            assert_eq!(
                first(&db.write("SELECT meta FROM model; SELECT user_id FROM tool; SELECT hex(content) FROM tool;").unwrap()),
                [
                    r#"{"a": "\ufffd\\\ufffd", "toolIds": ["mios_computer_use"]}"#,
                    "{\"a\": \"\u{fffd}\", \"toolIds\": [\"mios_computer_use\"]}",
                    "5.0e+20",
                    "78203D2022610062EFBFBD22"
                ]
            );
            assert_eq!(
                install(db, source, ids).unwrap(),
                ["mios_computer_use already current (10 chars) -- no change"]
            );
        });
    }

    #[test]
    fn a_busy_or_damaged_database_stops_it() {
        with_database(TABLES, |db| {
            db.write("PRAGMA journal_mode=WAL; INSERT INTO user VALUES ('a','admin',1);")
                .unwrap();
            let web_ui = rusqlite::Connection::open(db.path).unwrap();
            web_ui
                .execute_batch("BEGIN IMMEDIATE; INSERT INTO model VALUES ('mios-ai','{}',1);")
                .unwrap();
            let error = install(db, "v1", ids).unwrap_err().to_string();
            assert_eq!(error, "database is locked");
            web_ui.execute_batch("COMMIT;").unwrap();
            assert_eq!(install(db, "v1", ids).unwrap().len(), 2);
            drop(web_ui);
            fs::write(db.path, "no database at all, only text").unwrap();
            let error = install(db, "v1", ids).unwrap_err().to_string();
            assert_eq!(error, "file is not a database");
        });
    }

    /// The checksum of what the Python stored: another text would rewrite every current install.
    #[test]
    fn specs_keep_their_stored_text() {
        use sha2::Digest;
        let specs = Json::parse(SPECS).unwrap().dumps(false, true);
        let digest = format!("{:x}", sha2::Sha256::digest(specs));
        assert_eq!(
            digest,
            "296338bc12444dfe3157a0a74ce1dca40d8c990570f85ebb5d59426658c39d1e"
        );
        assert_eq!(Json::parse(META).unwrap().dumps(false, true), META);
    }
}
