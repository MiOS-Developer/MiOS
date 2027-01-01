// AI-hint: Makes or re-aligns the web UI's first administrator in its database with the operator's one login, and exports that account's API key.
// AI-related: usr/libexec/mios/mios-owui-bootstrap-admin, usr/libexec/mios/mios-hermes-firstboot, usr/lib/mios/mios_credentials.py
use crate::{
    shared::{
        mios_credentials::{operator_load, surface_password, RANDOM_OPT_IN},
        sqlite::{first, Sqlite},
    },
    support::{at, standard_flags, Outcome},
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

fn main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-owui-bootstrap-admin", HELP, args) {
        return code;
    }
    let db = Sqlite {
        path: &path("MIOS_OWUI_DB", DB),
        wait: Duration::from_secs(5),
        limit: Some(Duration::from_secs(30)),
    };
    let verify = args.iter().any(|arg| arg == "--verify");
    let columns = match user_columns(&db) {
        Ok(columns) => columns,
        Err((code, why)) => {
            log(&why);
            return code;
        }
    };
    bootstrap(&db, &columns, verify).unwrap_or_else(|error| {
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
fn user_columns(db: &Sqlite) -> Result<Vec<String>, (i32, String)> {
    if !db.path.exists() {
        return Err((
            NOT_READY,
            format!(
                "OWUI db {} not present yet -- skipping (re-run after first OWUI start)",
                db.path.display()
            ),
        ));
    }
    let columns = db
        .write("SELECT name FROM pragma_table_info('user')")
        .map_err(|error| {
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
    let columns = first(&columns);
    if columns.iter().any(|column| column == "id") {
        Ok(columns)
    } else {
        Err((
            NOT_READY,
            "OWUI user table not ready (no columns) -- skipping".into(),
        ))
    }
}

fn bootstrap(db: &Sqlite, columns: &[String], verify: bool) -> Outcome<i32> {
    let data = operator_load()?.data;
    let who = identity(&data);
    if verify
        && find_user(db, &who.email)?
            .or(find_user(db, &who.before)?)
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
    let Some(done) = reconcile(db, columns, &who, &password)? else {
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
        db,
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
    // Open WebUI stores addresses in lower case and looks them up whatever their case.
    let before = get("identity.email").map(|email| email.trim().to_lowercase());
    let before = before.unwrap_or_else(|| "admin@mios.local".into());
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
    db: &Sqlite,
    columns: &[String],
    who: &Identity,
    password: &str,
) -> Outcome<Option<Admin>> {
    let has = |column: &str| columns.iter().any(|have| have == column);
    let mut found = None;
    for email in [&who.email, &who.before] {
        if found.is_none() {
            found = find_user(db, email)?.map(|id| (id, email));
        }
    }
    // An account is switched off by `auth.active` in older versions and by `user.archived_at` in newer ones.
    let flag = db.write("SELECT 1 FROM pragma_table_info('auth') WHERE name='active'")?;
    let (set, name, value) = if flag.is_empty() {
        ("", "", "")
    } else {
        (", active=1", ", active", ", 1")
    };
    let now = chrono::Utc::now().timestamp();
    // Before the look-up: hashing is slow, and nobody may sign up between the count and the insert.
    // It takes the first 72 bytes of a longer password, as Open WebUI's sign-in does.
    let hash = text(&bcrypt::hash(password, 12)?);
    if let Some((id, email)) = found {
        let address = format!("(SELECT email FROM user WHERE id={id})");
        let restore = if has("archived_at") {
            format!("UPDATE user SET archived_at=NULL, archived_by=NULL WHERE id={id};\n")
        } else {
            String::new()
        };
        let role = if has("role") {
            format!("UPDATE user SET role='admin', updated_at={now} WHERE id={id};\n")
        } else {
            String::new()
        };
        db.write(&format!(
            "BEGIN IMMEDIATE;\n\
             UPDATE auth SET email={address}, password={hash}{set} WHERE id={id};\n\
             INSERT INTO auth (id, email, password{name}) SELECT {id}, {address}, {hash}{value} WHERE NOT EXISTS (SELECT 1 FROM auth WHERE id={id});\n\
             {role}{restore}COMMIT;\n"
        ))?;
        return Ok(Some(Admin {
            id,
            email: email.clone(),
            created: false,
        }));
    }
    let users = first(&db.write("SELECT count(*) FROM user")?).concat();
    if users != "0" {
        log(&format!(
            "OWUI has {users} user(s), none matching the configured admin -- leaving as-is"
        ));
        return Ok(None);
    }

    log("creating first OWUI admin from configured identity and credentials");
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let auth = format!("INSERT INTO auth (id, email, password{name}) VALUES");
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
    db.write(&format!(
        "BEGIN IMMEDIATE;\n\
         INSERT INTO user ({}) VALUES ({});\n\
         {auth} ({id}, {email}, {hash}{value});\n\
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
fn export_api_key(db: &Sqlite, id: &str, out: &Path) {
    let export = || -> Outcome<()> {
        let columns = first(&db.write("SELECT name FROM pragma_table_info('api_key')")?);
        if !columns.iter().any(|column| column == "key") {
            return Ok(());
        }
        let key = first(&db.write(&format!(
            "SELECT key FROM api_key WHERE user_id={id} ORDER BY created_at DESC LIMIT 1"
        ))?)
        .concat();
        let key = usable_key(&key).ok_or("the key is not UTF-8")?;
        if key.is_empty() {
            log("no OWUI admin api_key minted yet -- skipping export (install-pipe mints it; a later boot will export)");
            return Ok(());
        }
        write_file(out, &format!("{key}\n"), 0o640, 0)?;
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

/// The first line of a stored API key, up to a NUL and without the carriage return that may end it: none of them fits
/// in a header. None for bytes that were no UTF-8.
pub(super) fn usable_key(stored: &str) -> Option<&str> {
    let key = stored.split('\0').next()?;
    let readable = !key.contains(char::REPLACEMENT_CHARACTER);
    // Not `lines`: that keeps a carriage return with no newline after it.
    let line = key.split('\n').next()?;
    readable.then(|| line.strip_suffix('\r').unwrap_or(line))
}

/// The id of the user with this address, as an SQL expression.
fn find_user(db: &Sqlite, email: &str) -> Outcome<Option<String>> {
    let rows = db.write(&format!(
        "SELECT hex(id) FROM user WHERE lower(email)=lower({0}) ORDER BY email={0} DESC LIMIT 1",
        text(email)
    ))?;
    let hex = first(&rows).pop();
    Ok(hex.map(|hex| format!("CAST(X'{hex}' AS TEXT)")))
}

/// A text value for SQL. Hex keeps any content inside its own literal, and out of any error.
fn text(value: &str) -> String {
    let mut out = String::from("CAST(X'");
    for byte in value.bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out + "' AS TEXT)"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &Path) -> Sqlite<'_> {
        Sqlite {
            path,
            wait: Duration::from_millis(100),
            limit: None,
        }
    }

    /// The first column of every row, making the database when there is none.
    fn ran(path: &Path, script: &str) -> Outcome<Vec<String>> {
        Ok(first(&at(path).create(script)?))
    }

    const SCHEMA: &str = "CREATE TABLE user(id TEXT, name TEXT, email TEXT, role TEXT, updated_at INTEGER, oauth TEXT);\nCREATE TABLE auth(id TEXT, email TEXT, password TEXT, active INTEGER);\n";

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_database_gets_one_admin_and_gives_its_api_key() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("webui.db");
        let sql = |script: &str| ran(&db, script);
        assert_eq!(user_columns(&at(&db)).unwrap_err().0, NOT_READY);
        let broken = home.path().join("broken.db");
        fs::write(&broken, "no database, only text. ".repeat(99)).unwrap();
        let failed = user_columns(&at(&broken)).unwrap_err();
        assert!(
            failed.0 == 1 && failed.1.contains("not a database"),
            "{failed:?}"
        );

        sql(SCHEMA).unwrap();
        let columns = user_columns(&at(&db)).unwrap();
        let config = "identity = { username = 'Op', email = 'old@x.y' }\n\
                      owui.accounts = { enabled = true, email_domain = 'localhost' }";
        let owner = identity(&toml::from_str(config).unwrap());
        // The account from before the MiOS accounts keeps its address, whatever its id holds.
        let renamed =
            "UPDATE user SET id='u''; --', email='old@x.y', role='user';\nDELETE FROM auth;\n";
        let long = "\u{e9}".repeat(20) + &"x".repeat(60);
        let foreign = "UPDATE user SET email='other@x';\n";
        let back = "UPDATE user SET email='old@x.y';\nUPDATE auth SET active=0;\n";
        #[rustfmt::skip]
        let cases = [
            ("no user", "DELETE FROM user;\n", "it's", Some(true), "it's", "op@localhost"),
            ("the older account", renamed, "new", Some(false), "new", "old@x.y"),
            ("only a stranger", foreign, "x", None, "new", "other@x"),
            ("over 72 bytes, switched off", back, &long, Some(false), &long[..72], "old@x.y"),
        ];
        for (label, before, given, created, valid, email) in cases {
            sql(before).unwrap();
            let done = reconcile(&at(&db), &columns, &owner, given).unwrap();
            assert_eq!(done.map(|admin| admin.created), created, "{label}");
            let hash = sql("SELECT password FROM auth;\n").unwrap().concat();
            assert!(hash.starts_with("$2b$12$"), "{label}: {hash}");
            assert!(bcrypt::verify(valid, &hash).unwrap(), "{label}");
            let shorter = &valid[..valid.len() - 1];
            assert!(!bcrypt::verify(shorter, &hash).unwrap(), "{label}");
            let row = "SELECT json_array(name, u.email, role, oauth, active, u.id=a.id) FROM user u, auth a;\n";
            let expected = format!(r#"["Op","{email}","admin",null,1,1]"#);
            assert_eq!(sql(row).unwrap(), [expected], "{label}");
        }

        // Half an account would lock the operator out.
        sql("DELETE FROM user;\nDROP TABLE auth;\n").unwrap();
        let error = reconcile(&at(&db), &columns, &owner, "x").err().unwrap();
        let error = error.to_string();
        assert!(error.ends_with("no such table: auth"), "{error}");
        assert_eq!(sql("SELECT count(*) FROM user;\n").unwrap(), ["0"]);

        let out = home.path().join("k/key");
        sql("CREATE TABLE api_key(user_id TEXT, key TEXT, created_at INTEGER);\n").unwrap();
        export_api_key(&at(&db), &text("u1"), &out);
        assert!(!out.exists());
        sql("INSERT INTO api_key VALUES('u1','old',1),('u1','new',2),('u2','no',3);\n").unwrap();
        export_api_key(&at(&db), &text("u1"), &out);
        assert_eq!(fs::read_to_string(&out).unwrap(), "new\n");
        assert_eq!(mode(&out), 0o640);
        // A key that is none leaves the file alone; one with more lines or a NUL is cut there.
        for (stored, file) in [
            ("X'61FF62'", "new\n"),
            ("'sk-a'||char(13,10)||'b'", "sk-a\n"),
            ("'sk-b'||char(0)||'b'", "sk-b\n"),
            ("'sk-c'||char(13)", "sk-c\n"),
            ("char(13)", "sk-c\n"),
            ("''", "sk-c\n"),
        ] {
            sql(&format!("UPDATE api_key SET key=CAST({stored} AS TEXT)")).unwrap();
            export_api_key(&at(&db), &text("u1"), &out);
            assert_eq!(fs::read_to_string(&out).unwrap(), file, "{stored}");
        }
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
        let sql = |script: &str| ran(&db, script);
        sql(SCHEMA).unwrap();
        sql("INSERT INTO user(id,name,email,role) VALUES('a','x','old@x.y','user'),('b','x','op@localhost','user');\n").unwrap();
        let columns = user_columns(&at(&db)).unwrap();
        let taken = reconcile(&at(&db), &columns, &owner(), "new")
            .unwrap()
            .unwrap();
        assert!(!taken.created);
        assert_eq!(
            sql("SELECT id||email FROM user WHERE role='admin';\n").unwrap(),
            ["bop@localhost"]
        );
        assert_eq!(sql("SELECT email FROM auth;\n").unwrap(), ["op@localhost"]);
        assert_eq!(sql("SELECT count(*) FROM user;\n").unwrap(), ["2"]);
    }

    /// Newer versions have no `auth.active` and archive an account instead.
    #[test]
    fn a_web_ui_that_archives_accounts_gets_its_admin() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("webui.db");
        let sql = |script: &str| ran(&db, script);
        sql(
            "CREATE TABLE user(id, name, email, role, updated_at, archived_at, archived_by);
             CREATE TABLE auth(id, email, password, mfa);",
        )
        .unwrap();
        let columns = user_columns(&at(&db)).unwrap();
        for (before, created) in [
            ("", true),
            (
                "UPDATE user SET role='user', archived_at=1, archived_by='x'",
                false,
            ),
            ("DELETE FROM auth", false),
        ] {
            sql(before).unwrap();
            let done = reconcile(&at(&db), &columns, &owner(), "it's");
            assert_eq!(done.unwrap().unwrap().created, created, "{before}");
            let row = "SELECT json_array(u.email, a.email, role, archived_at, archived_by) FROM user u JOIN auth a USING(id)";
            assert_eq!(
                sql(row).unwrap(),
                [r#"["op@localhost","op@localhost","admin",null,null]"#],
                "{before}"
            );
        }
    }

    #[test]
    fn capitals_in_an_address_do_not_count() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("webui.db");
        let sql = |script: &str| ran(&db, script);
        sql(SCHEMA).unwrap();
        let columns = user_columns(&at(&db)).unwrap();
        let config = toml::from_str("identity = { username = 'Op', email = ' Op@Mios.Local' }");
        let who = identity(&config.unwrap());
        for (before, stored) in [
            ("", "op@mios.local"),
            ("UPDATE user SET email='OP@mios.local'", "OP@mios.local"),
            // The exact address wins.
            (
                "INSERT INTO user(id,email) VALUES('b','op@mios.local')",
                "op@mios.local",
            ),
        ] {
            sql(before).unwrap();
            assert!(reconcile(&at(&db), &columns, &who, "x").unwrap().is_some());
            let row = "SELECT json_array(u.email, a.email) FROM user u JOIN auth a USING(id) ORDER BY u.rowid DESC LIMIT 1";
            let expected = format!(r#"["{stored}","{stored}"]"#);
            assert_eq!(sql(row).unwrap(), [expected], "{before}");
        }
    }

    #[test]
    fn from_test_mios_cli_sqlsafety() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("webui.db");
        let sql = |script: &str| ran(&db, script);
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
        let columns = user_columns(&at(&db)).unwrap();
        for created in [true, false] {
            let done = reconcile(&at(&db), &columns, &who, "it's")
                .unwrap()
                .unwrap();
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

    #[test]
    fn a_web_ui_that_is_running_is_waited_for_and_no_error_shows_the_hash() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("webui.db");
        let db = at(&path);
        db.create(&format!("PRAGMA journal_mode=WAL; {SCHEMA}"))
            .unwrap();
        let web = rusqlite::Connection::open(&path).unwrap();
        web.execute_batch("INSERT INTO user(id, email) VALUES('u1', 'op@localhost');")
            .unwrap();
        let columns = user_columns(&db).unwrap();
        web.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let refused = || reconcile(&db, &columns, &owner(), "x").err().unwrap();
        assert_eq!(refused().to_string(), "database is locked");
        web.execute_batch("COMMIT; ALTER TABLE auth RENAME COLUMN password TO other;")
            .unwrap();
        assert_eq!(refused().to_string(), "no such column: password");
        web.execute_batch("ALTER TABLE auth RENAME COLUMN other TO password;")
            .unwrap();
        let done = reconcile(&db, &columns, &owner(), "x").unwrap().unwrap();
        assert!(!done.created);
        let count = "SELECT count(*) FROM user u JOIN auth a USING(id) WHERE role='admin'";
        assert_eq!(web.query_row(count, [], |row| row.get(0)), Ok(1));

        web.execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE;")
            .unwrap();
        let busy = user_columns(&db).unwrap_err();
        assert_eq!(busy.0, NOT_READY, "{busy:?}");
    }

    #[test]
    fn nothing_private_is_logged() {
        if env::var_os("MIOS_TEST_RUN_MAIN").is_some() {
            std::process::exit(main(&[]));
        }
        let home = tempfile::tempdir().unwrap();
        let (db, receipt) = (home.path().join("webui.db"), home.path().join("receipt"));
        let ssot = home.path().join("mios.toml");
        // The operator must have an account on this machine.
        let me = std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap();
        let me = String::from_utf8(me.stdout).unwrap();
        let host = format!(
            "owui.accounts.enabled = false\n[identity]\nusername = '{}'\n\
             email = 'PLANTED@x.y'\ndefault_password = 'planted-password'\n",
            me.trim()
        );
        fs::write(&ssot, host).unwrap();
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let run = |before: &str, code, says: &str| {
            ran(&db, before).unwrap();
            let done = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("port::mios_owui_bootstrap_admin::tests::nothing_private_is_logged")
                .env_clear()
                .env("PATH", env::var("PATH").unwrap())
                .env("HOME", home.path())
                .env("MIOS_TOML_ROOT", home.path())
                .env("MIOS_VENDOR_TOML", vendor)
                .env("MIOS_HOST_TOML", &ssot)
                .env("MIOS_OWUI_DB", &db)
                .env("MIOS_OWUI_PASSWORD_FILE", &receipt)
                .env("MIOS_OWUI_API_KEY_FILE", db.join("below-a-file"))
                .env("MIOS_TEST_RUN_MAIN", "1")
                .output()
                .unwrap();
            let all = [done.stdout, done.stderr].concat();
            let all = String::from_utf8_lossy(&all).to_lowercase();
            assert_eq!(done.status.code(), Some(code), "{says}: {all}");
            assert!(all.contains(says), "{says}: {all}");
            assert!(!all.contains("planted"), "{says}: {all}");
        };
        let schema =
            format!("{SCHEMA}CREATE TABLE api_key(user_id TEXT, key TEXT, created_at INTEGER);");
        run(&schema, 0, "admin user created");
        assert_eq!(
            ran(&db, "SELECT email FROM auth;").unwrap(),
            ["planted@x.y"]
        );
        // The key cannot be stored, which must not show it.
        let key = "INSERT INTO api_key SELECT id, 'planted-key', 1 FROM user;";
        run(key, 0, "api_key export skipped");
        run("", 0, "reconciled owui admin");
        assert_eq!(mode(&receipt), 0o600);
        let kept = fs::read_to_string(&receipt).unwrap();
        assert!(!kept.contains("planted-password"), "{kept}");
        run("DROP TABLE auth;", 1, "failed: ");
    }
}
