// AI-hint: Rebuilds an OCI layout from a block-level delta bundle, and gives the owner's locked login its password at runtime from the login database or from its own console.
// AI-related: usr/libexec/mios/mios-oci-delta-service.sh, usr/libexec/mios/build/mios-rechunk, usr/lib/systemd/system/mios-owner-password.service, usr/lib/systemd/system/mios-owner-password-console.service, src/mios-rs/mios-runtime/src/shared/mios_access.rs, usr/share/mios/mios.toml [accounts]
use crate::{
    shared::{
        mios_access::{from_database, is_password, OWNER_UID},
        mios_credentials::{refuse_broken_layers, sha512_crypt},
    },
    support::{at, config, run, standard_flags, Json, Outcome},
};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, IsTerminal, Read, Seek, SeekFrom, Write},
    os::fd::{AsFd, AsRawFd},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-oci-delta-apply", delta_main),
    ("mios-owner-password", owner_main),
];

/// A reader that went away stops no work here.
fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

const BLOCK_SIZE: u64 = 1024 * 1024;
const DELTA_USAGE: &str = "usage: mios-oci-delta-apply [-h] --key KEY old_dir new_dir in_tar";
const DELTA_HELP: &str = "
Apply a block-level delta to an OCI directory

positional arguments:
  old_dir     Previous OCI directory
  new_dir     Output New OCI directory
  in_tar      Input delta tar file

options:
  -h, --help  show this help message and exit
  --key KEY   PEM file with the Ed25519 public key the bundle must be signed with";

#[derive(serde::Deserialize)]
struct Manifest {
    files: BTreeMap<PathBuf, Rebuilt>,
}

#[derive(serde::Deserialize)]
struct Rebuilt {
    size: u64,
    blocks: Vec<Block>,
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Block {
    Copy {
        source: PathBuf,
        index: u64,
        sha256: String,
    },
    Data {
        file: PathBuf,
        sha256: String,
    },
}

fn hex(digest: Sha256) -> String {
    format!("{:x}", digest.finalize())
}

/// `name` below `folder`; the bundle came over the network, so a path that leads out of it is refused.
fn inside(folder: &Path, name: &Path) -> Outcome<PathBuf> {
    let plain = name
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !plain || name.as_os_str().is_empty() {
        return Err(format!(
            "the manifest names a path outside its directory: {}",
            name.display()
        )
        .into());
    }
    Ok(folder.join(name))
}

fn open(path: &Path) -> Outcome<File> {
    File::open(path).map_err(|e| format!("{}: {e}", path.display()).into())
}

/// The bundle holds files and directories only: a link in it would make this program read a file of the host.
fn only_files(folder: &Path) -> Outcome<()> {
    for entry in fs::read_dir(folder)? {
        let (entry, path) = entry.map(|e| (e.file_type(), e.path()))?;
        match entry? {
            kind if kind.is_dir() => only_files(&path)?,
            kind if kind.is_file() => {}
            _ => return Err("the delta bundle holds a link or a special file".into()),
        }
    }
    Ok(())
}

/// A block as mios-rechunk packed it: raw where the build had no zstd, and this machine then has none either.
fn unpacked(path: &Path) -> Outcome<Vec<u8>> {
    let done = Command::new("zstd")
        .args(["-d", "-c", "--quiet"])
        .arg(path)
        .stdin(Stdio::null())
        .output();
    match done {
        Ok(done) if done.status.success() => Ok(done.stdout),
        Ok(done) => Err(format!("zstd: {}", String::from_utf8_lossy(&done.stderr).trim()).into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let mut bytes = Vec::new();
            open(path)?.read_to_end(&mut bytes)?;
            Ok(bytes)
        }
        Err(e) => Err(format!("zstd: {e}").into()),
    }
}

/// What comes before the 32 key bytes in an Ed25519 SubjectPublicKeyInfo.
const SPKI: [u8; 12] = [48, 42, 48, 5, 6, 3, 43, 101, 112, 3, 33, 0];

fn public_key(path: &str) -> Outcome<ed25519_dalek::VerifyingKey> {
    let text = fs::read_to_string(path).map_err(|e| format!("public key {path}: {e}"))?;
    let bytes: Option<[u8; 32]> = (|| {
        let body = text
            .trim()
            .strip_prefix("-----BEGIN PUBLIC KEY-----")?
            .strip_suffix("-----END PUBLIC KEY-----")?;
        let body: String = body.split_whitespace().collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(body)
            .ok()?;
        der.strip_prefix(&SPKI)?.try_into().ok()
    })();
    bytes
        .and_then(|bytes| ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok())
        .ok_or_else(|| format!("{path} is not a PEM Ed25519 public key").into())
}

fn check_signature(manifest: &[u8], signature: &Path, key: &str) -> Outcome<()> {
    let key = public_key(key)?;
    let signature = match fs::read(signature) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err("the delta bundle is not signed: it holds no signature.ed25519".into())
        }
        read => read.map_err(|e| format!("signature.ed25519: {e}"))?,
    };
    let signature = ed25519_dalek::Signature::from_slice(&signature)
        .map_err(|_| "signature.ed25519 is not a raw 64-byte signature")?;
    key.verify_strict(manifest, &signature)
        .map_err(|_| "the signature does not match manifest.json and this public key".into())
}

