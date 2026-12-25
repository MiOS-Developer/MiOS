// AI-hint: Tests of people, their accounts and user ids, as one table of cases. Two run real PostgreSQL servers in temporary folders.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs, automation/11-user.sh, usr/share/mios/postgres/schema-init.sql
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    net::TcpListener,
    os::unix::fs::{chown, symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
const NOBODY: u32 = 65534;

type Text = Result<String, Box<dyn Error>>;

fn is_root() -> bool {
    fs::metadata("/proc/self").unwrap().uid() == 0
}
fn found(pattern: &str, text: &str) -> Vec<String> {
    let matches = Regex::new(pattern).unwrap();
    matches
        .captures_iter(text)
        .map(|row| row[row.len() - 1].to_owned())
        .collect()
}

/// A PostgreSQL server with its data and its socket in a temporary folder, stopped when dropped.
struct Server {
    bin: PathBuf,
    folder: tempfile::TempDir,
    port: u16,
}
impl Server {
    /// None: this machine has no PostgreSQL server.
    fn new() -> Option<Server> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let packaged = fs::read_dir("/usr/lib/postgresql").into_iter().flatten();
        let packaged = packaged.flatten().map(|row| row.path().join("bin"));
        let bin = std::env::split_paths(&path)
            .chain(packaged)
            .find(|bin| bin.join("initdb").is_file())?;
        let folder = tempfile::tempdir().unwrap();
        let open = fs::Permissions::from_mode(0o755);
        fs::set_permissions(folder.path(), open).unwrap();
        let server = Server {
            bin,
            folder,
            port: 0,
        };
        server.give("");
        Some(server)
    }
    fn at(&self, name: &str) -> String {
        self.folder.path().join(name).display().to_string()
    }
    /// The server refuses to run as root, so its files are nobody's then.
    fn give(&self, name: &str) {
        if is_root() {
            chown(self.at(name), Some(NOBODY), Some(NOBODY)).unwrap();
        }
    }
    fn program(&self, name: &str) -> Run {
        let program = self.bin.join(name);
        let run = if is_root() {
            let id = NOBODY.to_string();
            run("setpriv").args(["--reuid", &id, "--regid", &id, "--clear-groups"])
        } else {
            run("env")
        };
        run.args([program]).dir(self.folder.path())
    }
    fn start(&mut self, config: &str, access: &str) -> Check {
        let data = self.at("data");
        self.program("initdb")
            .args([
                "-D", &data, "-U", "postgres", "-A", "trust", "-E", "UTF8", "--locale", "C",
            ])
            .limit(300)
            .ok()?;
        fs::write(self.at("data/pg_hba.conf"), access)?;
        for attempt in 1.. {
            self.port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
            let (port, folder) = (self.port, self.at(""));
            let own = format!("port = {port}\nunix_socket_directories = '{folder}'\nshared_buffers = '16MB'\nmax_connections = 20\nfsync = off\n");
            fs::write(
                self.at("data/postgresql.conf"),
                format!("listen_addresses = ''\n{config}{own}"),
            )?;
            let log = self.at("log");
            let start = self.program("pg_ctl").limit(300);
            let start = start.args(["-D", &data, "-l", &log, "-w", "-t", "240", "start"]);
            match start.ok() {
                Ok(_) => break,
                // Another program can take the free port first.
                Err(_) if attempt < 5 => {}
                Err(e) => return Err(format!("{e}\n{}", fs::read_to_string(log)?).into()),
            }
        }
        Ok(())
    }
    fn client(&self, link: &str, sql: &str) -> Run {
        run(self.bin.join("psql"))
            .args(["-XAtqv", "ON_ERROR_STOP=1", "-d", link, "-c", sql])
            .limit(300)
    }
    fn link(&self, database: &str) -> String {
        let (folder, port) = (self.at(""), self.port);
        format!("host={folder} port={port} user=postgres dbname={database}")
    }
    fn sql(&self, database: &str, sql: &str) -> Text {
        let answer = self.client(&self.link(database), sql).ok()?;
        Ok(answer.trim().to_owned())
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let data = self.at("data");
        let stop = self
            .program("pg_ctl")
            .args(["-D", &data, "-m", "immediate"]);
        stop.args(["stop"]).done().ok();
    }
}

