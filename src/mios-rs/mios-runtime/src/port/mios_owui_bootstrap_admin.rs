// AI-hint: Makes or re-aligns the web UI's first administrator in its database with the operator's one login, and exports that account's API key.
// AI-related: usr/libexec/mios/mios-owui-bootstrap-admin, usr/libexec/mios/mios-hermes-firstboot, usr/lib/mios/mios_credentials.py
use crate::{
    shared::mios_credentials::{operator_load, surface_password, RANDOM_OPT_IN},
    support::{at, run, standard_flags, Outcome},
};
use std::{
    env,
    ffi::CString,
    fmt::Write as _,
    fs::{self, File, OpenOptions, Permissions},
    io::{Read, Write as _},
    os::unix::fs::{chown, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-owui-bootstrap-admin", main)];

const DB: &str = "/var/lib/mios/open-webui/webui.db";
const HELP: &str = "\
Create the first Open WebUI administrator from the operator's login, or re-align the one that
matches [identity]. The password is MIOS_OPERATOR_PASSWORD, then MIOS_OWUI_ADMIN_PASSWORD
(environment or secrets.env), then [identity].default_password; \"__random__\" generates one and
writes it to /etc/mios/owui-admin-password (0600).

  --verify   write nothing while the administrator is present

Exit status: 0 created, re-aligned or present; 2 no credential resolves; 4 there are users but none
matches [identity]; 5 the database or its schema is not ready.";

const NO_CREDENTIAL: i32 = 2;
const NO_MATCH: i32 = 4;
const NOT_READY: i32 = 5;

/// Runs one statement per input line, as the sqlite3 shell does, where the host has no such shell.
const PYTHON_SHELL: &str = r#"import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
for line in sys.stdin:
    for row in c.execute(line):
        print("" if row[0] is None else row[0])"#;

fn main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-owui-bootstrap-admin", HELP, args) {
        return code;
    }
    let db = path("MIOS_OWUI_DB", DB);
    let sql = |script: &str| query(&db, script);
    let verify = args.iter().any(|arg| arg == "--verify");
    let columns = match user_columns(&db, &sql) {
        Ok(columns) => columns,
        Err((code, why)) => {
            log(&why);
            return code;
        }
    };
    bootstrap(&sql, &columns, verify).unwrap_or_else(|error| {
        log(&format!("failed: {error}"));
        1
    })
}

fn log(line: &str) {
    let _ = writeln!(std::io::stderr(), "[mios-owui-bootstrap-admin] {line}");
}

fn path(name: &str, default: &str) -> PathBuf {
    env::var_os(name).unwrap_or_else(|| default.into()).into()
}

/// The columns of the user table, or the exit status and why there are none. A database that is only
/// busy is not ready; one that is broken or cannot be opened is a failure.
fn user_columns(db: &Path, sql: Sql) -> Result<Vec<String>, (i32, String)> {
    if !db.exists() {
        return Err((
            NOT_READY,
            format!(
                "OWUI db {} not present yet -- skipping (re-run after first OWUI start)",
                db.display()
            ),
        ));
    }
    let columns = sql("SELECT name FROM pragma_table_info('user');\n").map_err(|error| {
        let why = error.to_string();
        if why.contains("locked") || why.contains("I/O error") {
            (
                NOT_READY,
                format!("OWUI db schema not ready -- skipping ({why})"),
            )
        } else {
            (1, format!("failed: {why}"))
        }
    })?;
    if columns.iter().any(|column| column == "id") {
        Ok(columns)
    } else {
        Err((
            NOT_READY,
            "OWUI user table not ready (no columns) -- skipping".into(),
        ))
    }
}