fn apply_delta(old: &Path, new: &Path, bundle: &str, key: &str) -> Outcome<()> {
    say(&format!("Extracting delta bundle {bundle}..."));
    let work = tempfile::tempdir()?;
    let status = Command::new("tar")
        .args(["-x", "--force-local", "--no-same-owner", "-C"])
        .arg(work.path())
        .arg(format!("--file={bundle}"))
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    if !status.success() {
        return Err(format!("cannot extract {bundle}").into());
    }
    only_files(work.path())?;

    let mut text = Vec::new();
    open(&work.path().join("manifest.json"))?.read_to_end(&mut text)?;
    check_signature(&text, &work.path().join("signature.ed25519"), key)?;
    say("The signature matches the public key.");
    let manifest: Manifest =
        serde_json::from_slice(&text).map_err(|e| format!("manifest.json: {e}"))?;

    // Every path is checked before the first byte is written.
    for (name, file) in &manifest.files {
        inside(new, name)?;
        for block in &file.blocks {
            match block {
                Block::Copy { source, .. } => inside(old, source)?,
                Block::Data { file, .. } => inside(work.path(), file)?,
            };
        }
    }
    say("Reconstructing new OCI layout...");
    fs::create_dir_all(new)?;
    for (name, file) in &manifest.files {
        let path = inside(new, name)?;
        fs::create_dir_all(path.parent().unwrap_or(new))?;
        let mut out = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut size = 0;
        for block in &file.blocks {
            let (bytes, sha256, operation) = match block {
                Block::Copy {
                    source,
                    index,
                    sha256,
                } => {
                    let mut from = open(&inside(old, source)?)?;
                    from.seek(SeekFrom::Start(index.saturating_mul(BLOCK_SIZE)))?;
                    let mut bytes = Vec::new();
                    from.take(BLOCK_SIZE).read_to_end(&mut bytes)?;
                    (bytes, sha256, "copy")
                }
                Block::Data { file, sha256 } => (
                    unpacked(&inside(&work.path().join("data"), file)?)?,
                    sha256,
                    "data",
                ),
            };
            if *sha256 != hex(Sha256::new().chain_update(&bytes)) {
                return Err(format!(
                    "Block hash mismatch for {operation} operation in {}",
                    name.display()
                )
                .into());
            }
            out.write_all(&bytes)?;
            size += bytes.len() as u64;
        }
        if size != file.size {
            return Err(format!(
                "File {} size mismatch. Expected {}, got {size}",
                name.display(),
                file.size
            )
            .into());
        }
    }
    say(&format!(
        "Successfully reconstructed OCI layout at {}",
        new.display()
    ));
    Ok(())
}

/// The three paths and the key. As argparse does, a word that starts with "-" and has no space is an option.
fn delta_arguments(args: &[String]) -> Result<(Vec<&str>, &str), String> {
    let option = |word: &str| word.len() > 1 && word.starts_with('-') && !word.contains(' ');
    let (mut paths, mut key, mut unknown) = (Vec::new(), None, Vec::new());
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "--" => paths.extend(words.by_ref()),
            "--key" => match words.next() {
                Some(value) if !option(value) => key = Some(value),
                _ => return Err("argument --key: expected one argument".into()),
            },
            _ if word.starts_with("--key=") => key = Some(&word["--key=".len()..]),
            _ if option(word) => unknown.push(word),
            _ => paths.push(word),
        }
    }
    let wanted = ["old_dir", "new_dir", "in_tar"];
    let mut missing = wanted[paths.len().min(wanted.len())..].to_vec();
    if key.is_none() {
        missing.push("--key");
    }
    let (Some(key), true) = (key, missing.is_empty()) else {
        let missing = missing.join(", ");
        return Err(format!("the following arguments are required: {missing}"));
    };
    unknown.extend(paths.drain(wanted.len()..));
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok((paths, key))
}

fn delta_main(args: &[String]) -> i32 {
    if args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "-h" || arg == "--help")
    {
        say(&format!("{DELTA_USAGE}\n{DELTA_HELP}"));
        return 0;
    }
    let (paths, key) = match delta_arguments(args) {
        Ok(parsed) => parsed,
        Err(why) => {
            eprintln!("{DELTA_USAGE}\nmios-oci-delta-apply: error: {why}");
            return 2;
        }
    };
    match apply_delta(Path::new(paths[0]), Path::new(paths[1]), paths[2], key) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ERROR: {e}");
            1
        }
    }
}

const OWNER_HELP: &str = "Gives the owner's login its password at runtime.

  mios-owner-password            one pass: a locked owner login takes its password from the login database
  mios-owner-password --check    prints what a pass would do, and changes nothing
  mios-owner-password --console  a pass that, when no login database answers within
                                 [accounts].owner_database_wait_s, asks for the password at this terminal

