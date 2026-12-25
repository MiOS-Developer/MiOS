// AI-hint: Tests of the programs that fill, read, migrate, repair and back up PostgreSQL, against a stand-in server on loopback.
// AI-related: src/mios-rs/mios-tests/src/database_and_storage.rs, usr/libexec/mios/seed-db-config.py, usr/libexec/mios/materialize-config-toml.py, usr/libexec/mios/db/mios-db-migrate.py, installation/mios-install.sh
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

type Outcome<T> = Result<T, Box<dyn Error>>;
/// A cell on the wire: bytes, or NULL.
type Cell = Option<Vec<u8>>;

/// Loopback, but none of the names by which a MiOS machine reaches its own database.
const HOST: &str = "127.0.0.2";
const SECRET: &str = "MIOS-SENTINEL-CRED-9f3c7a1e";
const SHIPPED: &str = "usr/share/mios/mios.toml";

// ---- the stand-in server ----

#[derive(Default)]
struct Seen {
    logins: Vec<String>,
    sql: Vec<String>,
    /// The table and the {column: value} of every committed write.
    rows: Vec<(String, Value)>,
}

/// As much of a PostgreSQL server as the programs need: it answers their reads from `tables`, refuses the
/// table `unreadable` and every statement of an aborted transaction, and keeps what is committed.
struct Postgres {
    port: u16,
    seen: Arc<Mutex<Seen>>,
}