/// The people of mios.toml in the shipped account table, changed by mios-people with only the rights of its own
/// database role. `client` is the program that speaks to PostgreSQL.
fn people_become_rows(server: &Server, client: &str) -> Check {
    for old in ["DATABASE", "ROLE"].iter().zip(["mios", "mios_people"]) {
        server.sql("postgres", &format!("DROP {} IF EXISTS {}", old.0, old.1))?;
    }
    server.sql("postgres", "CREATE DATABASE mios")?;
    let sql = |text: &str| server.sql("mios", text);
    let table = found(
        r"(?s)(CREATE TABLE IF NOT EXISTS account \(.*?\n\);)",
        text(SCHEMA),
    );
    let columns = found(
        r"(?m)^(ALTER TABLE account ADD COLUMN IF NOT EXISTS .*?;)",
        text(SCHEMA),
    );
    sql(&[table, columns].concat().join("\n"))?;
    sql("CREATE ROLE mios_people LOGIN")?;
    let rights = setting(&["pgvector", "signin", "roles", "mios_people", "may"]);
    for right in rights.as_array().unwrap() {
        sql(&format!("GRANT {} TO mios_people", right.as_str().unwrap()))?;
    }
    sql(
        "INSERT INTO account (name, kind, display, uid, is_admin, os_targets, password_hash) VALUES
         ('user', 'user', 'MiOS Operator', 1000, true, 'both', '$6$fakesalt$fakehash'),
         ('mios-ai', 'service', NULL, NULL, false, 'none', NULL),
         ('mios-cli-1a2b3c', 'user', NULL, NULL, false, 'both', NULL),
         ('anna', 'user', 'Anna', 2001, false, 'both', NULL)",
    )?;

    let folder = tempfile::tempdir()?;
    let at = |name: &str| folder.path().join(name);
    let name = "echo '{\"Self\": {\"DNSName\": \"mios-x570.example.ts.net.\"}}'";
    stand_in(folder.path(), "tailscale", &format!("#!/bin/sh\n{name}\n"));
    // Keeps every envelope on its way to the client.
    let client = repo().join(client).display().to_string();
    let last = at("sent").display().to_string();
    let watched = format!("#!/bin/bash\n[ \"$1\" = --exec-json ] || exec {client} \"$@\"\ntee {last} | {client} --exec-json\n");
    let watched = stand_in(folder.path(), "query", &watched);
    stand_in(
        folder.path(),
        "mios-pg-query",
        &format!("#!/bin/sh\nexec {client} \"$@\"\n"),
    );
    let as_role = |run: Run, role: &str| {
        let port = server.port.to_string();
        run.limit(300)
            .path_first(folder.path())
            .env("MIOS_PGVECTOR_HOST", server.at(""))
            .env("MIOS_PORTS_PGVECTOR", &port)
            .env("MIOS_PG_PORT", &port)
            .env("MIOS_PGVECTOR_USER", role)
            .env("MIOS_PGVECTOR_DB", "mios")
    };
    let pass = |users: &str| -> Result<(i32, String), Box<dyn Error>> {
        write(&at("host.toml"), users);
        let run = as_role(miosd("mios-people"), "mios_people")
            .env("MIOS_PG_QUERY_BIN", &watched)
            .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
            .env("MIOS_HOST_TOML", at("host.toml"));
        let absent = ["VENDOR_TOML_D", "HOST_TOML_D", "USER_TOML", "USER_TOML_D"];
        let run = absent.iter().fold(run, |run, tier| {
            run.env(&format!("MIOS_{tier}"), at("none"))
        });
        let done = run.done()?;
        Ok((done.code, (done.out + &done.err).trim().to_owned()))
    };
    let sent = || -> Result<Value, Box<dyn Error>> {
        let envelope: Value = serde_json::from_str(&fs::read_to_string(at("sent"))?)?;
        Ok(envelope["statements"][0].clone())
    };
    let execute = |role: &str, envelope: Value| {
        let run = as_role(run(at("mios-pg-query")), role);
        run.args(["--exec-json"]).input(&envelope.to_string())
    };
    let gaboo = |more: &str| {
        format!("[users.gaboo]\nmachines = ['*']\nos = ['linux', 'windows']\n{more}\n")
    };
    let declared = gaboo("uid = 2000\ndisplay = 'Gaboo'");
    let same = (0, "Nothing to change".to_owned());

    let (code, said) = pass(&declared)?;
    assert!(code == 0 && said.starts_with("add gaboo"), "{code} {said}");
    let row = sql("SELECT kind, uid, is_admin, os_targets, enabled, password_hash IS NULL, meta->>'source', meta->'services' FROM account WHERE name = 'gaboo'")?;
    assert_eq!(
        row,
        r#"user|2000|f|both|t|t|mios.toml|["portal", "open-webui"]"#
    );
    assert_eq!(pass(&declared)?, same, "a second pass");

    let who = "SELECT display, uid, is_admin, enabled FROM account WHERE name = 'gaboo'";
    let mut update = Value::Null;
    for (users, code, row) in [
        (
            gaboo("uid = 2000\ndisplay = 'Gaboo'\nadmin = true"),
            0,
            "Gaboo|2000|t|t",
        ),
        (
            gaboo("uid = 2000\ndisplay = 'Gaboo B'"),
            0,
            "Gaboo B|2000|f|t",
        ),
        // The number is kept, and a person who is removed keeps the row.
        (
            gaboo("uid = 2001\ndisplay = 'Gaboo B'"),
            5,
            "Gaboo B|2000|f|t",
        ),
        (String::new(), 0, "Gaboo B|2000|f|f"),
    ] {
        let done = pass(&users)?;
        assert_eq!((done.0, sql(who)?.as_str()), (code, row), "{users}{done:?}");
        if users.contains("2000") {
            update = sent()?;
        }
    }
    let disable = sent()?;
    let untouched = "SELECT string_agg(name || ':' || enabled || ':' || coalesce(uid::text, '-'), ',' ORDER BY name) FROM account WHERE name <> 'gaboo'";
    let others = "anna:true:2001,mios-ai:true:-,mios-cli-1a2b3c:true:-,user:true:1000";
    assert_eq!(sql(untouched)?, others);

    // The program's own statements, aimed at somebody else, change nothing.
    has(update["sql"].as_str().unwrap(), &["is_admin"])?;
    has(disable["sql"].as_str().unwrap(), &["enabled = false"])?;
    let aimed_at = |statement: &Value, name: &str, uid: &str| {
        let mut statement = statement.clone();
        for value in statement["params"].as_array_mut().unwrap() {
            match value.as_str() {
                Some("gaboo") => *value = name.into(),
                Some("2000") => *value = uid.into(),
                _ => {}
            }
        }
        statement
    };
    let programs = ["user", "mios-ai", "mios-cli-1a2b3c"];
    let mut statements = Vec::from(programs.map(|name| aimed_at(&disable, name, "2000")));
    statements.push(aimed_at(&update, "user", "1000"));
    execute("mios_people", json!({ "statements": statements })).ok()?;
    assert_eq!(sql(untouched)?, others);
    let owner = "SELECT is_admin, display, password_hash FROM account WHERE name = 'user'";
    let owned = "t|MiOS Operator|$6$fakesalt$fakehash";
    assert_eq!(sql(owner)?, owned);
    for (change, params) in [
        (
            "UPDATE account SET password_hash = $1::text WHERE name = $2::text",
            json!(["$6$x$y", "gaboo"]),
        ),
        (
            "DELETE FROM account WHERE name = $1::text",
            json!(["gaboo"]),
        ),
    ] {
        execute("mios_people", json!({ "sql": change, "params": params }))
            .refused("permission denied")?;
    }

    pass(&declared)?;
    assert_eq!(sql(who)?, "Gaboo|2000|f|t", "declared again");
    // What mios-first-password sends; its own test compares its texts with this file.
    let first: Value = serde_json::from_str(text("tests/fixtures/first-password.json"))?;
    for (name, hash, saved) in [
        ("gaboo", "$6$fakesalt$fakefirst", "gaboo"),
        ("gaboo", "$6$fakesalt$fakesecond", ""),
        ("user", "$6$fakesalt$fakeowner", ""),
    ] {
        let save = json!({ "sql": first["save"], "params": [hash, name] });
        assert_eq!(execute("postgres", save).ok()?.trim(), saved, "{hash}");
    }
    let state = json!({ "sql": first["state"], "params": ["gaboo"] });
    let state: Value = serde_json::from_str(&execute("postgres", state).ok()?)?;
    assert_eq!(state, json!([{ "enabled": true, "first": false }]));
    assert_eq!(pass(&declared)?, same, "after the password");
    let first = sql("SELECT password_hash FROM account WHERE name = 'gaboo'")?;
    assert_eq!(first, "$6$fakesalt$fakefirst");
    assert_eq!(sql(owner)?, owned);
    Ok(())
}

