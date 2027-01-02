// AI-hint: Tests of PostgreSQL upkeep, backups and logs.
// AI-related: src/mios-rs/mios-tests/src/database_and_storage.rs, usr/libexec/mios/mios-pgvector-major-upgrade, usr/libexec/mios/mios-pg-query, usr/libexec/mios/mios-cache-clear, tools/lib/userenv.sh
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::fs::symlink,
    path::Path,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

pub(super) const CASES: &[Case] = &[
    (
        "a PostgreSQL major upgrade never loses the old cluster",
        major_upgrade,
    ),
    (
        "valkey moves data aside only when its check calls it damaged",
        valkey_damage,
    ),
    (
        "PostgreSQL leaves loopback only with a password of its own",
        off_loopback,
    ),
    (
        "the backup and embedding units are confined and take the port from the settings",
        confined_units,
    ),
    ("no PostgreSQL probe has a fixed address", probe_addresses),
    (
        "index tuning needs a measurement and the shipped major",
        tuning,
    ),
    ("the overlay sync service keeps running", overlay_sync),
    ("only real journal errors become rows", journal_rows),
    (
        "the journal continues behind the last stored line",
        journal_cursor,
    ),
    ("a repeated journal line is embedded once", journal_flood),
    (
        "a journal line that is not surely stored is not skipped",
        journal_failures,
    ),
    (
        "the journal stream keeps a batch until the database takes it",
        journal_retry,
    ),
    ("SQL values travel apart from the SQL", bound_values),
    (
        "a PostgreSQL connection has a time limit and no password",
        connection_limits,
    ),
    (
        "clearing the cache empties only its own tables",
        cache_clear,
    ),
];

fn major_upgrade() -> Check {
    let tools = tempfile::tempdir()?;
    for tool in ["bash", "tr", "date", "mv", "rm", "chown", "chmod"] {
        let found = ["/usr/bin", "/bin"].map(|dir| Path::new(dir).join(tool));
        let found = found.iter().find(|path| path.exists()).ok_or(tool)?;
        symlink(found, tools.path().join(tool))?;
    }
    // The cluster is PostgreSQL 17; only the last field's row may move it.
    for (image, podman, before, message, moved) in [
        ("pg17", "dumps", "", "", false),
        ("pg17", "dumps", "old dump", "clearing the spent", false),
        ("latest", "dumps", "", "no pgNN major", false),
        ("pg16", "dumps", "", "downgrade is not supported", false),
        ("pg18", "no-image", "", "not touching the data dir", false),
        ("pg18", "fails", "", "cluster failed", false),
        ("pg18", "empty", "", "cluster was empty", false),
        ("pg18", "", "", "podman not on PATH", false),
        ("pg18", "dumps", "", "old cluster kept at", true),
    ] {
        let what = format!("{image} {podman} {before}");
        let dir = tempfile::tempdir()?;
        let cluster = dir.path().join("data/pgdata");
        write(&cluster.join("PG_VERSION"), "17\n");
        write(&cluster.join("base.dat"), "the data");
        let done = upgrade(dir.path(), tools.path(), image, podman, before)?;
        has(&done, &[message]).map_err(|e| format!("{what}: {e}\n{done}"))?;
        let restore = fs::read_to_string(dir.path().join("restore.sql"))?;
        let kept = if moved {
            assert!(!cluster.exists(), "{what}");
            assert!(restore.contains("DROP TABLE IF EXISTS"), "{restore}");
            let mut beside = fs::read_dir(dir.path())?.flatten().map(|e| e.path());
            beside
                .find(|path| path.to_string_lossy().contains("/data.pg17."))
                .ok_or("the old cluster is gone")?
        } else {
            assert_eq!(restore, "", "{what}");
            cluster
        };
        assert_eq!(fs::read_to_string(kept.join("base.dat"))?, "the data");
        assert_eq!(fs::read_to_string(kept.join("PG_VERSION"))?, "17\n");
    }
    let fresh = tempfile::tempdir()?;
    let done = upgrade(fresh.path(), tools.path(), "pg18", "dumps", "")?;
    has(&done, &["no existing cluster"])?;
    let left = fs::read_dir(fresh.path())?.flatten().map(|e| e.file_name());
    assert!(!left
        .into_iter()
        .any(|name| name != "restore.sql" && name != "bin"));
    Ok(())
}

/// Runs the upgrade below `dir`; `podman` says how that stand-in behaves, "" leaves it out.
fn upgrade(
    dir: &Path,
    tools: &Path,
    image: &str,
    podman: &str,
    before: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    write(&dir.join("restore.sql"), before);
    let bin = dir.join("bin");
    if !podman.is_empty() {
        let script = format!(
            "#!/bin/sh\ncase $1:{podman} in image:no-image|run:fails) exit 1 ;; \
             run:dumps) echo 'DROP TABLE IF EXISTS knowledge;' ;; esac\n"
        );
        stand_in(&bin, "podman", &script);
    }
    let done = run(repo().join("usr/libexec/mios/mios-pgvector-major-upgrade"))
        .env("PATH", format!("{}:{}", bin.display(), tools.display()))
        .env("MIOS_PGVECTOR_DATA_DIR", dir.join("data"))
        .env("MIOS_PGVECTOR_RESTORE_SQL", dir.join("restore.sql"))
        .env(
            "MIOS_PGVECTOR_IMAGE",
            format!("docker.io/pgvector/pgvector:{image}"),
        )
        .done()?;
    let all = done.out + &done.err;
    assert_eq!(done.code, 0, "{all}");
    Ok(all)
}