fn postgres(tables: &Value, unreadable: &'static str) -> Postgres {
    let listener = TcpListener::bind((HOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (tables, kept) = (tables.clone(), seen.clone());
    thread::spawn(move || {
        for stream in listener.incoming() {
            session(stream.unwrap(), &tables, unreadable, &kept);
        }
    });
    Postgres { port, seen }
}

/// A port that nothing listens on.
fn closed() -> u16 {
    let free = TcpListener::bind((HOST, 0)).unwrap();
    free.local_addr().unwrap().port()
}

impl Postgres {
    fn rows(&self, table: &str) -> Vec<Value> {
        let seen = self.seen.lock().unwrap();
        let rows = seen.rows.iter().filter(|row| row.0 == table);
        rows.map(|row| row.1.clone()).collect()
    }
    fn count(&self, start: &str) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.sql.iter().filter(|sql| sql.starts_with(start)).count()
    }
}

fn frame(out: &mut Vec<u8>, kind: u8, body: &[u8]) {
    out.push(kind);
    out.extend((body.len() as i32 + 4).to_be_bytes());
    out.extend(body);
}

fn refuse(out: &mut Vec<u8>, aborted: bool) {
    let aborted_text: &[u8] = b"SERROR\0VERROR\0C25P02\0Mtransaction is aborted\0\0";
    let denied: &[u8] = b"SERROR\0VERROR\0C42501\0Mpermission denied\0\0";
    frame(out, b'E', if aborted { aborted_text } else { denied });
}

fn ready(out: &mut Vec<u8>, failed: bool) {
    frame(out, b'Z', if failed { b"E" } else { b"I" });
}

/// The table of a statement, and the name of each of its parameters in their order.
fn parameters(sql: &str) -> (String, Vec<String>) {
    if let Some((_, from)) = sql
        .split_once("FROM ")
        .filter(|_| sql.starts_with("SELECT"))
    {
        let layer = sql.contains("$1").then(|| "bigint".to_owned());
        let table = from.split_whitespace().next().unwrap();
        return (table.into(), layer.into_iter().collect());
    }
    let insert = r"^INSERT INTO (\w+) \(([^)]*)\) (?:VALUES \(([^)]*)\)|SELECT (.*?) FROM verb WHERE name = \$2)";
    let Some(found) = regex::Regex::new(insert).unwrap().captures(sql) else {
        return (sql.split(' ').next().unwrap().into(), Vec::new());
    };
    // Only a name that is a verb is written: there the second value is the verb's own name.
    let values = match found.get(3) {
        Some(values) => values.as_str().to_owned(),
        None => found[4].replace("name", "$2"),
    };
    let mut named: Vec<(usize, String)> = found[2]
        .split(',')
        .zip(values.split(','))
        .filter_map(|(name, value)| {
            let number = value.trim().strip_prefix('$')?.parse().unwrap();
            Some((number, name.trim().to_owned()))
        })
        .collect();
    named.sort();
    (
        found[1].into(),
        named.into_iter().map(|row| row.1).collect(),
    )
}

fn type_of(column: &str) -> i32 {
    match column {
        "value" | "params" | "examples" | "aliases" | "pkgs" | "deps" | "rules" | "features" => {
            3802
        }
        "ordinal" | "layer" | "parallel_limit" | "max_result_chars" => 23,
        "hidden" | "enable" => 16,
        "bigint" => 20,
        _ => 25,
    }
}

/// The result columns and the rows of a read, each cell in PostgreSQL's binary form.
fn answer(tables: &Value, table: &str, layer: &Value) -> (Vec<i32>, Vec<Vec<Cell>>) {
    let text = |value: &Value| value.as_str().map(|text| text.as_bytes().to_vec());
    let json = |value: &Value| Some(value.to_string().into_bytes());
    let of_layer = |row: &&Value| layer.is_null() || row["layer"] == *layer;
    let mut rows: Vec<&Value> = tables[table].as_array().into_iter().flatten().collect();
    rows.sort_by_key(|row| row["layer"].as_i64());
    let rows = rows.into_iter().filter(of_layer);
    match table {
        "config_kv" => {
            let cells = |row: &Value| vec![text(&row["scope"]), text(&row["key"]), json(&row["v"])];
            (vec![25; 3], rows.map(cells).collect())
        }
        "package_set" => {
            let cells = |row: &Value| {
                let pkgs = [b"\x01", row["pkgs"].to_string().as_bytes()].concat();
                vec![
                    text(&row["name"]),
                    Some(pkgs),
                    Some(vec![1]),
                    Some(Vec::new()),
                ]
            };
            (vec![25, 3802, 16, 25], rows.map(cells).collect())
        }
        "domain_verb" => {
            let cells = |row: &Value| ["domain", "desc", "verb"].map(|key| text(&row[key])).into();
            (vec![25; 3], rows.map(cells).collect())
        }
        "verb" => {
            let cells = |row: &Value| vec![text(&row["name"]), json(&row["columns"])];
            (vec![25; 2], rows.map(cells).collect())
        }
        other => panic!("nothing reads {other}"),
    }
}

/// The parameters of a Bind message, by name.
fn bound(names: &[String], mut body: &[u8]) -> Value {
    let mut take = |size: usize| {
        let (head, rest) = body.split_at(size);
        body = rest;
        head
    };
    let formats = u16::from_be_bytes(take(2).try_into().unwrap());
    take(2 * usize::from(formats) + 2);
    let mut row = json!({});
    for name in names {
        let size = i32::from_be_bytes(take(4).try_into().unwrap());
        row[name] = match (usize::try_from(size).map(&mut take), type_of(name)) {
            (Err(_), _) => Value::Null,
            (Ok(raw), 3802) => serde_json::from_slice(&raw[1..]).unwrap(),
            (Ok(raw), 25) => String::from_utf8(raw.into()).unwrap().into(),
            (Ok(raw), 16) => (raw == [1]).into(),
            (Ok(raw), 23) => i32::from_be_bytes(raw.try_into().unwrap()).into(),
            (Ok(raw), _) => i64::from_be_bytes(raw.try_into().unwrap()).into(),
        };
    }
    row
}

fn session(mut stream: TcpStream, tables: &Value, unreadable: &str, seen: &Mutex<Seen>) {
    let mut from = BufReader::new(stream.try_clone().unwrap());
    let mut read = |size: usize| {
        let mut bytes = vec![0; size];
        from.read_exact(&mut bytes).ok().map(|()| bytes)
    };
    let size =
        |bytes: Vec<u8>| u32::from_be_bytes(bytes[bytes.len() - 4..].try_into().unwrap()) as usize;
    let Some(hello) = read(4).and_then(|head| read(size(head) - 4)) else {
        return;
    };
    let hello = String::from_utf8_lossy(&hello[4..]).replace('\0', " ");
    seen.lock().unwrap().logins.push(hello);
    let mut out = Vec::new();
    frame(&mut out, b'R', &[0; 4]);
    ready(&mut out, false);
    let (mut failed, mut skip) = (false, false);
    let mut statements = HashMap::new();
    let (mut table, mut values, mut pending) = (String::new(), Value::Null, Vec::new());
    loop {
        // The programs wait for an answer only after a message that ends in "ready".
        if out.ends_with(b"Z\0\0\0\x05I") || out.ends_with(b"Z\0\0\0\x05E") {
            stream.write_all(&out).unwrap();
            out.clear();
        }
        let Some(head) = read(5).filter(|head| head[0] != b'X') else {
            return;
        };
        let kind = head[0];
        let body = read(size(head) - 4).unwrap();
        let mut words = body.split(|byte| *byte == 0);
        let mut word = || String::from_utf8_lossy(words.next().unwrap()).into_owned();
        match kind {
            b'S' => {
                skip = false;
                ready(&mut out, failed);
            }
            b'Q' => {
                let sql = word();
                failed &= !sql.starts_with("ROLLBACK");
                if failed {
                    refuse(&mut out, true);
                } else {
                    let tag = sql.split(' ').next().unwrap().to_owned() + "\0";
                    frame(&mut out, b'C', tag.as_bytes());
                }
                let mut seen = seen.lock().unwrap();
                if sql == "COMMIT" && !failed {
                    seen.rows.append(&mut pending);
                }
                seen.sql.push(sql);
                ready(&mut out, failed);
            }
            _ if skip => {}
            b'P' => {
                let (name, sql) = (word(), word());
                let found = parameters(&sql);
                let refused = found.0 == unreadable;
                seen.lock().unwrap().sql.push(sql.clone());
                if failed || refused {
                    refuse(&mut out, failed);
                } else {
                    let reads = sql.starts_with("SELECT");
                    statements.insert(name, (found.0, found.1, reads));
                    frame(&mut out, b'1', b"");
                }
                (failed, skip) = (failed || refused, failed || refused);
            }
            b'D' => {
                let (table, names, reads) = &statements[&word()[1..]];
                let mut types = (names.len() as u16).to_be_bytes().to_vec();
                types.extend(names.iter().flat_map(|name| type_of(name).to_be_bytes()));
                frame(&mut out, b't', &types);
                if *reads {
                    let columns = answer(tables, table, &Value::Null).0;
                    let mut text = (columns.len() as u16).to_be_bytes().to_vec();
                    for column in columns {
                        text.extend(b"c\0\0\0\0\0\0\0");
                        text.extend(column.to_be_bytes());
                        text.extend(b"\xff\xff\xff\xff\xff\xff\0\x01");
                    }
                    frame(&mut out, b'T', &text);
                } else {
                    frame(&mut out, b'n', b"");
                }
            }
            b'B' => {
                let (portal, name) = (word(), word());
                let (of, names, _) = &statements[&name];
                values = bound(names, &body[portal.len() + name.len() + 2..]);
                table = of.clone();
                frame(&mut out, b'2', b"");
            }
            b'E' if tables.get(&table).is_some() => {
                let rows = answer(tables, &table, &values["bigint"]).1;
                for row in &rows {
                    let mut cells = (row.len() as u16).to_be_bytes().to_vec();
                    for cell in row {
                        let size = cell.as_ref().map_or(-1, |cell| cell.len() as i32);
                        cells.extend(size.to_be_bytes());
                        cells.extend(cell.iter().flatten());
                    }
                    frame(&mut out, b'D', &cells);
                }
                frame(&mut out, b'C', b"SELECT 1\0");
            }
            b'E' => {
                pending.push((table.clone(), values.take()));
                frame(&mut out, b'C', b"INSERT 0 1\0");
            }
            b'C' => frame(&mut out, b'3', b""),
            other => panic!("message {}", other as char),
        }
    }
}

// ---- the programs ----

trait Fails {
    /// Like `refused`, but for an ordinary failure: exit 1, not the 2 of a database that is down, and no output.
    fn fails(self, why: &str) -> Outcome<String>;
}
impl Fails for Run {
    fn fails(self, why: &str) -> Outcome<String> {
        let done = self.done()?;
        assert_eq!((done.code, &*done.out), (1, ""), "{why}: {}", done.err);
        has(&done.err, &[why])?;
        Ok(done.err)
    }
}

/// A tool of miosd on this checkout's settings, without a host file.
fn tool(name: &str) -> Run {
    miosd(name)
        .env("MIOS_VENDOR_TOML", repo().join(SHIPPED))
        .env("MIOS_VENDOR_TOML_D", repo().join("usr/lib/mios/mios.d"))
        .env("MIOS_HOST_TOML", "/nonexistent/mios.toml")
}

fn on(run: Run, port: u16) -> Run {
    run.env("MIOS_PGVECTOR_HOST", HOST)
        .env("MIOS_PORTS_PGVECTOR", port.to_string())
        .limit(100)
}

fn materialize(port: u16, line: &str) -> Run {
    on(tool("materialize-config-toml.py"), port).args(line.split_whitespace())
}

fn read_toml(text: &str) -> Outcome<Value> {
    Ok(serde_json::to_value(text.parse::<toml::Table>()?)?)
}

/// The seeder on the file `toml`, started by `program`.
fn seeder(program: Run, port: u16, toml: &Path) -> Run {
    // A case may name another build of miosd for the catalog; the seeder stays the one under test.
    let program = match std::env::var("MIOS_MIOSD_BIN") {
        Ok(named) => program.env("MIOS_NATIVE_BIN_DIR", Path::new(&named).parent().unwrap()),
        Err(_) => program,
    };
    on(program, port).env("MIOS_TOML", toml)
}

fn kv(rows: &[(&str, &str, Value)]) -> Value {
    let row = |(scope, key, v): &(&str, &str, Value)| json!({"scope": scope, "key": key, "v": v, "layer": 0});
    rows.iter().map(row).collect()
}

fn verb(edits: Value) -> Value {
    let mut columns = json!({
        "sig": "find_file <query>", "desc": "Find files", "tier": "common", "permission": "read",
        "cmd": "mios-find", "params": {}, "section": null, "examples": null, "model_name": null,
        "hidden": false, "aliases": null, "conflict_group": null, "parallel_limit": 0, "max_result_chars": 0,
    });
    let edits = edits.as_object().unwrap().clone();
    columns.as_object_mut().unwrap().extend(edits);
    json!([{"name": "find_file", "columns": columns}])
}

/// A verb as it is written: two of its fields have no column.
fn find_file() -> Value {
    json!({"sig": "find_file <query>", "desc": "Find files", "cmd": "mios-find", "tier": "common",
        "sandbox_profile": "ro", "surface": ["cli"]})
}

/// A database that holds a small configuration.
fn database() -> Value {
    let domains = json!({
        "files": {"desc": "Files", "verbs": ["text_view", "find_file", "retired"]},
        "ghost": {"desc": "No rows", "verbs": ["find_file"]},
    });
    let base = json!({"enable": true, "pkgs": ["audit"], "requires_sections": ["security"]});
    let member = |verb: &str| json!({"domain": "files", "desc": "Files", "verb": verb});
    json!({
        "config_kv": kv(&[
            ("ports", "forge_http", json!(8080)),
            ("security", "secret_keys", json!({"keys": ["MIOS_IDENTITY_DEFAULT_PASSWORD"]})),
            ("identity", "username", json!("mios")),
            ("routing", "domains", domains),
            ("verbs", "_defaults", json!({"tier": "common", "permission": "read"})),
            ("verbs", "find_file", find_file()),
            ("packages", "sections", json!(["base"])),
            ("packages", "base", base),
        ]),
        "package_set": [{"name": "base", "pkgs": ["audit", "firewalld"], "layer": 0}],
        "domain_verb": [member("find_file"), member("list_dir"), member("text_view")],
        "verb": verb(json!({})),
    })
}

/// What stands between the two texts.
fn part<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let rest = text.split_once(from).expect(from).1;
    rest.split_once(to).expect(to).0
}