An image bakes no password: the owner's login is made locked. Only a locked or empty password is ever filled; once
the login has a password, nothing here changes it again, whatever the database says. A settings file that cannot
be read or does not parse stops it with exit status 1, and nothing changes.";

/// What a login holds that no password opens: locked by useradd, sysusers or passwd, or nothing at all. A hash
/// behind a "!" is a password its owner locked on purpose, so it is not one of these.
const NO_PASSWORD: [&str; 7] = ["", "!", "!!", "!*", "*", "*LK*", "x"];
/// No password yet: the login database does not answer or does not have the owner.
const EXIT_WAIT: i32 = 4;
const SHADOW: &str = "/etc/shadow";
/// One writer at a time: the timer's pass and the console's pass can both be waiting when the network arrives.
const LOCK: &str = "/run/lock/mios-owner-password.lock";
const RETRY: Duration = Duration::from_secs(5);

/// The password field of `name`, or None when the login is not there.
fn shadow_field(name: &str, shadow: &str) -> Outcome<Option<String>> {
    let text = fs::read(shadow).map_err(|e| format!("{shadow}: {e}"))?;
    let field = String::from_utf8_lossy(&text).lines().find_map(|line| {
        let mut parts = line.split(':');
        (parts.next() == Some(name)).then(|| parts.next().map(str::to_owned))?
    });
    Ok(field)
}

fn needs_password(field: Option<&str>) -> bool {
    field.is_some_and(|field| NO_PASSWORD.contains(&field))
}

#[derive(Debug, PartialEq)]
enum Plan {
    Keep,
    Take(String),
    Wait,
}

fn plan(field: Option<&str>, name: &str, rows: Option<&[Json]>, database: bool) -> (Plan, String) {
    if field.is_none() {
        return (
            Plan::Wait,
            format!("there is no login {name} in /etc/shadow"),
        );
    }
    if !needs_password(field) {
        return (
            Plan::Keep,
            format!("{name} already has a password; it is never changed here"),
        );
    }
    if !database {
        return (Plan::Wait, "[accounts].owner_from_database is false".into());
    }
    let Some(rows) = rows else {
        let why = "the login database does not answer, or does not know the owner yet";
        return (Plan::Wait, why.into());
    };
    let Some(row) = rows.iter().find(|row| {
        row.get("uid") == Some(&Json::Int(OWNER_UID))
            && row.get("name").and_then(Json::as_str) == Some(name)
    }) else {
        let why = format!("the login database has no owner row (UID {OWNER_UID}) named {name}");
        return (Plan::Wait, why);
    };
    match row.get("password_hash").and_then(Json::as_str) {
        Some(hash) if is_password(hash) => (
            Plan::Take(hash.into()),
            format!("give {name} the owner's password from the login database"),
        ),
        _ => (
            Plan::Wait,
            "the owner's row in the login database has no password yet".into(),
        ),
    }
}

/// The hash goes to `chpasswd` on stdin (an argument would show in the process list), under the lock and only if the
/// login is STILL without a password: a password set during a database wait or while a person types is the one that
/// stays.
fn give(name: &str, hash: &str, shadow: &str, lock: &str, chpasswd: &str) -> Outcome<bool> {
    let held = File::options()
        .append(true)
        .create(true)
        .open(lock)
        .map_err(|e| format!("{lock}: {e}"))?;
    held.lock().map_err(|e| format!("{lock}: {e}"))?;
    if !needs_password(shadow_field(name, shadow)?.as_deref()) {
        say(&format!(
            "mios-owner-password: {name} got a password meanwhile; it is kept"
        ));
        return Ok(true);
    }
    let done = run(
        &[chpasswd, "-e"],
        Some(format!("{name}:{hash}\n").as_bytes()),
        None,
    )
    .map_err(|e| format!("{chpasswd}: {e}"))?;
    if done.code != 0 {
        eprintln!("mios-owner-password: chpasswd refused the password for {name}");
    }
    Ok(done.code == 0)
}

extern "C" fn interrupted(_: libc::c_int) {}

/// One line typed at `tty` without echo. Ctrl-C ends the program, but only after the terminal has its echo back.
fn hidden_line(tty: &File, prompt: &str) -> Outcome<String> {
    let fd = tty.as_raw_fd();
    let mut line = Vec::new();
    // SAFETY: both structures are plain C data that the calls fill, `fd` stays open, and the handler does nothing.
    let read = unsafe {
        let mut before: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut before) != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut silent = before;
        silent.c_lflag &= !libc::ECHO;
        // No SA_RESTART: the signal has to end the read.
        let mut wake: libc::sigaction = std::mem::zeroed();
        wake.sa_sigaction = interrupted as extern "C" fn(libc::c_int) as libc::sighandler_t;
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGINT, &wake, &mut old);
        let read = if libc::tcsetattr(fd, libc::TCSAFLUSH, &silent) == 0 {
            (&mut &*tty)
                .write_all(prompt.as_bytes())
                .and_then(|()| type_line(tty, &mut line))
        } else {
            Err(std::io::Error::last_os_error())
        };
        libc::tcsetattr(fd, libc::TCSAFLUSH, &before);
        libc::sigaction(libc::SIGINT, &old, std::ptr::null_mut());
        if read
            .as_ref()
            .is_err_and(|e| e.kind() == ErrorKind::Interrupted)
        {
            libc::raise(libc::SIGINT);
        }
        read
    };
    let _ = (&mut &*tty).write_all(b"\n");
    read?;
    if line.is_empty() {
        return Err("the terminal closed before a password was typed".into());
    }
    let text = String::from_utf8(line).map_err(|_| "the typed password is not UTF-8")?;
    Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
}

