// AI-hint: Two PostgreSQL (mios-pgvector) tools: a compressed snapshot of the database with old ones purged, and the server's files for who may connect and what they may do, from [pgvector.signin].
// AI-related: usr/libexec/mios/db/mios-backup-pgvector.py, usr/libexec/mios/db/mios-db-signin.py, usr/share/mios/mios.toml [pgvector.signin], usr/lib/systemd/system/mios-backup-pgvector.service, usr/share/containers/systemd/mios-pgvector.container
use crate::{
    shared::mios_db_login,
    support::{at, run, Outcome},
};
use base64::Engine;
use mios_resolver::{layers, merge, terminal_tuis::is_installed};
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{chown, DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-backup-pgvector.py", backup_main),
    ("mios-db-signin.py", signin_main),
];

const BACKUP_USAGE: &str = "\
usage: mios-backup-pgvector.py [-h] [--db DB] [--host HOST] [--port PORT]
                               [--user USER] [--container CONTAINER]
                               [--output-dir OUTPUT_DIR]
                               [--retention-days RETENTION_DAYS] [--mock]
";
const BACKUP_HELP: &str = "
MiOS pgvector zstd backup engine

options:
  -h, --help            show this help message and exit
  --db DB               Database name
  --host HOST           PostgreSQL host
  --port PORT           PostgreSQL port
  --user USER           PostgreSQL user
  --container CONTAINER
                        Podman container fallback when host pg_dump is absent
  --output-dir OUTPUT_DIR
                        Backup storage directory
  --retention-days RETENTION_DAYS
                        Retention period in days
  --mock                Generate mock snapshot for testing
";

struct Backup {
    db: String,
    host: String,
    port: i64,
    user: String,
    container: String,
    output_dir: String,
    retention_days: i64,
    mock: bool,
}

impl Backup {
    fn from_environment() -> Outcome<Self> {
        let login = mios_db_login::login()?;
        let container = std::env::var("MIOS_PGVECTOR_CONTAINER").unwrap_or_default();
        Ok(Backup {
            db: login.dbname,
            host: login.host,
            port: login.port.into(),
            user: login.user,
            container: if container.is_empty() {
                "mios-pgvector".into()
            } else {
                container
            },
            output_dir: "/var/lib/mios/backups/pgvector".into(),
            retention_days: 7,
            mock: false,
        })
    }

    fn parse(&mut self, args: &[String]) -> Result<(), String> {
        let number = |name: &str, value: &str| {
            let parsed = value.trim().parse::<i64>();
            parsed.map_err(|_| format!("argument {name}: invalid int value: '{value}'"))
        };
        let mut rest = args.iter().map(String::as_str);
        while let Some(arg) = rest.next() {
            if arg == "--mock" {
                self.mock = true;
                continue;
            }
            let (name, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(name, value)| (name, Some(value)));
            let mut value = || {
                let plain = |v: &&str| !v.starts_with('-') || v.parse::<f64>().is_ok();
                inline
                    .or_else(|| rest.next().filter(plain))
                    .ok_or_else(|| format!("argument {name}: expected one argument"))
            };
            match name {
                "--db" => self.db = value()?.into(),
                "--host" => self.host = value()?.into(),
                "--port" => self.port = number(name, value()?)?,
                "--user" => self.user = value()?.into(),
                "--container" => self.container = value()?.into(),
                "--output-dir" => self.output_dir = value()?.into(),
                "--retention-days" => self.retention_days = number(name, value()?)?,
                _ => return Err(format!("unrecognized arguments: {arg}")),
            }
        }
        Ok(())
    }

    fn dump_command(&self) -> Command {
        let host_has_it = is_installed("pg_dump");
        let mut dump = Command::new(if host_has_it { "pg_dump" } else { "podman" });
        if !host_has_it {
            dump.args(["exec", &self.container, "pg_dump"]);
        }
        dump.args(["-h", &self.host, "-p", &self.port.to_string()]);
        dump.args(["-U", &self.user]);
        if !host_has_it {
            dump.arg("--no-password");
        }
        dump.args(["-d", &self.db, "--clean", "--if-exists"]);
        dump
    }

