// AI-hint: Enrolls the recovery and TPM2 keyslots [security.luks] asks for on every crypttab device, only from an operator terminal.
// AI-related: usr/lib/systemd/system/mios-luks-enroll.service, usr/share/mios/mios.toml [security.luks]
use crate::support::{at, config, quiet_pipe, Outcome};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, IsTerminal, Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const TOOLS: &[crate::Tool] = &[("mios-luks-enroll", main)];

const USAGE: &str = "usage: mios-luks-enroll [-h] [--check | --interactive]";
const BAD_PCRS: &str = "PCRs must be a nonempty list of integers from 0 through 23";

struct Settings {
    enabled: bool,
    clevis: bool,
    pcrs: BTreeSet<i64>,
}

/// The resolver skips a layer that is a dangling link or a directory; key enrollment refuses it.
fn check_layers() -> Outcome<()> {
    let (vendor, vendor_d, host, host_d, user, user_d) =
        mios_resolver::layers::resolve_tier_dirs(None);
    for (file, dir) in [(vendor, vendor_d), (host, host_d), (user, user_d)] {
        let drop_ins = fs::read_dir(dir).into_iter().flatten().flatten();
        let drop_ins = drop_ins.map(|entry| entry.path()).filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.ends_with(".toml") && !name.starts_with('.')
        });
        for path in std::iter::once(file).chain(drop_ins) {
            if path.symlink_metadata().is_err() {
                continue;
            }
            let name = path.display();
            if !path.is_file() {
                return Err(format!("{name}: not a regular file").into());
            }
            let bytes = fs::read(&path)
                .map_err(|error| format!("{name}: unreadable ({})", error.kind()))?;
            let text = String::from_utf8(bytes).ok();
            // The parser's own message quotes the file, which may hold secrets.
            if !text.is_some_and(|t| !t.starts_with('\u{feff}') && t.parse::<toml::Table>().is_ok())
            {
                return Err(format!("{name}: does not parse as TOML").into());
            }
        }
    }
    Ok(())
}

/// `mios_toml.keep_fixed()`: what [settings_page].fixed names stays as the vendor and host tiers
/// (`trusted`) have it, whatever a layer above them says; the shared resolver has no such rule.
fn keep_fixed(merged: &mut toml::Value, trusted: &toml::Value) {
    let empty = || toml::Value::Table(Default::default());
    let names = at(trusted, "settings_page.fixed").and_then(toml::Value::as_array);
    'names: for dotted in names.into_iter().flatten().filter_map(toml::Value::as_str) {
        let (parents, leaf) = dotted.rsplit_once('.').unwrap_or(("", dotted));
        let want = at(trusted, dotted);
        let mut node = &mut *merged;
        for part in parents.split('.').filter(|part| !part.is_empty()) {
            let Some(table) = node.as_table_mut() else {
                continue 'names;
            };
            if !table.get(part).is_some_and(toml::Value::is_table) {
                if want.is_none() {
                    continue 'names;
                }
                table.insert(part.to_owned(), empty());
            }
            node = &mut table[part];
        }
        if let Some(table) = node.as_table_mut() {
            match want {
                Some(value) => table.insert(leaf.to_owned(), value.clone()),
                None => table.remove(leaf),
            };
        }
    }
}

fn settings(merged: &toml::Value) -> Outcome<Settings> {
    let empty = toml::Value::Table(Default::default());
    let luks = at(merged, "security.luks").unwrap_or(&empty);
    if !luks.is_table()
        || merged
            .get("security")
            .is_some_and(|table| !table.is_table())
    {
        return Err("security.luks must be a table".into());
    }
    let flag = |key: &str, default: bool| match luks.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("security.luks.{key} must be a boolean")),
    };
    let enabled = flag("enabled", false)?;
    if luks
        .get("pin")
        .is_some_and(|pin| pin.as_str() != Some("tpm2"))
    {
        return Err("unsupported security.luks.pin for enrollment: only tpm2 is enrolled".into());
    }
    let clevis = match luks.get("backend").map(toml::Value::as_str) {
        None | Some(Some("systemd-cryptenroll")) => false,
        Some(Some("clevis")) => true,
        _ => return Err("unsupported enrollment backend".into()),
    };
    let pcrs = match luks.get("pcrs") {
        None => BTreeSet::from([7]),
        Some(value) => parse_pcrs(value)?,
    };
    let recovery = flag("recovery", true).map_err(|_| "recovery must be a boolean")?;
    if !recovery {
        return Err(
            "security.luks.recovery = false is refused: the recovery keyslot is mandatory".into(),
        );
    }
    Ok(Settings {
        enabled,
        clevis,
        pcrs,
    })
}

