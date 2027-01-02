// AI-hint: Integration tests for mios-gate's credential-literals check, including the value-pinning defect a key-only register could not see.
// AI-related: src/mios-rs/mios-gate/src/credentials.rs, usr/share/mios/mios.toml, usr/share/containers/systemd

use std::fs;
use std::path::Path;
use std::process::Command;

const PROBE: &str = "usr/share/containers/systemd/probe.container";
const SSOT: &str = "usr/share/mios/mios.toml";
const PIN: &str = "usr/share/containers/systemd/probe.container:POSTGRES_PASSWORD=mios";
const PINNED: &str = "Environment=POSTGRES_PASSWORD=mios";
/// An RPM's unit, installed next to MiOS's when this tree is a live root.
const FOREIGN: &str = "usr/lib/systemd/system/virtsecretd.service";
const FOREIGN_TEXT: &str = "[Service]\nEnvironment=VIRTSECRETD_ARGS=\"--timeout 120\"\n";
const NEW: &str = "NEW credential literal baked into a world-readable unit: ";
const GONE: &str = "grandfathered entry no longer present (shrink the list): ";

/// One Quadlet with these lines, one empty unit, and the register.
fn tree(dir: &Path, unit_lines: &str, register: &[&str], secret_keys: &str) {
    write(
        dir,
        PROBE,
        &format!("[Unit]\nDescription=probe\n[Service]\n{unit_lines}\n"),
    );
    write(dir, "usr/lib/systemd/system/other.service", "[Unit]\n");
    write(
        dir,
        SSOT,
        &format!("[security.credential_literals]\ngrandfathered = {register:?}\n{secret_keys}"),
    );
}

fn write(dir: &Path, rel: &str, text: &str) {
    fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
    fs::write(dir.join(rel), text).unwrap();
}

/// The exit code and the output, the check's name stripped from each line.
fn run(dir: &Path) -> (i32, Vec<String>) {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
        .args(["credential-literals", "--root"])
        .arg(dir)
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    let lines = String::from_utf8_lossy(&text)
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches("[credential-literals] ")
                .to_string()
        })
        .collect();
    (out.status.code().unwrap_or(-1), lines)
}

/// What is wrong with a run that wanted these findings, or this reason not to run.
fn misses(dir: &Path, want: &Result<Vec<String>, &str>) -> Option<String> {
    let (code, lines) = run(dir);
    let good = match want {
        Ok(findings) if findings.is_empty() => code == 0,
        Ok(findings) => code == 1 && lines == *findings,
        Err(why) => code == 2 && lines.iter().any(|l| l.contains(why)),
    };
    (!good).then(|| format!("want {want:?}, got {code} {lines:?}"))
}

#[test]
fn a_literal_is_clean_only_when_its_exact_value_is_registered() {
    let new = |entry: &str| format!("{NEW}{PROBE}:{entry}");
    let gone = |entry: &str| format!("{GONE}{entry}");
    let min_two = "[security.secret_keys]\nmin_keys = 3\nkeys = [\"A\", \"B\"]\n";
    let grant = "[security.secret_keys]\nmin_keys = 1\nkeys = [\"CUSTOM_DISPATCH_GRANT\"]\n";
    let key_only: &[&str] = &[PIN.trim_end_matches("=mios")];
    type Row<'a> = (&'a str, &'a str, &'a [&'a str], &'a str, Vec<String>);
    let rows: Vec<Row> = vec![
        ("a pinned placeholder", PINNED, &[PIN], "", vec![]),
        // A key-only register would read an operator's real password, baked in
        // by a build-environment variable, as the same entry.
        ("a changed value on a pinned key", "Environment=POSTGRES_PASSWORD=NOT-A-REAL-PASSWORD-negative-test", &[PIN], "",
            vec![new("POSTGRES_PASSWORD=NOT-A-REAL-PASSWORD-negative-test"), gone(PIN)]),
        ("a new literal", "Environment=POSTGRES_PASSWORD=mios\nEnvironment=SOME_API_KEY=abcd1234", &[PIN], "",
            vec![new("SOME_API_KEY=abcd1234")]),
        ("a new literal inside quotes, after another assignment", "Environment=A=1 \"SOME_API_KEY=ab cd\"", &[], "",
            vec![new("SOME_API_KEY=ab cd")]),
        ("a register entry that pins no value", PINNED, key_only, "", vec![
            format!("{}: register entry pins no value -- write it as path:KEY=value so a changed credential is a \
                     new finding rather than a silent pass", key_only[0]),
            new("POSTGRES_PASSWORD=mios"),
        ]),
        ("a stale register entry", PINNED, &[PIN, "usr/share/containers/systemd/gone.container:GONE_TOKEN=x"], "",
            vec![gone("usr/share/containers/systemd/gone.container:GONE_TOKEN=x")]),
        ("a value from the environment", "Environment=SOME_SECRET=${MIOS_PGVECTOR_PASS}", &[], "", vec![]),
        ("a value from a systemd specifier", "Environment=SOME_SECRET=%d/pgpass", &[], "", vec![]),
        ("an empty value", "Environment=SOME_SECRET=", &[], "", vec![]),
        ("counters and flags, however they are spelled", "Environment=MAX_TOKENS=4096\nEnvironment=CONTEXT_TOKENS=8192\n\
            Environment=ENABLE_SECRET_ROTATION=true\nEnvironment=TOKEN_LIMIT=10\nEnvironment=NUM_TOKEN_BUCKETS=4", &[], "", vec![]),
        ("the same names with values that are literals", "Environment=MAX_TOKENS=4k\nEnvironment=CONTEXT_TOKENS=8k\n\
            Environment=ENABLE_SECRET_ROTATION=yes\nEnvironment=SECRET_ROTATION_ENABLED=yes\nEnvironment=TOKEN_LIMIT=1k\n\
            Environment=NUM_TOKEN_BUCKETS=few", &[], "", vec![]),
        ("an empty register and no literal", "Environment=LOG_LEVEL=debug", &[], "", vec![]),
        ("fewer secret keys than the floor", "Environment=LOG_LEVEL=debug", &[], min_two,
            vec!["[security.secret_keys] declares 2 keys, below min_keys floor of 3".into()]),
        ("a declared secret key of any spelling", "Environment=CUSTOM_DISPATCH_GRANT=supersecret123", &[], grant,
            vec![new("CUSTOM_DISPATCH_GRANT=supersecret123")]),
    ];
    let mut failed = Vec::new();
    for (name, lines, register, secret_keys, want) in rows {
        let d = tempfile::tempdir().unwrap();
        tree(d.path(), lines, register, secret_keys);
        failed.extend(misses(d.path(), &Ok(want)).map(|m| format!("{name}: {m}")));
    }
    assert!(failed.is_empty(), "\n{}", failed.join("\n"));
}