    fn write_snapshot(&self) -> Outcome<PathBuf> {
        let folder = Path::new(&self.output_dir);
        if !folder.is_dir() {
            return Err("backup directory is not provisioned by tmpfiles".into());
        }
        let stamp = chrono::Utc::now().format("%Y%m%d_%H%M%SZ");
        let target = folder.join(format!("{}_backup_{stamp}.sql.zst", self.db));
        if self.mock {
            fs::write(
                &target,
                b"MOCK_ZSTD_POSTGRES_PGVECTOR_DUMP_DATA\x28\xb5\x2f\xfd",
            )?;
            return Ok(target);
        }
        if !is_installed("zstd") || !(is_installed("pg_dump") || is_installed("podman")) {
            return Err(
                "zstd and either pg_dump or podman binary are required on system PATH".into(),
            );
        }
        let mut zstd = Command::new("zstd");
        // `miosd stateful-backup` sends this folder to another machine, so only a whole dump may get the name.
        let partial = target.with_extension("zst.partial");
        zstd.args(["-3", "--check", "-T0", "-o"]).arg(&partial);
        let done = pack(self.dump_command(), zstd);
        let done = done.and_then(|()| Ok(fs::rename(&partial, &target)?));
        if done.is_err() {
            let _ = fs::remove_file(&partial);
        }
        done.map(|()| target)
    }
}

/// Run `dump` into `zstd`; it is an error when either fails.
fn pack(mut dump: Command, mut zstd: Command) -> Outcome<()> {
    let mut dump = dump.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let plain = dump.stdout.take().ok_or("pg_dump has no output")?;
    let complaints = dump.stderr.take().ok_or("pg_dump has no error output")?;
    // Read while zstd works: a full pipe of warnings would stop the dump.
    let complaints = std::thread::spawn(move || first_of(complaints));
    let packed = zstd
        .stdin(plain)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|zstd| zstd.wait_with_output());
    drop(zstd); // it holds the dump's pipe open, and a dump without a reader must end
    let dumped = dump.wait()?;
    let complaints = complaints.join().unwrap_or_default();
    let packed = packed?;
    // zstd first: when it stops, the dump fails too, of a closed pipe and without a word.
    if !packed.status.success() {
        let why = String::from_utf8_lossy(&packed.stderr);
        return Err(format!("zstd compression failed: {why}").into());
    }
    if !dumped.success() {
        return Err(format!("pg_dump failed: {complaints}").into());
    }
    Ok(())
}

/// The start of what a program says; the rest is read and dropped.
fn first_of(mut from: impl Read) -> String {
    let mut kept = Vec::new();
    let _ = from.by_ref().take(64 << 10).read_to_end(&mut kept);
    let _ = io::copy(&mut from, &mut io::sink());
    String::from_utf8_lossy(&kept).into_owned()
}

/// Remove the snapshots older than `days`, and what an interrupted one left; returns how many.
fn purge(folder: &str, days: i64) -> io::Result<usize> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let cutoff = now.as_secs_f64() - days as f64 * 86400.0;
    let mut purged = 0;
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let old = |m: fs::Metadata| {
            m.is_file() && m.mtime() as f64 + m.mtime_nsec() as f64 / 1e9 < cutoff
        };
        let name = path.as_os_str().as_bytes();
        let ours = name.ends_with(b".sql.zst") || name.ends_with(b".sql.zst.partial");
        if ours && fs::metadata(&path).is_ok_and(old) {
            fs::remove_file(&path)?;
            purged += 1;
        }
    }
    Ok(purged)
}

fn backup_main(args: &[String]) -> i32 {
    let mut out = io::stdout();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        let _ = write!(out, "{BACKUP_USAGE}{BACKUP_HELP}");
        return 0;
    }
    let mut work = || -> Outcome<i32> {
        let mut backup = Backup::from_environment()?;
        if let Err(message) = backup.parse(args) {
            eprintln!("{BACKUP_USAGE}mios-backup-pgvector.py: error: {message}");
            return Ok(2);
        }
        let target = backup.write_snapshot()?;
        let _ = writeln!(
            out,
            "[mios-backup-pgvector] Snapshot written: {}",
            target.display()
        );
        let purged = purge(&backup.output_dir, backup.retention_days)?;
        if purged > 0 {
            let _ = writeln!(
                out,
                "[mios-backup-pgvector] Purged {purged} expired snapshots"
            );
        }
        Ok(0)
    };
    work().unwrap_or_else(|error| {
        eprintln!("[mios-backup-pgvector] Error: {error}");
        1
    })
}