fn parse_pcrs(raw: &toml::Value) -> Outcome<BTreeSet<i64>> {
    let digits = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| text.parse().ok())?
    };
    let pcrs: Option<BTreeSet<i64>> = match raw {
        toml::Value::Integer(pcr) => Some(BTreeSet::from([*pcr])),
        toml::Value::String(text) => text.split(',').map(|part| digits(part.trim())).collect(),
        toml::Value::Array(rows) => rows
            .iter()
            .map(|row| row.as_integer().or_else(|| digits(row.as_str()?)))
            .collect(),
        _ => None,
    };
    pcrs.filter(|set| !set.is_empty() && set.iter().all(|pcr| (0..=23).contains(pcr)))
        .ok_or_else(|| BAD_PCRS.into())
}

fn configured_devices(crypttab: &Path) -> Outcome<Vec<(String, PathBuf)>> {
    let text = match fs::read_to_string(crypttab) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        read => read.map_err(|error| format!("{}: {error}", crypttab.display()))?,
    };
    let mut devices: Vec<(String, PathBuf)> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.next().filter(|name| !name.starts_with('#')) else {
            continue;
        };
        let source = fields.next().ok_or("invalid crypttab entry")?;
        let source = if let Some(id) = source.strip_prefix("UUID=") {
            format!("/dev/disk/by-uuid/{id}")
        } else if let Some(id) = source.strip_prefix("PARTUUID=") {
            format!("/dev/disk/by-partuuid/{id}")
        } else {
            source.to_owned()
        };
        let device = Some(source)
            .filter(|source| source.starts_with('/'))
            .and_then(|source| fs::canonicalize(source).ok())
            .ok_or_else(|| format!("configured encrypted device is unavailable: {name}"))?;
        if !fs::metadata(&device)?.file_type().is_block_device() {
            return Err(format!("crypttab source is not a block device: {name}").into());
        }
        if devices.iter().all(|known| known.1 != device) {
            devices.push((name.to_owned(), device));
        }
    }
    Ok(devices)
}

fn metadata(device: &Path) -> Outcome<Value> {
    let done = Command::new("cryptsetup")
        .args(["luksDump", "--dump-json-metadata"])
        .arg(device)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cryptsetup: {error}"))?;
    if !done.status.success() {
        return Err(format!("cannot inspect LUKS2 metadata: {}", device.display()).into());
    }
    let value: Value =
        serde_json::from_slice(&done.stdout).map_err(|_| "invalid LUKS2 metadata")?;
    if !value["tokens"].is_object() || !value["keyslots"].is_object() {
        return Err("incomplete LUKS2 metadata".into());
    }
    Ok(value)
}

fn tokens(value: &Value) -> impl Iterator<Item = &Value> {
    value["tokens"]
        .as_object()
        .into_iter()
        .flat_map(|t| t.values())
}

/// The token types present, with a clevis token bound to the TPM as `clevis-tpm2`.
fn token_kinds(value: &Value) -> Outcome<BTreeSet<&str>> {
    let mut kinds = BTreeSet::new();
    for token in tokens(value) {
        if !token.is_object() {
            return Err("invalid LUKS2 token".into());
        }
        let exists = |slot: &Value| {
            let slot = slot
                .as_str()
                .map_or_else(|| slot.to_string(), str::to_owned);
            value["keyslots"].get(slot).is_some()
        };
        let slots = token["keyslots"].as_array();
        if !slots.is_some_and(|slots| !slots.is_empty() && slots.iter().all(exists)) {
            return Err("LUKS2 token references missing keyslots".into());
        }
        match token["type"].as_str() {
            Some("clevis") => {
                if clevis_pin(token).ok_or("cannot inspect clevis token")? == "tpm2" {
                    kinds.insert("clevis-tpm2");
                }
            }
            Some(kind @ ("systemd-recovery" | "systemd-tpm2")) => {
                kinds.insert(kind);
            }
            _ => {}
        }
    }
    Ok(kinds)
}