fn valkey_damage() -> Check {
    let unit = text("usr/lib/systemd/system/valkey.service.d/10-mios-damaged-data.conf");
    assert_eq!(unit_values(unit, "Service", "Restart"), ["on-failure"]);
    let command = unit_values(unit, "Service", "ExecStopPost")[0];
    let script = command
        .strip_prefix("/bin/sh -c '")
        .and_then(|rest| rest.strip_suffix('\''))
        .ok_or("not one shell command")?
        .replace("$$", "$");
    let program = "/usr/bin/valkey-check-rdb";
    has(&script, &[program])?;
    let script = script.replace(program, "check");
    // Runs it as systemd does after a stop, with a check that ends with `status`.
    let stop = |dir: &Path, result: &str, status: i32| -> Check {
        let done = run("/bin/sh")
            .args(["-c", &format!("check() {{ return {status}; }}; {script}")])
            .dir(dir)
            .env("SERVICE_RESULT", result)
            .done()?;
        assert_eq!((done.code, &*done.err), (0, ""), "{result} {status}");
        Ok(())
    };
    let dir = tempfile::tempdir()?;
    let read = |name: &str| fs::read_to_string(dir.path().join(name)).ok();
    let names = || fs::read_dir(dir.path()).unwrap().count();
    stop(dir.path(), "exit-code", 1)?;
    assert_eq!(names(), 0, "no data is no failure");

    write(&dir.path().join("dump.rdb"), "first");
    // A normal stop, another failure, healthy data, and a check that was killed or could not start.
    for (result, status) in [
        ("success", 1),
        ("signal", 1),
        ("exit-code", 0),
        ("exit-code", 137),
        ("exit-code", 126),
        ("exit-code", 127),
    ] {
        stop(dir.path(), result, status)?;
        let kept = (read("dump.rdb").as_deref() == Some("first"), names());
        assert_eq!(kept, (true, 1), "{result} {status}");
    }
    stop(dir.path(), "exit-code", 1)?;
    assert_eq!(read("dump.rdb.damaged").as_deref(), Some("first"));
    assert_eq!(names(), 1);
    write(&dir.path().join("dump.rdb"), "second");
    stop(dir.path(), "exit-code", 1)?;
    assert_eq!(read("dump.rdb.damaged").as_deref(), Some("second"));
    assert_eq!(read("dump.rdb.damaged.~1~").as_deref(), Some("first"));
    assert_eq!(names(), 2);
    Ok(())
}

fn off_loopback() -> Check {
    let shipped = |key| setting(&["pgvector", key]);
    assert_eq!(shipped("listen_loopback").as_bool(), Some(true));
    assert_eq!(shipped("offbox_require_password").as_bool(), Some(true));
    assert_eq!(
        shipped("backup_dir").as_str(),
        Some("/var/lib/mios/backups")
    );
    assert!(shipped("backup_keep").as_integer() >= Some(1));
    let stock = strings(shipped("default_passwords"));
    assert!(
        stock.contains(&"") && stock.contains(&"postgres"),
        "{stock:?}"
    );

    let script = text("tools/lib/userenv.sh");
    let from = script.find("case \"${MIOS_PGVECTOR_LISTEN_LOOPBACK");
    let block = &script[from.ok_or("no bind block")?..];
    let block = &block[..block.find("\n_mios_legacy_get").ok_or("no end")?];
    let list = stock.join(",");
    let bind = |loopback: &str, password: &str, required: &str| {
        run("bash")
            .args(["-c", &format!("{block}\necho \"$MIOS_PG_BIND_ADDR\"")])
            .env("MIOS_PGVECTOR_LISTEN_LOOPBACK", loopback)
            .env("MIOS_PGVECTOR_PASS", password)
            .env("MIOS_PGVECTOR_OFFBOX_REQUIRE_PASSWORD", required)
            .env("MIOS_PGVECTOR_DEFAULT_PASSWORDS", &list)
            .done()
    };
    for (loopback, password, required, address) in [
        ("", "", "", "127.0.0.1\n"),
        ("true", "s3cret-Xy", "true", "127.0.0.1\n"),
        ("false", "s3cret-Xy", "true", "0.0.0.0\n"),
        ("false", "", "false", "0.0.0.0\n"),
    ] {
        let done = bind(loopback, password, required)?;
        assert_eq!(
            (&*done.out, &*done.err),
            (address, ""),
            "{loopback} {required}"
        );
    }
    for password in stock {
        let done = bind("false", password, "")?;
        assert_eq!(done.out, "127.0.0.1\n", "{password:?}");
        has(&done.err, &["refusing"])?;
    }
    Ok(())
}

/// The texts of a setting that is one text or a list of them.
fn strings(value: &'static toml::Value) -> Vec<&'static str> {
    match value {
        toml::Value::Array(rows) => rows.iter().filter_map(toml::Value::as_str).collect(),
        one => one.as_str().into_iter().collect(),
    }
}

/// The values of KEY in a unit's settings; a repeated key is stored as KEY#2 and so on.
fn unit_setting(unit: &str, key: &str) -> Vec<&'static str> {
    let service = setting(&["units", unit, "Service"]).as_table().unwrap();
    let mine = service
        .iter()
        .filter(|(name, _)| name.split('#').next() == Some(key));
    mine.flat_map(|(_, value)| strings(value)).collect()
}