// ---- the cases ----

/// Every shipped table and package is in `config`.
fn complete(config: &Value) {
    for (whole, at) in [
        (settings(), ""),
        (setting(&["packages"]).as_table().unwrap(), "/packages"),
    ] {
        let found = config.pointer(at).unwrap().as_object().unwrap();
        let missing: Vec<_> = whole
            .keys()
            .filter(|key| !found.contains_key(*key))
            .collect();
        assert!(missing.is_empty(), "{at}: {missing:?}");
    }
    assert_eq!(config.as_object().unwrap().len(), settings().len());
}

fn read_back() -> Check {
    let strings = r#"1.0|42|true|null|{"nested":true}|[1,2]||quoted "text""#;
    let mut config = database();
    let rows = config["config_kv"].as_array_mut().unwrap();
    rows.push(json!({"scope": "ports", "key": "forge_http", "v": 9090, "layer": 1}));
    rows.push(json!({"scope": "identity", "key": "username", "v": "", "layer": 1}));
    for (index, value) in strings.split('|').enumerate() {
        rows.push(json!({"scope": "a2a", "key": format!("v{index}"), "v": value, "layer": 0}));
    }
    // An older row holds a list as a JSON string.
    let overlay = json!({"name": "dev_overlay", "pkgs": "[\"base\", \"utils\"]", "layer": 0});
    config["package_set"].as_array_mut().unwrap().push(overlay);
    let own = json!({"section": "filesystem", "examples": "[\"find_file foo\"]", "model_name": "m",
        "aliases": "[\"ff\", \"locate\"]", "conflict_group": "fs_read", "parallel_limit": 2,
        "max_result_chars": 1000, "params": "{\"query\": {\"type\": \"string\"}}"});
    config["verb"] = verb(own);
    let server = postgres(&config, "");
    let done = materialize(server.port, "--merged").done()?;
    lacks(&done.err, &["falling back"])?;
    let found = read_toml(&done.out)?;
    complete(&found);
    for (at, want) in [
        ("/ports/forge_http", json!(9090)),
        ("/identity/username", json!("mios")),
        ("/packages/base/pkgs", json!(["audit", "firewalld"])),
        ("/packages/dev_overlay/sections", json!(["base", "utils"])),
    ] {
        assert_eq!(found.pointer(at), Some(&want), "{at}");
    }
    let back = &found["verbs"]["find_file"];
    for (key, value) in find_file().as_object().unwrap() {
        assert_eq!(&back[key], value, "{key}");
    }
    // The other columns come back too, under the names of the file.
    let own = json!([
        back["section"],
        back["examples"],
        back["model_name"],
        back["hidden_aliases"],
        back["conflict_group"],
        back["parallel_limit"],
        back["max_result_chars"],
        back["params"]
    ]);
    let want = json!(["filesystem", ["find_file foo"], "m", ["ff", "locate"], "fs_read", 2, 1000,
        {"query": {"type": "string"}}]);
    assert_eq!(own, want);
    for (index, value) in strings.split('|').enumerate() {
        assert_eq!(&found["a2a"][format!("v{index}")], value);
    }
    assert_eq!(
        server.count("SELECT scope, key, value::text FROM config_kv"),
        1
    );
    for (layer, port) in [("0", 8080), ("1", 9090)] {
        let text = materialize(server.port, &format!("--layer {layer}")).ok()?;
        assert_eq!(
            read_toml(&text)?["ports"]["forge_http"],
            port,
            "layer {layer}"
        );
    }

    let defaults = json!({"config_kv": kv(&[("verbs", "_defaults", json!("{}"))]), "verb": verb(json!({})),
        "package_set": [], "domain_verb": []});
    let text = materialize(postgres(&defaults, "").port, "").ok()?;
    assert_eq!(read_toml(&text)?["verbs"]["find_file"]["cmd"], "mios-find");
    let done = materialize(closed(), "--merged").done()?;
    has(&done.err, &["falling back to the mios.toml files"])?;
    complete(&read_toml(&done.out)?);
    Ok(())
}

