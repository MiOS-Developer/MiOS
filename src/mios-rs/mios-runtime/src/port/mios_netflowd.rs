// AI-hint: Rebuilds an OCI layout from a block-level delta bundle whose manifest carries a valid Ed25519 signature, and gives the owner's locked login its password at runtime from the login database or from its own console.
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
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{ErrorKind, IsTerminal, Read, Seek, SeekFrom, Write},
    os::fd::{AsFd, AsRawFd},
    path::{Component, Path, PathBuf},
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
Apply a signed block-level delta to an OCI directory

positional arguments:
  old_dir     Previous OCI directory
  new_dir     Output New OCI directory
  in_tar      Input delta tar file

options:
  -h, --help  show this help message and exit
  --key KEY   Ed25519 public key file (PEM) the bundle must be signed with";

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
        file: String,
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

/// The plain tar mios-rechunk writes. Members are read in place: until the signature is checked nothing is unpacked,
/// and a link or any other special member counts as missing.
struct Bundle {
    tar: File,
    members: HashMap<Vec<u8>, (u64, u64)>,
}

impl Bundle {
    fn open(path: &str) -> Outcome<Self> {
        let mut tar = open(Path::new(path))?;
        let end = tar.metadata()?.len();
        let (mut members, mut at, mut header) = (HashMap::new(), 0, [0; 512]);
        while tar.seek(SeekFrom::Start(at))? < end {
            tar.read_exact(&mut header)
                .map_err(|e| format!("{path}: {e}"))?;
            if header == [0; 512] {
                break;
            }
            let field = |from: usize, to: usize| header[from..to].split(|b| *b == 0).next();
            let octal = |from, to| {
                let text = std::str::from_utf8(field(from, to)?).ok()?;
                u64::from_str_radix(text.trim(), 8).ok()
            };
            // The checksum counts its own eight bytes as spaces.
            let bytes = header[..148].iter().chain(&[b' '; 8]).chain(&header[156..]);
            let (Some(name), Some(prefix), Some(size), true) = (
                field(0, 100),
                field(345, 500),
                octal(124, 136),
                octal(148, 156) == Some(bytes.map(|b| u64::from(*b)).sum()),
            ) else {
                return Err(format!("{path} is not a plain tar file").into());
            };
            let mut name = name.to_vec();
            if !prefix.is_empty() {
                name = [prefix, b"/", &name].concat();
            }
            // The last member of a name counts, whatever its kind.
            if matches!(header[156], 0 | b'0') && !name.ends_with(b"/") {
                members.insert(name, (at + 512, size));
            } else {
                members.remove(name.strip_suffix(b"/").unwrap_or(&name));
            }
            // Links, devices and directories have no data, whatever size they claim.
            at += match header[156] {
                b'1'..=b'6' => 512,
                _ => 512 + size.next_multiple_of(512),
            };
        }
        if at > end {
            return Err(format!("{path} ends inside a member").into());
        }
        Ok(Self { tar, members })
    }

    fn member(&self, name: &str) -> Outcome<Vec<u8>> {
        let Some((at, size)) = self.members.get(name.as_bytes()) else {
            return Err(format!("the bundle has no {name}").into());
        };
        let (mut tar, mut bytes) = (&self.tar, Vec::new());
        tar.seek(SeekFrom::Start(*at))?;
        if tar.take(*size).read_to_end(&mut bytes)? as u64 != *size {
            return Err(format!("the bundle ends inside {name}").into());
        }
        Ok(bytes)
    }