const SIGNIN_USAGE: &str = "\
usage: mios-db-signin.py <folder>       mios-pgvector.service runs it at every start and reload

    pg_hba.conf, pg_ident.conf   who may connect, and as whom
    passwd                       the names of the Linux accounts, for the server's container
    roles.sql                    what each login may do
    logins                       which programs use their own login (mios_db_login.py)
    first.env                    a random password for a new database, which nothing uses afterwards
";

/// What gives every role exactly its rights, after the tables `login`, `groups` and `rights` are filled.
const GRANTS: &str = r"SELECT format('CREATE ROLE %I', role) FROM login WHERE to_regrole(role) IS NULL \gexec
SELECT format('ALTER ROLE %I %s %s', role, may, rows) FROM login \gexec
SELECT format('REVOKE ALL ON ALL %s IN SCHEMA %I FROM %I', kind, nspname, role) FROM login, unnest(ARRAY['TABLES', 'SEQUENCES']) kind, pg_namespace
  WHERE nspname IN ('public', 'mios_identity', 'mios_security') \gexec
SELECT format('REVOKE %s FROM %s', roleid::regrole, member::regrole) FROM pg_auth_members JOIN login ON member = to_regrole(role) \gexec
SELECT format('GRANT %I TO %I', role, member) FROM groups \gexec
SELECT format('GRANT %s ON %s TO %I', may, tab, role) FROM rights WHERE to_regclass(tab) IS NOT NULL \gexec
-- The numbers of new rows
SELECT DISTINCT format('GRANT USAGE ON SEQUENCE %s TO %I', objid::regclass, role) FROM rights
  JOIN pg_depend ON refobjid = to_regclass(tab) AND deptype = 'a' JOIN pg_class s ON s.oid = objid AND relkind = 'S' WHERE may LIKE '%INSERT%' \gexec
COMMIT;
";

#[derive(Deserialize)]
struct Signin {
    moved: Vec<String>,
    closed: bool,
    connections: Vec<String>,
    connections_without_proof: Vec<String>,
    /// A table, not a map: the order in mios.toml is the order in the files.
    roles: toml::Table,
}

#[derive(Deserialize)]
struct Role {
    account: Option<String>,
    services: Option<Vec<String>>,
    #[serde(default)]
    may: Vec<String>,
    #[serde(default, rename = "in")]
    groups: Vec<String>,
    with: Option<String>,
}

/// The vendor and host layers. No user layer counts here, and one that is there but broken is an error that
/// names the file and nothing in it.
fn base_view() -> Outcome<toml::Value> {
    let (vendor, vendor_d, host, host_d, ..) = layers::resolve_tier_dirs(None);
    let mut merged = toml::Table::new();
    for (file, folder) in [(vendor, vendor_d), (host, host_d)] {
        let mut drop_ins: Vec<PathBuf> = fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                let name = path.file_name().unwrap_or_default().as_bytes();
                name.ends_with(b".toml") && !name.starts_with(b".")
            })
            .collect();
        drop_ins.sort();
        for path in std::iter::once(file).chain(drop_ins) {
            if path.symlink_metadata().is_err() {
                continue;
            }
            let shown = path.display();
            if !path.is_file() {
                return Err(format!("{shown}: not a regular file").into());
            }
            let text = fs::read(&path).map_err(|e| format!("{shown}: unreadable ({e})"))?;
            let layer = std::str::from_utf8(&text).ok().and_then(|t| t.parse().ok());
            let layer = layer.ok_or_else(|| format!("{shown}: does not parse as TOML"))?;
            merge::deep_merge_table(&mut merged, layer);
        }
    }
    if merged.is_empty() {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    Ok(merged.into())
}

/// The passwd records of those of `accounts` that exist. A static binary cannot ask the name services
/// itself, and getent can.
fn records(accounts: &[&str]) -> Outcome<Vec<Vec<String>>> {
    let done = run(
        &[&["getent", "passwd", "--"], accounts].concat(),
        None,
        None,
    )
    .map_err(|e| format!("getent: {e}"))?;
    if !matches!(done.code, 0 | 2) {
        return Err(format!("getent passwd failed with status {}", done.code).into());
    }
    let text = String::from_utf8(done.stdout)?;
    let split = |line: &str| line.split(':').map(str::to_owned).collect::<Vec<_>>();
    // getent also takes a number for an account, so only the name counts.
    Ok(text
        .lines()
        .map(split)
        .filter(|record| record.len() >= 4 && accounts.contains(&record[0].as_str()))
        .collect())
}