fn bootstrap(sql: Sql, columns: &[String], verify: bool) -> Outcome<i32> {
    let data = operator_load()?.data;
    let who = identity(&data);
    if verify
        && find_user(sql, &who.email)?
            .or(find_user(sql, &who.before)?)
            .is_some()
    {
        log("--verify: the OWUI admin is present -- nothing written");
        return Ok(0);
    }
    let Ok(login) = surface_password("owui", &data) else {
        log("no SSOT credential for the OWUI admin -- leaving it as-is (set [identity].default_password in mios.html)");
        return Ok(NO_CREDENTIAL);
    };
    let generated = login.value == RANDOM_OPT_IN;
    let (source, password) = if generated {
        (
            format!("generated ({}={RANDOM_OPT_IN})", login.tier),
            generate()?,
        )
    } else {
        (login.tier, login.value)
    };
    let Some(done) = reconcile(sql, columns, &who, &password)? else {
        return Ok(NO_MATCH);
    };
    write_receipt(
        &path("MIOS_OWUI_PASSWORD_FILE", "/etc/mios/owui-admin-password"),
        &who.name,
        &done.email,
        &source,
        generated.then_some(&password),
    )?;
    export_api_key(
        sql,
        &done.id,
        &path("MIOS_OWUI_API_KEY_FILE", "/etc/mios/owui-admin.key"),
    );
    log(if done.created {
        "credentials written to the configured private receipt (mode 0600)"
    } else {
        "reconciled OWUI admin credentials to SSOT"
    });
    Ok(0)
}

struct Identity {
    name: String,
    email: String,
    /// The address the account has until the MiOS accounts take it over.
    before: String,
}

fn identity(data: &toml::Value) -> Identity {
    let get = |key: &str| {
        at(data, key)
            .map(|value| value.as_str().map_or_else(|| value.to_string(), Into::into))
            .filter(|text: &String| !text.is_empty())
    };
    let username = get("identity.username");
    let before = get("identity.email").unwrap_or_else(|| "admin@mios.local".into());
    let enabled = at(data, "owui.accounts.enabled").and_then(toml::Value::as_bool) == Some(true);
    let email = match (&username, get("owui.accounts.email_domain")) {
        (Some(name), Some(domain)) if enabled => format!("{}@{domain}", name.to_lowercase()),
        _ => before.clone(),
    };
    Identity {
        name: username.unwrap_or_else(|| "mios".into()),
        email,
        before,
    }
}

struct Admin {
    /// An SQL expression, not the text.
    id: String,
    email: String,
    created: bool,
}

/// Give the operator's account the password and the admin role, or make it in an empty table.
/// None when there are users and none is the operator.
fn reconcile(
    sql: Sql,
    columns: &[String],
    who: &Identity,
    password: &str,
) -> Outcome<Option<Admin>> {
    let has = |column: &str| columns.iter().any(|have| have == column);
    let mut found = None;
    for email in [&who.email, &who.before] {
        if found.is_none() {
            found = find_user(sql, email)?.map(|id| (id, email));
        }
    }
    let now = chrono::Utc::now().timestamp();
    // Before the look-up: hashing is slow, and nobody may sign up between the count and the insert.
    let hash = text(&bcrypt::hash(password, 12)?);
    if let Some((id, email)) = found {
        let address = text(email);
        let role = if has("role") {
            format!("UPDATE user SET role='admin', updated_at={now} WHERE id={id};\n")
        } else {
            String::new()
        };
        sql(&format!(
            "BEGIN IMMEDIATE;\n\
             UPDATE auth SET email={address}, password={hash}, active=1 WHERE id={id};\n\
             INSERT INTO auth (id, email, password, active) SELECT {id}, {address}, {hash}, 1 WHERE NOT EXISTS (SELECT 1 FROM auth WHERE id={id});\n\
             {role}COMMIT;\n"
        ))?;
        return Ok(Some(Admin {
            id,
            email: email.clone(),
            created: false,
        }));
    }
    let users = first(sql("SELECT count(*) FROM user;\n")?);
    if users.as_deref() != Some("0") {
        log(&format!(
            "OWUI has {} user(s), none matching the configured admin -- leaving as-is",
            users.unwrap_or_default()
        ));
        return Ok(None);
    }

    log("creating first OWUI admin from configured identity and credentials");
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let (id, name, email, now) = (
        text(uuid.trim()),
        text(&who.name),
        text(&who.email),
        now.to_string(),
    );
    // The other columns this schema may have are left NULL.
    let (names, values): (Vec<_>, Vec<_>) = [
        ("id", id.as_str()),
        ("name", &name),
        ("username", &name),
        ("email", &email),
        ("role", "'admin'"),
        ("profile_image_url", "'/static/favicon.png'"),
        ("last_active_at", &now),
        ("updated_at", &now),
        ("created_at", &now),
        ("settings", "'{}'"),
    ]
    .into_iter()
    .filter(|column| has(column.0))
    .unzip();
    sql(&format!(
        "BEGIN IMMEDIATE;\n\
         INSERT INTO user ({}) VALUES ({});\n\
         INSERT INTO auth (id, email, password, active) VALUES ({id}, {email}, {hash}, 1);\n\
         COMMIT;\n",
        names.join(", "),
        values.join(", ")
    ))?;
    log("admin user created (role=admin)");
    Ok(Some(Admin {
        id,
        email: who.email.clone(),
        created: true,
    }))
}