    /// A block as mios-rechunk packed it: a zstd frame, or plain where the build had no zstd.
    fn block(&self, name: &str) -> Outcome<Vec<u8>> {
        let bytes = self.member(&format!("data/{name}"))?;
        if !bytes.starts_with(b"\x28\xb5\x2f\xfd") {
            return Ok(bytes);
        }
        let done = run(&["zstd", "-d", "-c", "--quiet"], Some(&bytes), None)
            .map_err(|e| format!("zstd: {e}"))?;
        if done.code != 0 {
            return Err(format!("zstd: {}", String::from_utf8_lossy(&done.stderr).trim()).into());
        }
        Ok(done.stdout)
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

fn check_signature(manifest: &[u8], signature: &[u8], key: &str) -> Outcome<()> {
    let key = public_key(key)?;
    let signature = ed25519_dalek::Signature::from_slice(signature)
        .map_err(|_| "signature.ed25519 is not a raw 64-byte signature")?;
    key.verify_strict(manifest, &signature)
        .map_err(|_| "the signature does not match manifest.json and this public key".into())
}

fn apply_delta(old: &Path, new: &Path, bundle: &str, key: &str) -> Outcome<()> {
    let bundle = Bundle::open(bundle)?;
    let text = bundle.member("manifest.json")?;
    check_signature(&text, &bundle.member("signature.ed25519")?, key)?;
    let manifest: Manifest =
        serde_json::from_slice(&text).map_err(|e| format!("manifest.json: {e}"))?;
    if new.as_os_str().is_empty() {
        return Err("no output directory is named".into());
    }

    // Every path is checked before the first byte is written.
    for (name, file) in &manifest.files {
        inside(new, name)?;
        for block in &file.blocks {
            if let Block::Copy { source, .. } = block {
                inside(old, source)?;
            }
        }
    }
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
                Block::Data { file, sha256 } => (bundle.block(file)?, sha256, "data"),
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
    say(&format!("Rebuilt the OCI layout at {}", new.display()));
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
            eprintln!("mios-oci-delta-apply: refused: {e}");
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
    const TYPED: &str = "$6$typedsal$bbbb";

    /// The answer of the login database to the first, second, ... time it is asked.
    type Rows<'a> = &'a dyn Fn(u32) -> Option<Vec<Json>>;
    /// The hash of what a person types at the console, or None without a terminal.
    type Typing<'a> = &'a dyn Fn() -> Option<String>;

    fn path(folder: &Path, name: &str) -> String {
        folder.join(name).to_string_lossy().into_owned()
    }

    fn openssl(args: &[&str]) -> String {
        let done = run(&[&["openssl"][..], args].concat(), None, None).unwrap();
        let said = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.code, 0, "{args:?}: {said}");
        String::from_utf8_lossy(&done.stdout).trim().to_owned()
    }

    /// The files of a new private key and its public half.
    fn key_pair(folder: &Path, name: &str) -> [String; 2] {
        let [private, public] = ["pem", "pub"].map(|end| path(folder, &format!("{name}.{end}")));
        openssl(&["genpkey", "-algorithm", "ed25519", "-out", &private]);
        openssl(&["pkey", "-in", &private, "-pubout", "-out", &public]);
        [private, public]
    }

    #[test]
    fn a_locked_owner_login_gets_its_password_once() {
        let good = format!(r#"{{"name":"kim","uid":1000,"password_hash":"{HASH}"}}"#);
        let take = || Plan::Take(HASH.into());
        // The login's field, the database's row ("" when it does not answer), owner_from_database.
        for (field, row, database, want) in [
            (Some("!*"), good.as_str(), true, take()),
            (Some("!"), &good, true, take()),
            (Some(""), &good, true, take()),
            (Some("*"), &good, true, take()),
            (Some("!!"), &good, true, take()),
            (Some("$6$other$x"), &good, true, Plan::Keep),
            (Some("!$6$locked$x"), &good, true, Plan::Keep),
            (Some("!*"), &good, false, Plan::Wait),
            (Some("!*"), "", true, Plan::Wait),
            (None, &good, true, Plan::Wait),
            (
                Some("!*"),
                r#"{"name":"other","uid":1000,"password_hash":"$6$a$b"}"#,
                true,
                Plan::Wait,
            ),
            (
                Some("!*"),
                r#"{"name":"kim","uid":1001,"password_hash":"$6$a$b"}"#,
                true,
                Plan::Wait,
            ),
            (
                Some("!*"),
                r#"{"name":"kim","uid":1000,"password_hash":null}"#,
                true,
                Plan::Wait,
            ),
            (
                Some("!*"),
                r#"{"name":"kim","uid":1000,"password_hash":"$6$a$b\nroot::0"}"#,
                true,
                Plan::Wait,
            ),
        ] {
            let rows = (!row.is_empty()).then(|| vec![Json::parse(row).unwrap()]);
            let got = plan(field, "kim", rows.as_deref(), database).0;
            assert_eq!(got, want, "{field:?} {row} {database}");
        }

        // The stand-in for chpasswd logs its arguments and input, refuses once the file `refuse` exists, and
        // otherwise writes the shadow file.
        let dir = tempfile::tempdir().unwrap();
        let [shadow, lock, got, refuse, source, chpasswd] =
            ["shadow", "lock", "got", "refuse", "source", "chpasswd"]
                .map(|name| path(dir.path(), name));
        let script = r#"#!/bin/sh
cd "${0%/*}"
echo "$@" >> got
cat > input
cat input >> got
test ! -e refuse || exit 1
IFS=: read -r name hash < input
echo "$name:$hash:20000:0:99999:7:::" > shadow
"#;
        fs::write(&source, script).unwrap();
        // Another process writes the program: one that a test forking next to this holds open cannot be executed.
        let done = run(&["install", "-m", "755", &source, &chpasswd], None, None).unwrap();
        assert_eq!(done.code, 0);
        let set = |field: &str| {
            let text = format!("root:!:1::::::\nkim:{field}:20000:0:99999:7:::\n");
            fs::write(&shadow, text).unwrap();
        };

        let answer = || Some(vec![Json::parse(&good).unwrap()]);
        let always: Rows<'_> = &|_| answer();
        let never: Rows<'_> = &|_| None;
        let third: Rows<'_> = &|ask| match ask {
            1 | 2 => None,
            3 => answer(),
            _ => panic!("asked again after an answer"),
        };
        let set_before_network: Rows<'_> = &|ask| {
            if ask == 3 {
                set(TYPED);
            }
            (ask > 3).then(answer).flatten()
        };
        let set_before_write: Rows<'_> = &|_| {
            set(TYPED);
            answer()
        };
        let nobody: Typing<'_> = &|| panic!("nobody is asked");
        let no_terminal: Typing<'_> = &|| None;
        let person: Typing<'_> = &|| Some(TYPED.to_owned());
        let person_after_timer: Typing<'_> = &|| {
            set(HASH);
            Some(TYPED.to_owned())
        };
        let (once, check, console) = ((false, false), (true, false), (false, true));
        let (locked, kept) = ("!*", "$6$set$x");
        let data = toml::from_str("accounts.owner_database_wait_s = 1").unwrap();
        let place = Place {
            shadow: &shadow,
            lock: &lock,
            chpasswd: &chpasswd,
            retry: Duration::from_millis(1),
        };
        // The field before, the flags, the database, the person; then the exit status, the field after and whether
        // chpasswd ran.
        #[rustfmt::skip]
        let passes = [
            ("a pass", locked, once, always, nobody, 0, HASH, true),
            ("--check", locked, check, always, nobody, 0, locked, false),
            ("has a password", kept, once, always, nobody, 0, kept, false),
            ("no database", locked, once, never, nobody, EXIT_WAIT, locked, false),
            ("no terminal", locked, console, never, no_terminal, EXIT_WAIT, locked, false),
            ("the network arrives", locked, console, third, nobody, 0, HASH, true),
            ("set during the wait", locked, console, set_before_network, nobody, 0, TYPED, false),
            ("set before the write", locked, once, set_before_write, nobody, 0, TYPED, false),
            ("set while typing", locked, console, never, person_after_timer, 0, HASH, false),
            ("typed", locked, console, never, person, 0, TYPED, true),
        ];
        for (case, before, flags, rows, typed, code, after, ran) in passes {
            set(before);
            let _ = fs::remove_file(&got);
            let mut asks = 0;
            let rows = || {
                asks += 1;
                rows(asks)
            };
            let done = owner_pass(("kim", &data), flags, &place, rows, |_, _| Ok(typed()));
            assert_eq!(done.unwrap(), code, "{case}");
            let field = shadow_field("kim", &shadow).unwrap();
            assert_eq!(field.as_deref(), Some(after), "{case}");
            // The hash is in the input, not in the arguments.
            let want = ran.then(|| format!("-e\nkim:{after}\n"));
            assert_eq!(fs::read_to_string(&got).ok(), want, "{case}");
        }

        set(locked);
        assert_eq!(shadow_field("anna", &shadow).unwrap(), None);
        assert_eq!(shadow_field("kim", &shadow).unwrap().as_deref(), Some("!*"));
        let give_hash = || give("kim", HASH, &shadow, &lock, &chpasswd).unwrap();
        fs::write(&refuse, "").unwrap();
        assert!(!give_hash());

        // A password set while another pass holds the lock stays.
        fs::remove_file(&refuse).unwrap();
        fs::remove_file(&got).unwrap();
        let first = File::open(&lock).unwrap();
        first.lock().unwrap();
        std::thread::scope(|scope| {
            let second = scope.spawn(give_hash);
            std::thread::sleep(Duration::from_millis(200));
            assert!(!second.is_finished());
            set("$6$typed$b");
            first.unlock().unwrap();
            assert!(second.join().unwrap());
        });
        assert!(!Path::new(&got).exists());

        // A person types it twice, without echo.
        let (mut person, mut tty) = (0, 0);
        let null = std::ptr::null_mut();
        // SAFETY: openpty fills both descriptors, and each File then owns one.
        let (mut person, tty) = unsafe {
            let status = libc::openpty(&mut person, &mut tty, null, null.cast(), null.cast());
            assert_eq!(status, 0);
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
        assert!(!seen.contains("short") && !seen.contains("long"), "{seen}");
        assert!(is_password(&hash), "{hash}");
        let salt = hash.split('$').nth(2).unwrap();
        assert_eq!(
            openssl(&["passwd", "-6", "-salt", salt, "long enough"]),
            hash
        );
        // SAFETY: `tty` is open, and termios is plain C data that the call fills.
        let echo = unsafe {
            let mut now: libc::termios = std::mem::zeroed();
            libc::tcgetattr(tty.as_raw_fd(), &mut now);
            now.c_lflag & libc::ECHO
        };
        assert_ne!(echo, 0);
    }

    #[test]
    fn a_delta_is_rebuilt_only_when_signed_and_whole() {
        for (line, want) in [
            ("--key=-k a b c", Ok("-k")),
            ("a b c --key /k.pub", Ok("/k.pub")),
            (
                "a b",
                Err("the following arguments are required: in_tar, --key"),
            ),
            ("a b c", Err("the following arguments are required: --key")),
            ("--key=k a b c d", Err("unrecognized arguments: d")),
            (
                "a b c --key -k",
                Err("argument --key: expected one argument"),
            ),
        ] {
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            let got = delta_arguments(&args).map(|(paths, key)| (paths.join(" "), key));
            let want = want.map(|key| ("a b c".to_owned(), key));
            assert_eq!(got, want.map_err(str::to_owned), "{line}");
        }

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let [old, new, bundle] = ["old", "new", "bundle"].map(|name| folder.join(name));
        fs::create_dir_all(old.join("a")).unwrap();
        fs::write(old.join("a/x"), "x".repeat(BLOCK_SIZE as usize) + "tail").unwrap();
        let [private, key] = key_pair(folder, "k");
        let [_, other] = key_pair(folder, "other");
        let [tar, text_file, signature_file] = ["d.tar", "m", "sig"].map(|name| path(folder, name));

        let sign = |text: &str| {
            fs::write(&text_file, text).unwrap();
            #[rustfmt::skip]
            openssl(&["pkeyutl", "-sign", "-inkey", &private, "-rawin", "-in", &text_file, "-out", &signature_file]);
            fs::read(&signature_file).unwrap()
        };
        let pack = || {
            let (from, script) = (path(folder, "bundle"), r#"cd "$0" && tar -cf "$1" *"#);
            let done = run(&["sh", "-c", script, &from, &tar], None, None);
            assert_eq!(done.unwrap().code, 0);
        };
        // Packs `text` as the manifest, one raw data block "hi\n" and, unless None, a signature.
        let store = |text: &str, signature: Option<&[u8]>| {
            let _ = fs::remove_dir_all(&bundle);
            fs::create_dir_all(bundle.join("data")).unwrap();
            fs::write(bundle.join("manifest.json"), text).unwrap();
            fs::write(bundle.join("data/d0"), "hi\n").unwrap();
            if let Some(bytes) = signature {
                fs::write(bundle.join("signature.ed25519"), bytes).unwrap();
            }
            pack();
        };
        let signed = |text: &str| store(text, Some(&sign(text)));
        let apply = |tar: &str, key: &str| {
            let _ = fs::remove_dir_all(&new);
            apply_delta(&old, &new, tar, key).map_err(|e| e.to_string())
        };
        // Only a block or a size that turns out wrong is found after writing began.
        let refused = |case: &str, tar: &str, key: &str, why: &str| {
            let said = apply(tar, key).expect_err(case);
            assert!(said.contains(why), "{case}: {said}");
            assert!(why.contains("mismatch") || !new.exists(), "{case}");
        };

        let sum = |bytes: &str| hex(Sha256::new().chain_update(bytes));
        let tail = sum("tail");
        let manifest = |name: &str, source: &str, sum: &str| {
            format!(
                r#"{{"files":{{"{name}":{{"size":4,"blocks":[{{"type":"copy","source":"{source}","index":1,"sha256":"{sum}"}}]}}}}}}"#
            )
        };
        let good = manifest("b/y", "a/x", &tail);
        signed(&good);
        apply(&tar, &key).unwrap();
        assert_eq!(fs::read(new.join("b/y")).unwrap(), b"tail");
        for (case, key, why) in [
            ("the key of another", other.as_str(), "does not match"),
            ("no key file", "/nonexistent.pub", "/nonexistent.pub"),
            ("an empty key name", "", "public key"),
            ("a private key", &private, "not a PEM Ed25519"),
        ] {
            refused(case, &tar, key, why);
        }
        refused(
            "no bundle",
            "/nonexistent.tar",
            &key,
            "/nonexistent.tar: No such file",
        );

        let signature = sign(&good);
        for (case, text, signature, why) in [
            ("no signature", good.as_str(), None, "no signature.ed25519"),
            (
                "a short signature",
                &good,
                Some(&signature[..63]),
                "64-byte",
            ),
            (
                "one byte more than was signed",
                &format!("{good}\n"),
                Some(&signature[..]),
                "does not match",
            ),
        ] {
            store(text, signature);
            refused(case, &tar, &key, why);
        }

        let outside = "outside its directory";
        for (text, why) in [
            (
                manifest("b/y", "a/x", "00"),
                "Block hash mismatch for copy operation in b/y",
            ),
            (
                good.replace(&format!(",\"sha256\":\"{tail}\""), ""),
                "missing field `sha256`",
            ),
            (
                good.replace("\"size\":4", "\"size\":5"),
                "size mismatch. Expected 5, got 4",
            ),
            (manifest("../out", "a/x", &tail), outside),
            (manifest("/out", "a/x", &tail), outside),
            (manifest("", "a/x", &tail), outside),
            (manifest("b/y", "../old/a/x", &tail), outside),
            (manifest("b/y", "/etc/passwd", &tail), outside),
            (manifest("b/y", "", &tail), outside),
        ] {
            signed(&text);
            refused(&text, &tar, &key, why);
        }

        // The block is plain, then a zstd frame of the same bytes, then either with other bytes put in after signing.
        signed(&format!(
            r#"{{"files":{{"d":{{"size":3,"blocks":[{{"type":"data","file":"d0","sha256":"{}"}}]}}}}}}"#,
            sum("hi\n")
        ));
        let frame = |text: &[u8]| [b"\x28\xb5\x2f\xfd\x20\x03\x19\0\0", text].concat();
        let zstd = run(&["zstd", "--version"], None, None).is_ok();
        let changed = "Block hash mismatch for data operation in d";
        let link = bundle.join("host");
        fs::write(&link, "hi\n").unwrap();
        for (case, bytes, why) in [
            ("plain", b"hi\n".to_vec(), None),
            ("packed", frame(b"hi\n"), (!zstd).then_some("zstd: ")),
            ("other bytes", b"ho\n".to_vec(), Some(changed)),
            (
                "other bytes, packed",
                frame(b"ho\n"),
                Some(if zstd { changed } else { "zstd: " }),
            ),
            ("a frame cut short", frame(b"hi"), Some("zstd: ")),
        ] {
            fs::write(bundle.join("data/d0"), bytes).unwrap();
            pack();
            let Some(why) = why else {
                apply(&tar, &key).unwrap();
                assert_eq!(fs::read(new.join("d")).unwrap(), b"hi\n", "{case}");
                continue;
            };
            let said = apply(&tar, &key).expect_err(case);
            assert!(said.contains(why), "{case}: {said}");
        }
        // A link never stands for the block, though the file it names holds the right bytes.
        fs::remove_file(bundle.join("data/d0")).unwrap();
        std::os::unix::fs::symlink(&link, bundle.join("data/d0")).unwrap();
        pack();
        let said = apply(&tar, &key).unwrap_err();
        assert!(said.contains("no data/d0"), "{said}");

        // Only a whole, uncompressed tar is read.
        signed(&good);
        let whole = fs::read(&tar).unwrap();
        let mut damaged = whole.clone();
        damaged[5] ^= 1;
        let gz = run(&["gzip", "-c", &tar], None, None).unwrap().stdout;
        // The members are data/, data/d0, manifest.json (its header is at 1536) and signature.ed25519.
        let members = 2048 + good.len().next_multiple_of(512) + 1024;
        let header = |field: usize, text: &[u8]| {
            let mut bytes = whole[1536..2048].to_vec();
            bytes[field..field + text.len()].copy_from_slice(text);
            bytes[148..156].fill(b' ');
            let sum: u32 = bytes.iter().map(|b| u32::from(*b)).sum();
            bytes[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            bytes
        };
        let renamed = [&whole[..1536], &header(345, b"sub"), &whole[2048..]].concat();
        let hidden = [&whole[..members], &header(156, b"5")].concat();
        let again = [&whole[..members], &header(156, b"0"), &whole[2048..members]].concat();
        for (case, bytes, why) in [
            ("compressed", &gz[..], "d.tar"),
            ("a damaged header", &damaged, "not a plain tar"),
            ("cut inside a header", &whole[..100], "d.tar"),
            (
                "cut in the manifest",
                &whole[..2052],
                "ends inside a member",
            ),
            (
                "cut in the last padding",
                &whole[..members - 1],
                "ends inside a member",
            ),
            ("a name with a prefix", &renamed, "no manifest.json"),
            (
                "a directory of that name after it",
                &hidden,
                "no manifest.json",
            ),
            ("empty", b"", "no manifest.json"),
        ] {
            fs::write(&tar, bytes).unwrap();
            refused(case, &tar, &key, why);
        }
        for bytes in [&whole[..members], &again] {
            fs::write(&tar, bytes).unwrap();
            apply(&tar, &key).unwrap();
        }
        let said = apply_delta(&old, Path::new(""), &tar, &key).unwrap_err();
        assert!(said.to_string().contains("no output directory"), "{said}");
    }
}
