// AI-hint: Keeps the newest nightly dumps of this machine's own database (mios-pgvector) in the shared login database, in pieces with a checksum (tables machine_copy and machine_copy_chunk), and writes one back to a file to restore a lost machine on another.
// AI-related: usr/share/mios/mios.toml [pgvector] [shared_login], usr/lib/systemd/system/mios-pgvector-copy.service, usr/lib/systemd/system/mios-pgvector-backup.service, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs, src/mios-rs/mios-tests/src/database_and_storage/login.rs
use crate::{
    shared::mios_db_login::{dial, shared, Shared, SHARED},
    support::{at, Outcome},
};
use chrono::{DateTime, NaiveDateTime, Utc};
use postgres::{IsolationLevel, Transaction};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};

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
/// The size of every row of machine_copy_chunk but a copy's last.
const BLOCK: usize = 1 << 20;
/// A copy from before the pieces has its dump in the row itself, and no checksum.
const INFO: &str =
    "SELECT taken, coalesce(total_bytes, octet_length(dump)), sha256 FROM machine_copy WHERE machine = $1";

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
        let reached = || -> Outcome<(Shared, bool)> {
            let mut client = dial(&link, &format!("{folder}/key"))?;
            let row = client.query_one(
                "SELECT current_setting('transaction_read_only') = 'on'",
                &[],
            )?;
            Ok((client, row.try_get(0)?))
        };
        match reached() {
            Ok((client, false)) => return Ok(client),
            Ok((client, true)) if !writable && copy.is_none() => copy = Some(client),
            Ok(_) => {}
            Err(error) => why = format!(" ({name}: {error})"),
        }
    }
    copy.ok_or_else(|| format!("No eligible shared login database is available{why}.").into())
}

struct Copy {
    taken: DateTime<Utc>,
    size: i64,
    sha256: Option<Vec<u8>>,
}

impl Copy {
    fn of(row: &postgres::Row) -> Outcome<Copy> {
        Ok(Copy {
            taken: row.try_get(0)?,
            size: row.try_get(1)?,
            sha256: row.try_get(2)?,
        })
    }
}

/// Reads a copy piece by piece into `out` and returns its checksum. An error when it is not whole.
fn stream(
    db: &mut Transaction,
    machine: &str,
    copy: &Copy,
    mut out: Option<&mut dyn Write>,
) -> Outcome<Vec<u8>> {
    let taken = &copy.taken;
    let block = BLOCK as i64;
    let sql = if copy.sha256.is_some() {
        let count = "SELECT count(*) FROM machine_copy_chunk WHERE machine = $1 AND taken = $2";
        let count: i64 = db.query_one(count, &[&machine, taken])?.try_get(0)?;
        if count != (copy.size + block - 1) / block {
            return Err("invalid chunk count".into());
        }
        "SELECT payload FROM machine_copy_chunk WHERE machine = $1 AND taken = $2 AND ordinal = $3"
    } else {
        // For each piece of a large compressed value PostgreSQL may have to unpack all that is before it.
        "SELECT substring(dump FROM ($3::bigint * 1048576 + 1)::int FOR 1048576) FROM machine_copy \
         WHERE machine = $1 AND taken = $2 \
         AND (octet_length(dump) <= 1048576 OR pg_column_compression(dump) IS NULL)"
    };
    let sql = db.prepare(sql)?;
    let mut digest = Sha256::new();
    for ordinal in 0..(copy.size + block - 1) / block {
        let row = db.query_opt(&sql, &[&machine, taken, &ordinal])?;
        let part: Option<&[u8]> = row.as_ref().map(|row| row.try_get(0)).transpose()?;
        let part = part
            .filter(|part| part.len() as i64 == block.min(copy.size - ordinal * block))
            .ok_or("incomplete copy or large compressed legacy bytea requiring offline recovery")?;
        digest.update(part);
        if let Some(out) = &mut out {
            out.write_all(part)?;
        }
    }
    let digest = digest.finalize().to_vec();
    if copy.sha256.as_ref().is_some_and(|sum| *sum != digest) {
        return Err("machine copy digest mismatch".into());
    }
    Ok(digest)
}

