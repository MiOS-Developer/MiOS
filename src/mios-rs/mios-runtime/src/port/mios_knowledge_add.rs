// AI-hint: Registers markdown files in the web UI's database, links them into a named Knowledge collection and binds that to a model.
// AI-related: usr/libexec/mios/mios-knowledge-add, usr/libexec/mios/mios-compact, usr/share/mios/owui/tool-hints.yaml
use crate::{
    shared::mios_agent_helpers::admin_user_id,
    support::{quiet_pipe, run, Json, Outcome},
};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-knowledge-add", |args| {
    quiet_pipe();
    main(args, "sqlite3")
})];

/// Answers as the sqlite3 command does where that is not installed: SQL on stdin, a line per row, stop at an error.
const PYTHON_SHELL: &str = r#"import sqlite3, sys
statement = ""
try:
    db = sqlite3.connect(sys.argv[1], timeout=60, isolation_level=None)
    for line in sys.stdin:
        statement += line
        if sqlite3.complete_statement(statement):
            for row in db.execute(statement):
                print("|".join("" if value is None else str(value) for value in row))
            statement = ""
except sqlite3.Error as why:
    sys.exit(f"Error: {why}")
"#;

const NAME: &str = "mios-knowledge-add";
const USAGE: &str = "\
usage: mios-knowledge-add [-h] [--collection COLLECTION]
                          [--description DESCRIPTION] [--replace] [--tag TAG]
                          [--dry-run] [--db DB] [--attach-to ATTACH_TO]
                          source";
const HELP: &str = "
mios-knowledge-add -- register a markdown file (or directory of

positional arguments:
  source                file or directory of .md files

options:
  -h, --help            show this help message and exit
  --collection COLLECTION
  --description DESCRIPTION
  --replace             replace existing same-named file content (default: add
                        new)
  --tag TAG             tag (repeatable)
  --dry-run
  --db DB
  --attach-to ATTACH_TO
                        model id to bind the collection to (empty string skips
                        binding)";
const FLAGS: [&str; 8] = [
    "--help",
    "--replace",
    "--dry-run",
    "--collection",
    "--description",
    "--tag",
    "--db",
    "--attach-to",
];

struct Options {
    source: String,
    collection: String,
    description: String,
    replace: bool,
    tags: Vec<Json>,
    dry_run: bool,
    db: String,
    attach_to: String,
}

/// The options, None for --help, or what is wrong with the command line.
fn options(args: &[String]) -> Result<Option<Options>, String> {
    let mut found = Options {
        source: String::new(),
        collection: "MiOS Session Memory".into(),
        description: "Daemon-produced session digests + operator-curated incident notes. RAG corpus \
                      the MiOS-Agent uses to remember prior turns. Refreshed on every mios-compact run."
            .into(),
        replace: false,
        tags: Vec::new(),
        dry_run: false,
        db: "/var/lib/mios/open-webui/webui.db".into(),
        attach_to: "mios-agent".into(),
    };
    let is_value = |arg: &str| {
        !arg.starts_with('-')
            || arg == "-"
            || arg.contains(' ')
            || (arg.parse::<f64>().is_ok() && !arg.contains(char::is_alphabetic))
    };
    let (mut sources, mut extra) = (Vec::new(), Vec::new());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            sources.extend(rest.by_ref().cloned());
            break;
        }
        if arg == "-h" {
            return Ok(None);
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        // An option may be shortened as long as it stays unambiguous.
        let mut near: Vec<_> = FLAGS.iter().filter(|f| f.starts_with(name)).collect();
        near.retain(|flag| name.len() > 2 && (**flag == name || !FLAGS.contains(&name)));
        let flag = match near[..] {
            [flag] => *flag,
            [] if is_value(arg) => {
                sources.push(arg.clone());
                continue;
            }
            [] => {
                extra.push(arg.clone());
                continue;
            }
            _ => {
                return Err(format!(
                    "ambiguous option: {name} could match several options"
                ))
            }
        };
        if FLAGS[..3].contains(&flag) {
            if inline.is_some() {
                return Err(format!("argument {flag}: ignored explicit argument"));
            }
            match flag {
                "--help" => return Ok(None),
                "--replace" => found.replace = true,
                _ => found.dry_run = true,
            }
            continue;
        }
        let value = inline
            .or_else(|| rest.next().filter(|next| is_value(next)).cloned())
            .ok_or_else(|| format!("argument {flag}: expected one argument"))?;
        match flag {
            "--collection" => found.collection = value,
            "--description" => found.description = value,
            "--tag" => found.tags.push(Json::Str(value)),
            "--db" => found.db = plain(Path::new(&value)).display().to_string(),
            _ => found.attach_to = value,
        }
    }
    if sources.is_empty() {
        return Err("the following arguments are required: source".into());
    }
    found.source = sources.remove(0);
    extra.extend(sources);
    if !extra.is_empty() {
        return Err(format!("unrecognized arguments: {}", extra.join(" ")));
    }
    Ok(Some(found))
}

