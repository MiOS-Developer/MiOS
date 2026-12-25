// AI-hint: Keeps the newest nightly dumps of this machine's own database (mios-pgvector) in the shared login database, table machine_copy, and writes one back to a file to restore a lost machine on another.
// AI-related: usr/share/mios/mios.toml [pgvector] [shared_login], usr/lib/systemd/system/mios-pgvector-copy.service, usr/lib/systemd/system/mios-pgvector-backup.service, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs, tests/test-login-db-copy.py
use crate::{
    shared::mios_db_login::{shared, SHARED},
    support::{at, Outcome},
};
use chrono::{DateTime, NaiveDateTime, Utc};
use postgres::{config::SslMode, Client, Config, NoTls};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, Write},
    net::SocketAddr,
    os::{
        fd::OwnedFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            net::UnixListener,
            process::CommandExt,
        },
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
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
const PATIENCE: Duration = Duration::from_secs(3);

pub fn run(args: &[String]) -> i32 {
    let code = match copies(args) {
        Ok(()) => 0,
        Err(error) => {
            match error.downcast_ref().and_then(postgres::Error::as_db_error) {
                Some(answer) => eprintln!("{answer}"),
                None => eprintln!("{error}"),
            }
            1
        }
    };
    // An openssl ends by itself once its connection is closed, and says goodbye to the server first.
    // SAFETY: wait takes a null status, and every child here is an openssl of `dial`.
    while unsafe { libc::wait(std::ptr::null_mut()) } > 0 {}
    code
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
fn connect(view: &toml::Value, folder: &str, writable: bool) -> Outcome<Client> {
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

/// Opens `link`, a libpq text of `mios_db_login::shared`. The static binary has no TLS of its own, so
/// openssl carries the connection from a socket only this account reaches. It checks the server as libpq's
/// sslmode=verify-full does: the certificate is one of the file's, and it has the machine's name.
fn dial(link: &str, key: &str) -> Outcome<Client> {
    let link: HashMap<_, _> = link
        .split_whitespace()
        .map(|word| word.split_once('='))
        .collect::<Option<_>>()
        .ok_or("a name or folder has a space in it")?;
    let of = |name: &str| link.get(name).copied().unwrap_or_default();
    // Never a name that would have to be looked up.
    let address = SocketAddr::new(of("hostaddr").parse()?, of("port").parse()?);
    // As libpq: nobody else may read the key, except that root's may be readable for a group.
    let file = fs::metadata(key).map_err(|error| format!("{key}: {error}"))?;
    let others = if file.uid() == 0 { 0o037 } else { 0o077 };
    if !file.is_file() || file.mode() & others != 0 {
        return Err(format!("{key}: not a file that only its owner can read").into());
    }
    let mine = of("sslcert");
    fs::metadata(mine).map_err(|error| format!("{mine}: {error}"))?;
    let near = tempfile::tempdir()?;
    let listener = UnixListener::bind(near.path().join(".s.PGSQL.1"))?;
    let mut config = Config::new();
    config.host_path(near.path()).port(1);
    config.user(of("user")).dbname(of("dbname"));
    config.ssl_mode(SslMode::Disable);
    let (done, connected) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(config.connect(NoTls));
    });
    let stream = listener.accept()?.0;
    let mut said = tempfile::tempfile()?;
    let mut openssl = Command::new("openssl");
    // SAFETY: prctl is async-signal-safe. A kill of this program ends openssl too, also before it has a
    // connection, when it does not look at its input.
    unsafe {
        openssl.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut tunnel = openssl
        // Without -verify the checks are only reported; without -nocommands a "Q" in the data ends it.
        .args(["s_client", "-quiet", "-no_ign_eof", "-nocommands"])
        .args(["-starttls", "postgres", "-min_protocol", "TLSv1.2"])
        .args(["-verify", "9", "-verify_return_error", "-verify_quiet"])
        .args(["-no-CApath", "-no-CAstore", "-CAfile", of("sslrootcert")])
        .args(["-verify_hostname", of("host"), "-servername", of("host")])
        .args(["-cert", mine, "-key", key])
        .args(["-connect", &address.to_string()])
        .stdin(Stdio::from(OwnedFd::from(stream.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(stream)))
        .stderr(said.try_clone()?)
        .spawn()
        .map_err(|error| format!("openssl: {error}"))?;
    // It holds the socket too, and then the end of openssl would not end the connection.
    drop(openssl);
    let failed = match connected.recv_timeout(PATIENCE) {
        Ok(Ok(client)) => return Ok(client),
        Ok(Err(error)) => Some(error),
        Err(_) => None,
    };
    let _ = tunnel.kill();
    let _ = tunnel.wait();
    let Some(error) = failed else {
        return Err("no answer in time".into());
    };
    if let Some(answer) = error.as_db_error() {
        return Err(answer.to_string().into());
    }
    let mut why = String::new();
    said.rewind()?;
    said.read_to_string(&mut why)?;
    Err(reason(&why).into())
}

/// The first error openssl names: a failed check, or an entry of its error queue
/// (thread:error:code:library:function:reason:file:line:data).
fn reason(said: &str) -> String {
    let Some(line) = said.lines().find(|line| line.contains("error:")) else {
        return match said.trim() {
            "" => "the server closed the connection or has no TLS".into(),
            said => format!("the connection ended: {said}"),
        };
    };
    match line.splitn(9, ':').collect::<Vec<_>>()[..] {
        [_, "error", _, _, _, reason, _, _, data] => format!("{reason} {data}").trim().to_owned(),
        _ => line.to_owned(),
    }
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
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn dumps_settings_and_links_are_read_and_failures_have_a_short_reason() {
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

        // An address is never a name, and nothing is left out.
        for (link, expected) in [
            ("hostaddr=localhost port=1", "invalid IP address syntax"),
            (
                "hostaddr=::1 port=1",
                "/no/key: No such file or directory (os error 2)",
            ),
            (
                "hostaddr=::1 port=1 user=a b",
                "a name or folder has a space in it",
            ),
        ] {
            let error = dial(link, "/no/key").err().unwrap().to_string();
            assert_eq!(error, expected, "{link}");
        }
        for (said, expected) in [
            (
                "40C7:error:8000006F:system library:BIO_connect:Connection refused:../b.c:114:calling connect()\nconnect:errno=111\n",
                "Connection refused calling connect()",
            ),
            (
                "depth=0 CN = a\nverify error:num=62:hostname mismatch\n40C7:error:0A000086:x\n",
                "verify error:num=62:hostname mismatch",
            ),
            ("write:errno=104\n", "the connection ended: write:errno=104"),
            ("", "the server closed the connection or has no TLS"),
        ] {
            assert_eq!(reason(said), expected, "{said}");
        }
    }

    fn certificate(folder: &std::path::Path, name: &str) {
        let made = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
            .args(["ec_paramgen_curve:P-256", "-nodes", "-days", "2"])
            .args(["-subj", &format!("/CN={name}"), "-addext"])
            .arg(format!("subjectAltName=DNS:{name}"))
            .args(["-addext", "basicConstraints=critical,CA:FALSE"])
            .args(["-keyout", &format!("{name}.key"), "-out", name])
            .current_dir(folder)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    /// Dials a server that has the certificate of `a` and lets in anyone who shows that of `me`.
    fn dialled(folder: &std::path::Path, host: &str, known: &str) -> Outcome<Client> {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let inner = free.local_addr().unwrap();
        drop(free);
        let mut tls = Command::new("openssl")
            .args(["s_server", "-quiet", "-naccept", "1", "-cert", "a"])
            .args(["-key", "a.key", "-CAfile", "me", "-Verify", "1"])
            .args(["-verify_return_error", "-accept", &inner.to_string()])
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (mut answers, mut asked) = (tls.stdin.take().unwrap(), tls.stdout.take().unwrap());
        let front = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = front.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut client = front.accept().unwrap().0;
            client.read_exact(&mut [0; 8]).unwrap();
            let mut server = loop {
                match TcpStream::connect(inner) {
                    Ok(server) => break server,
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            };
            client.write_all(b"S").unwrap();
            let (mut from, mut to) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut from, &mut to));
            let _ = std::io::copy(&mut server, &mut client);
        });
        std::thread::spawn(move || {
            if asked.read(&mut [0; 512]).unwrap() > 0 {
                // AuthenticationOk, ReadyForQuery
                let ready = b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I";
                answers.write_all(ready).unwrap();
                let _ = asked.read_to_end(&mut Vec::new());
            }
        });
        let at = |name: &str| folder.join(name).to_str().unwrap().to_owned();
        let link = format!(
            "host={host} hostaddr=127.0.0.1 port={port} dbname=login user=me sslmode=verify-full \
             sslcert={} sslrootcert={}",
            at("me"),
            at(known)
        );
        let client = dial(&link, &at("me.key"));
        let _ = tls.kill();
        let _ = tls.wait();
        client
    }

    #[test]
    fn only_a_known_server_with_the_right_name_is_talked_to() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        certificate(folder, "a");
        certificate(folder, "me");
        let refused = |host, known| dialled(folder, host, known).err().unwrap().to_string();
        assert!(dialled(folder, "a", "a").is_ok());
        assert_eq!(refused("b", "a"), "verify error:num=62:hostname mismatch");
        assert!(refused("a", "me").starts_with("verify error:num=18:"));
        let key = folder.join("me.key");
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(refused("a", "a").ends_with("not a file that only its owner can read"));
    }
}
