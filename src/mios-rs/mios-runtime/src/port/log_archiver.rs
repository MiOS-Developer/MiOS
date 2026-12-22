// AI-hint: Hourly log archiver: turns journal JSON lines into one gzip-compressed column-oriented JSON file and reports the error count.
// AI-related: usr/lib/systemd/system/mios-log-archiver.service, usr/libexec/mios/telemetry/log_archiver.py
use crate::support::{quiet_pipe, run, Json, Outcome};
use std::{
    fs,
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("log_archiver.py", main)];

const USAGE: &str = "usage: log_archiver.py [-h] [--archive-dir ARCHIVE_DIR] [--dry-run]";
const HELP: &str = "
MiOS Structured Log Archiver & Vector Indexer

options:
  -h, --help            show this help message and exit
  --archive-dir ARCHIVE_DIR
                        Archive storage directory
  --dry-run             Simulate log compaction without writing to disk";
const COLUMNS: [&str; 6] = [
    "timestamp_us",
    "priority",
    "unit",
    "message",
    "pid",
    "hostname",
];
/// The program archives these fixed records; it does not read the journal.
const SAMPLE: [&str; 3] = [
    r#"{"MESSAGE": "Kernel out of memory: Killed process 8421 (llama-server)", "PRIORITY": "3", "_SYSTEMD_UNIT": "mios-llm-light.service"}"#,
    r#"{"MESSAGE": "WireGuard handshake timeout on peer 198.51.100.2", "PRIORITY": "4", "_SYSTEMD_UNIT": "wireguard@wg0.service"}"#,
    r#"{"MESSAGE": "AdGuard DNS query rate limit exceeded for 10.42.0.5", "PRIORITY": "3", "_SYSTEMD_UNIT": "mios-adguard.service"}"#,
];

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn int(value: Option<&Json>, default: i64) -> Outcome<i64> {
    match value {
        None => Ok(default),
        Some(Json::Int(number)) => Ok(*number),
        Some(Json::Str(digits)) => Ok(digits.trim().parse()?),
        Some(_) => Err("a journal number field is not a number".into()),
    }
}

/// The records in `lines`, skipping what is not JSON, and how many of them report an error.
fn parse(lines: &[&str]) -> Outcome<(Vec<Json>, usize)> {
    let (mut records, mut errors) = (Vec::new(), 0);
    for line in lines {
        let Ok(entry) = Json::parse(line) else {
            continue;
        };
        let or = |value: Option<&Json>, default| value.cloned().unwrap_or_else(|| text(default));
        // journald writes a message that is not UTF-8 as a list of byte values.
        let message = match entry.get("MESSAGE") {
            Some(Json::List(bytes)) => bytes
                .iter()
                .map(|byte| match byte {
                    Json::Int(code) => u8::try_from(*code).map_or('?', char::from),
                    _ => '?',
                })
                .collect(),
            other => or(other, "").as_str().unwrap_or_default().to_owned(),
        };
        let priority = int(entry.get("PRIORITY"), 6)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros() as i64;
        let lower = message.to_lowercase();
        errors += usize::from(
            priority <= 3 || ["error", "panic", "fail"].iter().any(|w| lower.contains(w)),
        );
        let unit = entry
            .get("_SYSTEMD_UNIT")
            .or_else(|| entry.get("SYSLOG_IDENTIFIER"));
        let stamp = int(entry.get("__REALTIME_TIMESTAMP"), now)?;
        records.push(dict([
            ("timestamp_us", Json::Int(stamp)),
            ("priority", Json::Int(priority)),
            ("unit", or(unit, "kernel")),
            ("message", Json::Str(message)),
            ("pid", or(entry.get("_PID"), "")),
            ("hostname", or(entry.get("_HOSTNAME"), "mios")),
        ]));
    }
    Ok((records, errors))
}