/// The pin named in a clevis token's JWE header, empty when it names none; None when unreadable.
fn clevis_pin(token: &Value) -> Option<String> {
    let protected = token["jwe"]["protected"].as_str()?.trim_end_matches('=');
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(protected).ok()?).ok()?;
    match header.as_object()?.get("clevis") {
        None => Some(String::new()),
        Some(clevis) => Some(clevis.as_object()?.get("pin")?.as_str()?.to_owned()),
    }
}

fn expected(operation: &str, clevis: bool) -> &'static str {
    match (operation, clevis) {
        ("recovery", _) => "systemd-recovery",
        (_, true) => "clevis-tpm2",
        (_, false) => "systemd-tpm2",
    }
}

fn pending_operations(value: &Value, want: &Settings) -> Outcome<Vec<&'static str>> {
    let kinds = token_kinds(value)?;
    let same_policy = |token: &Value| {
        let policy = token["tpm2-pcrs"].as_array();
        let policy: Option<BTreeSet<i64>> =
            policy.and_then(|p| p.iter().map(Value::as_i64).collect());
        policy.as_ref() == Some(&want.pcrs)
    };
    if !want.clevis
        && kinds.contains("systemd-tpm2")
        && !tokens(value).any(|token| token["type"] == "systemd-tpm2" && same_policy(token))
    {
        return Err(
            "existing TPM2 PCR policy differs; review manually before changing keys".into(),
        );
    }
    Ok(["recovery", "tpm2"]
        .into_iter()
        .filter(|operation| !kinds.contains(expected(operation, want.clevis)))
        .collect())
}

fn enrollment_command(operation: &str, device: &Path, want: &Settings) -> Command {
    let pcrs: Vec<_> = want.pcrs.iter().map(i64::to_string).collect();
    let mut command = Command::new(match (operation, want.clevis) {
        ("recovery", _) | (_, false) => "systemd-cryptenroll",
        (_, true) => "clevis",
    });
    if operation == "recovery" {
        command.arg("--recovery-key").arg(device);
    } else if want.clevis {
        command.args(["luks", "bind", "-d"]).arg(device);
        command.args(["tpm2", &format!("{{\"pcr_ids\": \"{}\"}}", pcrs.join(","))]);
    } else {
        command.arg("--tpm2-device=auto");
        command
            .arg(format!("--tpm2-pcrs={}", pcrs.join("+")))
            .arg(device);
    }
    command
}

fn enroll(operation: &str, device: &Path, want: &Settings, mut terminal: &File) -> Outcome<()> {
    if !terminal.is_terminal() {
        return Err("enrollment requires an operator terminal".into());
    }
    // All three streams are the terminal: the recovery key must never reach a log or a file.
    let mut command = enrollment_command(operation, device, want);
    let status = command
        .stdin(terminal.try_clone()?)
        .stdout(terminal.try_clone()?)
        .stderr(terminal.try_clone()?)
        .env("SYSTEMD_LOG_TARGET", "console")
        .env("SYSTEMD_LOG_COLOR", "0")
        .status()
        .map_err(|_| {
            let program = command.get_program().to_string_lossy();
            format!("enrollment backend is unavailable: {program}")
        })?;
    if !status.success() {
        return Err("enrollment failed; see the operator terminal".into());
    }
    if !token_kinds(&metadata(device)?)?.contains(expected(operation, want.clevis)) {
        return Err("enrollment returned without the expected LUKS2 token".into());
    }
    if operation == "recovery" {
        terminal.write_all(
            b"Save the recovery key securely off this device, then press Enter to continue.\n",
        )?;
        let mut byte = [0];
        let mut answered = false;
        while terminal.read(&mut byte)? == 1 {
            answered = true;
            if byte == *b"\n" {
                break;
            }
        }
        if !answered {
            return Err("recovery-key acknowledgment interrupted".into());
        }
    }
    Ok(())
}