/// 24 characters from an alphabet of 64, so every byte maps evenly.
fn generate() -> Outcome<String> {
    const ALPHABET: &[u8; 64] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
    let mut bytes = [0; 24];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(byte & 63)]))
        .collect())
}

/// Record who the administrator is and where the password comes from. Only a generated password is
/// written: one the operator set is never copied into a second file.
fn write_receipt(
    path: &Path,
    name: &str,
    email: &str,
    source: &str,
    generated: Option<&String>,
) -> Outcome<()> {
    let password = generated.map_or_else(
        || format!("(not stored; set by {source})"),
        |password| password.clone(),
    );
    let body = format!(
        "# MiOS Open WebUI admin credentials
# Auto-created by mios-owui-bootstrap-admin at {}
# Source: {source}
#
# Use these to log in at http://localhost:8200/. This password is
# reconciled from the MiOS SSOT ([identity].default_password, or
# MIOS_OPERATOR_PASSWORD / MIOS_OWUI_ADMIN_PASSWORD) on every first-
# boot run -- to change it, set the SSOT field, NOT the OWUI profile
# UI (a reboot would otherwise revert that change).
#
  username: {name}
  email:    {email}
  password: {password}
",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
    );
    write_file(path, &body, 0o600, libc::O_NOFOLLOW)
        .map_err(|error| format!("receipt {}: {error}", path.display()).into())
}

/// The mode is set before the content is written.
fn write_file(path: &Path, body: &str, mode: u32, flags: i32) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .custom_flags(flags)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    file.write_all(body.as_bytes())
}

/// The agents cannot read the database, so they get the administrator's key in a file of their
/// group. A failure is only logged: the login above is what first boot needs.
fn export_api_key(sql: Sql, id: &str, out: &Path) {
    let export = || -> Outcome<()> {
        let columns = sql("SELECT name FROM pragma_table_info('api_key');\n")?;
        if !columns.iter().any(|column| column == "key") {
            return Ok(());
        }
        let key = first(sql(&format!(
            "SELECT key FROM api_key WHERE user_id={id} ORDER BY created_at DESC LIMIT 1;\n"
        ))?);
        let Some(key) = key.filter(|key| !key.is_empty()) else {
            log("no OWUI admin api_key minted yet -- skipping export (install-pipe mints it; a later boot will export)");
            return Ok(());
        };
        write_file(out, &(key + "\n"), 0o640, 0)?;
        let group = CString::new("mios-ai")?;
        // SAFETY: the static record is read at once, and this program has no other thread now.
        if let Some(entry) = unsafe { libc::getgrnam(group.as_ptr()).as_ref() } {
            let _ = chown(out, Some(0), Some(entry.gr_gid));
        }
        log(&format!(
            "exported OWUI admin api_key -> {} (mode 0640, root:mios-ai)",
            out.display()
        ));
        Ok(())
    };
    if export().is_err() {
        log("api_key export skipped: database or credential file unavailable");
    }
}

/// Runs a script of one statement per line and returns the first column of each row.
type Sql<'a> = &'a dyn Fn(&str) -> Outcome<Vec<String>>;

fn first(rows: Vec<String>) -> Option<String> {
    rows.into_iter().next()
}

/// The id of the user with this address, as an SQL expression.
fn find_user(sql: Sql, email: &str) -> Outcome<Option<String>> {
    let rows = sql(&format!(
        "SELECT hex(id) FROM user WHERE email={} LIMIT 1;\n",
        text(email)
    ))?;
    Ok(first(rows).map(|hex| format!("CAST(X'{hex}' AS TEXT)")))
}