/// What the login database that the machines share refuses, whoever asks, and which machine may connect.
fn login_database(server: &mut Server) -> Check {
    let tool = |args: &[&str]| {
        let toml = repo().join("usr/share/mios/mios.toml");
        miosd("mios-login-db.py").args(args).env("MIOS_TOML", toml)
    };
    let folder = server.at("");
    tool(&["files", &folder]).ok()?;
    let mut known = String::new();
    for name in ["a", "c"] {
        fs::create_dir(server.at(name))?;
        tool(&["certificate", &server.at(name), name]).ok()?;
        known += &fs::read_to_string(server.at(&format!("{name}/crt")))?;
    }
    server.give("a/key");
    fs::write(server.at("machines"), known)?;
    let mut config = fs::read_to_string(server.at("postgresql.conf"))?;
    for (key, file) in [("cert", "a/crt"), ("key", "a/key"), ("ca", "machines")] {
        config += &format!("ssl_{key}_file = '{}'\n", server.at(file));
    }
    let access = fs::read_to_string(server.at("pg_hba.conf"))?;
    server.start(&config, &access)?;
    server.sql("postgres", "CREATE DATABASE login")?;
    let tables = fs::read_to_string(server.at("tables.sql"))?;
    server.sql("login", &tables)?;
    let owner = tool(&["first-account"]).input("$6$salt$owner").ok()?;
    server.sql("login", &owner)?;
    for good in [
        "CREATE ROLE a LOGIN REPLICATION IN ROLE portal",
        "CREATE ROLE c LOGIN REPLICATION IN ROLE portal",
        "INSERT INTO account (name, uid, password_hash) VALUES ('anna', 2001, '$6$salt$anna')",
        "INSERT INTO account (name) VALUES ('nopass')",
    ] {
        server.sql("login", good)?;
    }
    let locked = "SELECT password_hash IS NULL FROM account WHERE name = 'nopass'";
    assert_eq!(server.sql("login", locked)?, "t");
    for (what, change) in [
        (
            "an empty password",
            "INSERT INTO account (name, password_hash) VALUES ('x', '')",
        ),
        (
            "a password that is no hash",
            "INSERT INTO account (name, password_hash) VALUES ('x', 'secret')",
        ),
        (
            "a number given twice",
            "INSERT INTO account (name, uid) VALUES ('x', 2001)",
        ),
        (
            "the owner switched off",
            "UPDATE account SET enabled = false WHERE uid = 1000",
        ),
        (
            "the owner no administrator",
            "UPDATE account SET is_admin = false WHERE uid = 1000",
        ),
    ] {
        let refused = server.client(&server.link("login"), change);
        refused
            .refused("constraint")
            .map_err(|e| format!("{what}: {e}"))?;
    }
    // A notification would leave the database with what a program says in it.
    let triggers = "SELECT count(*) FROM pg_trigger WHERE NOT tgisinternal";
    assert_eq!(server.sql("login", triggers)?, "0");

    // Another machine reads the people and cannot change them. The certificate says which machine it is.
    let link = format!(
        "host=a hostaddr=127.0.0.1 port={} dbname=login user=c sslmode=verify-full sslcert={folder}/c/crt sslkey={folder}/c/key sslrootcert={folder}/machines",
        server.port
    );
    let people = "SELECT count(*) FROM account";
    assert_eq!(server.client(&link, people).ok()?.trim(), "3");
    for change in ["UPDATE account SET is_admin = true", "DELETE FROM account"] {
        server.client(&link, change).refused("permission denied")?;
    }
    let certificate = format!("sslcert={folder}/c/crt sslkey={folder}/c/key");
    for (from, to) in [
        ("user=c", "user=a"),
        ("sslmode=verify-full", "sslmode=disable"),
        (certificate.as_str(), "sslcert=/none sslkey=/none"),
    ] {
        let link = link.replace(from, to);
        server.client(&link, people).refused("FATAL")?;
    }

    // Each machine's own database has the same tables for the Portal's logins.
    for name in ["portal_client", "portal_code", "portal_session"] {
        let pattern = format!(r"(?s)CREATE TABLE (?:IF NOT EXISTS )?{name} \((.*?)\n\);");
        let [ours, shipped] = [tables.as_str(), text(SCHEMA)].map(|sql| {
            let table = found(&pattern, sql).concat();
            table.split_whitespace().collect::<Vec<_>>().join(" ")
        });
        assert!(!ours.is_empty() && ours == shipped, "{name}");
    }
    Ok(())
}