fn type_line(mut tty: &File, line: &mut Vec<u8>) -> std::io::Result<()> {
    let mut bytes = [0; 4096];
    while line.last() != Some(&b'\n') {
        match tty.read(&mut bytes)? {
            0 => break,
            count => line.extend_from_slice(&bytes[..count]),
        }
    }
    Ok(())
}

/// The hash of a password typed twice at `tty`.
fn ask(tty: &File, name: &str, min_length: i64) -> Outcome<String> {
    say(&format!(
        "\nThis machine has no login database to take the password of {name} from."
    ));
    loop {
        let first = hidden_line(tty, &format!("New password for {name}: "))?;
        if (first.chars().count() as i64) < min_length {
            say(&format!("At least {min_length} characters."));
        } else if hidden_line(tty, "The same again: ")? != first {
            say("The two were not the same.");
        } else {
            return Ok(sha512_crypt(&first)?);
        }
    }
}

/// The name of UID 1000. getent, because a static binary itself sees only /etc/passwd.
fn owner_name() -> Outcome<Option<String>> {
    let limit = Some(Duration::from_secs(15));
    let done = run(&["getent", "passwd", &OWNER_UID.to_string()], None, limit)
        .map_err(|e| format!("getent: {e}"))?;
    match done.code {
        0 => Ok(String::from_utf8_lossy(&done.stdout)
            .split(':')
            .next()
            .map(str::to_owned)),
        2 => Ok(None),
        code => Err(format!("getent: exit status {code}").into()),
    }
}

fn number(data: &toml::Value, key: &str, default: i64) -> Outcome<i64> {
    match at(data, key) {
        None => Ok(default),
        Some(toml::Value::Integer(value)) => Ok(*value),
        Some(toml::Value::Float(value)) => Ok(*value as i64),
        Some(toml::Value::String(text)) if text.is_empty() => Ok(0),
        Some(value) => value
            .as_str()
            .and_then(|text| text.trim().parse().ok())
            .ok_or_else(|| format!("[{} is not a number", key.replace('.', "].")).into()),
    }
}

/// What a pass reads and writes. The tests put temporary files here.
struct Place<'a> {
    shadow: &'a str,
    lock: &'a str,
    chpasswd: &'a str,
    retry: Duration,
}

/// The hash of a password typed at this terminal, or None when there is none.
fn ask_here(name: &str, min_length: i64) -> Outcome<Option<String>> {
    let (input, output) = (std::io::stdin(), std::io::stdout());
    if !input.is_terminal() || !output.is_terminal() {
        return Ok(None);
    }
    let tty = File::options().read(true).write(true).open("/dev/tty");
    let tty = tty.or_else(|_| input.as_fd().try_clone_to_owned().map(File::from))?;
    ask(&tty, name, min_length).map(Some)
}

/// One pass for the login `name`. `rows` asks the login database, `typed` the person at the console.
fn owner_pass(
    (name, data): (&str, &toml::Value),
    (check, console): (bool, bool),
    place: &Place,
    mut rows: impl FnMut() -> Option<Vec<Json>>,
    typed: impl FnOnce(&str, i64) -> Outcome<Option<String>>,
) -> Outcome<i32> {
    let database = at(data, "accounts.owner_from_database") != Some(&toml::Value::Boolean(false));
    let wait = number(data, "accounts.owner_database_wait_s", 90)?;
    let min_length = match number(data, "accounts.owner_password_min_length", 8)? {
        0 => 1,
        length => length,
    };
    let mut look = || -> Outcome<_> {
        let field = shadow_field(name, place.shadow)?;
        let asks = database && needs_password(field.as_deref());
        let rows = asks.then(&mut rows).flatten();
        Ok(plan(field.as_deref(), name, rows.as_deref(), database))
    };
    let wait = Duration::from_secs(if console && !check {
        wait.max(0) as u64
    } else {
        0
    });
    let (mut verdict, mut why) = look()?;
    let start = Instant::now();
    while verdict == Plan::Wait && start.elapsed() < wait {
        std::thread::sleep(place.retry);
        (verdict, why) = look()?;
    }
    say(&format!("mios-owner-password: {why}"));
    let hash = match verdict {
        _ if check => return Ok(0),
        Plan::Keep => return Ok(0),
        Plan::Take(hash) => hash,
        Plan::Wait => {
            if !console || !needs_password(shadow_field(name, place.shadow)?.as_deref()) {
                return Ok(EXIT_WAIT);
            }
            match typed(name, min_length)? {
                Some(hash) => hash,
                None => return Ok(EXIT_WAIT),
            }
        }
    };
    let given = give(name, &hash, place.shadow, place.lock, place.chpasswd)?;
    Ok(i32::from(!given))
}

