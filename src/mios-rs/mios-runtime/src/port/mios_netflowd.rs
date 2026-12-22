// AI-hint: Rebuilds an OCI layout from a block-level delta bundle, and gives the owner's locked login its password at runtime from the login database or from its own console.
// AI-related: usr/libexec/mios/mios-oci-delta-service.sh, usr/libexec/mios/build/mios-rechunk, usr/lib/systemd/system/mios-owner-password.service, usr/lib/systemd/system/mios-owner-password-console.service, src/mios-rs/mios-runtime/src/shared/mios_access.rs, usr/share/mios/mios.toml [accounts]
use crate::{
    shared::{
        mios_access::{from_database, is_password, OWNER_UID},
        mios_credentials::sha512_crypt,
    },
    support::{at, config, run, standard_flags, Json, Outcome},
};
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
const DELTA_USAGE: &str = "usage: mios-oci-delta-apply [-h] [--key KEY] old_dir new_dir in_tar";
const DELTA_HELP: &str = "
Apply a block-level delta to an OCI directory

positional arguments:
  old_dir     Previous OCI directory
  new_dir     Output New OCI directory
  in_tar      Input delta tar file

options:
  -h, --help  show this help message and exit
  --key KEY   Public key for SEC-03 signature verification";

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
        #[serde(default, deserialize_with = "given")]
        sha256: Option<String>,
    },
    Data {
        file: PathBuf,
        #[serde(default, deserialize_with = "given")]
        sha256: Option<String>,
    },
}

/// A sum that is there has to be one: a null is refused, never read as "nothing to check".
fn given<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
    serde::Deserialize::deserialize(from).map(Some)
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

fn apply_delta(old: &Path, new: &Path, bundle: &str, key: Option<&str>) -> Outcome<()> {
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
    if let Some(key) = key {
        let Ok(expected) = fs::read_to_string(work.path().join("signature.sha256")) else {
            return Err(
                "Missing signature.sha256 in delta bundle, but verification is required.".into(),
            );
        };
        let (expected, actual) = (
            expected.trim(),
            hex(Sha256::new().chain_update(&text).chain_update(key)),
        );
        if actual != expected {
            return Err(format!(
                "Signature mismatch! Tampering detected. Expected {expected}, got {actual}"
            )
            .into());
        }
        say("Signature verified against trusted chain.");
    }
    let manifest: Manifest =
        serde_json::from_slice(&text).map_err(|e| format!("manifest.json: {e}"))?;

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
            if sha256
                .as_ref()
                .is_some_and(|sum| *sum != hex(Sha256::new().chain_update(&bytes)))
            {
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
            eprintln!(
                "WARNING: File {} size mismatch. Expected {}, got {size}",
                name.display(),
                file.size
            );
        }
    }
    say(&format!(
        "Successfully reconstructed OCI layout at {}",
        new.display()
    ));
    Ok(())
}