/// The SQL that gives every role exactly the rights in mios.toml. A table that does not exist yet is left out.
fn rights(roles: &[(&str, &Role)]) -> String {
    let table = |name: &str, columns: &str, rows: Vec<[&str; 3]>, width: usize| {
        let rows: Vec<_> = rows
            .iter()
            .map(|row| format!("('{}')", row[..width].join("', '")))
            .collect();
        format!(
            "CREATE TEMP TABLE {name} ({columns}) ON COMMIT DROP;\nINSERT INTO {name} VALUES\n  {};\n",
            rows.join(",\n  ")
        )
    };
    let login = roles.iter().map(|(name, role)| {
        let may = role.account.as_ref().map_or("NOLOGIN", |_| "LOGIN");
        [*name, may, role.with.as_deref().unwrap_or("NOBYPASSRLS")]
    });
    let groups = roles
        .iter()
        .flat_map(|(name, role)| role.groups.iter().map(|group| [group.as_str(), *name, ""]));
    let given = roles.iter().flat_map(|(name, role)| {
        role.may.iter().flat_map(move |text| {
            let (may, tables) = text.split_once(" ON ").unwrap_or((text, ""));
            tables.split(", ").map(move |table| [*name, may, table])
        })
    });
    [
        "\\set ON_ERROR_STOP on\nBEGIN;\nREVOKE CREATE ON SCHEMA public FROM PUBLIC;\n",
        &table(
            "login",
            "role text, may text, rows text",
            login.collect(),
            3,
        ),
        &table("groups", "role text, member text", groups.collect(), 2),
        &table(
            "rights",
            "role text, may text, tab text",
            given.collect(),
            3,
        ),
        GRANTS,
    ]
    .concat()
}

/// Write the server's files into `folder` and return the user and group number of its account.
fn write_files(view: &toml::Value, folder: &Path) -> Outcome<(u32, u32)> {
    let text = |dotted: &str| {
        at(view, dotted)
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{dotted} is not set in mios.toml"))
    };
    let (admin, server) = (text("pgvector.user")?, text("services.pgvector.user")?);
    let operator = text("identity.username")?;
    let signin: Signin = at(view, "pgvector.signin")
        .ok_or("[pgvector.signin] is not set in mios.toml")?
        .clone()
        .try_into()
        .map_err(|e| format!("[pgvector.signin]: {e}"))?;
    let mut roles = Vec::new();
    for (name, role) in &signin.roles {
        let mut role: Role = role
            .clone()
            .try_into()
            .map_err(|e| format!("[pgvector.signin.roles].{name}: {e}"))?;
        if role.account.as_deref() == Some("operator") {
            role.account = Some(operator.into());
        }
        roles.push((name.as_str(), role));
    }

    let mut hba = signin.connections;
    if !signin.closed {
        hba.extend(signin.connections_without_proof);
    }
    let mut ident = ["root", server].map(|a| format!("mios  {a}  all")).to_vec();
    let mut accounts = vec!["root", server];
    let mut logins = Vec::new();
    let every_program = ["*".to_owned()];
    for (name, role) in &roles {
        let Some(account) = role.account.as_deref() else {
            continue;
        };
        accounts.push(account);
        ident.push(format!("mios  {account}  {name}"));
        if signin.closed || signin.moved.iter().any(|moved| moved == name) {
            let services = role.services.as_deref().unwrap_or(&every_program);
            logins.extend(services.iter().map(|s| format!("{account} {s} {name}")));
        }
    }
    let mut seen = std::collections::HashSet::new();
    accounts.retain(|account| seen.insert(*account));
    let known = records(&accounts)?;
    let find = |account: &str| known.iter().find(|record| record[0] == account);
    let mut people = Vec::new();
    for account in accounts {
        match find(account) {
            Some(r) => people.push(format!("{}:x:{}:{}::/:/usr/sbin/nologin", r[0], r[2], r[3])),
            None => {
                eprintln!("This machine has no account {account}, so its programs cannot connect.")
            }
        }
    }
    let others: Vec<_> = roles
        .iter()
        .filter(|(name, _)| *name != admin)
        .map(|(name, role)| (*name, role))
        .collect();
    let mut sql = rights(&others);
    if signin.closed {
        sql += &format!("ALTER ROLE \"{admin}\" PASSWORD NULL;\n");
    }
    let mut secret = [0; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut secret)?;
    let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret);

    for (name, lines) in [
        ("pg_hba.conf", hba),
        ("pg_ident.conf", ident),
        ("passwd", people),
        ("roles.sql", vec![sql]),
        ("logins", logins),
        ("first.env", vec![format!("POSTGRES_PASSWORD={secret}")]),
    ] {
        // In place, not replaced: the container has passwd mounted as a single file.
        let path = folder.join(name);
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(if name == "first.env" { 0o600 } else { 0o644 })
            .open(&path)
            .and_then(|mut file| file.write_all((lines.join("\n") + "\n").as_bytes()))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let owner = find(server).ok_or_else(|| format!("the server's account {server} is missing"))?;
    Ok((owner[2].parse()?, owner[3].parse()?))
}