fn confined_units() -> Check {
    let fixed_port = Regex::new(r"MIOS_PORTS_PGVECTOR=\d")?;
    assert!(fixed_port.is_match("MIOS_PORTS_PGVECTOR=8600"));
    let no_write = strings(setting(&["unit_projection", "strict_no_write"]));
    assert!(!no_write.is_empty());
    for name in ["mios-pgvector-backup", "mios-embed-backfill"] {
        let unit = format!("{name}.service");
        let file = text(&format!("usr/lib/systemd/system/{unit}"));
        for from in ["file", "settings"] {
            let values = |key: &str| match from {
                "file" => unit_values(file, "Service", key),
                _ => unit_setting(&unit, key),
            };
            let what = format!("{unit} {from}");
            assert_eq!(values("ProtectSystem"), ["strict"], "{what}");
            let paths = values("ReadWritePaths").join(" ");
            let paths: Vec<_> = paths.split_whitespace().collect();
            assert!(paths.contains(&"/var/lib/mios"), "{what}: {paths:?}");
            assert!(!paths.contains(&"/") && !paths.contains(&"/etc"), "{what}");
            if name == "mios-embed-backfill" {
                assert_eq!(paths, ["/var/lib/mios"], "{what}");
                let files = values("EnvironmentFile");
                assert!(files.contains(&"-/etc/mios/install.env"), "{what}");
            } else {
                let env = values("Environment");
                assert!(
                    env.contains(&"MIOS_PORTS_PGVECTOR=${MIOS_PORTS_PGVECTOR}"),
                    "{what}: {env:?}"
                );
                assert!(!env.iter().any(|e| fixed_port.is_match(e)), "{what}");
                assert!(!fixed_port.is_match(file), "{what}");
            }
        }
        assert!(!no_write.contains(&&*unit), "{unit} does write");
        let timer = format!("{name}.timer");
        setting(&["units", &timer, "Timer"]);
        text(&format!("usr/lib/systemd/system/{timer}"));
    }
    let files = unit_setting("mios-account-sync.service", "EnvironmentFile");
    assert!(files.contains(&"-/etc/mios/install.env"), "{files:?}");
    Ok(())
}

fn probe_addresses() -> Check {
    let floats = "-h ${MIOS_NETWORK_LOOPBACK:-127.0.0.1}";
    let fixed = Regex::new(r"-h\s+\d{1,3}(\.\d{1,3}){3}")?;
    assert!(fixed.is_match("pg_isready -q -h 127.0.0.1 -p 8432"));
    assert!(!fixed.is_match(&format!("pg_isready -q {floats} -p 1")));
    for (unit, tables) in setting(&["units"]).as_table().unwrap() {
        let service = tables.get("Service").and_then(toml::Value::as_table);
        for (key, value) in service.into_iter().flatten() {
            for command in strings(value) {
                if command.contains("pg_isready") || command.contains("pg_dump") {
                    assert!(!fixed.is_match(command), "{unit} {key}: {command}");
                }
            }
        }
    }
    let probe = unit_setting("mios-sys-env-refresh.service", "ExecStartPre").join("\n");
    has(&probe, &["pg_isready", floats, "-p ${MIOS_PORTS_PGVECTOR}"])
}

fn tuning() -> Check {
    // What is wrong with the tuning table for an image.
    fn faults(tuning: &toml::Table, image: &str) -> Vec<&'static str> {
        let major = image.rsplit_once(":pg").and_then(|(_, n)| n.parse().ok());
        let set = |key: &&str| match &tuning[*key] {
            toml::Value::String(text) => !text.is_empty(),
            _ => true,
        };
        let tuned = [
            "maintenance_work_mem",
            "max_parallel_maintenance_workers",
            "max_wal_size",
            "hnsw_m",
            "hnsw_ef_construction",
        ];
        let measured = [
            "date",
            "server_version",
            "pgvector_version",
            "rows",
            "build_peak_rss_mb",
            "recall_at_10",
            "p95_ms",
            "wal_bytes_per_build",
        ];
        let known = |key: &&str| tuning["measured"].get(key).is_some();
        let checks = [
            (
                major.is_some() && tuning["image_major"].as_integer() == major,
                "major",
            ),
            (
                matches!(
                    tuning["wal_level_floor"].as_str(),
                    Some("replica" | "logical")
                ),
                "wal level",
            ),
            (
                !tuned.iter().any(set) || measured.iter().all(known),
                "not measured",
            ),
        ];
        checks.iter().filter(|c| !c.0).map(|c| c.1).collect()
    }
    let shipped = setting(&["pgvector", "tuning"]).as_table().unwrap();
    let image = setting(&["image", "sidecars", "pgvector"])
        .as_str()
        .unwrap();
    assert!(
        faults(shipped, image).is_empty(),
        "{:?}",
        faults(shipped, image)
    );
    for (key, value, image, fault) in [
        ("wal_level_floor", "minimal", image, "wal level"),
        ("max_wal_size", "8GB", image, "not measured"),
        (
            "max_wal_size",
            "",
            "docker.io/pgvector/pgvector:pg16",
            "major",
        ),
    ] {
        let mut broken = shipped.clone();
        broken.insert(key.into(), value.into());
        assert_eq!(faults(&broken, image), [fault]);
    }
    Ok(())
}