/// Every visible .md file under `folder`; links to folders are not followed and unreadable folders are skipped.
fn markdown(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.as_encoded_bytes();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            markdown(&path, found);
        } else if name.ends_with(b".md") && !name.starts_with(b".") && path.is_file() {
            found.push(path);
        }
    }
}

/// `path` without its `.` parts; the current folder is `.`.
fn plain(path: &Path) -> PathBuf {
    let path: PathBuf = path
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    if path.as_os_str().is_empty() {
        return ".".into();
    }
    path
}

/// A text value inside a statement. The sqlite3 command drops a carriage return that ends a line.
fn quoted(text: &str) -> String {
    let text = text.replace('\'', "''");
    format!("'{}'", text.replace('\r', "'||char(13)||'"))
}

/// Python's repr of a list of texts.
fn listed(texts: &[&str]) -> String {
    let one = |text: &&str| {
        let quote = if text.contains('\'') && !text.contains('"') {
            '"'
        } else {
            '\''
        };
        let mut out = String::from(quote);
        for c in text.chars() {
            match c {
                '\\' => out += "\\\\",
                '\n' => out += "\\n",
                '\r' => out += "\\r",
                '\t' => out += "\\t",
                c if c == quote => out.extend(['\\', c]),
                c if c.is_control() => out += &format!("\\x{:02x}", c as u32),
                c => out.push(c),
            }
        }
        out.push(quote);
        out
    };
    let texts: Vec<_> = texts.iter().map(one).collect();
    format!("[{}]", texts.join(", "))
}

/// Run a script on one connection and return what it selects, a line per row. The first error ends
/// it and undoes the open transaction.
fn sql(sqlite: &str, db: &str, script: &str) -> Outcome<Vec<String>> {
    // A bare name such as `file:x` or `-x` would mean something else to the shell.
    let path = if db.starts_with('/') {
        db.to_owned()
    } else {
        format!("./{db}")
    };
    let argv = [
        sqlite,
        "-batch",
        "-bail",
        "-init",
        "/dev/null",
        "-list",
        "-noheader",
        "-cmd",
        ".timeout 60000",
        &path,
    ];
    let python = ["python3", "-I", "-X", "utf8", "-c", PYTHON_SHELL, &path];
    // A shell that stops at an error leaves the rest of the script unread; that must not end this program.
    let before = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let done = run(&argv, Some(script.as_bytes()), None)
        .or_else(|_| run(&python, Some(script.as_bytes()), None));
    unsafe { libc::signal(libc::SIGPIPE, before) };
    let done = done.map_err(|why| format!("neither {sqlite} nor python3 can be run: {why}"))?;
    if done.code != 0 {
        let why = String::from_utf8_lossy(&done.stderr);
        return Err(format!("{db}: {}", why.trim()).into());
    }
    let text = String::from_utf8(done.stdout)?;
    Ok(text.lines().map(String::from).collect())
}