/// PostgreSQL refuses every later statement of an aborted transaction, so each table needs its savepoint.
fn unreadable_tables() -> Check {
    let server = postgres(&database(), "package_set");
    let done = materialize(server.port, "").done()?;
    lacks(&done.err, &["falling back"])?;
    let found = read_toml(&done.out)?;
    let verbs = json!(["text_view", "find_file", "list_dir"]);
    assert_eq!(found["routing"]["domains"]["files"]["verbs"], verbs);
    let verbs: Vec<_> = found["verbs"].as_object().unwrap().keys().collect();
    assert_eq!(verbs, ["_defaults", "find_file"]);
    assert_eq!(server.count("SAVEPOINT"), 3);
    Ok(())
}

fn artifact() -> Check {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("mios.toml");
    let line = |option: &str| format!("{option} {}", file.display());
    let load = || read_toml(&fs::read_to_string(&file).unwrap());
    let mode = || fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    let server = postgres(&database(), "");
    materialize(server.port, &line("--output")).ok()?;
    assert_eq!((mode(), server.count("SAVEPOINT")), (0o644, 0));
    // Only what the database holds: columns win, other fields and the written order stay.
    let base =
        json!({"enable": true, "pkgs": ["audit", "firewalld"], "requires_sections": ["security"]});
    let files = json!({"desc": "Files", "verbs": ["text_view", "find_file", "list_dir"]});
    let mut want = json!({
        "identity": {"username": "mios"},
        "packages": {"sections": ["base"], "base": base},
        "ports": {"forge_http": 8080},
        "routing": {"domains": {"files": files}},
        "security": {"secret_keys": {"keys": ["MIOS_IDENTITY_DEFAULT_PASSWORD"]}},
        "verbs": {"_defaults": {"tier": "common", "permission": "read"}, "find_file": find_file()},
    });
    assert_eq!(load()?, want);
    has(
        &materialize(server.port, &line("--output")).done()?.err,
        &["not rewritten"],
    )?;
    materialize(server.port, &line("--check")).ok()?;

    let mut edited = database();
    edited["verb"] = verb(json!({"tier": "advanced", "cmd": null}));
    materialize(postgres(&edited, "").port, &line("--output")).ok()?;
    let mut changed = want["verbs"]["find_file"].clone();
    changed["tier"] = json!("advanced");
    changed.as_object_mut().unwrap().remove("cmd");
    assert_eq!(load()?["verbs"]["find_file"], changed);
    // A verb deleted from its table is gone, whatever config_kv still says.
    edited["verb"] = json!([]);
    materialize(postgres(&edited, "").port, &line("--output")).ok()?;
    assert!(load()?["verbs"].get("find_file").is_none());

    // The credential in the file is no row, and replacing the file keeps it.
    fs::write(
        &file,
        "[identity]\ndefault_password = \"s3cret\"\nusername = \"stale\"\n",
    )?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640))?;
    materialize(server.port, &line("--output")).ok()?;
    want["identity"]["default_password"] = json!("s3cret");
    assert_eq!((load()?, mode()), (want, 0o640));
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

fn drift() -> Check {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("mios.toml");
    let check = |config: Value| {
        let config = json!({"config_kv": config, "package_set": [], "domain_verb": [], "verb": []});
        materialize(postgres(&config, "").port, "--check").args([&file])
    };
    let table = |b, c| kv(&[("a", "b", b), ("a", "c", c), ("a", "d", json!([1, 2]))]);
    let same = table(json!(8080), json!(true));
    check(same.clone()).fails("does not exist")?;
    let text = "[a]\nb = 8080\nc = true\nd = [1, 2]\n";
    fs::write(&file, text)?;
    check(same).ok()?;
    let said = check(table(json!(9191.0), json!(1))).fails("drift: ")?;
    assert_eq!(said.matches("drift: ").count(), 2, "{said}");
    has(
        &said,
        &[
            "drift: a.b (file integer -> database float)\n",
            "drift: a.c (file boolean -> database integer)\n",
        ],
    )?;
    lacks(&said, &["9191", "8080"])?;
    assert_eq!(fs::read_to_string(&file)?, text);
    Ok(())
}