fn overlay_sync() -> Check {
    let unit = text("usr/lib/systemd/system/mios-fhs-sync.service");
    assert!(!unit_values(unit, "Unit", "Description").is_empty());
    for (section, key, value) in [
        (
            "Service",
            "ExecStart",
            "/usr/bin/miosd fhs-sync --daemon --interval 15 --root /",
        ),
        ("Service", "Type", "simple"),
        ("Service", "Restart", "always"),
        ("Service", "LimitNOFILE", "65536"),
        ("Install", "WantedBy", "multi-user.target"),
    ] {
        assert_eq!(unit_values(unit, section, key), [value], "{key}");
    }
    Ok(())
}

/// What the database of a journal says to an insert that it does not store.
enum Says {
    /// An error with this code, whose text quotes the row.
    Error(&'static str),
    OneRowLess,
}

/// A PostgreSQL server that keeps the values it is sent.
#[derive(Default)]
struct Kept {
    rows: Vec<Vec<Option<String>>>,
    connections: usize,
    /// What was asked for when signing in.
    hello: String,
}

/// One message of a client, its kind and its body. The first one has no kind.
fn heard(mut from: &TcpStream, first: bool) -> Option<(u8, Vec<u8>)> {
    let (mut kind, mut size) = ([0], [0; 4]);
    if !first {
        from.read_exact(&mut kind).ok()?;
    }
    from.read_exact(&mut size).ok()?;
    let mut body = vec![0; u32::from_be_bytes(size) as usize - 4];
    from.read_exact(&mut body).ok()?;
    Some((kind[0], body))
}

/// The values of a Bind message; all are text.
fn bound(body: &[u8]) -> Vec<Option<String>> {
    // After the names of the portal and of the statement.
    let mut rest = body.splitn(3, |byte| *byte == 0).nth(2).unwrap();
    let mut take = |size: usize| {
        let (taken, left) = rest.split_at(size);
        rest = left;
        taken
    };
    let mut count = || usize::from(u16::from_be_bytes(take(2).try_into().unwrap()));
    let formats = count();
    (0..formats).for_each(|_| assert!(count() < 2));
    let values = count();
    let value = |_| {
        let size = i32::from_be_bytes(take(4).try_into().unwrap());
        let text = take(usize::try_from(size).ok()?).to_vec();
        Some(String::from_utf8(text).unwrap())
    };
    (0..values).map(value).collect()
}

/// Serves one connection: `plan` says what to answer next, and `Stored` after its end.
fn serve(mut stream: &TcpStream, kept: &Mutex<Kept>, plan: &Mutex<VecDeque<Says>>) -> Option<()> {
    let hello = heard(stream, true)?.1;
    {
        let mut kept = kept.lock().unwrap();
        kept.connections += 1;
        kept.hello = String::from_utf8_lossy(&hello[4..]).replace('\0', " ");
    }
    stream.write_all(READY).ok()?;
    let (mut out, mut sent) = (Vec::new(), Vec::new());
    loop {
        let (kind, body) = heard(stream, false)?;
        match kind {
            b'P' => {
                let values = body.iter().filter(|byte| **byte == b'$').count();
                // All of them are text, the type with the number 25.
                let types = [
                    &(values as u16).to_be_bytes()[..],
                    &[0, 0, 0, 25].repeat(values),
                ];
                out.extend(message(b"1", b""));
                out.extend(message(b"t", &types.concat()));
                out.extend(message(b"n", b""));
            }
            b'B' => {
                sent = bound(&body);
                out.extend(message(b"2", b""));
            }
            b'E' => {
                let rows = sent.len() / 8;
                let done = |rows: usize| message(b"C", format!("INSERT 0 {rows}\0").as_bytes());
                out.extend(match plan.lock().unwrap().pop_front() {
                    Some(Says::Error(code)) => {
                        let text = format!("SERROR\0VERROR\0C{code}\0Mrow: a secret\0\0");
                        message(b"E", text.as_bytes())
                    }
                    Some(Says::OneRowLess) => done(rows - 1),
                    None => {
                        let values = sent.chunks(8).map(<[_]>::to_vec);
                        kept.lock().unwrap().rows.extend(values);
                        done(rows)
                    }
                });
            }
            b'C' => out.extend(message(b"3", b"")),
            b'S' => {
                out.extend(message(b"Z", b"I"));
                stream.write_all(&std::mem::take(&mut out)).ok()?;
            }
            b'X' => return None,
            _ => {}
        }
    }
}

/// A journal, its database, and a stand-in for journalctl that keeps what it was given.
struct Journal {
    dir: tempfile::TempDir,
    port: u16,
    database: Arc<Mutex<Kept>>,
}
impl Journal {
    fn new() -> Journal {
        Journal::with([])
    }
    fn with<const N: usize>(plan: [Says; N]) -> Journal {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let database = Arc::<Mutex<Kept>>::default();
        let (kept, plan) = (database.clone(), Mutex::new(VecDeque::from(plan)));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                serve(&stream, &kept, &plan);
            }
        });
        let journal = Journal {
            dir,
            port,
            database,
        };
        journal.says("");
        journal
    }
    /// What journalctl does besides.
    fn says(&self, script: &str) {
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >\"$0.args\"\n{script}\n");
        stand_in(self.dir.path(), "journalctl", &script);
    }
    fn kept(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.dir.path().join(name)).ok()
    }
    fn tool(&self, args: &[&str]) -> Run {
        let dir = self.dir.path();
        let port = self.port.to_string();
        miosd("mios-log-streamer")
            .args(["--json", "--db-host", "127.0.0.1", "--db-port", &port])
            .args(["--cursor-file".into(), dir.join("state/cursor")])
            .args(args)
            .env("MIOS_TOML_ROOT", repo())
            .env("XDG_CONFIG_HOME", dir)
            .path_first(dir)
    }
    /// Streams these records, or journalctl's without any, and returns the summary.
    fn stream(
        &self,
        records: &[Value],
        args: &[&str],
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let mut tool = self.tool(args).args(["--once"]);
        if !records.is_empty() {
            let journal = self.dir.path().join("journal");
            write(&journal, &lines(records));
            tool = tool.args(["--input-file".into(), journal]);
        }
        Ok(serde_json::from_str(&tool.ok()?)?)
    }
    /// The stored rows: unit, priority, message, other fields, vector, time, origin and the vector's version.
    fn rows(&self) -> Vec<[Option<String>; 8]> {
        let rows = self.database.lock().unwrap().rows.clone();
        rows.into_iter()
            .map(|row| row.try_into().unwrap())
            .collect()
    }
}