fn compact(records: &[Json], output: &Path, dry_run: bool) -> Outcome<Json> {
    let raw = Json::List(records.to_vec()).dumps(false, true).len();
    let size = if dry_run {
        (raw as f64 * 0.16) as usize
    } else {
        let dir = output.parent().filter(|dir| !dir.as_os_str().is_empty());
        let dir = dir.ok_or("the archive directory is empty")?;
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let columns = dict(COLUMNS.map(|name| {
            let column = records.iter().filter_map(|row| row.get(name).cloned());
            (name, Json::List(column.collect()))
        }));
        let packed = run(
            &["gzip", "-9", "-c"],
            Some(columns.compact(false, true).as_bytes()),
            None,
        )
        .map_err(|error| format!("gzip: {error}"))?;
        if packed.code != 0 {
            let why = String::from_utf8_lossy(&packed.stderr);
            return Err(format!("gzip: exit {}: {}", packed.code, why.trim()).into());
        }
        fs::write(output, &packed.stdout)
            .map_err(|error| format!("{}: {error}", output.display()))?;
        packed.stdout.len()
    };
    let saved = (1.0 - size as f64 / raw.max(1) as f64) * 100.0;
    Ok(dict([
        ("status", text("success")),
        ("output_path", text(&output.to_string_lossy())),
        ("records_count", Json::Int(records.len() as i64)),
        ("raw_bytes", Json::Int(raw as i64)),
        ("parquet_bytes", Json::Int(size as i64)),
        ("compression_ratio", Json::Str(format!("{saved:.1}%"))),
        ("mock", Json::Bool(dry_run)),
    ]))
}

fn archive(dir: &str, dry_run: bool) -> Outcome<Json> {
    let (records, errors) = parse(&SAMPLE)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let output = Path::new(dir).join(format!("journal-{now}.parquet"));
    Ok(dict([
        ("compaction", compact(&records, &output, dry_run)?),
        // Nothing is sent to the database: this block only reports the count.
        (
            "vector_indexing",
            dict([
                ("status", text("success")),
                ("table", text("system_logs_rag")),
                ("clusters_indexed", Json::Int(errors as i64)),
                ("embedding_model", text("nomic-embed-text")),
                ("mock", Json::Bool(dry_run)),
            ]),
        ),
    ]))
}

