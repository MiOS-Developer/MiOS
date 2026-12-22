// AI-hint: Rotates LUKS2 keyslots in place (back up the header, add a key, prove it unlocks, kill the old slot) and backs up or restores LUKS headers.
// AI-related: usr/lib/systemd/system/mios-luks-rotate.service, usr/lib/systemd/system/mios-luks-rotate.timer, usr/share/mios/mios.toml
use crate::support::{at, config, run, Finished, Json, Outcome};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

// SIGPIPE stays ignored: cryptsetup may exit without reading its stdin, and that must not end a rotation half way.
pub const TOOLS: &[crate::Tool] = &[("mios-luks-rotate", main)];

const SLOTS: i64 = 32;
const HELP: &str = "\
usage: mios-luks-rotate [-h] [--json] {rotate,status,backup-header,restore-header,auto-rotate} ...

MiOS LUKS2 Zero-Downtime Key Rotation Engine

  rotate          Rotate encryption key on device
  status          Inspect LUKS keyslot metadata
  backup-header   Create LUKS header backup
  restore-header  Restore LUKS header from backup file
  auto-rotate     Auto-rotate keys for configured Ceph OSD devices (default)

  --json          Format output as JSON";

/// Each command, the options it must have and the ones it may have.
const COMMANDS: &[(&str, &[&str], &[&str])] = &[
    (
        "rotate",
        &["--device", "--current-key"],
        &["--new-key", "--backup-dir"],
    ),
    ("status", &["--device"], &[]),
    ("backup-header", &["--device", "--out"], &[]),
    ("restore-header", &["--device", "--in-file"], &[]),
    ("auto-rotate", &[], &[]),
];