/// The part of automation/11-user.sh that declares the login of an image, with every path under `root`.
fn stage_login(root: &Path, login: &str) -> Check {
    let script = text("automation/11-user.sh");
    let (_, block) = script.split_once("mios_log \"Creating login").unwrap();
    let (_, block) = block.split_once('\n').unwrap();
    let (block, _) = block.split_once("systemd-sysusers --root=/").unwrap();
    let under = format!("> {}/usr/lib/", root.display());
    let block = block.replace("> /usr/lib/", &under);
    for folder in ["etc", "usr/lib/sysusers.d", "usr/lib/tmpfiles.d"] {
        fs::create_dir_all(root.join(folder))?;
    }
    let script = format!("C_USER=\"$1\"\n{block}");
    run("bash").args(["-euc", &script, "stage", login]).ok()?;
    Ok(())
}

/// WHERE and the rule of every line that is neither empty nor a comment.
fn rules(pattern: &str) -> Vec<(String, String)> {
    let mut rules = Vec::new();
    for file in files(pattern) {
        for (number, line) in text(file).lines().enumerate() {
            let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if !line.is_empty() && !line.starts_with('#') {
                rules.push((format!("{file}:{}", number + 1), line));
            }
        }
    }
    assert!(!rules.is_empty(), "{pattern}");
    rules
}

/// Mentions of the account `mios` where a program means the person's login.
fn takes_mios_for_the_person(script: &str) -> Vec<String> {
    let pattern = r"(?m)\b((?:id(?: -[a-zA-Z]+)? |getent passwd |usermod -aG \S+ |(?:su|sudo|runuser) (?:- |-u ))mios)(?:[^\w.-]|$)";
    let matches = Regex::new(pattern).unwrap();
    matches
        .captures_iter(script)
        .map(|row| row[1].to_owned())
        .collect()
}