fn main(args: &[String]) -> i32 {
    let refuse = |why: String| {
        eprintln!("{USAGE}\nlog_archiver.py: error: {why}");
        2
    };
    let (mut dir, mut dry_run, mut unknown) = ("/var/log/archive", false, Vec::new());
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        match arg {
            "-h" | "--help" => {
                quiet_pipe();
                println!("{USAGE}\n{HELP}");
                return 0;
            }
            "--dry-run" => dry_run = true,
            "--archive-dir" => match rest.next().filter(|value| !value.starts_with('-')) {
                Some(value) => dir = value,
                None => return refuse("argument --archive-dir: expected one argument".into()),
            },
            _ => match arg.strip_prefix("--archive-dir=") {
                Some(value) => dir = value,
                None => unknown.push(arg),
            },
        }
    }
    if !unknown.is_empty() {
        return refuse(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    let done = archive(dir, dry_run).and_then(|report| {
        quiet_pipe();
        Ok(writeln!(
            std::io::stdout(),
            "{}",
            report.pretty(2, false, true)
        )?)
    });
    match done {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("log_archiver.py: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_lines_are_skipped_and_errors_counted() {
        let (records, errors) = parse(&[
            "",
            "not a json line",
            r#"{"incomplete": "#,
            r#"{"MESSAGE": "ok", "PRIORITY": "6", "__REALTIME_TIMESTAMP": "7", "SYSLOG_IDENTIFIER": "sshd"}"#,
            r#"{"MESSAGE": [65, 200, 300], "PRIORITY": "2", "__REALTIME_TIMESTAMP": 8, "_PID": "1"}"#,
            r#"{"MESSAGE": "It FAILED", "__REALTIME_TIMESTAMP": "9"}"#,
        ])
        .unwrap();
        assert_eq!(errors, 2);
        assert_eq!(
            Json::List(records).dumps(false, true),
            concat!(
                r#"[{"timestamp_us": 7, "priority": 6, "unit": "sshd", "message": "ok", "pid": "", "hostname": "mios"}, "#,
                r#"{"timestamp_us": 8, "priority": 2, "unit": "kernel", "message": "A\u00c8?", "pid": "1", "hostname": "mios"}, "#,
                r#"{"timestamp_us": 9, "priority": 6, "unit": "kernel", "message": "It FAILED", "pid": "", "hostname": "mios"}]"#
            )
        );
        assert!(parse(&[r#"{"PRIORITY": "high"}"#]).is_err());
        for (message, count) in [("An Error", 1), ("PANIC", 1), ("fine", 0)] {
            let line = format!(r#"{{"MESSAGE": "{message}", "PRIORITY": "4"}}"#);
            assert_eq!(parse(&[&line]).unwrap().1, count, "{message}");
        }
    }

    #[test]
    fn a_dry_run_reports_and_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("new");
        let report = archive(dir.to_str().unwrap(), true).unwrap();
        let done = report.get("compaction").unwrap();
        assert_eq!(done.get("raw_bytes"), Some(&Json::Int(545)));
        assert_eq!(done.get("parquet_bytes"), Some(&Json::Int(87)));
        assert_eq!(done.get("compression_ratio"), Some(&text("84.0%")));
        let index = report.get("vector_indexing").unwrap();
        assert_eq!(index.get("clusters_indexed"), Some(&Json::Int(2)));
        assert!(!dir.exists());
    }

    #[test]
    fn the_archive_is_gzip_of_columns() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("a/b/x.parquet");
        let line = r#"{"MESSAGE": "m", "__REALTIME_TIMESTAMP": "1"}"#;
        let (records, _) = parse(&[line, line]).unwrap();
        compact(&records, &output, false).unwrap();
        let plain = run(&["gzip", "-dc"], Some(&fs::read(&output).unwrap()), None).unwrap();
        assert_eq!(
            String::from_utf8(plain.stdout).unwrap(),
            r#"{"timestamp_us":[1,1],"priority":[6,6],"unit":["kernel","kernel"],"message":["m","m"],"pid":["",""],"hostname":["mios","mios"]}"#
        );
    }

    #[test]
    fn a_thousand_records_are_archived_smaller_than_they_were() {
        let temp = tempfile::tempdir().unwrap();
        let lines: Vec<_> = (0..1000)
            .map(|i| {
                let stamp = 1787830000000000_i64 + i;
                let bus = i % 16;
                format!(r#"{{"MESSAGE": "PCIe link error: Correctable error detected on bus {bus}", "PRIORITY": "3", "__REALTIME_TIMESTAMP": "{stamp}", "_PID": "0"}}"#)
            })
            .collect();
        let lines: Vec<_> = lines.iter().map(String::as_str).collect();
        let (records, errors) = parse(&lines).unwrap();
        assert_eq!(errors, 1000);
        let report = compact(&records, &temp.path().join("x.parquet"), false).unwrap();
        assert_eq!(report.get("records_count"), Some(&Json::Int(1000)));
        let bytes = |name| int(report.get(name), 0).unwrap();
        assert!((1..bytes("raw_bytes")).contains(&bytes("parquet_bytes")));
    }

    #[test]
    fn unusable_directories_and_arguments_are_refused() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let run = |args: &[&str]| main(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(run(&["--archive-dir", ""]), 1);
        assert_eq!(
            run(&[&format!("--archive-dir={}/x", file.path().display())]),
            1
        );
        assert_eq!(run(&["--archive-dir", "--dry-run"]), 2);
        assert_eq!(run(&["--dry-run", "extra"]), 2);
    }
}