fn signin_main(args: &[String]) -> i32 {
    let folder = match args {
        [folder] if !folder.is_empty() && !folder.starts_with('-') => Path::new(folder),
        _ => {
            eprintln!("{SIGNIN_USAGE}");
            return 1;
        }
    };
    let work = || -> Outcome<()> {
        let (uid, gid) = write_files(&base_view()?, folder)?;
        let socket = folder.join("socket"); // the only place the server may write
        if !socket.exists() {
            fs::DirBuilder::new()
                .mode(0o755)
                .create(&socket)
                .and_then(|()| chown(&socket, Some(uid), Some(gid)))
                .map_err(|e| format!("{}: {e}", socket.display()))?;
        }
        Ok(())
    };
    work().map_or_else(
        |error| {
            eprintln!("mios-db-signin: {error}");
            1
        },
        |()| 0,
    )
}

/// The tables `statements` use, each of which `role` must have the right to use so; for the tests of the
/// programs that sign in with that role.
#[cfg(test)]
pub fn allowed(role: &str, statements: &str) -> Vec<String> {
    let settings = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../usr/share/mios/mios.toml"
    );
    let settings = fs::read_to_string(settings).unwrap();
    let view = toml::Value::Table(settings.parse().unwrap());
    let roles = at(&view, "pgvector.signin.roles").unwrap();
    allowed_by(roles.as_table().unwrap(), role, statements)
}