/// Held until the returned file is dropped.
fn enrollment_lock(path: &Path) -> Outcome<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let info = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    let own = info.uid() == unsafe { libc::geteuid() };
    if !info.is_file() || !own || info.permissions().mode() & 0o7777 != 0o600 {
        return Err("unsafe enrollment lock".into());
    }
    file.lock()?;
    Ok(file)
}

fn on_path(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    // An empty PATH finds nothing; split_paths would make it the current directory.
    if path.is_empty() {
        return false;
    }
    std::env::split_paths(&path).any(|dir| {
        fs::metadata(dir.join(program))
            .is_ok_and(|info| info.is_file() && info.permissions().mode() & 0o111 != 0)
    })
}

fn run(check: bool, interactive: bool, crypttab: &Path) -> Outcome<i32> {
    check_layers()?;
    let invalid = "the merged configuration is invalid";
    let mut merged = config().map_err(|_| invalid)?;
    let trusted = mios_resolver::resolve_below_user(None).map_err(|_| invalid)?;
    keep_fixed(&mut merged, &trusted);
    let want = settings(&merged)?;
    if !want.enabled {
        println!("LUKS enrollment disabled in merged configuration.");
        return Ok(0);
    }
    if !on_path("cryptsetup") {
        return Err("cryptsetup is unavailable".into());
    }
    let devices = configured_devices(crypttab)?;
    let mut pending = Vec::new();
    for (name, device) in &devices {
        let operations = pending_operations(&metadata(device)?, &want)?;
        if !operations.is_empty() {
            pending.push((name, device, operations.join(", ")));
        }
    }
    if pending.is_empty() {
        println!(
            "{}",
            if devices.is_empty() {
                "No encrypted devices configured."
            } else {
                "No LUKS enrollment pending."
            }
        );
        return Ok(0);
    }
    for (name, _, operations) in &pending {
        println!("{name}: pending {operations}");
    }
    if check {
        return Ok(2);
    }
    if !interactive {
        eprintln!(
            "Operator enrollment required: sudo /usr/libexec/mios/mios-luks-enroll --interactive"
        );
        return Ok(2);
    }
    if !["/dev/tpmrm0", "/dev/tpm0"]
        .iter()
        .any(|path| Path::new(path).exists())
    {
        return Err("TPM2 hardware is unavailable".into());
    }
    let _lock = enrollment_lock(Path::new("/run/lock/mios-luks-enroll.lock"))?;
    let terminal = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|error| format!("/dev/tty: {error}"))?;
    for (_, device, _) in pending {
        // Read again under the lock: another run may have finished this device meanwhile.
        for operation in pending_operations(&metadata(device)?, &want)? {
            enroll(operation, device, &want, &terminal)?;
        }
    }
    println!("Requested LUKS2 tokens verified.");
    Ok(0)
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let (mut check, mut interactive, mut unknown) = (false, false, Vec::new());
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}\n\noptions:\n  -h, --help     show this help message and exit\n  --check        read-only inspection; exit 2 if enrollment is pending\n  --interactive  enroll missing credentials on the controlling terminal");
                return 0;
            }
            "--check" | "--interactive" => {
                let (own, other, name) = if arg == "--check" {
                    (&mut check, interactive, "--interactive")
                } else {
                    (&mut interactive, check, "--check")
                };
                if other {
                    eprintln!("{USAGE}\nmios-luks-enroll: error: argument {arg}: not allowed with argument {name}");
                    return 2;
                }
                *own = true;
            }
            other => unknown.push(other),
        }
    }
    if !unknown.is_empty() {
        let unknown = unknown.join(" ");
        eprintln!("{USAGE}\nmios-luks-enroll: error: unrecognized arguments: {unknown}");
        return 2;
    }
    run(check, interactive, Path::new("/etc/crypttab")).unwrap_or_else(|error| {
        eprintln!("LUKS enrollment: {error}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{os::fd::FromRawFd, ptr::null_mut};

    fn want(clevis: bool, pcrs: &[i64]) -> Settings {
        Settings {
            enabled: true,
            clevis,
            pcrs: pcrs.iter().copied().collect(),
        }
    }

    fn error<T>(result: Outcome<T>) -> String {
        result.err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn settings_tokens_devices_and_the_lock_fail_closed() {
        let read = |body: &str| settings(&format!("[security.luks]\n{body}").parse().unwrap());
        let good = read("enabled = true\npcrs = \"14, 7\"\nbackend = \"clevis\"").unwrap();
        assert!(good.enabled && good.clevis && good.pcrs == BTreeSet::from([7, 14]));
        assert!(!read("pcrs = [7, \"07\"]").unwrap().enabled);
        for (body, message) in [
            ("pcrs = [7, true]", BAD_PCRS),
            ("pcrs = [24]", BAD_PCRS),
            ("pcrs = []", BAD_PCRS),
            ("pcrs = true", BAD_PCRS),
            ("pcrs = \"\"", BAD_PCRS),
            ("pcrs = \"7,\"", BAD_PCRS),
            ("pcrs = [\" 7\"]", BAD_PCRS),
            ("pcrs = -1", BAD_PCRS),
            ("pcrs = 7.0", BAD_PCRS),
            (
                "recovery = false",
                "security.luks.recovery = false is refused: the recovery keyslot is mandatory",
            ),
            ("recovery = \"yes\"", "recovery must be a boolean"),
            ("enabled = 1", "security.luks.enabled must be a boolean"),
            (
                "pin = \"tang\"",
                "unsupported security.luks.pin for enrollment: only tpm2 is enrolled",
            ),
            ("backend = \"\"", "unsupported enrollment backend"),
        ] {
            assert_eq!(error(read(body)), message, "{body}");
        }

        // A fixed setting keeps its vendor or host value; None is a refusal.
        let off = "security.luks = {enabled = false, backend = \"clevis\"}";
        let on = "{enabled = true}";
        let one = "security.luks.enabled";
        for (fixed, luks, user, enabled_and_clevis) in [
            ("security.luks", on, off, Some((true, false))),
            ("security", on, "security = 1", Some((true, false))),
            (one, on, off, Some((true, true))),
            // The lower tiers leave this one out, so it is removed.
            ("security.luks.backend", on, off, Some((false, false))),
            ("users", on, off, Some((false, true))),
            (one, "{}", "security.luks = 1", None),
        ] {
            let trusted =
                format!("[security]\nluks = {luks}\n[settings_page]\nfixed = [\"{fixed}\"]");
            let mut merged = user.parse().unwrap();
            keep_fixed(&mut merged, &trusted.parse().unwrap());
            let kept = settings(&merged).map(|s| (s.enabled, s.clevis)).ok();
            assert_eq!(kept, enabled_and_clevis, "{fixed} over {user}");
        }

        let pending = |rows: &Value, want: &Settings| {
            let rows = rows.as_array().unwrap().iter().enumerate();
            let tokens: serde_json::Map<_, _> =
                rows.map(|(i, t)| (i.to_string(), t.clone())).collect();
            let keyslots = json!({"0": {}, "1": {}, "2": {}});
            pending_operations(&json!({"tokens": tokens, "keyslots": keyslots}), want)
        };
        let clevis = |header: &str| json!({"type": "clevis", "keyslots": ["1"], "jwe": {"protected": URL_SAFE_NO_PAD.encode(header)}});
        let pinned = |pin: &str| clevis(&json!({"clevis": {"pin": pin}}).to_string());
        let tpm = json!({"type": "systemd-tpm2", "keyslots": ["1"], "tpm2-pcrs": [7]});
        let recovery = json!({"type": "systemd-recovery", "keyslots": [2]});
        let (native, bound) = (want(false, &[7]), want(true, &[7]));
        for (rows, want, expected) in [
            (json!([]), &native, vec!["recovery", "tpm2"]),
            (json!([recovery]), &native, vec!["tpm2"]),
            (json!([tpm]), &native, vec!["recovery"]),
            (json!([tpm, recovery]), &native, vec![]),
            (json!([pinned("tpm2"), recovery]), &bound, vec![]),
            (json!([pinned("tang"), recovery]), &bound, vec!["tpm2"]),
        ] {
            assert_eq!(pending(&rows, want).unwrap(), expected, "{rows}");
        }
        let missing = "LUKS2 token references missing keyslots";
        for (token, want, message) in [
            (
                tpm,
                &want(false, &[7, 14]),
                "existing TPM2 PCR policy differs; review manually before changing keys",
            ),
            (clevis("not json"), &bound, "cannot inspect clevis token"),
            (
                json!({"type": "clevis", "keyslots": ["1"]}),
                &bound,
                "cannot inspect clevis token",
            ),
            (json!({"type": "systemd-tpm2"}), &bound, missing),
            (
                json!({"type": "systemd-tpm2", "keyslots": ["9"]}),
                &bound,
                missing,
            ),
            (json!(1), &bound, "invalid LUKS2 token"),
        ] {
            assert_eq!(error(pending(&json!([token]), want)), message, "{token}");
        }

        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("crypttab");
        assert!(configured_devices(&table).unwrap().is_empty());
        let not_block = format!("# none\n\nroot {} none luks\n", table.display());
        let unavailable = "configured encrypted device is unavailable: root";
        for (rows, message) in [
            (
                not_block.as_str(),
                "crypttab source is not a block device: root",
            ),
            ("root", "invalid crypttab entry"),
            ("root UUID=none", unavailable),
            ("root LABEL=x", unavailable),
        ] {
            fs::write(&table, rows).unwrap();
            assert_eq!(error(configured_devices(&table)), message, "{rows}");
        }

        let path = dir.path().join("lock");
        let held = enrollment_lock(&path).unwrap();
        assert_eq!(held.metadata().unwrap().mode() & 0o7777, 0o600);
        assert!(File::open(&path).unwrap().try_lock().is_err());
        drop(held);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(error(enrollment_lock(&path)), "unsafe enrollment lock");
        std::os::unix::fs::symlink(&path, dir.path().join("link")).unwrap();
        assert!(enrollment_lock(&dir.path().join("link")).is_err());
    }

    /// Runs itself again with stub programs on PATH, so no other test sees that PATH.
    #[test]
    fn enrollment_uses_the_terminal_and_verifies_the_token() {
        let script = |dir: &Path, name: &str, body: &str| {
            let path = dir.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let Some(dir) = std::env::var_os("LUKS_STUBS").map(PathBuf::from) else {
            let dir = tempfile::tempdir().unwrap();
            script(dir.path(), "cryptsetup", "cat \"$LUKS_STUBS/dump\"");
            script(
                dir.path(),
                "systemd-cryptenroll",
                "[ -t 0 ] || exit 1\necho \"$*\" >> \"$LUKS_STUBS/argv\"; echo KEY-ON-TTY; echo $SYSTEMD_LOG_TARGET >&2\ncp \"$LUKS_STUBS/next\" \"$LUKS_STUBS/dump\"",
            );
            let path = format!("{}:/usr/bin:/bin", dir.path().display());
            let done = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("port::mios_luks_enroll::tests::enrollment_uses_the_terminal_and_verifies_the_token")
                .env("LUKS_STUBS", dir.path())
                .env("PATH", path)
                .env("MIOS_VENDOR_TOML", dir.path().join("vendor.toml"))
                .env("MIOS_VENDOR_TOML_D", dir.path().join("vendor.d"))
                .env("MIOS_HOST_TOML", dir.path().join("host.toml"))
                .env("MIOS_USER_TOML", dir.path().join("user.toml"))
                .output()
                .unwrap();
            let text =
                String::from_utf8_lossy(&done.stdout) + String::from_utf8_lossy(&done.stderr);
            assert!(done.status.success() && text.contains("1 passed"), "{text}");
            assert!(!text.contains("KEY-ON-TTY"));
            return;
        };
        let (mut master, mut slave) = (0, 0);
        // SAFETY: both out-pointers are valid and the descriptors are owned once, just below.
        let (mut master, slave) = unsafe {
            assert_eq!(
                libc::openpty(&mut master, &mut slave, null_mut(), null_mut(), null_mut()),
                0
            );
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        };
        let (native, disk) = (want(false, &[7, 14]), Path::new("/dev/stub"));
        let refused = |operation: &str| error(enroll(operation, disk, &native, &slave));
        let bare = r#"{"tokens": {}, "keyslots": {"0": {}}}"#;
        let recovery = r#"{"tokens": {"0": {"type": "systemd-recovery", "keyslots": ["0"]}}, "keyslots": {"0": {}}}"#;
        fs::write(dir.join("dump"), bare).unwrap();
        fs::write(dir.join("next"), recovery).unwrap();
        master.write_all(b"\n").unwrap();
        enroll("recovery", disk, &native, &slave).unwrap();
        let mut shown = String::new();
        while !shown.contains("Enter to continue") {
            let mut part = [0; 256];
            let size = master.read(&mut part).unwrap();
            shown.push_str(&String::from_utf8_lossy(&part[..size]));
        }
        assert!(
            shown.contains("KEY-ON-TTY\r\nconsole\r\nSave the recovery key"),
            "{shown}"
        );

        // The tool said yes, but the device has no TPM2 token.
        assert!(refused("tpm2").contains("without the expected"));
        assert_eq!(
            fs::read_to_string(dir.join("argv")).unwrap(),
            "--recovery-key /dev/stub\n--tpm2-device=auto --tpm2-pcrs=7+14 /dev/stub\n"
        );
        let both = r#"{"tokens": {"0": {"type": "systemd-recovery", "keyslots": ["0"]}, "1": {"type": "systemd-tpm2", "keyslots": ["1"], "tpm2-pcrs": [7, 14]}}, "keyslots": {"0": {}, "1": {}}}"#;
        fs::write(dir.join("next"), both).unwrap();
        enroll("tpm2", disk, &native, &slave).unwrap();
        // Ctrl-D instead of Enter is not an acknowledgment.
        master.write_all(b"\x04").unwrap();
        assert!(refused("recovery").contains("interrupted"));
        let bind = enrollment_command("tpm2", disk, &want(true, &[7, 14]));
        assert_eq!(
            bind.get_args().collect::<Vec<_>>(),
            [
                "luks",
                "bind",
                "-d",
                "/dev/stub",
                "tpm2",
                "{\"pcr_ids\": \"7,14\"}"
            ]
        );
        let argv = || fs::read_to_string(dir.join("argv")).unwrap();
        script(
            &dir,
            "systemd-cryptenroll",
            "echo ran >> \"$LUKS_STUBS/argv\"; echo SECRET; exit 1",
        );
        assert_eq!(
            refused("tpm2"),
            "enrollment failed; see the operator terminal"
        );
        let (file, before) = (File::open(dir.join("dump")).unwrap(), argv());
        assert_eq!(
            error(enroll("tpm2", disk, &native, &file)),
            "enrollment requires an operator terminal"
        );

        // The whole read-only run, on any block device this machine has; the stub never opens it.
        let vendor = "[security.luks]\nenabled = true\npcrs = \"7,14\"\n";
        fs::write(dir.join("vendor.toml"), vendor).unwrap();
        let table = dir.join("crypttab");
        let check = || run(true, false, &table);
        assert_eq!(check().unwrap(), 0);
        let block = fs::read_dir("/dev")
            .unwrap()
            .flatten()
            .find(|entry| entry.file_type().is_ok_and(|kind| kind.is_block_device()));
        if let Some(block) = block {
            fs::write(&table, format!("root {} none\n", block.path().display())).unwrap();
            // Complete, so not even --interactive looks for a TPM or a terminal.
            assert_eq!(run(false, true, &table).unwrap(), 0);
            fs::write(dir.join("dump"), bare).unwrap();
            assert_eq!(check().unwrap(), 2);
            assert_eq!(run(false, false, &table).unwrap(), 2);
        }
        assert_eq!(argv(), before);
        script(&dir, "cryptsetup", "echo SECRET; echo SECRET >&2; exit 1");
        assert_eq!(
            error(metadata(disk)),
            "cannot inspect LUKS2 metadata: /dev/stub"
        );
        for (label, user) in [
            ("unclosed string", &b"[security]\ntoken = \"SECRET\n"[..]),
            ("byte order mark", &b"\xef\xbb\xbfx = 1\n"[..]),
            ("not UTF-8", &b"x = \"\xff\"\n"[..]),
        ] {
            fs::write(dir.join("user.toml"), user).unwrap();
            let why = error(check());
            assert!(
                why.ends_with("user.toml: does not parse as TOML"),
                "{label}: {why}"
            );
        }
        std::os::unix::fs::symlink("absent", dir.join("host.toml")).unwrap();
        assert!(error(check()).ends_with("host.toml: not a regular file"));
    }
}