fn refused_output() -> Check {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("mios.toml");
    let text = "[ports]\nforge_http = 1\n";
    fs::write(&file, text)?;
    let empty = json!({"config_kv": [], "package_set": [], "domain_verb": [], "verb": []});
    let mut null = empty.clone();
    null["config_kv"] = kv(&[("t", "a", json!([1, null]))]);
    for (config, unreadable, why) in [
        (database(), "verb", "permission denied"),
        (null.clone(), "", "a list holds a null"),
        (empty, "", "the database holds no configuration"),
    ] {
        let output = materialize(postgres(&config, unreadable).port, "--output").args([&file]);
        output.fails(why)?;
        assert_eq!(fs::read_to_string(&file)?, text, "{why}");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1, "{why}");
    }
    // A key that is null is left out instead.
    null["config_kv"] = kv(&[("t", "a", Value::Null), ("t", "b", json!(1))]);
    materialize(postgres(&null, "").port, "--output")
        .args([&file])
        .ok()?;
    assert_eq!(fs::read_to_string(&file)?, "[t]\nb = 1\n");
    Ok(())
}

fn seeded_rows() -> Check {
    let dir = tempfile::tempdir()?;
    let toml = dir.path().join("mios.toml");
    let phases = r#"[{"ordinal": 1, "script": "01-a.sh", "deps": []}]"#;
    let script = format!("#!/bin/sh\necho '{phases}'\n");
    let catalog = stand_in(dir.path(), "catalog", &script);
    let seed = |text: &str| -> Outcome<(Postgres, Value, String)> {
        fs::write(&toml, text)?;
        let server = postgres(&json!({}), "");
        let done = seeder(miosd("seed-db-config.py"), server.port, &toml)
            .env("MIOS_MIOSD_BIN", &catalog)
            .done()?;
        assert_eq!(done.code, 0, "{}", done.err);
        let mut kept = json!({});
        for row in server.rows("config_kv") {
            // The defaults of the verbs are a row of their own, whatever the file holds.
            if row["key"] != "_defaults" {
                kept[row["scope"].as_str().unwrap()][row["key"].as_str().unwrap()] =
                    row["value"].clone();
            }
        }
        Ok((server, kept, done.out + &done.err))
    };
    let (server, kept, _) = seed("")?;
    assert_eq!(kept, json!({}));
    let logins = server.seen.lock().unwrap().logins.join("|");
    assert_eq!(logins.matches("user mios ").count(), 1, "{logins}");
    has(&logins, &["database mios "])?;
    assert_eq!(seed("verbs = []")?.1, json!({}));

    let text = r#"
        [security.secret_keys]
        keys = ["MIOS_PORTAL_PASSWORD", "MIOS_IDENTITY_DEFAULT_PASSWORD", "MIOS_FORGE_ADMIN_PASSWORD", "MIOS_VERBS_LOGIN_TOKEN"]
        [identity]
        username = "operator"
        default_password = "SECRET"
        [portal]
        password = "SECRET"
        title = "Portal"
        [forge]
        admin_password = "SECRET"
        [routing]
        mode = "auto"
        domains.files = { desc = "Files", verbs = ["b", "a"] }
        [packages]
        sections = ["base"]
        base = { enable = true, pkgs = ["audit"], requires_sections = ["x"] }
        [verbs]
        _defaults = { tier = "common" }
        login = { sig = "login", desc = "Log in", token = "SECRET", sandbox_profile = "ro" }
        not_a_table = 3
    "#
    .replace("SECRET", SECRET);
    let (server, kept, said) = seed(&text)?;
    let mut want = read_toml(&text)?;
    // As written, but for the credentials and what is no verb.
    for gone in "/identity default_password|/portal password|/verbs _defaults|/verbs not_a_table|/verbs/login token| forge".split('|') {
        let (table, key) = gone.split_once(' ').unwrap();
        let table = want.pointer_mut(table).unwrap().as_object_mut().unwrap();
        assert!(table.remove(key).is_some(), "{gone}");
    }
    assert_eq!(kept, want);
    let committed = format!("{:?}", server.seen.lock().unwrap().rows);
    has(
        &committed,
        &["\"system_config\"", "\"package_set\"", "Log in"],
    )?;
    lacks(&(committed + &said), &[SECRET])
}

fn seeded_phases() -> Check {
    let dir = tempfile::tempdir()?;
    let shipped = repo().join(SHIPPED);
    // The seeder starts this stand-in for the catalog, which tells which program its parent is.
    let found = dir.path().join("program");
    let tell = format!(
        "#!/bin/sh\nreadlink \"/proc/$PPID/exe\" > '{}'\n",
        found.display()
    );
    let parent = stand_in(dir.path(), "parent", &tell);
    let seed = seeder(miosd("seed-db-config.py"), closed(), &shipped);
    seed.env("MIOS_MIOSD_BIN", parent)
        .fails("Build phase catalog unavailable")?;

    // The program where the image has it, with older builds in the source folder beside it.
    let tree = dir.path().join("tree");
    let program = tree.join("usr/libexec/mios/miosd");
    fs::create_dir_all(program.parent().unwrap())?;
    fs::copy(fs::read_to_string(&found)?.trim(), &program)?;
    let started = dir.path().join("started");
    for profile in ["release", "debug"] {
        let old = format!("#!/bin/sh\ntouch '{}'\n", started.display());
        stand_in(
            &tree.join("src/mios-rs/target").join(profile),
            "miosd",
            &old,
        );
    }
    let first_boot = files(r"^automation/firstboot/[^/]*\.sh$");
    for script in &first_boot {
        write(&tree.join(script), "");
    }
    let catalog = run(&program)
        .args(["build-phase-catalog", "--toml"])
        .args([&shipped])
        .ok()?;
    let catalog: Vec<Value> = serde_json::from_str(&catalog)?;
    let phases = setting(&["build", "phases", "list"]).as_array().unwrap();
    assert_eq!(catalog.len(), phases.len());
    let mut before = json!([]);
    for (row, phase) in catalog.iter().zip(phases) {
        let phase = serde_json::to_value(phase)?;
        assert_eq!(
            (&row["script"], &row["native"]),
            (&phase["script"], &phase["native"])
        );
        assert_eq!(
            (&row["deps"], &row["stage"]),
            (&before, &json!("container"))
        );
        before = json!([row["script"]]);
    }
    assert!(phases.iter().any(|phase| phase.get("native").is_some()));

    let server = postgres(&json!({}), "");
    // Without the setting that names a build, the program itself prints the catalog.
    let itself = run("env").args(["-u", "MIOS_MIOSD_BIN"]).args([&program]);
    seeder(
        itself.args(["run", "seed-db-config.py"]),
        server.port,
        &shipped,
    )
    .ok()?;
    assert!(!started.exists());
    let (inside, outside): (Vec<_>, Vec<_>) = server
        .rows("build_phase")
        .into_iter()
        .partition(|row| row["stage"] == "container");
    let same = |rows: &[Value]| -> Vec<Value> {
        rows.iter()
            .map(|row| json!([row["ordinal"], row["script"], row["deps"]]))
            .collect()
    };
    assert_eq!(same(&inside), same(&catalog));
    assert!(outside.iter().all(|row| row["stage"] == "firstboot"));
    let mut names: Vec<_> = outside
        .iter()
        .map(|row| format!("automation/{}", row["script"].as_str().unwrap()))
        .collect();
    names.sort();
    assert!(names == first_boot && !names.is_empty(), "{names:?}");
    Ok(())
}