#[cfg(test)]
fn allowed_by(roles: &toml::Table, role: &str, statements: &str) -> Vec<String> {
    use std::collections::BTreeSet;
    fn has(roles: &toml::Table, name: &str) -> BTreeSet<String> {
        let Some(role) = roles.get(name) else {
            return BTreeSet::new(); // PostgreSQL's own
        };
        let role: Role = role.clone().try_into().unwrap();
        let columns = regex::Regex::new(r"\([^)]*\)").unwrap();
        let mut found = BTreeSet::new();
        for (may, tables) in role.may.iter().filter_map(|text| text.split_once(" ON ")) {
            for verb in columns.replace_all(may, "").split(',') {
                let row = |table| format!("{} {table}", verb.trim());
                found.extend(tables.split(", ").map(row));
            }
        }
        found.extend(role.groups.iter().flat_map(|group| has(roles, group)));
        found
    }
    let schema = include_str!("../../../../../usr/share/mios/postgres/schema-init.sql");
    let rights = has(roles, role);
    let verbs = r"\b(FROM|JOIN|INSERT\s+INTO|UPDATE|DELETE\s+FROM)\s+(\w+)";
    let mut used = BTreeSet::new();
    for found in regex::Regex::new(verbs).unwrap().captures_iter(statements) {
        if schema.contains(&format!("CREATE TABLE IF NOT EXISTS {} ", &found[2])) {
            let verb = found[1].split_whitespace().next().unwrap();
            let verb = verb.replace("FROM", "SELECT").replace("JOIN", "SELECT");
            if verb == "DELETE" {
                // Its WHERE reads the table.
                used.insert(format!("SELECT {}", &found[2]));
            }
            used.insert(format!("{verb} {}", &found[2]));
        }
    }
    let missing: Vec<_> = used.difference(&rights).collect();
    assert!(missing.is_empty(), "{role} may not {missing:?}");
    used.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_are_written_packed_and_purged() {
        let root = tempfile::tempdir().unwrap();
        let mut backup = Backup {
            db: "mios".into(),
            host: "localhost".into(),
            port: 8600,
            user: "mios".into(),
            container: "mios-pgvector".into(),
            output_dir: root.path().join("a/b").to_string_lossy().into_owned(),
            retention_days: 7,
            mock: true,
        };
        // tmpfiles makes the folder; a dump anywhere else would not be sent or purged.
        let missing = backup.write_snapshot().unwrap_err().to_string();
        assert_eq!(missing, "backup directory is not provisioned by tmpfiles");
        assert!(!root.path().join("a").exists());
        fs::create_dir_all(&backup.output_dir).unwrap();
        let target = backup.write_snapshot().unwrap();
        let name = target.file_name().unwrap().to_str().unwrap();
        assert!(regex::Regex::new(r"^mios_backup_\d{8}_\d{6}Z\.sql\.zst$")
            .unwrap()
            .is_match(name));
        assert!(fs::metadata(&target).unwrap().len() > 10);
        let folder = target.parent().unwrap();
        let eight_days_ago = SystemTime::now() - std::time::Duration::from_secs(8 * 86400);
        for old in ["old.sql.zst", "old.sql.zst.partial", "old.txt"] {
            let file = fs::File::create(folder.join(old)).unwrap();
            file.set_modified(eight_days_ago).unwrap();
        }
        fs::create_dir(folder.join("folder.sql.zst")).unwrap();
        assert_eq!(purge(&backup.output_dir, 7).unwrap(), 2);
        assert!(!folder.join("old.sql.zst").exists() && folder.join("old.txt").exists());
        assert_eq!(purge(&backup.output_dir, -1).unwrap(), 1);
        assert!(!target.exists() && folder.join("folder.sql.zst").is_dir());
        assert!(purge("/no/such", 7).is_err());
        backup.output_dir.clear();
        assert!(backup.write_snapshot().is_err());

        let sh = |script: &str| {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        };
        let much = "head -c 300000 /dev/zero";
        for (dump, zstd, want) in [
            (&format!("{much} >&2; {much}")[..], "cat", Ok(())),
            (
                "echo no >&2; exit 1",
                "cat",
                Err("pg_dump failed: no\n".to_owned()),
            ),
            (
                much,
                "echo full >&2; exit 1",
                Err("zstd compression failed: full\n".to_owned()),
            ),
        ] {
            let done = pack(sh(dump), sh(zstd)).map_err(|e| e.to_string());
            assert_eq!(done, want, "{dump} | {zstd}");
        }
        assert!(pack(Command::new("yes"), Command::new("/no/such")).is_err());

        let mut parse = |line: &str| {
            let args: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
            let done = backup.parse(&args);
            done.map(|()| (backup.db.clone(), backup.port, backup.retention_days))
        };
        assert_eq!(
            parse("--db=x --port 5 --retention-days -1 --mock"),
            Ok(("x".to_owned(), 5, -1))
        );
        for (line, message) in [
            ("--port abc", "argument --port: invalid int value: 'abc'"),
            ("--db", "argument --db: expected one argument"),
            ("--db --mock", "argument --db: expected one argument"),
            ("--nope", "unrecognized arguments: --nope"),
        ] {
            assert_eq!(parse(line).unwrap_err(), message, "{line}");
        }
    }

    const VIEW: &str = r#"
        identity.username = "daemon"
        services.pgvector.user = "root"
        [pgvector]
        user = "mios"
        [pgvector.signin]
        moved = ["m_b"]
        closed = false
        connections = ["local  all  all  peer  map=mios"]
        connections_without_proof = ["host all all ::1/128 trust"]
        [pgvector.signin.roles]
        mios = { account = "root" }
        m_z = { may = ["SELECT, INSERT ON t1, t2", "SELECT (id, name) ON account"] }
        m_b = { account = "no-such-account", services = ["a.service", "b.service"], in = ["m_z"], with = "BYPASSRLS" }
        m_a = { account = "operator", in = ["m_z"] }
    "#;
    const TABLES: &str = "\\set ON_ERROR_STOP on
BEGIN;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
CREATE TEMP TABLE login (role text, may text, rows text) ON COMMIT DROP;
INSERT INTO login VALUES
  ('m_z', 'NOLOGIN', 'NOBYPASSRLS'),
  ('m_b', 'LOGIN', 'BYPASSRLS'),
  ('m_a', 'LOGIN', 'NOBYPASSRLS');
CREATE TEMP TABLE groups (role text, member text) ON COMMIT DROP;
INSERT INTO groups VALUES
  ('m_z', 'm_b'),
  ('m_z', 'm_a');
CREATE TEMP TABLE rights (role text, may text, tab text) ON COMMIT DROP;
INSERT INTO rights VALUES
  ('m_z', 'SELECT, INSERT', 't1'),
  ('m_z', 'SELECT, INSERT', 't2'),
  ('m_z', 'SELECT (id, name)', 'account');
SELECT format('CREATE ROLE %I', role)";

    #[test]
    fn sign_in_files_give_each_role_its_rights() {
        let made = |from: &str, to: &str| {
            let root = tempfile::tempdir().unwrap();
            let view = VIEW.replace(from, to).parse::<toml::Table>().unwrap();
            (write_files(&view.into(), root.path()), root)
        };
        let read = |root: &tempfile::TempDir, name: &str| {
            fs::read_to_string(root.path().join(name)).unwrap()
        };
        let (done, open) = made("", "");
        assert_eq!(done.unwrap(), (0, 0));
        let (_, closed) = made("closed = false", "closed = true");
        for (label, root, name, want) in [
            (
                "open",
                &open,
                "pg_hba.conf",
                "local  all  all  peer  map=mios\nhost all all ::1/128 trust\n",
            ),
            (
                "open",
                &open,
                "pg_ident.conf",
                "mios  root  all\nmios  root  all\nmios  root  mios\nmios  no-such-account  m_b\nmios  daemon  m_a\n",
            ),
            (
                "open",
                &open,
                "logins",
                "no-such-account a.service m_b\nno-such-account b.service m_b\n",
            ),
            (
                "closed",
                &closed,
                "pg_hba.conf",
                "local  all  all  peer  map=mios\n",
            ),
            (
                "closed",
                &closed,
                "logins",
                "root * mios\nno-such-account a.service m_b\nno-such-account b.service m_b\ndaemon * m_a\n",
            ),
        ] {
            assert_eq!(read(root, name), want, "{label} {name}");
        }
        let people = read(&open, "passwd");
        assert!(people.starts_with("root:x:0:0::/:/usr/sbin/nologin\ndaemon:x:"));
        assert_eq!(people.lines().count(), 2);
        let sql = read(&open, "roles.sql");
        assert!(sql.starts_with(TABLES), "{sql}");
        assert!(sql.ends_with("\\gexec\nCOMMIT;\n\n"), "{sql}");
        let sql = read(&closed, "roles.sql");
        assert!(sql.ends_with("COMMIT;\nALTER ROLE \"mios\" PASSWORD NULL;\n\n"));
        let secret = read(&open, "first.env");
        assert_eq!(secret.len(), "POSTGRES_PASSWORD=".len() + 43 + 1);
        let (_, again) = made("", "");
        assert_ne!(secret, read(&again, "first.env"), "the same settings");
        let mode = fs::metadata(open.path().join("first.env")).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");

        let server = r#"services.pgvector.user = "root""#;
        let (done, root) = made(server, &server.replace("root", "no-such-server"));
        assert!(done.unwrap_err().to_string().contains("no-such-server"));
        assert!(read(&root, "passwd").starts_with("root:x:0:0:"));
        let (done, root) = made("closed = false", "closed = 'no'");
        assert!(done.is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);

        // The check that other modules' tests make of their own statements.
        let used = "SELECT data FROM sys_env; SELECT 1 FROM no_table";
        assert_eq!(allowed("mios_sys_env", used), ["SELECT sys_env"]);
        for refused in ["DELETE FROM sys_env", "SELECT name FROM account"] {
            let found = std::panic::catch_unwind(|| allowed("mios_sys_env", refused));
            assert!(found.is_err(), "{refused}");
        }
        let delete = "DELETE FROM sys_env WHERE name = $1";
        let given = |verbs: &str| {
            let roles = format!("a.may = ['{verbs} ON sys_env']").parse().unwrap();
            std::panic::catch_unwind(|| allowed_by(&roles, "a", delete))
        };
        assert!(given("INSERT, DELETE").is_err());
        assert_eq!(
            given("SELECT, DELETE").unwrap(),
            ["DELETE sys_env", "SELECT sys_env"]
        );
    }
}