/// A text value for SQL. Hex keeps any content inside its one line and its own literal.
fn text(value: &str) -> String {
    let mut out = String::from("CAST(X'");
    for byte in value.bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out + "' AS TEXT)"
}

/// Scripts go in on stdin, so no password hash reaches the process list.
fn query(db: &Path, script: &str) -> Outcome<Vec<String>> {
    let db = db.to_str().ok_or("the database path is not UTF-8")?;
    let shell = [
        "sqlite3",
        "-batch",
        "-bail",
        "-init",
        "/dev/null",
        "-cmd",
        ".timeout 5000",
        db,
    ];
    let start = |argv: &[&str]| run(argv, Some(script.as_bytes()), Some(Duration::from_secs(30)));
    let done = match start(&shell) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            start(&["python3", "-I", "-c", PYTHON_SHELL, db])
        }
        done => done,
    }
    .map_err(|error| format!("neither sqlite3 nor python3 can be run: {error}"))?;
    if done.code != 0 {
        // Only this line: the shell goes on to quote the statement, which holds a password hash.
        let text = String::from_utf8_lossy(&done.stderr);
        let line = text.lines().find(|line| line.contains("rror"));
        return Err(format!("database: {}", line.unwrap_or("no message")).into());
    }
    Ok(String::from_utf8(done.stdout)?
        .lines()
        .map(String::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "CREATE TABLE user(id TEXT, name TEXT, email TEXT, role TEXT, updated_at INTEGER, oauth TEXT);\nCREATE TABLE auth(id TEXT, email TEXT, password TEXT, active INTEGER);\n";

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_database_gets_one_admin_and_gives_its_api_key() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("webui.db");
        let sql = |script: &str| query(&db, script);
        assert_eq!(user_columns(&db, &sql).unwrap_err().0, NOT_READY);
        let broken = home.path().join("broken.db");
        fs::write(&broken, "no database, only text. ".repeat(99)).unwrap();
        let failed = user_columns(&broken, &|script: &str| query(&broken, script)).unwrap_err();
        assert!(
            failed.0 == 1 && failed.1.contains("not a database"),
            "{failed:?}"
        );

        sql(SCHEMA).unwrap();
        let columns = user_columns(&db, &sql).unwrap();
        let config = "identity = { username = 'Op', email = 'old@x.y' }\n\
                      owui.accounts = { enabled = true, email_domain = 'localhost' }";
        let owner = identity(&toml::from_str(config).unwrap());
        // The account from before the MiOS accounts keeps its address, whatever its id holds.
        let renamed =
            "UPDATE user SET id='u''; --', email='old@x.y', role='user';\nDELETE FROM auth;\n";
        let foreign = "UPDATE user SET email='other@x';\n";
        #[rustfmt::skip]
        let cases = [
            ("no user", "DELETE FROM user;\n", "it's", Some(true), "it's", "op@localhost"),
            ("the older account", renamed, "new", Some(false), "new", "old@x.y"),
            ("only a stranger", foreign, "x", None, "new", "other@x"),
        ];
        for (label, before, given, created, valid, email) in cases {
            sql(before).unwrap();
            let done = reconcile(&sql, &columns, &owner, given).unwrap();
            assert_eq!(done.map(|admin| admin.created), created, "{label}");
            let hash = first(sql("SELECT password FROM auth;\n").unwrap()).unwrap();
            assert!(hash.starts_with("$2b$12$"), "{label}: {hash}");
            assert!(bcrypt::verify(valid, &hash).unwrap(), "{label}");
            let row = "SELECT json_array(name, u.email, role, oauth, active, u.id=a.id) FROM user u, auth a;\n";
            let expected = format!(r#"["Op","{email}","admin",null,1,1]"#);
            assert_eq!(sql(row).unwrap(), [expected], "{label}");
        }

        // Half an account would lock the operator out.
        sql("DELETE FROM user;\nDROP TABLE auth;\n").unwrap();
        let error = reconcile(&sql, &columns, &owner, "x").err().unwrap();
        let error = error.to_string();
        assert!(error.ends_with("no such table: auth"), "{error}");
        assert_eq!(sql("SELECT count(*) FROM user;\n").unwrap(), ["0"]);

        let out = home.path().join("k/key");
        sql("CREATE TABLE api_key(user_id TEXT, key TEXT, created_at INTEGER);\n").unwrap();
        export_api_key(&sql, &text("u1"), &out);
        assert!(!out.exists());
        sql("INSERT INTO api_key VALUES('u1','old',1),('u1','new',2),('u2','no',3);\n").unwrap();
        export_api_key(&sql, &text("u1"), &out);
        assert_eq!(fs::read_to_string(&out).unwrap(), "new\n");
        assert_eq!(mode(&out), 0o640);
    }

    #[test]
    fn the_receipt_is_private_and_holds_only_a_generated_password() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("etc/receipt");
        write_file(&file, "old", 0o644, 0).unwrap();
        let made = generate().unwrap();
        assert_eq!(made.len(), 24);
        let ssot = "[identity].default_password";
        let unstored = format!("(not stored; set by {ssot})");
        for (source, generated, shown) in
            [(ssot, None, &unstored), ("generated", Some(&made), &made)]
        {
            write_receipt(&file, "Op", "a@b", source, generated).unwrap();
            let body = fs::read_to_string(&file).unwrap();
            let end = format!("  email:    a@b\n  password: {shown}\n");
            assert!(body.ends_with(&end), "{source}: {body}");
            assert_eq!(mode(&file), 0o600, "{source}");
        }

        let link = home.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(write_receipt(&link, "Op", "a@b", "s", None).is_err());
    }

    fn owner() -> Identity {
        identity(
            &toml::from_str(
                "identity = { username = 'Op', email = 'old@x.y' }\n\
                 owui.accounts = { enabled = true, email_domain = 'localhost' }",
            )
            .unwrap(),
        )
    }

    #[test]
    fn from_test_mios_owui_accounts() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("webui.db");
        let sql = |script: &str| query(&db, script);
        sql(SCHEMA).unwrap();
        sql("INSERT INTO user(id,name,email,role) VALUES('a','x','old@x.y','user'),('b','x','op@localhost','user');\n").unwrap();
        let columns = user_columns(&db, &sql).unwrap();
        let taken = reconcile(&sql, &columns, &owner(), "new").unwrap().unwrap();
        assert!(!taken.created);
        assert_eq!(
            sql("SELECT id||email FROM user WHERE role='admin';\n").unwrap(),
            ["bop@localhost"]
        );
        assert_eq!(sql("SELECT email FROM auth;\n").unwrap(), ["op@localhost"]);
        assert_eq!(sql("SELECT count(*) FROM user;\n").unwrap(), ["2"]);
    }

    #[test]
    fn from_test_mios_cli_sqlsafety() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("webui.db");
        let sql = |script: &str| query(&db, script);
        // Columns this program does not know, named so that a script with one of them would do harm.
        let hostile = r#""email) VALUES ('x'); --", """email"" --", "x; DROP TABLE y", unknown"#;
        sql(&format!(
            "CREATE TABLE user(id, name, email, role, updated_at, {hostile});\n\
             CREATE TABLE auth(id, email, password, active);\n\
             CREATE TABLE y(id);\nINSERT INTO y VALUES('keep');\n"
        ))
        .unwrap();
        let (name, email) = (
            "x'); drop table alias; --",
            "global'; delete from person; --",
        );
        let who = Identity {
            name: name.into(),
            email: email.into(),
            before: email.into(),
        };
        let columns = user_columns(&db, &sql).unwrap();
        for created in [true, false] {
            let done = reconcile(&sql, &columns, &who, "it's").unwrap().unwrap();
            assert_eq!(done.created, created);
            let row = format!("SELECT json_array(name, u.email, a.email, role, u.id=a.id, y.id, {hostile}) FROM user u, auth a, y;\n");
            assert_eq!(
                sql(&row).unwrap(),
                [format!(
                    r#"["{name}","{email}","{email}","admin",1,"keep",null,null,null,null]"#
                )]
            );
        }
    }
}