fn owner_login(check: bool, console: bool) -> Outcome<i32> {
    let Some(name) = owner_name()? else {
        say(&format!(
            "mios-owner-password: no login with UID {OWNER_UID} on this machine"
        ));
        return Ok(0);
    };
    // A skipped file could be the one that keeps the database's password away from this login.
    refuse_broken_layers(None, false)
        .map_err(|why| format!("{why}. Repair that file; the login of {name} was not changed"))?;
    let data = config()?;
    let place = Place {
        shadow: SHADOW,
        lock: LOCK,
        chpasswd: "chpasswd",
        retry: RETRY,
    };
    owner_pass(
        (&name, &data),
        (check, console),
        &place,
        from_database,
        ask_here,
    )
}

fn owner_main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-owner-password", OWNER_HELP, args) {
        return code;
    }
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    owner_login(has("--check"), has("--console")).unwrap_or_else(|e| {
        eprintln!("mios-owner-password: {e}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    const HASH: &str = "$6$saltsalt$aaaa";

    fn owner(row: &str) -> Vec<Json> {
        vec![Json::parse(row).unwrap()]
    }

    #[test]
    fn only_a_locked_login_takes_a_whole_hash_of_the_owner() {
        let good = owner(&format!(
            r#"{{"name":"kim","uid":1000,"password_hash":"{HASH}"}}"#
        ));
        let verdict = |field, rows: Option<&[Json]>, database| plan(field, "kim", rows, database).0;
        for field in ["!*", "!", "", "*", "!!"] {
            assert_eq!(
                verdict(Some(field), Some(&good), true),
                Plan::Take(HASH.into())
            );
        }
        for field in ["$6$other$x", "!$6$locked$x"] {
            assert_eq!(verdict(Some(field), Some(&good), true), Plan::Keep);
        }
        assert_eq!(verdict(Some("!*"), Some(&good), false), Plan::Wait);
        assert_eq!(verdict(Some("!*"), None, true), Plan::Wait);
        assert_eq!(verdict(None, Some(&good), true), Plan::Wait);
        for row in [
            r#"{"name":"other","uid":1000,"password_hash":"$6$a$b"}"#,
            r#"{"name":"kim","uid":1001,"password_hash":"$6$a$b"}"#,
            r#"{"name":"kim","uid":1000,"password_hash":null}"#,
            r#"{"name":"kim","uid":1000,"password_hash":"$6$a$b\nroot::0"}"#,
        ] {
            assert_eq!(
                verdict(Some("!*"), Some(&owner(row)), true),
                Plan::Wait,
                "{row}"
            );
        }
    }

    /// A stand-in for chpasswd that keeps its input, or refuses.
    fn stand_in(folder: &Path, body: &str) -> String {
        let path = |name| folder.join(name).to_string_lossy().into_owned();
        let (source, program) = (path("source"), path("chpasswd"));
        fs::write(&source, format!("#!/bin/sh\n{body}\n")).unwrap();
        // Another process writes the program: one that a test forking next to this holds open cannot be executed.
        let done = run(&["install", "-m", "755", &source, &program], None, None).unwrap();
        assert_eq!(done.code, 0);
        program
    }

    #[test]
    fn a_password_set_while_another_pass_holds_the_lock_stays() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
        let (shadow, lock, got) = (path("shadow"), path("lock"), path("got"));
        let chpasswd = stand_in(folder.path(), &format!("echo \"$@\" > {got}; cat >> {got}"));
        let locked = "root:!:1::::::\nkim:!*:20000:0:99999:7:::\n";
        fs::write(&shadow, locked).unwrap();
        assert_eq!(shadow_field("anna", &shadow).unwrap(), None);
        assert_eq!(shadow_field("kim", &shadow).unwrap().as_deref(), Some("!*"));
        assert!(give("kim", HASH, &shadow, &lock, &chpasswd).unwrap());
        assert_eq!(
            fs::read_to_string(&got).unwrap(),
            format!("-e\nkim:{HASH}\n")
        );
        fs::remove_file(&got).unwrap();

        let first = File::open(&lock).unwrap();
        first.lock().unwrap();
        std::thread::scope(|scope| {
            let second = scope.spawn(|| give("kim", HASH, &shadow, &lock, &chpasswd).unwrap());
            std::thread::sleep(Duration::from_millis(200));
            assert!(!second.is_finished());
            fs::write(&shadow, "kim:$6$typed$b:20000::::::\n").unwrap();
            first.unlock().unwrap();
            assert!(second.join().unwrap());
        });
        assert!(!Path::new(&got).exists());

        fs::write(&shadow, locked).unwrap();
        let refuses = stand_in(folder.path(), "cat > /dev/null; exit 1");
        assert!(!give("kim", HASH, &shadow, &lock, &refuses).unwrap());
    }

    /// A first join on temporary files: chpasswd writes the shadow file and counts its runs.
    struct Join {
        folder: tempfile::TempDir,
        chpasswd: String,
    }

    const TYPED: &str = "$6$typedsal$bbbb";

    impl Join {
        fn new(field: &str) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let body = "cd \"${0%/*}\"; echo \"$@\" >> runs; IFS=: read -r name hash\n\
                        echo \"$name:$hash:20000:0:99999:7:::\" > shadow";
            let chpasswd = stand_in(folder.path(), body);
            let join = Self { folder, chpasswd };
            join.set(field);
            join
        }

        fn path(&self, name: &str) -> String {
            self.folder.path().join(name).to_string_lossy().into_owned()
        }

        fn set(&self, field: &str) {
            let text = format!("root:!:1::::::\nkim:{field}:20000:0:99999:7:::\n");
            fs::write(self.path("shadow"), text).unwrap();
        }

        /// The exit status, the password field afterwards and the arguments chpasswd was run with.
        fn pass(
            &self,
            (check, console): (bool, bool),
            rows: impl FnMut() -> Option<Vec<Json>>,
            typed: impl FnOnce() -> Option<String>,
        ) -> (i32, String, String) {
            let data = toml::from_str("accounts.owner_database_wait_s = 1").unwrap();
            let (shadow, lock) = (self.path("shadow"), self.path("lock"));
            let place = Place {
                shadow: &shadow,
                lock: &lock,
                chpasswd: &self.chpasswd,
                retry: Duration::from_millis(1),
            };
            let typed = |_: &str, _: i64| Ok(typed());
            let code = owner_pass(("kim", &data), (check, console), &place, rows, typed).unwrap();
            (
                code,
                shadow_field("kim", &shadow).unwrap().unwrap(),
                fs::read_to_string(self.path("runs")).unwrap_or_default(),
            )
        }
    }

    fn good() -> Option<Vec<Json>> {
        let row = format!(r#"{{"name":"kim","uid":1000,"password_hash":"{HASH}"}}"#);
        Some(owner(&row))
    }

    fn nobody_types() -> Option<String> {
        panic!("nobody is asked")
    }

    fn result(code: i32, field: &str, runs: &str) -> (i32, String, String) {
        (code, field.into(), runs.into())
    }

    #[test]
    fn a_pass_gives_the_hash_once_and_otherwise_changes_nothing() {
        let (once, check) = ((false, false), (true, false));
        let locked = || Join::new("!*");
        // The hash is not in the arguments.
        assert_eq!(
            locked().pass(once, good, nobody_types),
            result(0, HASH, "-e\n")
        );
        assert_eq!(
            locked().pass(check, good, nobody_types),
            result(0, "!*", "")
        );
        assert_eq!(
            Join::new("$6$set$x").pass(once, good, nobody_types),
            result(0, "$6$set$x", "")
        );
        assert_eq!(
            locked().pass(once, || None, nobody_types),
            result(EXIT_WAIT, "!*", "")
        );
        // The console, but no terminal to type at.
        assert_eq!(
            locked().pass((false, true), || None, || None),
            result(EXIT_WAIT, "!*", "")
        );
    }

    #[test]
    fn a_locked_login_takes_the_database_password_when_the_network_arrives() {
        let mut answers = [None, None, good()].into_iter();
        let rows = || answers.next().unwrap();
        assert_eq!(
            Join::new("!*").pass((false, true), rows, nobody_types),
            result(0, HASH, "-e\n")
        );
    }

    #[test]
    fn a_password_set_at_any_moment_of_a_first_join_stays() {
        let console = (false, true);
        // During the wait, before the network arrives.
        let join = Join::new("!*");
        let mut asked = 0;
        let rows = || {
            asked += 1;
            if asked == 3 {
                join.set(TYPED);
            }
            if asked > 3 {
                good()
            } else {
                None
            }
        };
        assert_eq!(join.pass(console, rows, nobody_types), result(0, TYPED, ""));
        // Between the answer of the database and the write.
        let join = Join::new("!*");
        let rows = || {
            join.set(TYPED);
            good()
        };
        assert_eq!(
            join.pass((false, false), rows, nobody_types),
            result(0, TYPED, "")
        );
        // By the timer's pass, while the owner types at the console.
        let join = Join::new("!*");
        let typed = || {
            join.set(HASH);
            Some(TYPED.to_owned())
        };
        assert_eq!(join.pass(console, || None, typed), result(0, HASH, ""));
        // Nothing else set one: what was typed is given.
        assert_eq!(
            Join::new("!*").pass(console, || None, || Some(TYPED.to_owned())),
            result(0, TYPED, "-e\n")
        );
    }

    #[test]
    fn a_password_is_typed_twice_without_echo() {
        let (mut person, mut tty) = (0, 0);
        let null = std::ptr::null_mut();
        // SAFETY: openpty fills both descriptors, and each File then owns one.
        let (mut person, tty) = unsafe {
            assert_eq!(
                libc::openpty(&mut person, &mut tty, null, null.cast(), null.cast()),
                0
            );
            (File::from_raw_fd(person), File::from_raw_fd(tty))
        };
        let answer = std::thread::spawn(move || ask(&tty, "kim", 8).map(|hash| (hash, tty)));
        let mut seen = String::new();
        let typed = [
            "short",
            "long enough",
            "not the same",
            "long enough",
            "long enough",
        ];
        for (count, text) in typed.iter().enumerate() {
            while seen.matches(": ").count() <= count {
                let mut bytes = [0; 256];
                let size = person.read(&mut bytes).unwrap();
                seen.push_str(&String::from_utf8_lossy(&bytes[..size]));
            }
            person.write_all(format!("{text}\n").as_bytes()).unwrap();
        }
        let (hash, tty) = answer.join().unwrap().unwrap();
        assert!(
            is_password(&hash) && !seen.contains("short") && !seen.contains("long"),
            "{seen}"
        );
        let salt = hash.split('$').nth(2).unwrap();
        let again = run(
            &["openssl", "passwd", "-6", "-salt", salt, "long enough"],
            None,
            None,
        )
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&again.stdout).trim(), hash);
        // SAFETY: `tty` is open, and termios is plain C data that the call fills.
        let echo = unsafe {
            let mut now: libc::termios = std::mem::zeroed();
            libc::tcgetattr(tty.as_raw_fd(), &mut now);
            now.c_lflag & libc::ECHO
        };
        assert_ne!(echo, 0);
    }

    fn pack(folder: &Path) -> String {
        let tar = folder.join("d.tar").to_string_lossy().into_owned();
        let args = ["-cf", &tar, "-C"].map(str::to_owned);
        let mut pack = Command::new("tar");
        pack.args(args).arg(folder.join("bundle")).arg(".");
        assert!(pack.status().unwrap().success());
        tar
    }

    /// Packs `manifest` with one raw data block "hi\n" and, unless None, a signature.
    fn bundle(folder: &Path, manifest: &str, signature: Option<&[u8]>) -> String {
        let from = folder.join("bundle");
        let _ = fs::remove_dir_all(&from);
        fs::create_dir_all(from.join("data")).unwrap();
        fs::write(from.join("manifest.json"), manifest).unwrap();
        fs::write(from.join("data/d0"), "hi\n").unwrap();
        if let Some(bytes) = signature {
            fs::write(from.join("signature.ed25519"), bytes).unwrap();
        }
        pack(folder)
    }

    /// Writes the public half of a fixed test key as PEM; returns its path and the private half.
    fn key_pair(folder: &Path, seed: u8) -> (String, ed25519_dalek::SigningKey) {
        let private = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        let der = [&SPKI[..], private.verifying_key().as_bytes()].concat();
        let body = base64::engine::general_purpose::STANDARD.encode(der);
        let path = folder.join(format!("{seed}.pub"));
        let pem = format!("-----BEGIN PUBLIC KEY-----\n{body}\n-----END PUBLIC KEY-----\n");
        fs::write(&path, pem).unwrap();
        (path.to_string_lossy().into_owned(), private)
    }

    #[test]
    fn a_delta_is_rebuilt_only_when_signed_and_whole() {
        use ed25519_dalek::Signer;
        let folder = tempfile::tempdir().unwrap();
        let (old, new) = (folder.path().join("old"), folder.path().join("new"));
        fs::create_dir_all(old.join("a")).unwrap();
        let mut source = vec![b'x'; BLOCK_SIZE as usize];
        source.extend_from_slice(b"tail");
        fs::write(old.join("a/x"), &source).unwrap();
        let sum = hex(Sha256::new().chain_update("tail"));
        let manifest = |name: &str, source: &str, sum: &str| {
            format!(
                r#"{{"files":{{"{name}":{{"size":4,"blocks":[{{"type":"copy","source":"{source}","index":1,"sha256":"{sum}"}}]}}}}}}"#
            )
        };
        let (key, private) = key_pair(folder.path(), 1);
        let (other, _) = key_pair(folder.path(), 2);
        let apply = |tar: &str, key: &str| {
            let _ = fs::remove_dir_all(&new);
            apply_delta(&old, &new, tar, key).map_err(|e| e.to_string())
        };
        let refused = |tar: &str, key: &str, why: &str| {
            let said = apply(tar, key).unwrap_err();
            assert!(said.contains(why), "{said}");
        };
        let signed = |text: &str| {
            let signature = private.sign(text.as_bytes()).to_bytes();
            bundle(folder.path(), text, Some(&signature))
        };

        let good = manifest("b/y", "a/x", &sum);
        apply(&signed(&good), &key).unwrap();
        assert_eq!(fs::read(new.join("b/y")).unwrap(), b"tail");

        let tar = signed(&good);
        refused(&tar, &other, "does not match");
        refused(&tar, "/nonexistent.pub", "/nonexistent.pub");
        refused(&tar, "", "public key");
        let private_file = folder.path().join("wrong.pem");
        fs::write(&private_file, "-----BEGIN PRIVATE KEY-----\nAAAA\n").unwrap();
        refused(&tar, private_file.to_str().unwrap(), "not a PEM Ed25519");
        let signature = private.sign(good.as_bytes()).to_bytes();
        for (text, signature, why) in [
            (good.as_str(), None, "not signed"),
            (good.as_str(), Some(&signature[..63]), "64-byte"),
            // One byte more than what was signed.
            (&format!("{good}\n"), Some(&signature[..]), "does not match"),
        ] {
            refused(&bundle(folder.path(), text, signature), &key, why);
            assert!(!new.exists());
        }

        refused(
            &signed(&manifest("b/y", "a/x", "00")),
            &key,
            "Block hash mismatch for copy operation in b/y",
        );
        let no_sum = good.replace(&format!(",\"sha256\":\"{sum}\""), "");
        assert_ne!(no_sum, good);
        refused(&signed(&no_sum), &key, "missing field `sha256`");
        refused(
            &signed(&good.replace("\"size\":4", "\"size\":5")),
            &key,
            "size mismatch. Expected 5, got 4",
        );
        for (name, source) in [
            ("../out", "a/x"),
            ("/out", "a/x"),
            ("", "a/x"),
            ("b/y", "../old/a/x"),
            ("b/y", "/etc/passwd"),
            ("b/y", ""),
        ] {
            refused(
                &signed(&manifest(name, source, &sum)),
                &key,
                "outside its directory",
            );
            assert!(!new.exists());
        }
        // A data block, unpacked as on this machine, then swapped for other bytes after signing.
        let sum = hex(Sha256::new().chain_update("hi\n"));
        let data = format!(
            r#"{{"files":{{"d":{{"size":3,"blocks":[{{"type":"data","file":"d0","sha256":"{sum}"}}]}}}}}}"#
        );
        signed(&data);
        let block = folder.path().join("bundle/data/d0");
        let store = |bytes: &str| {
            fs::write(&block, bytes).unwrap();
            let packed = Command::new("zstd").args(["-c", "-q"]).arg(&block).output();
            if let Ok(packed) = packed {
                fs::write(&block, packed.stdout).unwrap();
            }
            pack(folder.path())
        };
        apply(&store("hi\n"), &key).unwrap();
        assert_eq!(fs::read(new.join("d")).unwrap(), b"hi\n");
        refused(
            &store("ho\n"),
            &key,
            "Block hash mismatch for data operation in d",
        );

        signed(&good);
        std::os::unix::fs::symlink("d0", folder.path().join("bundle/data/link")).unwrap();
        refused(&pack(folder.path()), &key, "link");
        assert!(apply("/nonexistent.tar", &key).is_err());
    }

    #[test]
    fn keys_and_signatures_of_openssl_are_accepted() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
        let (private, public, signature) = (path("k.pem"), path("k.pub"), path("sig"));
        let manifest = r#"{"files":{}}"#;
        fs::write(path("m"), manifest).unwrap();
        for args in [
            &["genpkey", "-algorithm", "ed25519", "-out", &private][..],
            &["pkey", "-in", &private, "-pubout", "-out", &public],
            &[
                "pkeyutl",
                "-sign",
                "-inkey",
                &private,
                "-rawin",
                "-in",
                &path("m"),
                "-out",
                &signature,
            ],
        ] {
            assert!(Command::new("openssl")
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let signature = Path::new(&signature);
        check_signature(manifest.as_bytes(), signature, &public).unwrap();
        assert!(check_signature(b"{}", signature, &public).is_err());
    }

    #[test]
    fn arguments_are_read_as_argparse_reads_them() {
        let read = |line: &[&str]| {
            let args: Vec<_> = line.iter().map(|word| word.to_string()).collect();
            delta_arguments(&args).map(|(paths, key)| (paths.join(" "), key.to_owned()))
        };
        let key = |text: &str| Ok(("a b c".to_owned(), text.to_owned()));
        assert_eq!(read(&["--key=-k", "a", "b", "c"]), key("-k"));
        assert_eq!(read(&["a", "b", "c", "--key", "/k.pub"]), key("/k.pub"));
        for (line, why) in [
            (
                &["a", "b"][..],
                "the following arguments are required: in_tar, --key",
            ),
            (
                &["a", "b", "c"],
                "the following arguments are required: --key",
            ),
            (
                &["--key=k", "a", "b", "c", "d"],
                "unrecognized arguments: d",
            ),
            (
                &["a", "b", "c", "--key", "-k"],
                "argument --key: expected one argument",
            ),
        ] {
            assert_eq!(read(line), Err(why.into()));
        }
    }
}