fn uuid() -> io::Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/uuid")?
        .trim()
        .to_owned())
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

/// SQL for the JSON object in `column` with `item` added to its list `key`; anything but an object
/// holding a list, or nothing, under `key` is an error.
fn appended(column: &str, key: &str, item: &str) -> String {
    let object = object(column);
    format!(
        "CASE WHEN json_type({object})<>'object' THEN json('not an object: '||{column}) \
         WHEN coalesce({object}->'$.{key}', 'null') IN ('null', 'false', '0', '\"\"', '{{}}') \
         THEN json_set({object}, '$.{key}', json_array({item})) \
         WHEN json_type({object}, '$.{key}')<>'array' THEN json('not a list: '||{column}) \
         ELSE json_insert({object}, '$.{key}[#]', {item}) END"
    )
}

fn object(column: &str) -> String {
    format!("coalesce(nullif(nullif({column}, ''), 'null'), '{{}}')")
}

/// The transaction that registers and links `files`. It selects the collection's id, then 1 or 0
/// for each file newly linked or not.
fn registration(files: &[PathBuf], options: &Options, user: &str, now: u64) -> Outcome<String> {
    let user = quoted(user);
    let name = quoted(&options.collection);
    let marker = dict(vec![("managed_by", text(NAME))]).dumps(false, true);
    let mut script = format!(
        "PRAGMA temp_store=MEMORY;\nPRAGMA synchronous=NORMAL;\n\
         CREATE TEMP TABLE picked(kid, fid);\nBEGIN IMMEDIATE;\n\
         INSERT INTO knowledge (id, user_id, name, description, meta, created_at, updated_at, data) \
         SELECT '{}', {user}, {name}, {}, {}, {now}, {now}, '{{\"file_ids\": []}}' \
         WHERE NOT EXISTS (SELECT 1 FROM knowledge WHERE name={name});\n\
         INSERT INTO picked SELECT id, NULL FROM knowledge WHERE name={name} LIMIT 1;\n\
         SELECT kid FROM picked;\n",
        uuid()?,
        quoted(&options.description),
        quoted(&marker),
    );
    let add_id = appended("data", "file_ids", "(SELECT fid FROM picked)");
    let data = object("data");
    for file in files {
        let failed = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
        let content = fs::read(file).map_err(|e| failed(&e))?;
        let content = String::from_utf8_lossy(&content)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let full = fs::canonicalize(file).map_err(|e| failed(&e))?;
        let filename = file.file_name().and_then(|name| name.to_str());
        let (Some(filename), Some(full)) = (filename, full.to_str()) else {
            return Err(failed(&"the name is not UTF-8").into());
        };
        let meta = dict(vec![
            ("managed_by", text(NAME)),
            ("source_path", text(full)),
            ("tags", Json::List(options.tags.clone())),
            ("content_type", text("text/markdown")),
        ]);
        let hash = <sha2::Sha256 as sha2::Digest>::digest(&content);
        let hash = quoted(&hash.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let held = dict(vec![("content", Json::Str(content))]).dumps(false, true);
        let (filename, full) = (quoted(filename), quoted(full));
        let (meta, held) = (quoted(&meta.dumps(false, true)), quoted(&held));
        let known = if options.replace {
            format!("(SELECT id FROM file WHERE filename={filename} AND coalesce(meta, '') LIKE '%{NAME}%' LIMIT 1)")
        } else {
            "NULL".into()
        };
        script += &format!("UPDATE picked SET fid={known};\n");
        if options.replace {
            script += &format!(
                "UPDATE file SET hash={hash}, data={held}, meta={meta}, updated_at={now}, path={full} \
                 WHERE id=(SELECT fid FROM picked) AND hash IS NOT {hash};\n"
            );
        }
        let id = uuid()?;
        script += &format!(
            "INSERT INTO file (id, user_id, filename, meta, created_at, hash, data, updated_at, path) \
             SELECT '{id}', {user}, {filename}, {meta}, {now}, {hash}, {held}, {now}, {full} \
             FROM picked WHERE fid IS NULL;\n\
             UPDATE picked SET fid=coalesce(fid, '{id}');\n\
             INSERT INTO knowledge_file (id, user_id, knowledge_id, file_id, created_at, updated_at) \
             SELECT '{}', {user}, kid, fid, {now}, {now} FROM picked WHERE NOT EXISTS \
             (SELECT 1 FROM knowledge_file WHERE knowledge_id=kid AND file_id=fid);\n\
             SELECT changes();\n\
             UPDATE knowledge SET data={add_id}, updated_at={now} \
             WHERE changes()>0 AND id=(SELECT kid FROM picked) AND NOT EXISTS \
             (SELECT 1 FROM json_each({data}, '$.file_ids') WHERE value=(SELECT fid FROM picked));\n",
            uuid()?
        );
    }
    Ok(script + "COMMIT;\n")
}

/// Bind the collection to each model that exists and lacks it; returns the models changed.
fn attach(
    sqlite: &str,
    options: &Options,
    collection: &str,
    models: &[&str],
    now: u64,
) -> Outcome<Vec<String>> {
    let entry = dict(vec![
        ("id", text(collection)),
        ("name", text(&options.collection)),
        (
            "description",
            Json::Str(options.description.chars().take(200).collect()),
        ),
    ]);
    let meta = appended(
        "meta",
        "knowledge",
        &format!("json({})", quoted(&entry.dumps(false, true))),
    );
    let (object, id) = (object("meta"), quoted(collection));
    let mut script = String::from("BEGIN IMMEDIATE;\n");
    for model in models {
        script += &format!(
            "UPDATE model SET meta={meta}, updated_at={now} WHERE id={} AND NOT EXISTS \
             (SELECT 1 FROM json_each({object}, '$.knowledge') \
             WHERE iif(type='object', value->>'$.id', value)={id});\nSELECT changes();\n",
            quoted(model)
        );
    }
    let changed = sql(sqlite, &options.db, &(script + "COMMIT;\n"))?;
    let changed = models.iter().zip(changed).filter(|(_, count)| count != "0");
    Ok(changed.map(|(model, _)| model.to_string()).collect())
}

fn add(options: &Options, sqlite: &str) -> Outcome<i32> {
    let source = plain(Path::new(&options.source));
    let mut files = Vec::new();
    if source.is_file() {
        files.push(source.clone());
    } else if source.is_dir() {
        markdown(&source, &mut files);
        files = files.iter().map(|file| plain(file)).collect();
        files.sort();
    }
    if files.is_empty() {
        eprintln!("{NAME}: no .md files at {}", source.display());
        return Ok(2);
    }
    if !Path::new(&options.db).is_file() {
        eprintln!("{NAME}: db not found at {}", options.db);
        return Ok(1);
    }
    let collection = &options.collection;
    if options.dry_run {
        println!(
            "[dry-run] would register {} file(s) into collection '{collection}':",
            files.len()
        );
        for file in &files {
            println!(
                "  - {}  ({} bytes)",
                file.display(),
                fs::metadata(file)?.len()
            );
        }
        return Ok(0);
    }

    // The first line is the journal mode.
    let user = admin_user_id(|query| {
        let script = format!("PRAGMA journal_mode=WAL;\n{query};\n");
        Ok(sql(sqlite, &options.db, &script)?.into_iter().nth(1))
    })?;
    let Some(user) = user.filter(|user| !user.is_empty()) else {
        eprintln!("{NAME}: no admin user found (run mios-owui-bootstrap-admin first)");
        return Ok(1);
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let rows = sql(
        sqlite,
        &options.db,
        &registration(&files, options, &user, now)?,
    )?;
    let (id, linked) = rows.split_first().ok_or("the database did not answer")?;
    let added = linked.iter().filter(|count| *count != "0").count();
    println!(
        "[{NAME}] collection='{collection}' id={}...",
        id.chars().take(8).collect::<String>()
    );
    println!(
        "  files seen: {}, newly linked: {added}, already-present: {}",
        files.len(),
        files.len() - added
    );
    println!("  marker: meta.managed_by='{NAME}' (mios-cache-clear will preserve these)");

    if options.attach_to.is_empty() {
        return Ok(0);
    }
    let mut models = vec![options.attach_to.as_str()];
    if options.attach_to == "mios-agent" {
        models.push("mios_agent.mios-agent");
    }
    let attached = attach(sqlite, options, id, &models, now)?;
    if attached.is_empty() {
        println!(
            "  attach skipped (model(s) {} either absent or already linked)",
            listed(&models)
        );
    } else {
        println!("  attached to model(s): {}", attached.join(", "));
    }
    Ok(0)
}

fn main(args: &[String], sqlite: &str) -> i32 {
    match options(args) {
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            0
        }
        Err(why) => {
            eprintln!("{USAGE}\n{NAME}: error: {why}");
            2
        }
        Ok(Some(options)) => add(&options, sqlite).unwrap_or_else(|why| {
            eprintln!("{NAME}: {why}");
            1
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not installed anywhere, so these tests use the python3 stand-in.
    const ENGINE: &str = "/nonexistent/sqlite3";
    const TABLES: &str = "CREATE TABLE user(id, role, created_at);
        CREATE TABLE knowledge(id, user_id, name, description, meta, created_at, updated_at, data);
        CREATE TABLE file(id, user_id, filename, meta, created_at, hash, data, updated_at, path);
        CREATE TABLE knowledge_file(id, user_id, knowledge_id, file_id, created_at, updated_at);
        CREATE TABLE model(id, meta, updated_at);
        INSERT INTO user VALUES ('late', 'admin', 9), ('adm', 'admin', 1), ('u', 'user', 0);
        INSERT INTO model VALUES ('mios-agent', '{\"t\": 1.5e30, \"knowledge\": [\"other\"]}', 1), ('bad', '{x', 1);\n";

    struct Site {
        folder: tempfile::TempDir,
        db: String,
    }

    impl Site {
        fn new() -> Site {
            let folder = tempfile::tempdir().unwrap();
            let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
            let db = path("web.db");
            sql(ENGINE, &db, TABLES).unwrap();
            fs::create_dir_all(folder.path().join("in/sub")).unwrap();
            fs::write(
                folder.path().join("in/it's.md"),
                b"a\r\nb\rc '\xff\0 \xc3\xa9",
            )
            .unwrap();
            fs::write(folder.path().join("in/sub/b.md"), "B\n").unwrap();
            fs::write(folder.path().join("in/.hidden.md"), "no").unwrap();
            Site { folder, db }
        }
        fn add(&self, source: &str, more: &[&str]) -> i32 {
            let source = self.folder.path().join(source);
            let args = [&[source.to_str().unwrap(), "--db", &self.db], more].concat();
            main(
                &args.into_iter().map(String::from).collect::<Vec<_>>(),
                ENGINE,
            )
        }
        fn ask(&self, query: &str) -> Vec<String> {
            sql(ENGINE, &self.db, &format!("{query};\n")).unwrap()
        }
    }

    #[test]
    fn files_are_stored_linked_and_bound_once() {
        let site = Site::new();
        assert_eq!(site.add("in", &["--dry-run"]), 0);
        assert_eq!(site.ask("SELECT count(*) FROM file"), ["0"]);
        assert_eq!(site.add("in", &["--tag", "x", "--tag=y"]), 0);
        // The hash and the stored text are what the Python wrote for the same bytes.
        assert_eq!(
            site.ask(
                "SELECT user_id, filename, hash, data, meta->>'$.tags' FROM file ORDER BY rowid"
            ),
            [
                r#"adm|it's.md|d67838b7dc41f3ba846612a5aa331a7e955bf224935b4344ee7715e4991dfb32|{"content": "a\nb\nc '\ufffd\u0000 \u00e9"}|["x","y"]"#,
                r#"adm|b.md|c0cde77fa8fef97d476c10aad3d2d54fcc2f336140d073651c2dcccf1e379fd6|{"content": "B\n"}|["x","y"]"#
            ]
        );
        assert_eq!(site.add("in", &["--replace"]), 0);
        assert_eq!(site.ask("SELECT count(*) FROM file"), ["2"]);
        assert_eq!(
            site.ask("SELECT json_array_length(data, '$.file_ids') FROM knowledge"),
            ["2"]
        );
        assert_eq!(
            site.ask("SELECT meta->>'$.t', json_array_length(meta, '$.knowledge'), \
                      meta->>'$.knowledge[1].id'=(SELECT id FROM knowledge) FROM model WHERE id='mios-agent'"),
            ["1.5e+30|2|1"]
        );
        let old = site.ask("SELECT id FROM file WHERE filename='b.md'");
        fs::write(site.folder.path().join("in/sub/b.md"), "new").unwrap();
        assert_eq!(site.add("in/sub/b.md", &["--repl"]), 0);
        assert_eq!(
            site.ask("SELECT id FROM file WHERE data->>'$.content'='new'"),
            old
        );
        assert_eq!(site.add("in/sub/b.md", &["--attach-to", ""]), 0);
        assert_eq!(site.ask("SELECT count(*) FROM file"), ["3"]);
    }

    #[test]
    fn texts_survive_the_script_and_the_report() {
        let site = Site::new();
        let name = "a\r\n;\n.quit\n'é'";
        assert_eq!(site.add("in", &["--collection", name]), 0);
        assert_eq!(
            site.ask("SELECT hex(name) FROM knowledge"),
            [name.bytes().map(|b| format!("{b:02X}")).collect::<String>()]
        );
        assert_eq!(
            listed(&["a", "it's", "'\"\\\n"]),
            r#"['a', "it's", '\'"\\\n']"#
        );
    }

    #[test]
    fn a_failure_is_reported_and_leaves_no_half_registration() {
        let site = Site::new();
        assert_eq!(site.add("nothing", &[]), 2);
        assert_eq!(site.add("in", &["--d"]), 2);
        assert_eq!(site.add("in", &["--tag", "-x"]), 2);
        assert_eq!(site.add("in", &["--db", "/nonexistent"]), 1);
        assert_eq!(site.add("in", &["--attach-to", "bad"]), 1);
        assert_eq!(site.ask("SELECT count(*) FROM file"), ["2"]);
        for wrong in ["[]", "{\"knowledge\": {\"a\": 1}}"] {
            site.ask(&format!("UPDATE model SET meta='{wrong}' WHERE id='bad'"));
            assert_eq!(site.add("in", &["--attach-to", "bad"]), 1);
            assert_eq!(site.ask("SELECT meta FROM model WHERE id='bad'"), [wrong]);
        }
        site.ask("DELETE FROM file WHERE rowid>2");
        site.ask("DELETE FROM knowledge_file");
        site.ask("CREATE UNIQUE INDEX one ON knowledge_file(user_id)");
        assert_eq!(site.add("in", &["--collection", "N'2"]), 1);
        assert_eq!(site.ask("SELECT count(*) FROM file"), ["2"]);
        assert_eq!(site.ask("SELECT count(*) FROM knowledge"), ["1"]);
        site.ask("DELETE FROM user");
        assert_eq!(site.add("in", &[]), 1);
    }
}
