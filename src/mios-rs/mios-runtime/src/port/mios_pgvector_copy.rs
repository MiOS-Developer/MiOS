// AI-hint: Keeps the newest nightly dumps of this machine's own database (mios-pgvector) in the shared login database, table machine_copy, and writes one back to a file to restore a lost machine on another.
// AI-related: usr/share/mios/mios.toml [pgvector] [shared_login], usr/lib/systemd/system/mios-pgvector-copy.service, usr/lib/systemd/system/mios-pgvector-backup.service, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs, tests/test-login-db-copy.py
use crate::{
    shared::mios_db_login::{dial, shared, Shared, SHARED},
    support::{at, Outcome},
};
use chrono::{DateTime, NaiveDateTime, Utc};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf};

pub const TOOLS: &[crate::Tool] = &[("mios-pgvector-copy.py", run)];

const USAGE: &str = "\
The machine's own database stays on the machine; a copy of its nightly dump goes to the shared login database, which
every machine holds. It signs in as this machine, so it can add and remove only this machine's copies, and read all.

    mios-pgvector-copy.py store                              the newest dump of [pgvector].backup_dir (mios-pgvector-copy.service)
    mios-pgvector-copy.py list                               the copies of every machine
    mios-pgvector-copy.py restore <machine> [<time>] [<file>]
                                                             writes that machine's newest copy (or the one taken at <time>) to
                                                             a file, by default ./<machine>-mios-pgvector-<time>.sql.gz

Nothing happens while [shared_login].machines is empty. MIOS_LOGIN_FOLDER names another login folder (tests).
";
const STAMP: &str = "%Y%m%dT%H%M%SZ";

pub fn run(args: &[String]) -> i32 {
    match copies(args) {
        Ok(()) => 0,
        Err(error) => {
            match error.downcast_ref().and_then(postgres::Error::as_db_error) {
                Some(answer) => eprintln!("{answer}"),
                None => eprintln!("{error}"),
            }
            1
        }
    }
}

/// What it prints goes through `writeln!`: SIGPIPE stays ignored, or a connection that breaks would end
/// the program without a word.
fn copies(args: &[String]) -> Outcome<()> {
    let view = mios_resolver::resolve_below_user(None)?;
    if view.as_table().is_none_or(toml::Table::is_empty) {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    let folder = std::env::var("MIOS_LOGIN_FOLDER")
        .ok()
        .filter(|folder| !folder.is_empty())
        .unwrap_or_else(|| SHARED.into());
    if !is_shared(&view)? {
        writeln!(
            std::io::stdout(),
            "[shared_login].machines is empty: there is no shared database to keep copies in."
        )?;
        return Ok(());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["store"] => store(&view, &folder),
        ["list"] => list(&view, &folder),
        ["restore", machine] => restore(&view, &folder, machine, "", ""),
        ["restore", machine, when] => restore(&view, &folder, machine, when, ""),
        ["restore", machine, when, target] => restore(&view, &folder, machine, when, target),
        _ => Err(USAGE.into()),
    }
}

/// Whether there is a shared database. A value of a wrong type is an error, or the nightly copies would
/// stop without a word.
fn is_shared(view: &toml::Value) -> Outcome<bool> {
    let Some(login) = view.get("shared_login") else {
        return Ok(false);
    };
    let login = login.as_table().ok_or("[shared_login] is not a table")?;
    match login.get("machines") {
        None | Some(toml::Value::Boolean(false)) => Ok(false),
        Some(toml::Value::Table(machines)) => Ok(!machines.is_empty()),
        Some(none) if none.as_str() == Some("") => Ok(false),
        Some(none) if none.as_array().is_some_and(Vec::is_empty) => Ok(false),
        Some(_) => Err("[shared_login].machines is not a table".into()),
    }
}

fn text<'a>(view: &'a toml::Value, key: &str) -> Outcome<&'a str> {
    at(view, key)
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("{key} is not set in mios.toml").into())
}

/// The newest finished dump, named as mios-pgvector-backup.service names them, and when it was taken.
fn newest_dump(folder: &str) -> Outcome<Option<(PathBuf, DateTime<Utc>)>> {
    let name = regex::Regex::new(r"^mios-pgvector-([0-9]{8}T[0-9]{6}Z)\.sql\.gz$")?;
    let newest = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(|n| name.is_match(n)))
        .map(|entry| entry.path())
        .max();
    let Some(path) = newest else { return Ok(None) };
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    let taken = NaiveDateTime::parse_from_str(&name.replace(&file, "$1"), STAMP)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(Some((path, taken.and_utc())))
}

/// A connection as this machine to the server in charge, or, unless `writable`, to any that answers.
fn connect(view: &toml::Value, folder: &str, writable: bool) -> Outcome<Shared> {
    let (mut copy, mut why) = (None, String::new());
    for (name, link) in shared(view, folder)? {
        match dial(&link, &format!("{folder}/key")) {
            Ok(mut client) => {
                let row = client.query_one("SELECT pg_is_in_recovery()", &[])?;
                if !row.try_get::<_, bool>(0)? {
                    return Ok(client);
                }
                if !writable && copy.is_none() {
                    copy = Some(client);
                }
            }
            Err(error) => why = format!(" ({name}: {error})"),
        }
    }
    let role = if writable {
        " as the one in charge"
    } else {
        ""
    };
    copy.ok_or_else(|| format!("No machine of [shared_login].machines answers{role}{why}.").into())
}