fn lines(records: &[Value]) -> String {
    records.iter().map(|record| format!("{record}\n")).collect()
}

fn journal_rows() -> Check {
    let server = "mios-pgvector.service";
    let (mut records, mut stored) = (Vec::new(), Vec::new());
    for (priority, unit, message, keep) in [
        (6, "cron", "Job completed", false),
        (4, "sshd.service", "Connection closed by user", false),
        (2, "mios-llm-light.service", "out of memory at 127.0.0.1:8642: it's full", true),
        (1, "kernel", "Kernel panic: unable to handle paging request", true),
        (3, "mios-log-streamer.service", "embed failed", false),
        (3, "mios-backup-remote.service", "embed failed", true),
        (3, server, "2026-12-12 22:06:01.123 UTC [812] LOG:  connection authenticated: identity=\"mios-ai\" method=peer", false),
        (3, server, "2026-12-12 22:06:01.123 UTC [812] FATAL:  password authentication failed for user \"x\"", true),
        (3, server, "time=2026-12-12T22:06:01Z level=debug msg=\"span finished\"", false),
        (3, server, "time=2026-12-12T22:06:01Z level=error msg=\"push failed\"", true),
        (3, server, "127.0.0.1 - - [12/Dec/2026 22:06:01] \"GET /info HTTP/1.1\" 200 -", false),
        (3, server, "127.0.0.1 - - [12/Dec/2026 22:06:01] \"GET /info HTTP/1.1\" 500 -", true),
    ] {
        records.push(json!({"PRIORITY": priority.to_string(), "_SYSTEMD_UNIT": unit, "MESSAGE": message, "_PID": "10442"}));
        if keep {
            stored.push([unit.to_owned(), priority.to_string(), message.to_owned()]);
        }
    }
    let journal = Journal::new();
    let summary = journal.stream(&records, &["--mock-embeddings"])?;
    assert_eq!(summary["status"], "success");
    assert_eq!(summary["records_processed"], stored.len());
    let rows = journal.rows();
    let seen: Vec<_> = rows
        .iter()
        .map(|[unit, priority, message, ..]| [unit, priority, message].map(|v| v.clone().unwrap()))
        .collect();
    assert_eq!(seen, stored);
    for [_, _, _, fields, vector, _, origin, version] in &rows {
        let [fields, vector] = [fields, vector].map(|text| text.as_deref().unwrap());
        assert_eq!(serde_json::from_str::<Value>(fields)?["pid"], "10442");
        assert_eq!(origin.as_deref(), Some("local"));
        let vector: Vec<f64> = serde_json::from_str(vector)?;
        let length = vector.iter().map(|x| x * x).sum::<f64>().sqrt();
        assert_eq!((vector.len(), version), (768, &None));
        assert!((length - 1.0).abs() < 1e-3, "{length}");
    }
    let database = journal.database.lock().unwrap();
    assert_eq!(database.connections, 1);
    has(
        &database.hello,
        &[
            "application_name mios-log-streamer",
            "statement_timeout=15000",
            "synchronous_commit=on",
        ],
    )
}

fn journal_cursor() -> Check {
    let journal = Journal::new();
    let asked = || journal.kept("journalctl.args").unwrap();
    journal.stream(&[], &[])?;
    lacks(&asked(), &["--after-cursor"])?;
    let line = [json!({"PRIORITY": "3", "MESSAGE": "disk full", "__CURSOR": "s=548a;i=1a4b"})];
    let cursor = || journal.kept("state/cursor");
    for mock in [&["--mock"][..], &["--mock-embeddings", "--dry-run"]] {
        let summary = journal.stream(&line, mock)?;
        assert_eq!(summary["batches_flushed"], 1);
        assert!(journal.rows().is_empty(), "a mock run stores nothing");
        assert_eq!(cursor(), None, "and moves no cursor");
    }
    let summary = journal.stream(&line, &["--mock-embeddings"])?;
    assert_eq!(summary["status"], "success");
    assert_eq!(
        (journal.rows().len(), cursor()),
        (1, Some("s=548a;i=1a4b".into()))
    );
    journal.stream(&[], &[])?;
    has(&asked(), &["--after-cursor\ns=548a;i=1a4b\n"])?;
    lacks(&asked(), &["--no-tail"])?;
    // One that follows takes the whole backlog, not only its last ten lines.
    journal.tool(&["--since", "yesterday"]).ok()?;
    has(&asked(), &["-f\n--no-tail\n--after-cursor\n"])?;
    lacks(&asked(), &["--since"])
}