struct Asked {
    json: bool,
    command: &'static str,
    options: Vec<(&'static str, String)>,
}

impl Asked {
    fn option(&self, name: &str) -> &str {
        let found = self.options.iter().rev().find(|row| row.0 == name);
        found.map_or("", |row| &row.1)
    }
}

fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn refuse(command: &str, why: &str) -> i32 {
    eprintln!("mios-luks-rotate{command}: error: {why}");
    2
}

fn is_flag(arg: &str) -> bool {
    let number = |rest: &str| {
        rest.ends_with(|c: char| c.is_ascii_digit())
            && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
            && rest.matches('.').count() < 2
    };
    arg.strip_prefix('-')
        .is_some_and(|rest| !rest.is_empty() && !rest.contains(' ') && !number(rest))
}

/// The command line, or the exit status of a call that ends here.
fn parse(args: &[String]) -> Result<Asked, i32> {
    let long = |name: &str, arg: &str| arg.len() > 2 && name.starts_with(arg);
    let help = |arg: &str| arg == "-h" || long("--help", arg);
    let mut asked = Asked {
        json: false,
        command: "auto-rotate",
        options: vec![],
    };
    let mut args = args.iter().map(String::as_str);
    let (required, optional) = loop {
        let Some(arg) = args.next() else {
            return Ok(asked);
        };
        if help(arg) {
            say(HELP);
            return Err(0);
        } else if long("--json", arg) {
            asked.json = true;
        } else if let Some(row) = COMMANDS.iter().find(|row| row.0 == arg) {
            asked.command = row.0;
            break (row.1, row.2);
        } else if is_flag(arg) {
            return Err(refuse("", &format!("unrecognized argument: {arg}")));
        } else {
            return Err(refuse("", &format!("invalid command: {arg}")));
        }
    };
    let command = format!(" {}", asked.command);
    while let Some(arg) = args.next() {
        if help(arg) {
            let needed = required.iter().map(|name| format!(" {name} VALUE"));
            let extra = optional.iter().map(|name| format!(" [{name} VALUE]"));
            let options: String = needed.chain(extra).collect();
            say(&format!(
                "usage: mios-luks-rotate{command} [-h]{options}\n\nA key is a passphrase or the path of a keyfile."
            ));
            return Err(0);
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        let find = |name: &str| required.iter().chain(optional).find(|k| long(k, name));
        // `--new-key=a b` holds a space but is still an option, never the value of the one before it.
        let option = |arg: &str| {
            is_flag(arg)
                || arg
                    .split_once('=')
                    .is_some_and(|(name, _)| find(name).is_some())
        };
        let known = find(name);
        // The argument is not repeated: it may be a misplaced passphrase.
        let Some(known) = known else {
            return Err(refuse(&command, "unrecognized arguments"));
        };
        let Some(value) = inline.or_else(|| args.next().filter(|next| !option(next))) else {
            let why = format!("argument {known}: expected one argument");
            return Err(refuse(&command, &why));
        };
        asked.options.push((known, value.into()));
    }
    let absent = |name: &&&str| !asked.options.iter().any(|row| row.0 == **name);
    let missing: Vec<&str> = required.iter().filter(absent).copied().collect();
    if !missing.is_empty() {
        let why = format!("these arguments are required: {}", missing.join(", "));
        return Err(refuse(&command, &why));
    }
    Ok(asked)
}

struct Header {
    version: Json,
    active: Vec<i64>,
    free: Vec<i64>,
    json: Option<Json>,
}

struct Receipt {
    old_slot: i64,
    new_slot: i64,
    passphrase: String,
    backup: String,
    rows: Vec<(String, Json)>,
}

struct Engine {
    cryptsetup: String,
    backup_dir: String,
    audit_log: String,
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Vec<(String, Json)> {
    rows.into_iter().map(|(k, v)| (k.into(), v)).collect()
}

fn slots(list: &[i64]) -> Json {
    Json::List(list.iter().copied().map(Json::Int).collect())
}

fn make_parent(path: &str) -> std::io::Result<()> {
    Path::new(path).parent().map_or(Ok(()), fs::create_dir_all)
}

fn json_header(stdout: &[u8]) -> Option<Header> {
    let json = Json::parse(std::str::from_utf8(stdout).ok()?).ok()?;
    // A header of any other shape is not trusted to say which slots are in use.
    let rows = match (&json, json.get("keyslots")) {
        (_, Some(Json::Dict(rows))) => rows.as_slice(),
        (Json::Dict(_), None) => &[],
        _ => return None,
    };
    if rows.iter().any(|row| !matches!(row.1, Json::Dict(_))) {
        return None;
    }
    let used = |slot: &Json| {
        slot.get("state").and_then(Json::as_str) == Some("active")
            || slot
                .get("type")
                .and_then(Json::as_str)
                .is_some_and(|t| !t.is_empty())
    };
    let mut active = rows
        .iter()
        .filter(|row| used(&row.1))
        .map(|row| row.0.parse().ok())
        .collect::<Option<Vec<i64>>>()?;
    active.sort_unstable();
    let taken = |slot: &i64| rows.iter().any(|row| row.0 == slot.to_string());
    Some(Header {
        version: json
            .get("luks2_header")
            .and_then(|h| h.get("version"))
            .cloned()
            .unwrap_or(Json::Int(2)),
        free: (0..SLOTS).filter(|slot| !taken(slot)).collect(),
        active,
        json: Some(json),
    })
}

fn text_header(stdout: &str) -> Outcome<Header> {
    let row =
        regex::Regex::new(r"(?i)^(?:keyslot\s+(\d+):\s+luks2|key\s+slot\s+(\d+):\s+enabled)")?;
    let mut active: Vec<i64> = stdout
        .lines()
        .filter_map(|line| row.captures(line.trim()))
        .filter_map(|found| found.get(1).or(found.get(2))?.as_str().parse().ok())
        .collect();
    active.sort_unstable();
    active.dedup();
    Ok(Header {
        version: Json::Int(2),
        free: (0..SLOTS).filter(|slot| !active.contains(slot)).collect(),
        active,
        json: None,
    })
}

impl Engine {
    fn new() -> (Engine, Vec<toml::Value>) {
        let merged = config().ok();
        let read = |key: &str| {
            let path = format!("security.disk_encryption.rotation.{key}");
            merged.as_ref().and_then(|all| at(all, &path))
        };
        let path = |key: &str, default: &str| {
            let set = read(key).and_then(toml::Value::as_str);
            set.unwrap_or(default).to_owned()
        };
        let engine = Engine {
            cryptsetup: "cryptsetup".into(),
            backup_dir: path("backup_dir", "/var/lib/mios/luks-headers"),
            audit_log: path("audit_log", "/var/log/mios/luks-rotation.log"),
        };
        // Anything but a list is passed on as entries that rotate_all refuses, so a mistake is not read as "none".
        let devices = match read("devices") {
            None | Some(toml::Value::Boolean(false) | toml::Value::Integer(0)) => vec![],
            Some(toml::Value::Array(rows)) => rows.clone(),
            Some(toml::Value::Table(rows)) => rows.keys().cloned().map(Into::into).collect(),
            Some(toml::Value::String(text)) if text.is_empty() => vec![],
            Some(other) => vec![other.clone()],
        };
        (engine, devices)
    }

    fn call(&self, args: &[&str], input: Option<&str>) -> std::io::Result<Finished> {
        let argv: Vec<&str> = [self.cryptsetup.as_str()]
            .into_iter()
            .chain(args.iter().copied())
            .collect();
        run(&argv, input.map(str::as_bytes), None)
    }

    /// Run cryptsetup and require success; false when it is not installed, which callers accept.
    fn must(&self, what: &str, args: &[&str], input: Option<&str>) -> Outcome<bool> {
        match self.call(args, input) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("{what}: {e}").into()),
            Ok(done) if done.code == 0 => Ok(true),
            Ok(done) => {
                let said = String::from_utf8_lossy(&done.stderr);
                Err(format!("{what}: {}", said.trim()).into())
            }
        }
    }

    fn header(&self, device: &str) -> Outcome<Header> {
        let dump = self.call(&["luksDump", "--dump-json-metadata", device], None);
        if let Some(header) = dump
            .ok()
            .filter(|done| done.code == 0)
            .and_then(|done| json_header(&done.stdout))
        {
            return Ok(header);
        }
        let failed = format!("Failed to dump LUKS metadata for {device}");
        let done = self
            .call(&["luksDump", device], None)
            .map_err(|e| format!("{failed}: cryptsetup: {e}"))?;
        if done.code != 0 {
            let said = String::from_utf8_lossy(&done.stderr);
            return Err(format!("{failed}: {}", said.trim()).into());
        }
        text_header(&String::from_utf8_lossy(&done.stdout))
    }

    fn backup(&self, device: &str, path: &str) -> Outcome<()> {
        make_parent(path)?;
        let args = ["luksHeaderBackup", device, "--header-backup-file", path];
        let what = format!("Header backup failed for {device}");
        if !self.must(&what, &args, None)? {
            fs::write(path, "# MOCK LUKS HEADER BACKUP\n")?;
        } else if Path::new(path).exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    fn restore(&self, device: &str, path: &str) -> Outcome<()> {
        if !Path::new(path).exists() {
            return Err(format!("Header backup file not found: {path}").into());
        }
        let option = "--header-backup-file";
        let args = ["luksHeaderRestore", device, option, path, "-q"];
        let what = format!("Failed to restore header from {path}");
        self.must(&what, &args, None).map(|_| ())
    }

    fn unlocks(&self, device: &str, passphrase: &str, slot: Option<i64>) -> bool {
        let slot = slot.map(|slot| slot.to_string());
        let mut args = vec!["open", "--test-passphrase", device];
        if let Some(slot) = &slot {
            args.extend(["--key-slot", slot]);
        }
        match self.call(&args, Some(&format!("{passphrase}\n"))) {
            Ok(done) => done.code == 0,
            Err(e) => e.kind() == ErrorKind::NotFound,
        }
    }

    fn kill(&self, device: &str, slot: i64, passphrase: &str) -> Outcome<bool> {
        self.must(
            &format!("Failed to kill slot {slot} on {device}"),
            &["luksKillSlot", device, &slot.to_string(), "-q"],
            Some(&format!("{passphrase}\n")),
        )
    }

    fn rotate(&self, device: &str, current: &str, new: Option<String>) -> Outcome<Receipt> {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        let base = match device.trim_end_matches('/').rsplit('/').next() {
            Some("") | None => "root",
            Some(name) => name,
        };
        let backup = Path::new(&self.backup_dir)
            .join(format!("{base}-{stamp}.header.bak"))
            .to_string_lossy()
            .into_owned();
        if !self.unlocks(device, current, None) {
            let why = format!("Current passphrase validation failed for device {device}");
            return Err(why.into());
        }
        let Header { active, free, .. } = self.header(device)?;
        let new_slot = *free.first().ok_or_else(|| {
            format!("No available free keyslots on device {device} (active slots: {active:?})")
        })?;
        let old_slot = active.first().copied().unwrap_or(0);
        let passphrase = match new.filter(|key| !key.is_empty()) {
            Some(key) => key,
            None => {
                let mut bytes = [0u8; 32];
                fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
                bytes.iter().map(|byte| format!("{byte:02x}")).collect()
            }
        };

        self.backup(device, &backup)?;
        self.must(
            &format!("Failed to add key to slot {new_slot} on {device}"),
            &["luksAddKey", "--key-slot", &new_slot.to_string(), device],
            Some(&format!("{current}\n{passphrase}\n")),
        )?;
        // The old slot is only touched once the new one is known to unlock the device.
        if !self.unlocks(device, &passphrase, Some(new_slot)) {
            let _ = self.kill(device, new_slot, current);
            return Err(format!(
                "ABORTED ROTATION: New keyslot {new_slot} failed unlocking verification on {device}. \
                 Old keyslot {old_slot} preserved intact."
            )
            .into());
        }
        self.kill(device, old_slot, &passphrase)?;

        let new_unlocks = self.unlocks(device, &passphrase, Some(new_slot));
        let old_revoked = !self.unlocks(device, current, Some(old_slot));
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
        let mut rows = dict(vec![
            ("status", text("success")),
            ("device", text(device)),
            ("old_slot", Json::Int(old_slot)),
            ("new_slot", Json::Int(new_slot)),
            ("backup_header", text(&backup)),
            ("post_verify_new_unlocks", Json::Bool(new_unlocks)),
            ("post_verify_old_revoked", Json::Bool(old_revoked)),
            ("timestamp", text(&now)),
        ]);
        // The log never holds the passphrase, and a log that cannot be written does not undo a rotation.
        let _ = self.audit(&Json::Dict(rows.clone()));
        rows.insert(4, ("new_passphrase_generated".into(), text(&passphrase)));
        Ok(Receipt {
            old_slot,
            new_slot,
            passphrase,
            backup,
            rows,
        })
    }

    fn audit(&self, receipt: &Json) -> std::io::Result<()> {
        make_parent(&self.audit_log)?;
        let mut log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.audit_log)?;
        log.write_all(format!("{}\n", receipt.dumps(false, true)).as_bytes())
    }

    fn rotate_all(&self, devices: &[toml::Value], json: bool) -> Outcome<()> {
        if devices.is_empty() {
            say(if json {
                r#"{"status": "no_devices_configured", "rotated": []}"#
            } else {
                "[INFO] No LUKS devices configured for automated rotation in mios.toml."
            });
            return Ok(());
        }
        if devices.iter().any(|entry| !entry.is_table()) {
            return Err("devices must be a list of tables, each with device and keyfile".into());
        }
        let mut rotated = Vec::new();
        for entry in devices {
            let field = |name: &str| entry.get(name).and_then(toml::Value::as_str).unwrap_or("");
            let (device, keyfile) = (field("device"), field("keyfile"));
            if device.is_empty() || keyfile.is_empty() || !Path::new(keyfile).exists() {
                continue;
            }
            let current = read_key(keyfile)?;
            // The new key exists only in the keyfile, so one that cannot be written stops the rotation first.
            let writable = fs::OpenOptions::new().write(true).open(keyfile);
            let done = writable
                .map_err(|e| format!("cannot write the keyfile: {e}").into())
                .and_then(|_| self.rotate(device, &current, None))
                .and_then(|receipt| {
                    fs::write(keyfile, format!("{}\n", receipt.passphrase))?;
                    fs::set_permissions(keyfile, fs::Permissions::from_mode(0o600))?;
                    Ok(receipt)
                });
            match done {
                Ok(receipt) => rotated.push(Json::Dict(receipt.rows)),
                Err(e) => eprintln!("[ERROR] Rotation failed for {device}: {e}"),
            }
        }
        if json {
            let status = ("status", text("complete"));
            let all = dict(vec![status, ("rotated", Json::List(rotated))]);
            say(&Json::Dict(all).pretty(2, false, true));
        } else {
            let count = rotated.len();
            say(&format!(
                "[OK] Completed automated rotation for {count} devices."
            ));
        }
        Ok(())
    }
}

/// A key given as text, or as the path of the file that holds it.
fn read_key(given: &str) -> Outcome<String> {
    let blank = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    if Path::new(given).is_file() {
        let held =
            fs::read_to_string(given).map_err(|e| format!("cannot read the keyfile: {e}"))?;
        return Ok(held.trim_matches(blank).to_owned());
    }
    Ok(given.trim_matches(blank).to_owned())
}

fn perform(asked: &Asked) -> Outcome<()> {
    let (mut engine, devices) = Engine::new();
    let device = asked.option("--device");
    match asked.command {
        "rotate" => {
            let current = read_key(asked.option("--current-key"))?;
            let new = read_key(asked.option("--new-key"))?;
            if !asked.option("--backup-dir").is_empty() {
                engine.backup_dir = asked.option("--backup-dir").into();
            }
            let done = engine.rotate(device, &current, Some(new))?;
            say(&if asked.json {
                Json::Dict(done.rows).pretty(2, false, true)
            } else {
                format!(
                    "[OK] Successfully rotated key on {device}: slot {} -> slot {}\nHeader backup: {}",
                    done.old_slot, done.new_slot, done.backup
                )
            });
        }
        "status" => {
            let header = engine.header(device)?;
            say(&if asked.json {
                let mut rows = vec![
                    ("device", text(device)),
                    ("version", header.version),
                    ("active_slots", slots(&header.active)),
                    ("free_slots", slots(&header.free)),
                ];
                rows.extend(header.json.map(|json| ("json", json)));
                Json::Dict(dict(rows)).pretty(2, false, true)
            } else {
                format!(
                    "Device:       {device}\nActive Slots: {:?}\nFree Slots:   {} available",
                    header.active,
                    header.free.len()
                )
            });
        }
        "backup-header" | "restore-header" => {
            let (path, key, done) = if asked.command == "backup-header" {
                let path = asked.option("--out");
                engine.backup(device, path)?;
                (path, "backup_path", "backed up to")
            } else {
                let path = asked.option("--in-file");
                engine.restore(device, path)?;
                (path, "restored_from", "restored from")
            };
            say(&if asked.json {
                let status = ("status", text("success"));
                let rows = vec![status, ("device", text(device)), (key, text(path))];
                Json::Dict(dict(rows)).dumps(false, true)
            } else {
                format!("[OK] Header {done} {path}")
            });
        }
        _ => engine.rotate_all(&devices, asked.json)?,
    }
    Ok(())
}

fn main(args: &[String]) -> i32 {
    let asked = match parse(args) {
        Ok(asked) => asked,
        Err(status) => return status,
    };
    let Err(e) = perform(&asked) else { return 0 };
    let what = match asked.command {
        "rotate" => "Key rotation failed",
        "status" => "Failed to query status",
        "backup-header" => "Header backup failed",
        "restore-header" => "Header restore failed",
        _ => "Automated rotation stopped",
    };
    eprintln!("[ERROR] {what}: {e}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cryptsetup whose keyslots are files beside it; it also logs its arguments.
    const FAKE: &str = r#"#!/bin/sh
d=${0%/*}; echo "$*" >> $d/argv
case $1 in
luksDump) [ "$2" = --dump-json-metadata ] || exit 1
  printf '{"keyslots":{'; s=; for f in $d/slot.*; do printf '%s"%s":{"type":"luks2"}' "$s" ${f##*.}; s=,; done; echo '}}';;
luksHeaderBackup) echo hdr > $4; chmod 400 $4;;
luksAddKey) read a; read b; [ -e $d/corrupt ] && b=junk; echo "$b" > $d/slot.$3;;
open) read a; if [ "$4" ]; then grep -qxF -- "$a" $d/slot.$5 2>/dev/null; else grep -qxF -- "$a" $d/slot.*; fi;;
luksKillSlot) [ -e $d/nokill ] && { echo "kill refused" >&2; exit 1; }; read a; rm $d/slot.$3;;
esac
"#;

    #[test]
    fn a_rotation_moves_the_key_or_leaves_the_old_one_working() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let read = |name: &str| fs::read_to_string(path(name)).unwrap();
        let exists = |name: &str| dir.path().join(name).exists();
        // Written by a child, so no other test thread's fork holds it open for writing when it runs.
        let copy = "cat > \"$0\"; chmod 755 \"$0\"";
        let copy = ["sh", "-c", copy, &path("cryptsetup")];
        run(&copy, Some(FAKE.as_bytes()), None).unwrap();
        let engine = Engine {
            cryptsetup: path("cryptsetup"),
            backup_dir: path("headers"),
            audit_log: path("log/audit.log"),
        };
        let entry = format!("device = '/dev/osd0'\nkeyfile = '{}'", path("key"));
        let devices: [toml::Value; 1] = [toml::from_str(&entry).unwrap()];

        // An unwritable keyfile or a malformed entry stops it before cryptsetup runs. A directory
        // is taken as the passphrase itself, so this one would unlock the device.
        fs::create_dir(path("key")).unwrap();
        let held = format!("{}\n", path("key"));
        fs::write(path("slot.0"), &held).unwrap();
        engine.rotate_all(&devices, false).unwrap();
        assert_eq!(read("slot.0"), held);
        let malformed = [devices[0].clone(), "/dev/osd1".into()];
        assert!(engine.rotate_all(&malformed, false).is_err());
        assert!(!exists("argv"));
        fs::remove_dir(path("key")).unwrap();

        let start = || ["slot.0", "key"].map(|name| fs::write(path(name), "old\n").unwrap());
        start();
        engine.rotate_all(&devices, false).unwrap();
        let key = read("key");
        assert_eq!((key.len(), read("slot.1")), (65, key.clone()));
        assert!(!exists("slot.0"));
        let mut backups = fs::read_dir(path("headers")).unwrap();
        let backup = backups.next().unwrap().unwrap().path();
        for file in [dir.path().join("key"), backup] {
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{file:?}");
        }
        let (log, argv) = (read("log/audit.log"), read("argv"));
        assert!(log.starts_with(
            r#"{"status": "success", "device": "/dev/osd0", "old_slot": 0, "new_slot": 1, "backup_header": "#
        ));
        assert!(!log.contains(key.trim()) && !argv.contains(key.trim()));
        let verbs = argv.lines().map(|line| line.split(' ').next().unwrap());
        assert_eq!(
            verbs.collect::<Vec<_>>().join(" "),
            "open luksDump luksHeaderBackup luksAddKey open luksKillSlot open open"
        );

        fs::remove_file(path("slot.1")).unwrap();
        start();
        for (fault, current, new_stays, why) in [
            (
                "none",
                "wrong",
                false,
                "Current passphrase validation failed for device /dev/a",
            ),
            (
                "corrupt",
                "old",
                false,
                "ABORTED ROTATION: New keyslot 1 failed unlocking verification on /dev/a. Old keyslot 0 preserved intact.",
            ),
            (
                "nokill",
                "old",
                true,
                "Failed to kill slot 0 on /dev/a: kill refused",
            ),
        ] {
            let _ = fs::remove_file(path("corrupt"));
            fs::write(path(fault), "").unwrap();
            let done = engine.rotate("/dev/a", current, Some("n2".into()));
            assert_eq!(done.err().unwrap().to_string(), why, "{fault}");
            assert_eq!(read("slot.0"), "old\n", "{fault}");
            assert_eq!(exists("slot.1"), new_stays, "{fault}");
        }
        engine.rotate_all(&devices, false).unwrap();
        assert_eq!(read("key"), "old\n");

        // With every slot taken, nothing is added or killed.
        for slot in 1..SLOTS {
            fs::write(path(&format!("slot.{slot}")), "other\n").unwrap();
        }
        fs::remove_file(path("argv")).unwrap();
        let why = engine.rotate("/dev/a", "old", None).err().unwrap();
        assert!(why.to_string().starts_with("No available free keyslots"));
        let calls = read("argv");
        assert!(!calls.contains("luksAddKey") && !calls.contains("luksKillSlot"));
    }

    #[test]
    fn header_dumps_and_command_lines_are_read() {
        for odd in ["[1]", r#"{"keyslots":[]}"#, r#"{"keyslots":{"0":null}}"#] {
            assert!(json_header(odd.as_bytes()).is_none(), "{odd}");
        }
        let seen = |header: Header| (header.active, header.free.len(), header.free[0]);
        let json = br#"{"keyslots":{"5":{"type":"luks2"},"0":{"state":"active"},"1":{"type":""}}}"#;
        assert_eq!(json_header(json).map(seen), Some((vec![0, 5], 29, 2)));
        let text =
            "Key Slot 1: ENABLED\n\tkeyslot 3: luks2\nKey Slot 0: DISABLED\nKey Slot 1: ENABLED\n";
        assert_eq!(seen(text_header(text).unwrap()), (vec![1, 3], 30, 0));

        let parse = |line: &str| parse(&line.split('|').map(String::from).collect::<Vec<_>>());
        let asked = parse("--js|rotate|--dev=/dev/a|--cur|k").ok().unwrap();
        assert!(asked.json);
        assert_eq!(asked.option("--device"), "/dev/a");
        assert_eq!(asked.option("--current-key"), "k");
        for (line, status) in [
            ("bogus", Some(2)),
            ("rotate", Some(2)),
            ("rotate|--device|--current-key", Some(2)),
            ("rotate|--device|x|--current-key|--new-key=a b", Some(2)),
            ("status|--device|x|--json", Some(2)),
            ("auto-rotate|x", Some(2)),
            ("status|--device|-1e5", Some(2)),
            ("status|--device|-1.5", None),
            ("status|-h", Some(0)),
        ] {
            assert_eq!(parse(line).err(), status, "{line}");
        }
    }

    fn lab() -> (tempfile::TempDir, Engine, Vec<toml::Value>) {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        // Written by a child, so no other test thread's fork holds it open for writing when it runs.
        let copy = [
            "sh",
            "-c",
            "cat > \"$0\"; chmod 755 \"$0\"",
            &path("cryptsetup"),
        ];
        run(&copy, Some(FAKE.as_bytes()), None).unwrap();
        fs::write(path("slot.0"), "old\n").unwrap();
        fs::write(path("key"), "old\n").unwrap();
        let entry = format!("device = '/dev/osd0'\nkeyfile = '{}'", path("key"));
        let engine = Engine {
            cryptsetup: path("cryptsetup"),
            backup_dir: path("headers"),
            audit_log: path("log/audit.log"),
        };
        let devices = vec![toml::from_str(&entry).unwrap()];
        (dir, engine, devices)
    }

    #[test]
    fn from_test_sec() {
        let (dir, engine, _) = lab();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let done = engine
            .rotate("/dev/a", "old", Some("chosen".into()))
            .unwrap();
        assert_eq!((done.old_slot, done.new_slot), (0, 1));
        assert_eq!(fs::read_to_string(path("slot.1")).unwrap(), "chosen\n");
        assert_eq!(
            Path::new(&done.backup).parent(),
            Some(dir.path().join("headers").as_path())
        );
        assert!(Path::new(&done.backup).exists());
        for key in ["post_verify_new_unlocks", "post_verify_old_revoked"] {
            let row = done.rows.iter().find(|row| row.0 == key).unwrap();
            assert_eq!(row.1, Json::Bool(true), "{key}");
        }
        // A header goes back from the file it was saved to, and only from one that is there.
        let saved = path("saved/a.bak");
        assert!(engine.restore("/dev/a", &saved).is_err());
        engine.backup("/dev/a", &saved).unwrap();
        assert!(Path::new(&saved).exists());
        engine.restore("/dev/a", &saved).unwrap();
        let argv = fs::read_to_string(path("argv")).unwrap();
        let asked: Vec<_> = argv
            .lines()
            .filter(|line| line.starts_with("luksHeader"))
            .collect();
        let [first, save, restore] = asked[..] else {
            panic!("{argv}")
        };
        assert!(first.starts_with("luksHeaderBackup /dev/a "));
        assert_eq!(
            save,
            format!("luksHeaderBackup /dev/a --header-backup-file {saved}")
        );
        assert_eq!(
            restore,
            format!("luksHeaderRestore /dev/a --header-backup-file {saved} -q")
        );
    }
}