fn store(view: &toml::Value, folder: &str) -> Outcome<()> {
    let backups = text(view, "pgvector.backup_dir")?;
    let Some((path, taken)) = newest_dump(backups)? else {
        writeln!(std::io::stdout(), "There is no dump in {backups} yet.")?;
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
    let bad = |error: std::io::Error| format!("{}: {error}", path.display());
    let mut dump = fs::File::open(&path).map_err(bad)?;
    let size = dump.metadata().map_err(bad)?.len() as i64;
    if copies.min(size) < 1 {
        return Err("empty dump or invalid retention".into());
    }
    let mut client = connect(view, folder, true)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut dump, &mut digest).map_err(bad)?;
    let digest = digest.finalize().to_vec();
    dump.rewind().map_err(bad)?;

    let mut change = client.transaction()?;
    // The session keeps the lock until it ends, so the removal below is under it too.
    let me = "SELECT current_user::text, pg_advisory_lock(hashtextextended(current_user::text, 0))";
    if change.query_one(me, &[])?.try_get::<_, &str>(0)? != machine {
        return Err("wrong machine identity".into());
    }
    let added = change.execute(
        "INSERT INTO machine_copy (machine, taken, copy_version, total_bytes, sha256) \
         VALUES (current_user, $1, 2, $2, $3) ON CONFLICT DO NOTHING",
        &[&taken, &size, &digest],
    )?;
    if added == 1 {
        let add = change.prepare(
            "INSERT INTO machine_copy_chunk (machine, taken, ordinal, payload) VALUES (current_user, $1, $2, $3)",
        )?;
        let (mut left, mut ordinal) = (size as usize, 0i64);
        while left > 0 {
            let mut part = vec![0; left.min(BLOCK)];
            dump.read_exact(&mut part).map_err(bad)?;
            change.execute(&add, &[&taken, &ordinal, &part])?;
            left -= part.len();
            ordinal += 1;
        }
        if dump.read(&mut [0]).map_err(bad)? > 0 {
            return Err("dump grew during transfer".into());
        }
    }
    // What is there now, also from before, has to be this dump.
    let row = change.query_opt(&format!("{INFO} AND taken = $2"), &[&machine, &taken])?;
    let there = row.as_ref().map(Copy::of).transpose()?;
    let same = match &there {
        Some(there) if there.size == size => stream(&mut change, machine, there, None)? == digest,
        _ => false,
    };
    if !same {
        return Err("conflicting machine copy".into());
    }
    change.commit()?;
    let removed = client.execute(
        "DELETE FROM machine_copy WHERE machine = current_user AND taken NOT IN \
         (SELECT taken FROM machine_copy WHERE machine = current_user ORDER BY taken DESC LIMIT $1)",
        &[&copies],
    )?;
    writeln!(
        std::io::stdout(),
        "{} ({size} bytes) {} as {machine}'s copy; {removed} older copies removed, {copies} kept.",
        path.file_name().unwrap_or_default().to_string_lossy(),
        if added == 1 {
            "is stored"
        } else {
            "was stored before"
        },
    )?;
    Ok(())
}

fn list(view: &toml::Value, folder: &str) -> Outcome<()> {
    let rows = connect(view, folder, false)?.query(
        "SELECT machine, taken, coalesce(total_bytes, octet_length(dump)) FROM machine_copy ORDER BY machine, taken DESC",
        &[],
    )?;
    let mut out = std::io::stdout().lock();
    for row in &rows {
        let (machine, taken): (&str, DateTime<Utc>) = (row.try_get(0)?, row.try_get(1)?);
        let size: i64 = row.try_get(2)?;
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
    let mut client = connect(view, folder, false)?;
    let read = client.build_transaction().read_only(true);
    let mut read = read
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()?;
    let newest = format!(
        "{INFO} AND ($2 = '' OR taken = nullif($2, '')::timestamptz) ORDER BY taken DESC LIMIT 1"
    );
    let Some(row) = read.query_opt(&newest, &[&machine, &when])? else {
        return Err(format!("There is no copy of {machine}.").into());
    };
    let copy = Copy::of(&row)?;
    let stamp = copy.taken.format(STAMP);
    let target = if target.is_empty() {
        format!("{machine}-mios-pgvector-{stamp}.sql.gz")
    } else {
        target.to_owned()
    };
    let parent = match Path::new(&target).parent() {
        Some(parent) if parent != Path::new("") => parent,
        _ => Path::new("."),
    };
    // Only its owner reads it: it holds that machine's memory. It gets its name once it is whole.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    stream(&mut read, machine, &copy, Some(&mut file))?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&target)
        .map_err(|error| format!("{target}: {}", error.error))?;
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