fn journal_failures() -> Check {
    let record = [json!({"PRIORITY": "3", "MESSAGE": "a secret", "__CURSOR": "new"})];
    let run = |journal: &Journal, args: &[&str]| -> Result<Done, Box<dyn std::error::Error>> {
        let done = journal.tool(args).args(["--mock-embeddings"]).done()?;
        assert_eq!(done.code, 1, "{done:?}");
        lacks(&format!("{done:?}"), &["secret"])?;
        Ok(done)
    };
    for (says, why) in [
        (
            Says::Error("53100"),
            "database_insert_unconfirmed:sqlstate=53100; cursor retained",
        ),
        (
            Says::OneRowLess,
            "database_insert_count_unconfirmed; cursor retained",
        ),
    ] {
        let journal = Journal::with([says]);
        write(&journal.dir.path().join("journal"), &lines(&record));
        let input = journal.dir.path().join("journal").display().to_string();
        let done = run(&journal, &["--once", "--input-file", &input])?;
        has(&done.err, &[why])?;
        has(&done.out, &["\"degraded\"", "\"batches_flushed\": 0"])?;
        assert_eq!(journal.kept("state/cursor"), None);
        // Nothing is lost: the next run stores it.
        journal.stream(&record, &["--mock-embeddings"])?;
        assert_eq!(journal.rows().len(), 1);
        assert_eq!(journal.kept("state/cursor").as_deref(), Some("new"));
    }
    // Port 1 has no server, and nobody can write below /proc.
    for (args, why, stored) in [
        (["--db-port", "1"], "database_signin_failed", 0),
        (
            ["--cursor-file", "/proc/none/cursor"],
            "journal_cursor_write_failed",
            1,
        ),
    ] {
        let journal = Journal::new();
        let line = lines(&record);
        let args = [&args[..], &["--once"]].concat();
        journal.says(&format!("printf '%s' '{line}'"));
        let done = run(&journal, &args)?;
        has(&done.err, &[why, "; cursor retained"])?;
        assert_eq!(journal.rows().len(), stored, "{why}");
        assert_eq!(journal.kept("state/cursor"), None);
    }
    // journalctl itself fails, also after a line, or gives a line that cannot be resumed from.
    let without = json!({"PRIORITY": "3", "MESSAGE": "a secret"});
    for script in [
        "exit 1".to_owned(),
        format!("echo '{}'; exit 1", record[0]),
        format!("echo '{without}'"),
    ] {
        let journal = Journal::new();
        journal.says(&script);
        let done = run(&journal, &[])?;
        has(&done.err, &["journal_or_batch_failed; cursor retained"])?;
        assert!(journal.rows().is_empty(), "{script}");
    }
    // To start anew would skip what came since.
    let journal = Journal::new();
    write(&journal.dir.path().join("state/cursor"), "\n");
    let done = run(&journal, &[])?;
    has(&done.err, &["journal_cursor_unreadable; not advancing"])?;
    assert_eq!(journal.kept("journalctl.args"), None);
    let many = journal.tool(&["--batch-size", "8192"]).done()?;
    assert_eq!(many.code, 2);
    has(&many.err, &["batch-size must be 1..8191"])
}

fn journal_retry() -> Check {
    let journal = Journal::with([Says::Error("57P01")]);
    let record = |n: i32| json!({"PRIORITY": "3", "MESSAGE": "down", "__CURSOR": n.to_string()});
    let args = ["--mock-embeddings", "--input-file", "-"];
    let args = [&args[..], &["--batch-size", "2"]].concat();
    let input = lines(&[1, 2, 3].map(record));
    let done = journal.tool(&args).input(&input).done()?;
    assert_eq!(done.code, 0, "{done:?}");
    let why = "database_insert_unconfirmed:sqlstate=57P01; retry in 5s; batch retained";
    has(&done.err, &[why])?;
    let summary: Value = serde_json::from_str(&done.out)?;
    let counts = ["records_processed", "batches_flushed", "errors"].map(|key| &summary[key]);
    assert_eq!(counts, [3, 2, 1], "each batch once");
    assert_eq!(summary["status"], "degraded");
    assert_eq!(journal.rows().len(), 3);
    assert_eq!(journal.kept("state/cursor").as_deref(), Some("3"));
    let connections = journal.database.lock().unwrap().connections;
    assert_eq!(connections, 2, "a new one after the failure, and no more");
    Ok(())
}