/// Which units are this tree's own: in a checkout what git tracks or would track,
/// elsewhere every file. A scan of nothing is not a clean one.
#[test]
fn every_unit_the_tree_owns_is_scanned() {
    fn repo(dir: &Path) {
        write(
            dir,
            ".gitignore",
            "usr/lib/systemd/system/*\n!usr/lib/systemd/system/mios-*.service\n/usr/share/containers/systemd/mios-rendered.container\n",
        );
        write(dir, FOREIGN, FOREIGN_TEXT);
        for args in [["init", "-q"], ["add", "."]] {
            let ran = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap();
            assert!(ran.success(), "git {args:?} failed");
        }
    }
    type Row<'a> = (&'a str, fn(&Path), Result<Vec<String>, &'a str>);
    let rows: Vec<Row> = vec![
        ("an ignored foreign unit in a checkout", repo, Ok(vec![])),
        (
            "an untracked MiOS unit in a checkout",
            |d| {
                repo(d);
                write(
                    d,
                    "usr/lib/systemd/system/mios-new.service",
                    "[Service]\nEnvironment=MIOS_API_KEY=abcd1234\n",
                );
            },
            Ok(vec![format!(
                "{NEW}usr/lib/systemd/system/mios-new.service:MIOS_API_KEY=abcd1234"
            )]),
        ),
        (
            "a rendered unit that .gitignore names in full",
            |d| {
                repo(d);
                write(
                    d,
                    "usr/share/containers/systemd/mios-rendered.container",
                    "[Container]\nEnvironment=MIOS_API_KEY=abcd1234\n",
                );
            },
            Ok(vec![format!(
                "{NEW}usr/share/containers/systemd/mios-rendered.container:MIOS_API_KEY=abcd1234"
            )]),
        ),
        (
            "outside a checkout the foreign unit counts",
            |d| write(d, FOREIGN, FOREIGN_TEXT),
            Ok(vec![format!(
                "{NEW}{FOREIGN}:VIRTSECRETD_ARGS=--timeout 120"
            )]),
        ),
        (
            "a checkout git refuses",
            |d| fs::create_dir(d.join(".git")).unwrap(),
            Err("the owned unit corpus is unknown"),
        ),
        (
            "an unreadable unit",
            |d| {
                std::os::unix::fs::symlink(
                    "/proc/self/mem",
                    d.join("usr/lib/systemd/system/x.service"),
                )
                .unwrap();
            },
            Err("x.service could not be read"),
        ),
        (
            "a unit that is not UTF-8 text throughout",
            |d| {
                let text = b"# \xe9\n[Service]\nEnvironment=MIOS_API_KEY=abcd1234\n";
                fs::write(d.join("usr/lib/systemd/system/x.service"), text).unwrap();
            },
            Ok(vec![format!(
                "{NEW}usr/lib/systemd/system/x.service:MIOS_API_KEY=abcd1234"
            )]),
        ),
        (
            "no unit directory",
            |d| {
                fs::remove_dir_all(d.join("usr/share/containers")).unwrap();
                fs::remove_dir_all(d.join("usr/lib")).unwrap();
            },
            Err("nothing was compared"),
        ),
        (
            "no SSOT",
            |d| fs::remove_file(d.join(SSOT)).unwrap(),
            Err("is missing"),
        ),
        (
            "a malformed SSOT",
            |d| write(d, SSOT, "[unclosed\n"),
            Err("did not parse"),
        ),
    ];
    let mut failed = Vec::new();
    for (name, plant, want) in rows {
        let d = tempfile::tempdir().unwrap();
        tree(d.path(), PINNED, &[PIN], "");
        plant(d.path());
        failed.extend(misses(d.path(), &want).map(|m| format!("{name}: {m}")));
    }
    assert!(failed.is_empty(), "\n{}", failed.join("\n"));
}