fn seeder_refusals() -> Check {
    let dir = tempfile::tempdir()?;
    let (shipped, invalid) = (repo().join(SHIPPED), dir.path().join("invalid.toml"));
    let known = "native = \"chrony\"";
    has(text(SHIPPED), &[known])?;
    fs::write(
        &invalid,
        text(SHIPPED).replace(known, "native = \"unknown\""),
    )?;
    let server = postgres(&json!({}), "");
    let seed = |toml| seeder(miosd("seed-db-config.py"), server.port, toml);
    let missing = dir.path().join("missing");
    for run in [
        seed(&invalid),
        seed(&shipped).env("MIOS_MIOSD_BIN", missing),
        seed(&shipped).env("MIOS_MIOSD_BIN", ""),
    ] {
        run.fails("Build phase catalog unavailable")?;
    }
    assert!(server.seen.lock().unwrap().logins.is_empty());
    seeder(miosd("seed-db-config.py"), closed(), &shipped)
        .fails("DEGRADED: database seeding failed")?;
    Ok(())
}

fn credential_tool() -> Check {
    let dir = tempfile::tempdir()?;
    let [vendor, user] = ["vendor.toml", "user.toml"].map(|name| dir.path().join(name));
    let settings = "[identity]\nusername = 'operator'\ndefault_password = 'vendor-default-pw'\n\
        [autounattend.service]\nenable = false\n\
        [security.secret_keys]\npaths = ['identity.default_password', 'portal.password']\n\
        [security.operator_tier]\nvalues = ['identity.default_password']\n[portal]\npassword = 'SECRET'\n";
    fs::write(&vendor, settings.replace("SECRET", SECRET))?;
    fs::write(
        &user,
        format!("[identity]\ndefault_password = '{SECRET}'\n"),
    )?;
    fs::set_permissions(&user, fs::Permissions::from_mode(0o600))?;
    let bad = Some(SECRET);
    for (line, hash, good, says) in [
        ("check", None, true, ""),
        ("username", None, true, "operator"),
        ("hash", None, true, "$6$"),
        ("get identity.default_password", None, false, ""),
        ("get portal.password", None, false, ""),
        ("hash", bad, false, ""),
        ("bake-hash", bad, false, ""),
    ] {
        let mut run = miosd("mios-credential")
            .args(line.split(' '))
            .env("MIOS_VENDOR_TOML", &vendor)
            .env("MIOS_TOML", &vendor)
            .env("MIOS_USER_TOML", &user)
            .env("MIOS_HOST_TOML", dir.path().join("absent"));
        if let Some(hash) = hash {
            run = run.env("MIOS_USER_PASSWORD_HASH", hash);
        }
        let done = run.done()?;
        assert_eq!(done.code == 0, good, "{line}: {}", done.err);
        assert!(done.out.starts_with(says), "{line}");
        lacks(&(done.out + &done.err), &[SECRET])?;
    }
    Ok(())
}

fn installer_credential() -> Check {
    let installer = text("installation/mios-install.sh");
    let settings = part(installer, "cat > \"${PROFILE_FILE}\" <<EOF", "\nEOF\n");
    let secrets =
        "USER_PASSWORD DEFAULT_PASSWORD MIOS_PASSWORD TAILSCALE_KEY GH_TOKEN GITHUB_TOKEN";
    lacks(settings, &secrets.split(' ').collect::<Vec<_>>())?;
    let token = r#"(umask 077; printf 'https://%s:%s@github.com\n' "${LINUX_USER}" "${GH_TOKEN}" > "${home}/.git-credentials")"#;
    has(installer, &[token])?;

    let writer = part(
        installer,
        "<<'OPERATOR_CREDENTIAL_PY'\n",
        "\nOPERATOR_CREDENTIAL_PY",
    );
    let home = tempfile::tempdir()?;
    let file = home.path().join(".config/mios/mios.toml");
    let shadow = home.path().join(".config/mios/mios.d/99-shadow.toml");
    let record = |typed: &str| -> Outcome<bool> {
        let run = run("python3")
            .args(["-I", "-c", writer])
            .args([home.path()]);
        let done = run.input(typed).done()?;
        lacks(&(done.out + &done.err), &[SECRET])?;
        Ok(done.code == 0)
    };
    assert!(record(SECRET)?);
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    let kept = fs::read_to_string(&file)?;
    assert_eq!(read_toml(&kept)?["identity"]["default_password"], SECRET);
    assert!(!record(&format!("{SECRET}\n"))?, "a control character");
    write(&shadow, "[identity]\ndefault_password = \"shadowed\"\n");
    assert!(
        !record(&format!("{SECRET}-v2"))?,
        "a fragment that hides it"
    );
    fs::remove_file(&shadow)?;
    assert_eq!(fs::read_to_string(&file)?, kept);
    fs::write(&file, "[identity\nbroken = true\n")?;
    assert!(!record(SECRET)?, "a file that does not parse");
    Ok(())
}