fn journal_flood() -> Check {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    let asked = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut from = BufReader::new(stream);
        let (mut line, mut size) = (String::new(), 0);
        while line != "\r\n" {
            line.clear();
            from.read_line(&mut line).unwrap();
            if let Some(length) = line.to_lowercase().strip_prefix("content-length:") {
                size = length.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; size];
        from.read_exact(&mut body).unwrap();
        let reply = r#"{"data":[{"index":0,"embedding":[1.0]},{"index":1,"embedding":[2.0]}]}"#;
        let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length";
        write!(from.get_mut(), "{head}: {}\r\n\r\n{reply}", reply.len()).unwrap();
        serde_json::from_slice::<Value>(&body).unwrap()
    });
    let journal = Journal::new();
    let lines = ["db down", "db down", "disk full", "db down"]
        .map(|m| json!({"PRIORITY": "3", "_SYSTEMD_UNIT": "a.service", "MESSAGE": m}));
    journal.stream(&lines, &["--endpoint", &endpoint])?;
    let rows = journal.rows();
    let vectors = rows.iter().map(|row| row[4].as_deref().unwrap());
    let vectors: Result<Vec<[f64; 1]>, _> = vectors.map(serde_json::from_str).collect();
    assert_eq!(vectors?, [[1.0], [1.0], [2.0], [1.0]]);
    assert!(rows.iter().all(|row| row[7].is_some()), "the version");
    let asked = asked.join().unwrap();
    assert_eq!(
        asked["input"],
        json!(["[a.service] db down", "[a.service] disk full"])
    );
    Ok(())
}

const READY: &[u8] = b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I";
const HELLO: &[u8] = b"\0\0\0!\0\x03\0\0user\0mios\0database\0mios\0\0";

/// The shipped mios-pg-query and the one in miosd, both of which must say the same to the server.
fn pg_queries(port: u16) -> [Run; 2] {
    [
        run("python3").args(["usr/libexec/mios/mios-pg-query"]),
        miosd("mios-pg-query"),
    ]
    .map(|tool| {
        tool.args(["--exec-json"])
            .env("MIOS_PGVECTOR_HOST", "127.0.0.1")
            .env("MIOS_PORTS_PGVECTOR", port.to_string())
            .env("MIOS_PGVECTOR_USER", "mios")
            .env("MIOS_PGVECTOR_DB", "mios")
    })
}

/// A PostgreSQL server that gives both tools this answer, and what it hears from each.
fn pg_server(answer: Vec<u8>) -> (u16, JoinHandle<[Vec<u8>; 2]>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = thread::spawn(move || {
        [(); 2].map(|()| {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(&answer).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let mut heard = Vec::new();
            stream.read_to_end(&mut heard).unwrap();
            heard
        })
    });
    (port, heard)
}

/// A message of the wire protocol: its kind, its length, its body.
fn message(kind: &[u8], body: &[u8]) -> Vec<u8> {
    let length = (body.len() as u32 + 4).to_be_bytes();
    [kind, &length, body].concat()
}

/// The messages of one statement whose values are bound as text; None is NULL.
fn statement(sql: &str, values: &[Option<&str>]) -> Vec<u8> {
    let mut bind = b"\0\0\0\x01\0\0".to_vec();
    bind.extend((values.len() as u16).to_be_bytes());
    for value in values {
        let length = value.map_or(-1, |text| text.len() as i32);
        bind.extend(length.to_be_bytes());
        bind.extend(value.unwrap_or_default().as_bytes());
    }
    bind.extend(b"\0\0");
    [
        message(b"P", format!("\0{sql}\0\0\0").as_bytes()),
        message(b"B", &bind),
        message(b"E", b"\0\0\0\0\0"),
        message(b"S", b""),
    ]
    .concat()
}

fn bound_values() -> Check {
    let hostile = "x'); DROP TABLE agent_memory; --";
    let values = json!([hostile, null, true, false, 5, 1.5, [1, 2], {"a": 1}]);
    let sent = [
        Some(hostile),
        None,
        Some("true"),
        Some("false"),
        Some("5"),
        Some("1.5"),
        Some("[1, 2]"),
        Some("{\"a\": 1}"),
    ];
    let (delete, insert) = ("DELETE FROM t WHERE k = $1", "INSERT INTO t VALUES ($1)");
    let end = message(b"X", b"");
    for (queries, envelope, asked) in [
        (
            1,
            json!({"sql": "SELECT $1", "params": values}),
            statement("SELECT $1", &sent),
        ),
        (1, json!({"sql": "SELECT 1"}), statement("SELECT 1", &[])),
        // Several statements are one transaction.
        (
            4,
            json!({"statements": [{"sql": delete, "params": ["a"]}, {"sql": insert, "params": ["a"]}]}),
            [
                message(b"Q", b"BEGIN\0"),
                statement(delete, &[Some("a")]),
                statement(insert, &[Some("a")]),
                message(b"Q", b"COMMIT\0"),
            ]
            .concat(),
        ),
    ] {
        // One row, then ready once for each query.
        let row = message(b"D", b"\0\x02\0\0\0\x01a\xff\xff\xff\xff");
        let ready = message(b"Z", b"I").repeat(queries);
        let (port, heard) = pg_server([READY, &row, &ready].concat());
        for tool in pg_queries(port) {
            assert_eq!(tool.input(&envelope.to_string()).ok()?, "a\t\n");
        }
        let all = [HELLO, &asked, &end].concat().escape_ascii().to_string();
        for heard in heard.join().unwrap() {
            assert_eq!(heard.escape_ascii().to_string(), all);
        }
    }
    let silent = TcpListener::bind("127.0.0.1:0")?;
    for bad in ["[]", "{}", r#"{"params": []}"#, "not json"] {
        for tool in pg_queries(silent.local_addr()?.port()) {
            let done = tool.input(bad).done()?;
            assert_eq!(done.code, 2, "{bad}: {}", done.err);
            has(&done.err, &["bad --exec-json envelope"])?;
        }
    }
    Ok(())
}