fn store(view: &toml::Value, folder: &str) -> Outcome<()> {
    let backups = text(view, "pgvector.backup_dir")?;
    let Some((path, taken)) = newest_dump(backups)? else {
        writeln!(
            std::io::stdout(),
            "There is no dump in {backups} yet (mios-pgvector-backup.service makes them)."
        )?;
        return Ok(());
    };
    let machine = text(view, "shared_login.machine")?;
    let copies = at(view, "pgvector.copies")
        .and_then(|n| {
            let whole = n.as_float().filter(|n| n.is_finite()).map(|n| n as i64);
            whole
                .or(n.as_integer())
                .or_else(|| n.as_str()?.trim().parse().ok())
        })
        .ok_or("[pgvector].copies is not a number")?;
    let dump = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut client = connect(view, folder, true)?;
    let mut change = client.transaction()?;
    let added = change.execute(
        "INSERT INTO machine_copy (machine, taken, dump) VALUES (current_user, $1, $2) ON CONFLICT DO NOTHING",
        &[&taken, &dump],
    )?;
    let removed = change.execute(
        "DELETE FROM machine_copy WHERE machine = current_user AND taken NOT IN \
         (SELECT taken FROM machine_copy WHERE machine = current_user ORDER BY taken DESC LIMIT $1)",
        &[&copies],
    )?;
    change.commit()?;
    writeln!(
        std::io::stdout(),
        "{} ({} bytes) {} as {machine}'s copy; {removed} older {} removed, {copies} kept.",
        path.file_name().unwrap_or_default().to_string_lossy(),
        dump.len(),
        if added == 1 {
            "is stored"
        } else {
            "was stored before"
        },
        if removed == 1 { "copy" } else { "copies" },
    )?;
    Ok(())
}

fn list(view: &toml::Value, folder: &str) -> Outcome<()> {
    let rows = connect(view, folder, false)?.query(
        "SELECT machine, taken, octet_length(dump) FROM machine_copy ORDER BY machine, taken DESC",
        &[],
    )?;
    let mut out = std::io::stdout().lock();
    for row in &rows {
        let (machine, taken): (&str, DateTime<Utc>) = (row.try_get(0)?, row.try_get(1)?);
        let size: i32 = row.try_get(2)?;
        writeln!(out, "{machine}\t{}\t{size} bytes", taken.format(STAMP))?;
    }
    if rows.is_empty() {
        writeln!(out, "No machine has stored a copy yet.")?;
    }
    Ok(())
}

/// An empty `when` is the newest copy, and an empty `target` the default file.
fn restore(
    view: &toml::Value,
    folder: &str,
    machine: &str,
    when: &str,
    target: &str,
) -> Outcome<()> {
    let row = connect(view, folder, false)?.query_opt(
        "SELECT taken, dump FROM machine_copy WHERE machine = $1 \
         AND ($2 = '' OR taken = nullif($2, '')::timestamptz) ORDER BY taken DESC LIMIT 1",
        &[&machine, &when],
    )?;
    let Some(row) = row else {
        let at = if when.is_empty() {
            String::new()
        } else {
            format!(" taken at {when}")
        };
        return Err(format!("There is no copy of {machine}{at}.").into());
    };
    let (taken, dump): (DateTime<Utc>, &[u8]) = (row.try_get(0)?, row.try_get(1)?);
    let stamp = taken.format(STAMP);
    let target = if target.is_empty() {
        format!("{machine}-mios-pgvector-{stamp}.sql.gz")
    } else {
        target.to_owned()
    };
    // It holds that machine's memory.
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target)
        .and_then(|mut file| file.write_all(dump))
        .map_err(|error| format!("{target}: {error}"))?;
    writeln!(
        std::io::stdout(),
        "{target}: {machine}'s dump of {stamp}. Load it into an empty mios-pgvector with:\n  \
         gunzip -c {target} | sudo podman exec -i mios-pgvector psql -U {} -d {}",
        text(view, "pgvector.user")?,
        text(view, "pgvector.db")?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dumps_and_settings_are_read() {
        let folder = tempfile::tempdir().unwrap();
        let find = || newest_dump(folder.path().to_str().unwrap());
        assert_eq!(newest_dump("/no/such/folder").unwrap(), None);
        let add = |name: &str| fs::write(folder.path().join(name), "x").unwrap();
        for name in [
            "mios-pgvector-20261202T003000Z.sql.gz",
            "mios-pgvector-20261201T003000Z.sql.gz",
            ".mios-pgvector-20261203T003000Z.sql.partial",
            "mios-pgvector-20261204T003000Z.sql",
            "mios-pgvector-zz.sql.gz",
        ] {
            add(name);
        }
        let (path, taken) = find().unwrap().unwrap();
        assert!(path.ends_with("mios-pgvector-20261202T003000Z.sql.gz"));
        assert_eq!(taken.to_rfc3339(), "2026-12-02T00:30:00+00:00");
        add("mios-pgvector-99999999T999999Z.sql.gz");
        assert!(find().is_err());

        // Only a missing or empty list of machines means none.
        for (config, expected) in [
            ("", Some(false)),
            ("[shared_login]", Some(false)),
            ("[shared_login.machines]", Some(false)),
            ("[shared_login]\nmachines = ''", Some(false)),
            ("[shared_login.machines]\na = '::1'", Some(true)),
            ("[shared_login]\nmachines = 'a'", None),
            ("[shared_login]\nmachines = ['a']", None),
            ("shared_login = 3", None),
        ] {
            let view = toml::from_str(config).unwrap();
            assert_eq!(is_shared(&view).ok(), expected, "{config}");
        }
    }
}