fn migrations() -> Check {
    let dir = tempfile::tempdir()?;
    let (sql, bin) = (dir.path().join("sql"), dir.path().join("bin"));
    let ledger = dir.path().join("ledger");
    fs::write(&ledger, "")?;
    // The client runs a whole migration or none of it, and the ledger holds what was committed.
    let client = r#"#!/bin/sh
for sql; do :; done
printf '%s\n' "$sql" >> 'LEDGER.log'
case "$sql" in
*"FROM schema_version"*) cat 'LEDGER' ;;
*BROKEN*) echo 'syntax error' >&2; exit 1 ;;
*BEGIN\;*COMMIT\;*) printf '%s\n' "$sql" |
    sed -n "s/^VALUES (\([0-9]*\), '\(.*\)', '\(.*\)', now(), 0, 'applied')\$/\1\t\2\t\3\tnow\t0\tapplied/p" >> 'LEDGER' ;;
esac
"#;
    stand_in(
        &bin,
        "psql",
        &client.replace("LEDGER", &ledger.display().to_string()),
    );
    let program = |folder: &Path, line: &str| {
        run(repo().join("usr/libexec/mios/db/mios-db-migrate.py"))
            .args(["--json", "--dir"])
            .args([folder])
            .args(line.split_whitespace())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .path_first(&bin)
    };
    let states = || -> Outcome<Vec<(String, String)>> {
        let rows: Vec<Value> = serde_json::from_str(&program(&sql, "--status").ok()?)?;
        let word = |value: &Value| value.as_str().unwrap().to_owned();
        let row = |row: &Value| (word(&row["filename"]), word(&row["state"]));
        Ok(rows.iter().map(row).collect())
    };
    let named = |state: &str, names: &[&str]| -> Vec<(String, String)> {
        let row = |name: &&str| (name.to_string(), state.to_owned());
        names.iter().map(row).collect()
    };
    let [one, two, ten] = ["0001_init.sql", "0002_add_field.sql", "0010_indexes.sql"];
    write(&sql.join(ten), "CREATE INDEX i ON users(name);");
    write(&sql.join(two), "ALTER TABLE users ADD email text;");
    write(&sql.join(one), "CREATE TABLE users (id int);");
    write(&sql.join("notes.txt"), "no migration");
    assert_eq!(states()?, named("pending", &[one, two, ten]));
    let plan: Value = serde_json::from_str(&program(&sql, "--dry-run").ok()?)?;
    let details = plan["applied_details"].as_array().unwrap();
    assert!(details.len() == 3 && details.iter().all(|row| row["status"] == "dry_run"));
    assert_eq!(fs::read_to_string(&ledger)?, "");

    let done: Value = serde_json::from_str(&program(&sql, "").ok()?)?;
    assert_eq!(
        (&done["status"], &done["total_applied"]),
        (&json!("completed"), &json!(3))
    );
    assert_eq!(states()?, named("applied", &[one, two, ten]));
    let sum = run("sha256sum").args([sql.join(one)]).ok()?;
    let recorded = fs::read_to_string(&ledger)?;
    assert!(
        recorded.starts_with(&format!("1\tinit\t{}\t", &sum[..64])),
        "{recorded}"
    );

    // A failed migration is not recorded, and the one before it stays.
    write(&sql.join("0011_good.sql"), "CREATE TABLE good (id int);");
    write(&sql.join("0012_bad.sql"), "BROKEN;");
    program(&sql, "").fails(
        "0012_bad.sql failed: psql execution error (code 1): syntax error. Transaction ROLLED BACK",
    )?;
    let mut want = named("applied", &[one, two, ten, "0011_good.sql"]);
    want.extend(named("pending", &["0012_bad.sql"]));
    assert_eq!(states()?, want);

    // A migration edited after it was applied stops the next run before anything is sent.
    write(&sql.join(one), "CREATE TABLE users (id int); -- edited");
    write(&sql.join("0012_bad.sql"), "CREATE TABLE next (id int);");
    program(&sql, "").fails("checksum mismatch on previously applied migration(s): 1_init")?;
    assert_eq!(states()?[0].1, "checksum_mismatch");
    lacks(
        &fs::read_to_string(dir.path().join("ledger.log"))?,
        &["TABLE next"],
    )?;

    // The shipped ones are in order, and each has a number of its own.
    let shipped = "usr/share/mios/postgres/migrations";
    let done: Value = serde_json::from_str(&program(&repo().join(shipped), "--mock").ok()?)?;
    let done = done["applied_details"].as_array().unwrap();
    let found: Vec<_> = done.iter().map(|row| row["filename"].as_str()).collect();
    let tracked = files(&format!("^{shipped}/.*\\.sql$"));
    let tracked: Vec<_> = tracked.iter().map(|path| path.rsplit('/').next()).collect();
    assert!(found == tracked && found.len() >= 3, "{found:?}");
    Ok(())
}

const LOGIN: &str = "--db mios --host 127.0.0.1 --port 5432 --user postgres";