fn connection_limits() -> Check {
    let query = r#"{"sql": "SELECT 1"}"#;
    // The server asks for a password (code 5): nothing more is sent and the connection closes.
    let (port, heard) = pg_server(b"R\0\0\0\x08\0\0\0\x05".to_vec());
    for tool in pg_queries(port) {
        tool.input(query)
            .env("MIOS_PGVECTOR_PASS", "s3cret")
            .env("MIOS_PG_QUERY_TIMEOUT_S", "600")
            .refused("asks for a password")?;
    }
    for heard in heard.join().unwrap() {
        assert_eq!(
            heard.escape_ascii().to_string(),
            HELLO.escape_ascii().to_string()
        );
    }
    let silent = TcpListener::bind("127.0.0.1:0")?;
    let port = silent.local_addr()?.port();
    silent.set_nonblocking(true)?;
    for limit in ["0", "-1", "nan", "inf", "3601"] {
        for tool in pg_queries(port) {
            let tool = tool.input(query).env("MIOS_PG_QUERY_TIMEOUT_S", limit);
            tool.refused("must be positive and at most 3600 seconds")?;
        }
    }
    assert!(silent.accept().is_err(), "a refused limit still connected");
    // Without the setting the limit would be 15 seconds.
    for tool in pg_queries(port) {
        let tool = tool.input(query).env("MIOS_PG_QUERY_TIMEOUT_S", "0.2");
        tool.limit(12).refused("timed out")?;
    }
    Ok(())
}

fn cache_clear() -> Check {
    let script = text("usr/libexec/mios/mios-cache-clear");
    // An f-string with SQL may only carry a checked name.
    let sql = Regex::new(r#"f["'].*?\b(?:SELECT|INSERT|UPDATE|DELETE|PRAGMA)\b(.*)"#)?;
    let raw = |line: &str| {
        let names = sql
            .captures(line)
            .map(|found| found[1].replace("{safe_", ""));
        names.is_some_and(|rest| rest.contains('{'))
    };
    assert!(raw(r#"c.execute(f"DELETE FROM {t}")"#) && !raw(r#"f"DELETE FROM {safe_t}""#));
    let code = script.lines().filter(|l| !l.trim_start().starts_with('#'));
    assert_eq!(code.filter(|line| raw(line)).collect::<Vec<_>>(), [""; 0]);

    let program = script
        .split_once("python3 - <<'EOF'\n")
        .ok_or("no program")?;
    let program = program.1.split_once("\nEOF\n").ok_or("no end")?.0;
    // Once with its own copy of the name check, once with the shared one of this checkout.
    let library = repo().join("usr/lib/mios").display().to_string();
    let shared = program.replace("\"/usr/lib/mios\"", &format!("{library:?}"));
    assert_ne!(shared, program);
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("t.db");
    let python = |program: &str| {
        run("python3")
            .args(["-I", "-c", program])
            .env("OWUI_DB", &base)
    };
    let fill = "import os, sqlite3\nc = sqlite3.connect(os.environ['OWUI_DB'])\n\
        for t in ('chat', 'user', 'y'):\n    c.execute(f'DROP TABLE IF EXISTS {t}')\n    \
        c.execute(f'CREATE TABLE {t}(id)')\n    c.execute(f'INSERT INTO {t} VALUES (1), (2)')\nc.commit()";
    let count = "import os, sqlite3\nc = sqlite3.connect(os.environ['OWUI_DB'])\n\
        print(*(c.execute(f'SELECT count(*) FROM {t}').fetchone()[0] for t in ('chat', 'user', 'y')))";
    for program in [program, &shared] {
        python(fill).ok()?;
        for hostile in ["x; DROP TABLE y", "\\\"x\\\" --"] {
            let broken = program.replacen("\"tag\",", &format!("\"{hostile}\","), 1);
            assert_ne!(broken, program);
            let done = python(&broken).done()?;
            assert_eq!(done.code, 2, "{hostile}: {}", done.err);
            has(&done.err, &["Invalid SQL identifier format"])?;
            assert_eq!(python(count).ok()?, "2 2 2\n", "nothing ran");
        }
        python(program).ok()?;
        assert_eq!(python(count).ok()?, "0 2 2\n");
    }

    let check = format!(
        "import sys\nsys.path.insert(0, {library:?})\nfrom mios_db_config import safe_ident\n\
         print(safe_ident(sys.argv[1], frozenset(('chat', 'role'))))"
    );
    let check = |name: &str| run("python3").args(["-I", "-c", &check, name]);
    assert_eq!(check("chat").ok()?, "chat\n");
    for (name, why) in [
        ("x; DROP TABLE chat; --", "Invalid SQL identifier format"),
        ("role) VALUES ('evil'); --", "Invalid SQL identifier format"),
        ("secret_table", "not in schema allowlist"),
    ] {
        check(name).refused(why)?;
    }
    Ok(())
}