const CASES: &[Case] = &[
    (
        "mios-people changes only its own rows in PostgreSQL",
        || {
            let Some(mut server) = Server::new() else {
                return skip("no PostgreSQL server");
            };
            server.start("", "local all all trust\n")?;
            // The client that is shipped and the one that replaces it.
            let link = tempfile::tempdir()?;
            let tool = repo().join("tools/lib/miosd.sh");
            let rust = format!("#!/bin/sh\nexec {} mios-pg-query \"$@\"\n", tool.display());
            let rust = stand_in(link.path(), "client", &rust);
            for client in ["usr/libexec/mios/mios-pg-query", rust.to_str().unwrap()] {
                people_become_rows(&server, client).map_err(|e| format!("{client}: {e}"))?;
            }
            Ok(())
        },
    ),
    (
        "the shared login database keeps its rules and its machines",
        || {
            let Some(mut server) = Server::new() else {
                return skip("no PostgreSQL server");
            };
            login_database(&mut server)
        },
    ),
    (
        "a refused person does not stop an installation half way",
        || {
            let script = text("automation/13-accounts-db.sh");
            let (_, rest) = script.split_once("_people_status=0").unwrap();
            let (block, _) = rest.split_once("esac").unwrap();
            let tool = "/usr/libexec/mios/mios-people --validate";
            has(block, &[tool])?;
            let block = block.replace(tool, "mios_people");
            for (status, code, said) in [(0, 0, "AFTER\n"), (5, 0, "WARNED\nAFTER\n"), (6, 6, "")] {
                let script = format!(
                "set -euo pipefail\nmios_people() {{ return {status}; }}\nmios_warn() {{ echo WARNED; }}\n_people_status=0{block}esac\necho AFTER\n"
            );
                let done = run("bash").args(["-c", &script]).done()?;
                assert_eq!((done.code, done.out.as_str()), (code, said), "{status}");
            }
            Ok(())
        },
    ),
    (
        "the first start seeds the owner and the agents and no other person",
        || {
            // [[autounattend.accounts]] once gave administrators with the published password.
            let script = text("usr/libexec/mios/mios-ai-firstboot");
            lacks(
                script,
                &["merged.get(\"autounattend\"", "\"role\": \"user\""],
            )?;
            let (_, seed) = script.split_once("\nident = merged.get(").unwrap();
            let (seed, _) = seed.split_once("\nif statements:\n").unwrap();
            let person = json!({ "username": "mallory", "name": "mallory", "uid": 2000, "admin": true, "role": "user" });
            let merged = json!({
                "identity": { "username": "owner" },
                "users": { "mallory": person },
                "autounattend": { "accounts": [person] },
                "agents": { "coder": { "role": "coder" }, "_defaults": {} },
            });
            let program = format!(
                "import json, os, sys\nmerged, accounts, env_pwhash = json.load(sys.stdin), [], '$6$x$y'\n\
                 new_database, pg_array = False, list\n\
                 _cred = dict(username='owner', fullname='Owner', default_password='')\nident = merged.get({seed}\n\
                 print(json.dumps([[s['sql'], s['params']] for s in statements]))"
            );
            let seeded = run("python3")
                .args(["-c", &program])
                .env("PYTHONPATH", repo().join("usr/lib/mios"));
            let seeded: Value = serde_json::from_str(&seeded.input(&merged.to_string()).ok()?)?;
            let mut rows = Vec::new();
            for row in seeded.as_array().unwrap() {
                let (sql, params) = (row[0].as_str().unwrap(), &row[1]);
                rows.push(if sql.contains("INSERT INTO account (") {
                    json!(["account", params[0], params[1], params[4]])
                } else {
                    has(sql, &["INSERT INTO mios_identity.aliases"])?;
                    json!(["identity", params[7], params[14]])
                });
            }
            assert_eq!(
                json!(rows),
                json!([
                    ["account", "owner", "user", true],
                    ["identity", "owner", "operator"],
                    ["account", "agent-coder", "service", false],
                    ["identity", "agent-coder", "coder"],
                ])
            );
            Ok(())
        },
    ),
    (
        "a person's own settings file adds nobody and no rule for accounts",
        || {
            let folder = tempfile::tempdir()?;
            let at = |name: &str| folder.path().join(name);
            let own = "[users.mallory]\nuid = 2000\nadmin = true\ngroups = ['wheel']\n\
                   [accounts]\napply = ['logins']\n[accounts.new_person]\nallowed_verbs = ['powershell_run']\n\
                   [colors]\nbg = '#123456'\n";
            write(&at("own.toml"), own);
            write(&at("shipped.toml"), text("usr/share/mios/mios.toml"));
            let program = "import json, mios_toml\nd = mios_toml.load_merged()\n\
                       print(json.dumps([sorted(d.get('users', {})), d['accounts'], d['colors']['bg']]))";
            let read = |host: &str, user: &str| -> Result<Value, Box<dyn Error>> {
                let seen = run("python3")
                    .args(["-c", program])
                    .env("PYTHONPATH", repo().join("usr/lib/mios"))
                    .env("MIOS_VENDOR_TOML", at("shipped.toml"))
                    .env("MIOS_HOST_TOML", at(host))
                    .env("MIOS_USER_TOML", at(user))
                    .env("MIOS_VENDOR_TOML_D", at("none"))
                    .env("MIOS_HOST_TOML_D", at("none"))
                    .env("MIOS_USER_TOML_D", at("none"));
                Ok(serde_json::from_str(&seen.ok()?)?)
            };
            let shipped = read("none", "none")?;
            let person = read("none", "own.toml")?;
            assert_eq!((&person[0], &person[1]), (&shipped[0], &shipped[1]));
            assert_eq!(person[2], "#123456", "it was read");
            let root = read("own.toml", "none")?;
            has(&root[0].to_string(), &["mallory"])?;
            assert_eq!(root[1]["apply"], json!(["logins"]));
            Ok(())
        },
    ),
    (
        "the account sync service is confined as mios.toml says and stays off",
        || {
            let name = "mios-account-sync.service";
            let unit = text("usr/lib/systemd/system/mios-account-sync.service");
            for (key, value) in [
                ("ProtectSystem", "full"),
                ("ProtectHome", "read-only"),
                ("NoNewPrivileges", "yes"),
                ("PrivateTmp", "yes"),
            ] {
                assert_eq!(unit_values(unit, "Service", key), [value], "{key}");
                let declared = setting(&["units", name, "Service", key]);
                assert_eq!(declared.as_str(), Some(value), "{key}");
            }
            let held = setting(&["security", "preset_hold", "units"]).to_string();
            has(&held, &[name])?;
            lacks(&setting(&["accounts", "apply"]).to_string(), &["logins"])
        },
    ),
    (
        "the services that may use the tools are named, and no login",
        || {
            let names = |path: &[&str]| -> BTreeSet<&str> {
                let list = setting(path).as_array().unwrap().iter();
                list.map(|name| name.as_str().unwrap()).collect()
            };
            let accounts = names(&["security", "local_callers", "accounts"]);
            let front_ends = names(&["security", "local_callers", "front_ends"]);
            let users = ["mios-mcp.service", "mios-agent-pipe.service"].map(|unit| {
                setting(&["units", unit, "Service", "User"])
                    .as_str()
                    .unwrap()
            });
            for name in ["mios-ai", "mios-open-webui", "mios-mcp-gateway"]
                .iter()
                .chain(&users)
            {
                assert!(accounts.contains(name), "{name}");
            }
            for name in ["mios-editor", "agent", "nobody"] {
                assert!(!accounts.contains(name), "{name}");
            }
            assert!(front_ends.contains("mios-open-webui") && front_ends.is_subset(&accounts));
            // mios-editor made itself an administrator in PostgreSQL once; socat runs as root for every caller.
            assert!(names(&["accounts", "keep"]).contains("mios-editor"));
            let forwarders = names(&["security", "local_callers", "forwarders"]);
            assert!(forwarders.contains("mios-ai-legacy-forward.service"));
            Ok(())
        },
    ),
    ("no web page operates the Windows desktop", || {
        // The owner's browser runs as the owner, so the account does not tell a page from the owner's program.
        let server = text("usr/share/mios/windows/mios-oscontrol-server.ps1");
        let (_, requests) = server.split_once("while ($listener.IsListening)").unwrap();
        let (first, _) = requests.split_once("elseif").unwrap();
        let refusal = r"if \(\$ctx\.Request\.Headers\['Origin'\] -or \$ctx\.Request\.Headers\['Sec-Fetch-Site'\]\) (\{\s+Write-JsonResponse \$ctx 403)";
        assert_eq!(found(refusal, first).len(), 1, "before anything else");
        Ok(())
    }),
    ("container id ranges follow from the user number", || {
        let tool = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
            let run = miosd("mios-subuid-alloc").args(args).args(["--json"]);
            Ok(serde_json::from_str(&run.ok()?)?)
        };
        for (uid, base) in [
            ("1000", 100000),
            ("1001", 165536),
            ("1002", 231072),
            ("1005", 427680),
        ] {
            let range = tool(&["--user", "someone", "--uid", uid])?;
            assert_eq!(
                (&range["base"], &range["count"]),
                (&json!(base), &json!(65536)),
                "{uid}"
            );
        }
        let folder = tempfile::tempdir()?;
        let path = |name: &str| folder.path().join(name).display().to_string();
        let (uids, gids) = (path("subuid"), path("subgid"));
        let both = ["--subuid", &uids, "--subgid", &gids];
        let made = tool(&[&["--sync"][..], &both].concat())?;
        assert_eq!(made["status"], "synchronized");
        assert!(fs::read_to_string(&uids)?.contains(":100000:65536\n"));
        let checked = tool(&[&["--check"][..], &both].concat())?;
        for (key, value) in [
            ("status", json!("valid")),
            ("subuid_collision_free", json!(true)),
            ("subgid_collision_free", json!(true)),
        ] {
            assert_eq!(checked[key], value, "{key}");
        }
        fs::write(&gids, "a:100000:65536\nb:165535:65536\n")?;
        let check = miosd("mios-subuid-alloc").args(["--check"]).args(both);
        check.refused("FAIL")?;

        let link = fs::read_link(repo().join("usr/libexec/mios/mios-subuid-alloc"))?;
        assert_eq!(link, Path::new("../../bin/miosd"));
        let step = fs::metadata(repo().join("automation/31-subuid-alloc.sh"))?;
        assert_ne!(step.permissions().mode() & 0o111, 0);
        Ok(())
    }),
    ("every machine has the login and the system account", || {
        if !installed("systemd-sysusers") {
            return skip("no systemd-sysusers");
        }
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        for conf in files(r"^usr/lib/sysusers\.d/[^/]+\.conf$") {
            write(&root.join(conf), text(conf));
        }
        stage_login(root, "user")?;
        let at = format!("--root={}", root.display());
        run("systemd-sysusers").args([at]).ok()?;
        let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
        let (passwd, group) = (read("etc/passwd"), read("etc/group"));
        let users: BTreeMap<_, _> = passwd
            .lines()
            .map(|line| line.split(':').collect::<Vec<_>>())
            .map(|row| (row[0], row))
            .collect();
        let (login, system) = (&users["user"], &users["mios"]);
        assert_eq!(
            (login[2], login[5], login[6]),
            ("1000", "/var/home/user", "/bin/bash")
        );
        assert_eq!(
            (system[2], system[3], system[6]),
            ("799", "798", "/usr/sbin/nologin")
        );
        let groups_of = |name: &str| -> BTreeSet<&str> {
            let rows = group
                .lines()
                .map(|line| line.split(':').collect::<Vec<_>>());
            rows.filter(|row| row[3].split(',').any(|member| member == name))
                .map(|row| row[0])
                .collect()
        };
        let own = ["mios-ai", "mios-sys", "mios-hermes"];
        assert_eq!(groups_of("mios"), own.into());
        // Group mios may use the rootful podman socket.
        let more = [
            "wheel", "libvirt", "kvm", "video", "render", "input", "dialout", "docker", "mios",
            "gamemode",
        ];
        assert_eq!(groups_of("user"), own.into_iter().chain(more).collect());
        let tmpfiles = read("usr/lib/tmpfiles.d/15-mios-login.conf");
        has(
            &tmpfiles,
            &["f /var/lib/systemd/linger/user 0644 root root -\n"],
        )?;
        for line in tmpfiles.lines() {
            let row: Vec<_> = line.split_whitespace().collect();
            let home = row[1].starts_with("/var/home/");
            assert!(!home || row[3..5] == ["user", "user"], "{line}");
        }
        Ok(())
    }),
    ("the login cannot be the system account", || {
        let folder = tree(&["automation/11-user.sh"]);
        symlink(repo().join("usr"), folder.path().join("usr"))?;
        let path = folder.path().join("automation/11-user.sh");
        let script = text("automation/11-user.sh");
        // Up to the first line that changes the machine.
        let (names, changes) = script
            .split_once("\nif [[ -n \"$_live_operator\" ]]; then\n")
            .unwrap();
        has(changes, &["> /usr/lib/sysusers.d/15-mios-custom.conf"])?;
        write(&path, &format!("{names}\necho \"login $C_USER\"\n"));
        let bin = folder.path().join("bin");
        stand_in(&bin, "authselect", "#!/bin/sh\n");
        let stage = |login: &str| {
            let run = run("bash").args([&path]).path_first(&bin);
            run.env("MIOS_IDENTITY_USERNAME", login)
        };
        has(&stage("user").ok()?, &["login user"])?;
        stage("mios").refused("system account")?;
        for bad in ["a b", "../x", "a\nu root 0"] {
            stage(bad).refused("Invalid SSOT Linux account name")?;
        }
        Ok(())
    }),
    (
        "the account step removes no account and bakes no password",
        || {
            let step = text("automation/11-user.sh");
            lacks(step, &["userdel", "groupdel", "chpasswd"])?;
            has(step, &["usermod -p '!*' \"${C_USER}\""])?;
            for path in [
                "Containerfile",
                "Justfile",
                "usr/libexec/mios/mios-build-driver",
            ] {
                lacks(text(path), &["id=mios_user_password_hash", "bake-hash"])
                    .map_err(|e| format!("{path}: {e}"))?;
            }
            Ok(())
        },
    ),
    (
        "WSL opens its terminals as the login and leaves mios alone",
        || {
            let login = setting(&["identity", "username"]).as_str().unwrap();
            let conf = text("etc/wsl.conf");
            assert_eq!(unit_values(conf, "user", "default"), [login]);

            let folder = tempfile::tempdir()?;
            let bin = folder.path();
            write(&bin.join("wsl.conf"), conf);
            let log = bin.join("log");
            for name in ["useradd", "passwd", "chage", "usermod"] {
                let say = format!("#!/bin/sh\necho {name} \"$@\" >> {}\n", log.display());
                stand_in(bin, name, &say);
            }
            let script = text("usr/libexec/mios/wsl-setup");
            let ours = bin.join("wsl.conf").display().to_string();
            let script = script.replace("/etc/wsl.conf", &ours);
            let made = format!("useradd -m -u 1000 -G wheel -s /bin/bash {login}\n");
            for (accounts, changes) in [(format!("{login}|mios"), ""), ("mios".into(), &made)] {
                write(&log, "");
                stand_in(
                    bin,
                    "id",
                    &format!("#!/bin/sh\ncase $2 in {accounts}) ;; *) exit 1;; esac\n"),
                );
                run("bash").args(["-c", &script]).path_first(bin).ok()?;
                assert_eq!(fs::read_to_string(&log)?, changes, "{accounts}");
            }
            Ok(())
        },
    ),
    ("no program takes the system account for the person", || {
        for (script, hits) in [
            ("id -u mios >/dev/null", 1),
            ("getent passwd mios\n", 1),
            ("usermod -aG wheel mios", 1),
            ("sudo -u mios-ai x; su - mios.x; id -u \"$login\"", 0),
        ] {
            assert_eq!(takes_mios_for_the_person(script).len(), hits, "{script}");
        }
        let mut hits = Vec::new();
        for path in files(r"^(usr/libexec/mios|usr/bin|automation)/[^/]+$") {
            let links = repo().join(path).is_symlink() || path.ends_with("/manifest.json");
            if !links {
                let found = takes_mios_for_the_person(text(path));
                hits.extend(found.iter().map(|hit| format!("{path}: {hit}")));
            }
        }
        assert!(hits.is_empty(), "{hits:#?}");
        Ok(())
    }),
    (
        "only the login and the agents are root by sudo, and no line is there twice",
        || {
            let sudoers = rules(r"^(etc|usr/lib)/sudoers\.d/");
            let who = |rule: &str| rule.split(' ').next().unwrap().to_owned();
            for (place, rule) in &sudoers {
                assert_ne!(who(rule), "mios", "{place}");
            }
            assert!(sudoers
                .iter()
                .any(|row| row.1 == "user ALL=(ALL) NOPASSWD: ALL"));
            let agents = rules(r"^etc/sudoers\.d/10-mios-hermes$");
            let agents: Vec<_> = agents.iter().map(|row| row.1.as_str()).collect();
            let expected = [
                "Defaults:mios-hermes !requiretty",
                "mios-hermes ALL=(ALL) NOPASSWD: ALL",
                "Defaults:mios-ai !requiretty",
                "mios-ai ALL=(ALL) NOPASSWD: ALL",
            ];
            assert_eq!(agents, expected);
            let mut first = BTreeMap::new();
            for (place, line) in rules(r"^usr/lib/sysusers\.d/[^/]+\.conf$") {
                assert!(!line.starts_with("m mios wheel"), "{place}");
                if let Some(before) = first.insert(line.clone(), place.clone()) {
                    return Err(format!("{place} repeats {before}: {line}").into());
                }
            }
            Ok(())
        },
    ),
    (
        "the login of a plain Fedora machine becomes the MiOS login",
        || {
            // The installer runs the Python file; miosd has the same program.
            let programs: [fn() -> Run; 2] = [
                || run("python3").args(["usr/libexec/mios/user/uid_enforce.py"]),
                || miosd("uid_enforce.py"),
            ];
            let alice = "alice:x:1000:1000:Alice:/home/alice:/bin/zsh\n";
            let bob = "bob:x:1001:1001::/home/bob:/bin/bash\n";
            let (root, rename) = (
                "root:x:0:0:root:/root:/bin/bash\n",
                "user:x:1000:1000:Alice:/home/alice:/bin/zsh\n",
            );
            for (at, program) in programs.iter().enumerate() {
                let machine = |accounts: &str| {
                    let folder = tempfile::tempdir().unwrap();
                    for (name, content) in [
                        ("etc/passwd", format!("{root}{accounts}").as_str()),
                        (
                            "etc/shadow",
                            "root:!:1::::::\nalice:$6$hash:20000:0:99999:7:::\n",
                        ),
                        (
                            "etc/group",
                            "root:x:0:\nwheel:x:10:bob,alice\nalice:x:1000:\n",
                        ),
                        ("etc/gshadow", "wheel:::bob,alice\nalice:!::\n"),
                        ("etc/subuid", "alice:524288:65536\n"),
                        ("var/lib/systemd/linger/alice", ""),
                        ("home/alice/file", ""),
                    ] {
                        write(&folder.path().join(name), content);
                    }
                    let private = fs::Permissions::from_mode(0o600);
                    fs::set_permissions(folder.path().join("etc/shadow"), private).unwrap();
                    folder
                };
                let read = |folder: &tempfile::TempDir, name: &str| {
                    fs::read_to_string(folder.path().join("etc").join(name)).unwrap()
                };
                let claim = |folder: &tempfile::TempDir, login: &str| {
                    program().args([login, "--root"]).args([folder.path()])
                };
                let plain = machine(&format!("{alice}{bob}"));
                for again in [false, true] {
                    claim(&plain, "user").ok()?;
                    for (name, content) in [
                        ("passwd", format!("{root}{rename}{bob}").as_str()),
                        (
                            "shadow",
                            "root:!:1::::::\nuser:$6$hash:20000:0:99999:7:::\n",
                        ),
                        ("group", "root:x:0:\nwheel:x:10:bob,user\nuser:x:1000:\n"),
                        ("gshadow", "wheel:::bob,user\nuser:!::\n"),
                        ("subuid", "user:524288:65536\n"),
                    ] {
                        assert_eq!(read(&plain, name), content, "{at} {name} {again}");
                    }
                }
                let top = plain.path();
                assert_eq!(fs::metadata(top.join("etc/shadow"))?.mode() & 0o777, 0o600);
                assert_eq!(
                    fs::read_link(top.join("home/user"))?,
                    Path::new("/home/alice")
                );
                let linger = top.join("var/lib/systemd/linger");
                assert!(linger.join("user").exists() && !linger.join("alice").exists());

                let taken = machine(&format!("{alice}user:x:1002:1002::/home/user:/bin/bash\n"));
                let before = read(&taken, "passwd");
                for (login, why) in [
                    ("user", "already exists"),
                    ("mios", "belongs to the system"),
                    ("root", "belongs to the system"),
                    ("a b", "not a login name"),
                ] {
                    claim(&taken, login).refused(why)?;
                }
                assert_eq!(read(&taken, "passwd"), before, "{at}");
                // A machine without a login gets it from the account step.
                let empty = machine("");
                claim(&empty, "user").ok()?;
                assert_eq!(read(&empty, "passwd"), root, "{at}");
            }
            Ok(())
        },
    ),
    (
        "the Windows setups take only a real login account of the machine",
        || {
            let mut probes = BTreeSet::new();
            for path in files(r"^usr/share/mios/windows/[^/]+\.ps1$") {
                lacks(text(path), &["getpwuid(1000)"]).map_err(|e| format!("{path}: {e}"))?;
                let guard = found(
                    r"(?m)^\s*\$identityProbe = '((?:[^']|'')*)'\s*$",
                    text(path),
                );
                let caller = path.ends_with("/mios-native-client-setup.ps1")
                    || path.ends_with("/mios-claude-mcp-setup.ps1");
                assert!(!caller || guard.len() == 1, "{path} has no guard");
                probes.extend(guard);
            }
            assert_eq!(probes.len(), 1, "the guards differ");
            let probe = probes.first().unwrap().replace("''", "'");

            let folder = tempfile::tempdir()?;
            let vendor = folder.path().join("mios.toml");
            let ask = |name: &str| {
                write(&vendor, &format!("[identity]\nusername = \"{name}\"\n"));
                run("python3")
                    .args(["-c", &probe])
                    .env("PYTHONPATH", repo().join("usr/lib/mios"))
                    .env("MIOS_VENDOR_TOML", &vendor)
                    .env("MIOS_HOST_TOML", folder.path().join("none"))
                    .env("MIOS_VENDOR_TOML_D", folder.path().join("none"))
                    .env("MIOS_HOST_TOML_D", folder.path().join("none"))
            };
            let passwd = fs::read_to_string("/etc/passwd")?;
            let account = |fits: fn(u32, bool) -> bool| {
                let mut rows = passwd
                    .lines()
                    .map(|line| line.split(':').collect::<Vec<_>>());
                rows.find(|row| {
                    let closed = row[6].ends_with("nologin") || row[6].ends_with("false");
                    fits(row[2].parse().unwrap(), closed)
                })
                .map(|row| row[0])
            };
            // Numbers that are below, and above, the first login's on every distribution.
            let system = account(|uid, _| (1..500).contains(&uid));
            let closed = account(|uid, closed| uid >= 1000 && closed);
            for name in ["root", "", "no-such-mios-account"]
                .into_iter()
                .chain(system)
                .chain(closed)
            {
                let done = ask(name).done()?;
                assert_eq!((done.code, done.out.as_str()), (1, ""), "{name:?}");
                has(&done.err, &["[identity].username"])?;
            }
            match account(|uid, closed| uid >= 1000 && !closed) {
                Some(login) => assert_eq!(ask(login).ok()?.trim(), login),
                None => return skip("no login account to accept"),
            }
            Ok(())
        },
    ),
    (
        "an archive unpacked by root leaves no file of user 1000 in the system",
        || {
            // The Bibata cursor's upstream archive has user 1000 as the owner.
            let mut flags = Vec::new();
            let extracts = Regex::new(r"(^|\s)(--extract|-[A-Za-z]*x[A-Za-z]*)(\s|$)")?;
            for path in [
                "automation/57-gnome.sh",
                "usr/libexec/mios/mios-cursor-ensure",
            ] {
                let code = text(path).replace("\\\n", " ");
                let code = code
                    .lines()
                    .filter(|line| !line.trim_start().starts_with('#'));
                let code = code.map(|line| line.split(" #").next().unwrap());
                let code = code.collect::<Vec<_>>().join("\n");
                let mut unpacks = found(r"\btar\s+([^;|&\n]*)", &code);
                unpacks.retain(|words| extracts.is_match(words));
                assert_eq!(unpacks.len(), 1, "{path}: {unpacks:?}");
                let own = unpacks[0]
                    .split_whitespace()
                    .filter(|word| word.starts_with("--") && *word != "--extract");
                let own: Vec<String> = own.map(str::to_owned).collect();
                assert_eq!(own, ["--no-same-owner"], "{path}");
                flags.push(own);
            }

            let script = text("automation/57-gnome.sh");
            let (_, after) = script.split_once("tar -xf").unwrap();
            let (check, _) = after
                .split_once("mios_ok \"Bibata cursor installed")
                .unwrap();
            let (_, check) = check
                .split_once("\nif [ -n \"$(find \"$BIBATA_DIR\"")
                .unwrap();
            let (check, _) = check.split_once("\nfi\n").unwrap();
            let check = format!("die() {{ echo \"$*\" >&2; exit 1; }}\nif [ -n \"$(find \"$BIBATA_DIR\"{check}\nfi\n");
            if !is_root() {
                return skip("only root unpacks files of another user");
            }
            let folder = tempfile::tempdir()?;
            let at = |name: &str| folder.path().join(name).display().to_string();
            write(Path::new(&at("Theme/cursors/left_ptr")), "");
            let archive = at("theme.tar");
            run("tar")
                .args([
                    "--owner=1000",
                    "--group=1000",
                    "-cf",
                    &archive,
                    "-C",
                    &at(""),
                    "Theme",
                ])
                .ok()?;
            flags.push(Vec::new());
            for (number, own) in flags.iter().enumerate() {
                let to = at(&format!("to{number}"));
                fs::create_dir(&to)?;
                let owner = if own.is_empty() { 1000 } else { 0 };
                run("tar")
                    .args(["-xf", &archive, "-C", &to])
                    .args(own)
                    .ok()?;
                for name in ["Theme", "Theme/cursors", "Theme/cursors/left_ptr"] {
                    assert_eq!(
                        fs::metadata(Path::new(&to).join(name))?.uid(),
                        owner,
                        "{name}"
                    );
                }
                // The build's own look at the result, also when only the user or only the group is foreign.
                let look = || {
                    run("bash")
                        .args(["-c", &check])
                        .env("BIBATA_DIR", format!("{to}/Theme"))
                };
                if owner == 0 {
                    look().ok()?;
                    let file = format!("{to}/Theme/cursors/left_ptr");
                    for (user, group) in [(1000, 0), (0, 1000)] {
                        chown(&file, Some(user), Some(group))?;
                        look()
                            .refused("not owned by root:root")
                            .map_err(|e| format!("{user}:{group}: {e}"))?;
                    }
                } else {
                    look().refused("not owned by root:root")?;
                }
            }
            Ok(())
        },
    ),
];
#[test]
fn people() {
    table(CASES);
}