fn upkeep_client() -> Check {
    let root = tempfile::tempdir()?;
    let (bin, log) = (root.path().join("usr/bin"), root.path().join("log"));
    // Every program of this system writes down that it was started, and with what.
    let script = r#"#!/bin/sh
sql=$(cat)
printf '%s\t%s\n' "$0 $*" "$(echo $sql)" >> 'LOG'
case "$sql" in *pg_index*) printf 'i1\tknowledge\thnsw\n';; esac
"#
    .replace("LOG", &log.display().to_string());
    for name in "psql podman docker vacuumdb reindexdb mios-pg-query".split(' ') {
        stand_in(&bin, name, &script);
    }
    let optimize = || {
        tool("mios-pgvector-optimize.py")
            .env("MIOS_ROOT", root.path())
            .path_first(&bin)
            .args(format!("--json {LOGIN} --parallel 4 --tables knowledge").split(' '))
    };
    let folder = root.path().join("usr/libexec/mios");
    let shared = folder.join("mios-pg-query").display().to_string();
    let missing = "canonical mios-pg-query transport is missing: ";
    optimize().fails(&format!("{missing}{shared}\n"))?;
    assert!(!log.exists(), "another client was started instead");
    stand_in(&folder, "mios-pg-query", &script);
    let report: Value = serde_json::from_str(&optimize().ok()?)?;
    assert_eq!(report["status"], "completed");
    let seen = fs::read_to_string(&log)?;
    let sent: Vec<_> = seen
        .lines()
        .filter_map(|line| line.strip_prefix(&format!("{shared} \t")))
        .collect();
    assert_eq!((sent.len(), seen.lines().count()), (4, 4), "{seen}");
    assert!(sent[0].contains("pg_stat_user_tables") && sent[2].contains("pg_index"));
    assert_eq!(sent[1], "VACUUM (ANALYZE, PARALLEL 4) knowledge;");
    assert_eq!(sent[3], "REINDEX INDEX CONCURRENTLY i1;");

    let installed = "/usr/libexec/mios/mios-pg-query";
    if Path::new(installed).exists() {
        return skip(format!(
            "{installed} is installed here, and a live run would start it"
        ));
    }
    let run = tool("mios-pgvector-optimize.py").args(LOGIN.split(' '));
    run.fails(&format!("{missing}{installed}\n"))?;
    Ok(())
}

/// The Quadlet makes the role and the database of [pgvector], so upkeep must not fall back to another login.
fn upkeep_settings() -> Check {
    let optimize = |line: &str| {
        tool("mios-pgvector-optimize.py")
            .args(["--mock"])
            .args(line.split_whitespace())
    };
    let report: Value = serde_json::from_str(&optimize("--json").ok()?)?;
    let port = setting(&["ports", "pgvector"]).as_integer();
    assert_eq!(report["port"].as_i64(), port);
    assert_eq!(
        report["database"].as_str(),
        setting(&["pgvector", "db"]).as_str()
    );
    let user = setting(&["pgvector", "user"]).as_str().unwrap();
    assert!(!user.is_empty() && user != "postgres");
    let steps = report["reindex_details"].as_array().unwrap();
    assert!(!steps.is_empty() && report["indexes_reindexed"] == steps.len());
    let dead = report["dead_tuple_stats"].as_array().unwrap();
    for table in ["knowledge", "agent_memory"] {
        assert!(dead.iter().any(|row| row["table_name"] == table), "{table}");
    }
    for step in steps {
        has(
            &step["command"].to_string(),
            &["\"REINDEX INDEX CONCURRENTLY "],
        )?;
        assert!(
            step["status"] == "success" && step["index_type"] == "hnsw",
            "{step}"
        );
    }
    let dir = tempfile::tempdir()?;
    let broken = dir.path().join("mios.toml");
    fs::write(&broken, format!("[pgvector]\nuser = \"{SECRET}\n"))?;
    let said = optimize("")
        .env("MIOS_VENDOR_TOML", broken)
        .fails("layered SSOT")?;
    lacks(&said, &[SECRET, "Starting"])
}

fn ledger_reports() -> Check {
    let dir = tempfile::tempdir()?;
    let ledger = |line: &str| -> Outcome<(i32, Value, String)> {
        let line = line.replace('@', &dir.path().display().to_string());
        // An empty root has no settings, so no signing key either.
        let done = miosd("mios-ledger-sync")
            .env("MIOS_TOML_ROOT", dir.path())
            .args(format!("--json {line}").split(' '))
            .done()?;
        let report = serde_json::from_str(&done.out).unwrap_or_default();
        Ok((done.code, report, done.err))
    };
    let sync = "sync --src @/hot --dst @/bulk --reconciliation-log @/log";
    for index in 0..3 {
        let block = ledger("--secret-key k append --dir @/hot --payload {\"n\":1}")?.1;
        assert!(block["index"] == index && block["signature"].is_string());
        let (code, report, _) = ledger(sync)?;
        let found = json!([
            code,
            report["status"],
            report["synced_blocks"],
            report["total_blocks"]
        ]);
        assert_eq!(found, json!([0, "synchronized", 1, index + 1]));
    }
    let verify = |line: &str| -> Outcome<Value> {
        let (code, report, _) = ledger(line)?;
        let first = report["errors"][0].as_str().unwrap_or("").to_owned();
        Ok(json!([code, report["valid"], report["block_count"], first]))
    };
    let sound = json!([0, true, 3, ""]);
    assert_eq!(verify("verify --dir @/bulk")?, sound);
    assert_eq!(verify("--secret-key k verify --dir @/bulk")?, sound);
    let unsigned = "Block 0 signature verification failed";
    let found = verify("--secret-key other verify --dir @/bulk")?;
    assert_eq!(found, json!([1, false, 3, unsigned]));
    let block = dir.path().join("hot/blocks/block_00000001.json");
    let changed = fs::read_to_string(&block)?.replace("\"n\"", "\"m\"");
    fs::write(&block, changed)?;
    let tampered = "Block 1 payload hash mismatch";
    let found = verify("verify --dir @/hot")?;
    assert!(found[0] == 1 && found[3].as_str().unwrap().contains(tampered));
    let (code, _, said) = ledger(sync)?;
    assert_eq!(code, 1);
    has(&said, &[tampered])
}

pub(super) const CASES: &[Case] = &[
    ("the database reads back whole", read_back),
    ("one unreadable table hides no other", unreadable_tables),
    ("mios.toml becomes what the database holds", artifact),
    ("drift names keys and no value", drift),
    ("a refused write leaves mios.toml alone", refused_output),
    ("the seeder stores no credential", seeded_rows),
    ("the seeder stores every phase", seeded_phases),
    ("no phase list, no sign-in", seeder_refusals),
    ("mios-credential prints no password", credential_tool),
    (
        "the installer keeps passwords private",
        installer_credential,
    ),
    ("migrations apply once and whole", migrations),
    ("the ledger reports what it holds", ledger_reports),
    ("upkeep uses only the shared client", upkeep_client),
    ("upkeep signs in as the settings say", upkeep_settings),
];