/// The three paths and the key. As argparse does, a word that starts with "-" and has no space is an option.
fn delta_arguments(args: &[String]) -> Result<(Vec<&str>, Option<&str>), String> {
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
    if paths.len() < wanted.len() {
        let missing = wanted[paths.len()..].join(", ");
        return Err(format!("the following arguments are required: {missing}"));
    }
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
    // An empty key asks for no verification.
    let key = key.filter(|key| !key.is_empty());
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
the login has a password, nothing here changes it again, whatever the database says.";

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

fn owner_pass(check: bool, console: bool) -> Outcome<i32> {
    let Some(name) = owner_name()? else {
        say(&format!(
            "mios-owner-password: no login with UID {OWNER_UID} on this machine"
        ));
        return Ok(0);
    };
    let data = config()?;
    let database = at(&data, "accounts.owner_from_database") != Some(&toml::Value::Boolean(false));
    let wait = number(&data, "accounts.owner_database_wait_s", 90)?;
    let min_length = match number(&data, "accounts.owner_password_min_length", 8)? {
        0 => 1,
        length => length,
    };
    let look = || -> Outcome<_> {
        let field = shadow_field(&name, SHADOW)?;
        let asks = database && needs_password(field.as_deref());
        let rows = asks.then(from_database).flatten();
        Ok(plan(field.as_deref(), &name, rows.as_deref(), database))
    };
    let wait = Duration::from_secs(if console && !check {
        wait.max(0) as u64
    } else {
        0
    });
    let (mut verdict, mut why) = look()?;
    let start = Instant::now();
    while verdict == Plan::Wait && start.elapsed() < wait {
        std::thread::sleep(RETRY);
        (verdict, why) = look()?;
    }
    say(&format!("mios-owner-password: {why}"));
    let hash = match verdict {
        _ if check => return Ok(0),
        Plan::Keep => return Ok(0),
        Plan::Take(hash) => hash,
        Plan::Wait => {
            let (input, output) = (std::io::stdin(), std::io::stdout());
            let typing = console && input.is_terminal() && output.is_terminal();
            if !typing || !needs_password(shadow_field(&name, SHADOW)?.as_deref()) {
                return Ok(EXIT_WAIT);
            }
            let tty = File::options().read(true).write(true).open("/dev/tty");
            let tty = tty.or_else(|_| input.as_fd().try_clone_to_owned().map(File::from))?;
            ask(&tty, &name, min_length)?
        }
    };
    Ok(i32::from(!give(&name, &hash, SHADOW, LOCK, "chpasswd")?))
}

fn owner_main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-owner-password", OWNER_HELP, args) {
        return code;
    }
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    owner_pass(has("--check"), has("--console")).unwrap_or_else(|e| {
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
        use std::os::unix::fs::PermissionsExt;
        let path = folder.join("chpasswd");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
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

    /// Packs `manifest` with one raw data block "hi\n" and, unless None, a signature file.
    fn bundle(folder: &Path, manifest: &str, signature: Option<&str>) -> String {
        let from = folder.join("bundle");
        let _ = fs::remove_dir_all(&from);
        fs::create_dir_all(from.join("data")).unwrap();
        fs::write(from.join("manifest.json"), manifest).unwrap();
        fs::write(from.join("data/d0"), "hi\n").unwrap();
        if let Some(text) = signature {
            fs::write(from.join("signature.sha256"), text).unwrap();
        }
        let tar = folder.join("d.tar").to_string_lossy().into_owned();
        assert!(Command::new("tar")
            .args(["-cf", &tar, "-C"])
            .arg(from)
            .arg(".")
            .status()
            .unwrap()
            .success());
        tar
    }

    #[test]
    fn a_delta_is_rebuilt_only_from_blocks_that_match() {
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
        let apply = |tar: &str, key| apply_delta(&old, &new, tar, key).map_err(|e| e.to_string());

        let good = manifest("b/y", "a/x", &sum);
        let signature = hex(Sha256::new().chain_update(&good).chain_update("K"));
        let tar = bundle(folder.path(), &good, Some(&format!("{signature}\n")));
        apply(&tar, Some("K")).unwrap();
        assert_eq!(fs::read(new.join("b/y")).unwrap(), b"tail");
        assert!(apply(&tar, Some("other"))
            .unwrap_err()
            .starts_with("Signature mismatch!"));
        assert!(apply(&bundle(folder.path(), &good, None), Some("K"))
            .unwrap_err()
            .starts_with("Missing signature"));

        let wrong = bundle(folder.path(), &manifest("b/y", "a/x", "00"), None);
        assert_eq!(
            apply(&wrong, None).unwrap_err(),
            "Block hash mismatch for copy operation in b/y"
        );
        let null = good.replace(&format!("\"{sum}\""), "null");
        assert!(apply(&bundle(folder.path(), &null, None), None)
            .unwrap_err()
            .starts_with("manifest.json: "));
        for (name, source) in [("../out", "a/x"), ("/out", "a/x"), ("b/y", "../old/a/x")] {
            let tar = bundle(folder.path(), &manifest(name, source, &sum), None);
            assert!(apply(&tar, None)
                .unwrap_err()
                .contains("outside its directory"));
        }
        std::os::unix::fs::symlink("d0", folder.path().join("bundle/data/link")).unwrap();
        let from = folder.path().join("bundle");
        assert!(Command::new("tar")
            .args(["-cf", &tar, "-C"])
            .arg(from)
            .arg(".")
            .status()
            .unwrap()
            .success());
        assert!(apply(&tar, None).unwrap_err().contains("link"));
        assert!(apply("/nonexistent.tar", None).is_err());
    }

    #[test]
    fn arguments_are_read_as_argparse_reads_them() {
        let read = |line: &[&str]| {
            let args: Vec<_> = line.iter().map(|word| word.to_string()).collect();
            delta_arguments(&args).map(|(paths, key)| (paths.join(" "), key.map(str::to_owned)))
        };
        let key = |text: &str| Ok(("a b c".to_owned(), Some(text.to_owned())));
        assert_eq!(read(&["a", "b", "c"]), Ok(("a b c".into(), None)));
        assert_eq!(read(&["--key=-k", "a", "b", "c"]), key("-k"));
        assert_eq!(
            read(&["a", "b", "c", "--key", "-----BEGIN PUBLIC KEY-----\n"]),
            key("-----BEGIN PUBLIC KEY-----\n")
        );
        for (line, why) in [
            (
                &["a", "b"][..],
                "the following arguments are required: in_tar",
            ),
            (&["a", "b", "c", "d"], "unrecognized arguments: d"),
            (
                &["a", "b", "c", "--key", "-----BEGIN", "PUBLIC"],
                "argument --key: expected one argument",
            ),
        ] {
            assert_eq!(read(line), Err(why.into()));
        }
    }
}
