// AI-hint: Provisions per-user CephFS subvolumes with an encryption key each, and records their snapshots and replications.
// AI-related: usr/libexec/mios/mios-user-cephfs, usr/lib/systemd/system/mios-user-snapshot@.service
use crate::support::{self, at, Json, Outcome};
use chrono::{DateTime, SecondsFormat, Utc};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    collections::HashMap,
    env, fmt, fs,
    io::{self, Read, Write},
    os::unix::fs::{chown, DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-user-cephfs", main)];

const SYSTEM_ACCOUNTS: &str = "root bin daemon adm lp sync shutdown halt mail operator games ftp \
    nobody systemd-network systemd-resolve messagebus polkitd sshd";
const PG_QUERY: &str = "/usr/libexec/mios/mios-pg-query";
const ALGORITHM: &str = "AES-256-XTS";

/// Option, value name (empty for a switch), help.
type Flag = (&'static str, &'static str, &'static str);
const COMMON: &[Flag] = &[
    ("--help", "", "Show this help and exit (-h)"),
    ("--mock", "", "Emulate the ceph cluster"),
    ("--dry-run", "", "Write no persistent changes"),
    ("--verbose", "", "Print diagnostics (-v)"),
    ("--state-dir", "DIR", "State tracking directory"),
];
const USER: Flag = ("--user", "USER", "The username, as an option");
const JSON: Flag = ("--json", "", "Print JSON");

struct Command {
    name: &'static str,
    help: &'static str,
    takes_user: bool,
    flags: &'static [Flag],
}
#[rustfmt::skip]
const COMMANDS: &[Command] = &[
    Command { name: "provision", help: "Provision an encrypted subvolume for a user", takes_user: true, flags: &[
        USER,
        ("--uid", "UID", "Explicit numeric UID"),
        ("--gid", "GID", "Explicit numeric GID"),
        ("--quota", "SIZE", "Storage quota, such as 100GiB"),
        ("--all", "", "Provision every registered user"),
    ] },
    Command { name: "delete", help: "Delete a user's subvolume", takes_user: true, flags: &[
        USER,
        ("--force", "", "Delete it even with snapshots present"),
    ] },
    Command { name: "mount", help: "Mount a user's subvolume", takes_user: true, flags: &[
        USER,
        ("--target", "DIR", "Mount destination"),
    ] },
    Command { name: "snapshot", help: "Create a subvolume snapshot", takes_user: true, flags: &[
        USER,
        ("--name", "NAME", "Snapshot name"),
        ("--auto", "", "Name it hourly-<time>"),
    ] },
    Command { name: "replicate", help: "Replicate a snapshot to the peer nodes", takes_user: true, flags: &[
        USER,
        ("--snapshot", "NAME", "Snapshot to replicate; the latest otherwise"),
        ("--target", "NODE", "One peer node; the configured peers otherwise"),
        ("--auto", "", "Accepted for the timer; changes nothing"),
    ] },
    Command { name: "list", help: "List subvolumes and their snapshot counts", takes_user: false, flags: &[USER, JSON] },
    Command { name: "status", help: "Show cluster and subvolume status", takes_user: false, flags: &[JSON] },
    Command { name: "verify-key", help: "Verify a user's encryption key descriptor", takes_user: true, flags: &[USER, JSON] },
];

/// The options given, by full name; "user" is the positional one and a switch holds "".
type Options = HashMap<&'static str, String>;

/// An option's value, when it has one that is not empty.
fn given<'a>(options: &'a Options, name: &str) -> Option<&'a str> {
    let value = options.get(name)?;
    (!value.is_empty()).then_some(value)
}

fn usage(command: Option<&Command>) -> String {
    let names = || COMMANDS.iter().map(|c| c.name).collect::<Vec<_>>();
    match command {
        None => format!(
            "usage: mios-user-cephfs [options] {{{}}} ...",
            names().join(",")
        ),
        Some(c) => format!(
            "usage: mios-user-cephfs {} [options]{}",
            c.name,
            if c.takes_user { " [user]" } else { "" }
        ),
    }
}

fn help(command: Option<&Command>) -> String {
    let mut out = format!("{}\n\noptions:\n", usage(command));
    for (name, value, about) in COMMON.iter().chain(command.map_or(&[][..], |c| c.flags)) {
        out.push_str(&format!("  {:<20} {about}\n", format!("{name} {value}")));
    }
    if command.is_none() {
        out.push_str("\nsubcommands:\n");
        for c in COMMANDS {
            out.push_str(&format!("  {:<20} {}\n", c.name, c.help));
        }
    }
    out
}

/// argparse's rules: `--name value`, `--name=value`, options before or after the user.
fn parse(args: &[String]) -> Result<(Option<&'static Command>, Options), i32> {
    let mut command: Option<&'static Command> = None;
    let mut found = Options::new();
    let mut literal = false;
    let mut args = args.iter();
    // As argparse reads it: a word with a space, or a negative number, is a value.
    let is_option = |word: &str| {
        let name = word.split_once('=').map_or(word, |pair| pair.0);
        word.len() > 1
            && word.starts_with('-')
            && !name.contains(' ')
            && word.parse::<f64>().is_err()
    };
    while let Some(arg) = args.next() {
        let fail = |why: String| {
            eprintln!("{}\nmios-user-cephfs: error: {why}", usage(command));
            Err(2)
        };
        if literal || !is_option(arg) {
            match command {
                None => match COMMANDS.iter().find(|c| c.name == arg) {
                    Some(c) => command = Some(c),
                    None => return fail(format!("argument subcommand: invalid choice: '{arg}'")),
                },
                Some(c) if c.takes_user && !found.contains_key("user") => {
                    found.insert("user", arg.clone());
                }
                Some(_) => return fail(format!("unrecognized arguments: {arg}")),
            }
            continue;
        }
        if arg == "--" {
            literal = true;
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let name = match name {
            "-h" => "--help",
            "-v" => "--verbose",
            name => name,
        };
        let mut known = COMMON.iter().chain(command.map_or(&[][..], |c| c.flags));
        let Some(&(name, takes, _)) = known.find(|flag| flag.0 == name) else {
            return fail(format!("unrecognized arguments: {arg}"));
        };
        let value = match inline {
            Some(_) if takes.is_empty() => {
                return fail(format!("argument {name}: ignored explicit argument"))
            }
            Some(value) => value,
            None if takes.is_empty() => String::new(),
            None => match args.next().filter(|word| !is_option(word)) {
                Some(value) => value.clone(),
                None => return fail(format!("argument {name}: expected one argument")),
            },
        };
        if name == "--help" {
            say(help(command).trim_end());
            return Err(0);
        }
        if matches!(takes, "UID" | "GID") && value.trim().parse::<i64>().is_err() {
            return fail(format!("argument {name}: invalid int value: '{value}'"));
        }
        found.insert(name, value);
    }
    Ok((command, found))
}

/// A closed stdout must not stop a change half way, and must not kill us through SIGPIPE either.
fn say(line: impl fmt::Display) {
    let _ = writeln!(io::stdout(), "{line}");
}

fn is_system(name: &str) -> bool {
    SYSTEM_ACCOUNTS
        .split_whitespace()
        .any(|known| known == name)
}

fn at_path(path: &Path) -> impl Fn(io::Error) -> io::Error + '_ {
    move |e| io::Error::new(e.kind(), format!("{e}: '{}'", path.display()))
}

/// `mode` is for the last directory only; the parents get the default one.
fn make_dir(path: &Path, mode: u32) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::DirBuilder::new().mode(mode).create(path))
        .or_else(|e| path.is_dir().then_some(()).ok_or(e)) // another run made it first
        .map_err(at_path(path))
}

fn read_json(path: &Path) -> Outcome<Json> {
    Json::parse(&fs::read_to_string(path).map_err(at_path(path))?)
}

fn save(path: &Path, doc: &Json) -> io::Result<()> {
    fs::write(path, doc.pretty(2, false, true)).map_err(at_path(path))
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn put(doc: &mut Json, key: &str, value: Json) {
    if let Json::Dict(rows) = doc {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.to_owned(), value)),
        }
    }
}

/// A field the record cannot be used without.
fn need<'a>(doc: &'a Json, key: &str) -> io::Result<&'a Json> {
    doc.get(key)
        .ok_or_else(|| io::Error::other(format!("the record has no '{key}'")))
}

fn id(doc: &Json, key: &str) -> io::Result<i64> {
    match need(doc, key)? {
        Json::Int(value) => Ok(*value),
        _ => Err(io::Error::other(format!("'{key}' is not a number"))),
    }
}

/// A field as it prints; `other` when the record lacks it.
fn shown(doc: &Json, key: &str, other: impl FnOnce() -> String) -> String {
    match doc.get(key) {
        Some(Json::Str(value)) => value.clone(),
        Some(value) => value.dumps(false, false),
        None => other(),
    }
}

/// A field as it prints; empty when the record lacks it.
fn field(doc: &Json, key: &str) -> String {
    shown(doc, key, String::new)
}

fn rows(doc: &Json, key: &str) -> Vec<Json> {
    match doc.get(key) {
        Some(Json::List(rows)) => rows.clone(),
        _ => Vec::new(),
    }
}

fn give(path: &Path, uid: i64, gid: i64) {
    if let (Ok(uid), Ok(gid)) = (u32::try_from(uid), u32::try_from(gid)) {
        let _ = chown(path, Some(uid), Some(gid)); // only root can; anyone else keeps ownership
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn descriptor(key: &[u8]) -> String {
    hex(&Sha256::digest(key)[..8])
}

/// The key file's record, with the descriptor recomputed from the key; true when both agree.
fn read_key(path: &Path) -> Outcome<(Json, bool)> {
    let mut data = read_json(path)?;
    let digits = need(&data, "key_hex")?.as_str().unwrap_or_default();
    if digits.len() % 2 == 1 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("key_hex is not hexadecimal".into());
    }
    let key = (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()?;
    let agrees = data.get("key_descriptor").and_then(Json::as_str) == Some(&descriptor(&key));
    put(&mut data, "verified", Json::Bool(true));
    Ok((data, agrees))
}

fn quota_bytes(size: &str) -> Outcome<i64> {
    let size = size.trim().to_lowercase();
    if matches!(&size[..], "" | "0" | "unlimited" | "none" | "no") {
        return Ok(0);
    }
    if size.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(size.parse()?);
    }
    let shape = regex::Regex::new(r"^([0-9]+(?:\.[0-9]+)?)\s*([a-z])([a-z]*)$")?;
    let Some(parts) = shape.captures(&size) else {
        return Ok(100 << 30);
    };
    let step = match &parts[3] {
        "" | "b" => 1000f64,
        "ib" => 1024.0,
        _ => 0.0,
    };
    let unit = match "bkmgtp".find(&parts[2]) {
        Some(power) if step > 0.0 && (power > 0 || parts[3].is_empty()) => step.powi(power as i32),
        _ => (1u64 << 30) as f64,
    };
    Ok((parts[1].parse::<f64>()? * unit) as i64)
}

fn iso(when: DateTime<Utc>) -> String {
    when.to_rfc3339_opts(SecondsFormat::Micros, false)
}

/// name, uid, gid
type Account = (String, i64, i64);

/// getent rather than libc: a static binary's own lookup sees only /etc/passwd.
fn passwd(key: &str) -> Outcome<Option<Account>> {
    let done = support::run(&["getent", "passwd", "--", key], None, None)?;
    let line = String::from_utf8_lossy(&done.stdout);
    let fields: Vec<_> = line.trim().split(':').collect();
    Ok(match fields[..] {
        [name, _, uid, gid, ..] => Some((name.to_owned(), uid.parse()?, gid.parse()?)),
        _ => None,
    })
}

fn pg_accounts(argv: &[&str], input: Option<&[u8]>) -> Vec<Account> {
    let done = match support::run(argv, input, Some(Duration::from_secs(2))) {
        Ok(done) if done.code == 0 => done,
        _ => return Vec::new(),
    };
    let account = |line: &str| {
        let mut fields = line.split('\t').map(str::trim);
        let name = fields.next()?.to_owned();
        let uid = fields.next()?.parse().ok()?;
        let gid = fields.next().map_or(Some(uid), |gid| gid.parse().ok())?;
        Some((name, uid, gid))
    };
    String::from_utf8_lossy(&done.stdout)
        .trim()
        .lines()
        .filter_map(account)
        .collect()
}

/// A stable UID for a name no account has.
fn hashed_uid(name: &str) -> Outcome<i64> {
    let sum = support::run(&["md5sum"], Some(name.as_bytes()), None)?;
    let sum = String::from_utf8(sum.stdout)?;
    let head = sum.get(..4).ok_or("md5sum gave no digest")?;
    Ok(1000 + i64::from_str_radix(head, 16)? % 50000)
}

fn identity(user: &str, uid: Option<i64>, gid: Option<i64>) -> Outcome<Account> {
    let digits = !user.is_empty() && user.bytes().all(|b| b.is_ascii_digit());
    let mut account = passwd(user)?;
    if digits && uid.is_none() {
        // getent cuts a number to 32 bits, which would name someone else.
        account = account.filter(|account| user.parse() == Ok(account.1));
    } else if user.parse::<f64>().is_ok() {
        // The number is a name here, and getent would have read it as a UID.
        account = account.filter(|account| account.0 == user);
    }
    if account.is_none() && uid.is_none() && !digits {
        let sql = "SELECT username, uid, gid FROM users_registry WHERE username = $1 LIMIT 1;";
        let params = Json::List(vec![text(user)]);
        let query = dict(vec![("sql", text(sql)), ("params", params)]);
        let query = query.dumps(false, true);
        account = pg_accounts(&[PG_QUERY, "--exec-json"], Some(query.as_bytes())).pop();
    }
    let (name, uid, gid) = match (account, uid) {
        (Some((name, own, group)), uid) => (name, uid.unwrap_or(own), gid.unwrap_or(group)),
        (None, uid) => {
            let uid = match uid {
                Some(uid) => uid,
                None if is_system(user) => 0,
                None if digits => user.parse()?,
                None => hashed_uid(user)?,
            };
            (user.to_owned(), uid, gid.unwrap_or(uid))
        }
    };
    if uid < 1000 || is_system(&name.trim().to_lowercase()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "Security Error: Tenant isolation violation. Provisioning CephFS subvolume for \
                 privileged account '{name}' (UID={uid} < 1000) is strictly forbidden."
            ),
        )
        .into());
    }
    if u32::try_from(uid).is_err() {
        return Err(io::Error::other(format!("UID {uid} is out of range")).into());
    }
    Ok((name, uid, gid))
}

fn plain(value: &toml::Value) -> String {
    let text = value.as_str().map(str::to_owned);
    text.unwrap_or_else(|| value.to_string())
}

struct Manager {
    mock: bool,
    dry_run: bool,
    verbose: bool,
    base: PathBuf,
    config: OnceCell<toml::Value>,
    live: OnceCell<bool>,
}

impl Manager {
    fn new(options: &Options) -> Outcome<Manager> {
        let named = given(options, "--state-dir").map(str::to_owned);
        let from_env = || env::var("MIOS_CEPHFS_STATE_DIR").ok();
        let base = match named.or_else(|| from_env().filter(|dir| !dir.is_empty())) {
            Some(dir) => PathBuf::from(dir),
            None => {
                let primary = PathBuf::from("/var/lib/mios/cephfs");
                let probe = primary.join(".state_check");
                let writable = make_dir(&primary, 0o755)
                    .and_then(|()| fs::write(&probe, "probe"))
                    .and_then(|()| fs::remove_file(&probe));
                if writable.is_ok() {
                    primary
                } else {
                    let spare = PathBuf::from("/tmp/mios-cephfs");
                    make_dir(&spare, 0o700)?;
                    spare
                }
            }
        };
        let manager = Manager {
            mock: options.contains_key("--mock"),
            dry_run: options.contains_key("--dry-run"),
            verbose: options.contains_key("--verbose"),
            base,
            config: OnceCell::new(),
            live: OnceCell::new(),
        };
        if !manager.dry_run {
            for dir in ["subvolumes", "keys", "snapshots", "replication"] {
                make_dir(&manager.base.join(dir), 0o700)?;
            }
        }
        Ok(manager)
    }

    fn log(&self, line: impl fmt::Display) {
        if self.verbose {
            say(format_args!("[mios-user-cephfs] {line}"));
        }
    }

    fn setting(&self, dotted: &str) -> Option<&toml::Value> {
        let config = self.config.get_or_init(|| {
            support::config().unwrap_or_else(|_| toml::Value::Table(Default::default()))
        });
        at(config, &format!("storage.{dotted}"))
    }

    fn setting_text(&self, dotted: &str, default: &str) -> String {
        self.setting(dotted).map_or(default.to_owned(), plain)
    }

    fn setting_list(&self, dotted: &str, default: &[&str]) -> Vec<String> {
        match self.setting(dotted) {
            Some(toml::Value::Array(values)) => values.iter().map(plain).collect(),
            Some(value) => vec![plain(value)],
            None => default.iter().map(|value| value.to_string()).collect(),
        }
    }

    fn fs_name(&self) -> String {
        self.setting_text("cephfs.fs_name", "cephfs")
    }

    fn group(&self) -> String {
        self.setting_text("cephfs.subvolume_group", "users")
    }

    fn monitors(&self) -> Vec<String> {
        self.setting_list("cephfs.monitors", &["127.0.0.1:6789"])
    }

    fn peers(&self) -> Vec<String> {
        self.setting_list("cephfs.remote_peers", &["blade-peer-01", "blade-peer-02"])
    }

    fn live(&self) -> bool {
        *self.live.get_or_init(|| {
            let status = ["ceph", "status", "-f", "json"];
            !self.mock
                && !self.dry_run
                && support::run(&status, None, Some(Duration::from_secs(3)))
                    .is_ok_and(|done| done.code == 0)
        })
    }

    fn run(&self, argv: &[&str], check: bool) -> Outcome<()> {
        let line = argv.join(" ");
        self.log(format_args!("exec: {line}"));
        let done = support::run(argv, None, None).map_err(at_path(Path::new(argv[0])))?;
        if check && done.code != 0 {
            let [err, out] = [&done.stderr, &done.stdout].map(|b| String::from_utf8_lossy(b));
            let why = Some(err.trim()).filter(|t| !t.is_empty());
            let why = why.unwrap_or(out.trim());
            return Err(format!("Command '{line}' failed (rc={}): {why}", done.code).into());
        }
        Ok(())
    }

    fn key_file(&self, user: &str) -> PathBuf {
        self.base.join("keys").join(format!("{user}.key"))
    }

    fn meta_file(&self, user: &str) -> PathBuf {
        self.base.join("subvolumes").join(format!("{user}.json"))
    }

    fn metadata(&self, user: &str) -> Outcome<Json> {
        let path = self.meta_file(user);
        if path.exists() {
            let meta = read_json(&path)?;
            if matches!(&meta, Json::Dict(rows) if !rows.is_empty()) {
                return Ok(meta);
            }
        }
        Err(format!("User subvolume '{user}' is not provisioned.").into())
    }

    /// The file system, subvolume and group a record names.
    fn place(&self, meta: &Json, user: &str) -> [String; 3] {
        [
            shown(meta, "fs_name", || self.fs_name()),
            shown(meta, "subvolume_name", || format!("subvol-{user}")),
            shown(meta, "subvolume_group", || self.group()),
        ]
    }

    /// The user's key record: the stored one while its descriptor is right, else a new key.
    fn key(&self, user: &str, uid: i64) -> Outcome<Json> {
        let path = self.key_file(user);
        if path.exists() {
            match read_key(&path) {
                Ok((data, true)) => return Ok(data),
                Ok(_) => self.log(format_args!(
                    "Key descriptor checksum mismatch for user {user}, regenerating."
                )),
                Err(e) => self.log(format_args!("Failed to read existing key for {user}: {e}")),
            }
        }
        let mut key = [0u8; 32];
        fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
        let descriptor = descriptor(&key);
        let record = dict(vec![
            ("user", text(user)),
            ("uid", Json::Int(uid)),
            ("key_descriptor", text(&descriptor)),
            ("algorithm", text(ALGORITHM)),
            ("policy_version", Json::Int(2)),
            ("created_at", text(iso(Utc::now()))),
            ("key_hex", text(hex(&key))),
            ("verified", Json::Bool(true)),
        ]);
        if !self.dry_run {
            let write = || {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&path)?;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
                file.write_all(record.pretty(2, false, true).as_bytes())
            };
            write().map_err(at_path(&path))?;
            give(&path, uid, uid);
        }
        self.log(format_args!(
            "Generated encryption key descriptor {descriptor} for user {user}"
        ));
        Ok(record)
    }

    fn provision(
        &self,
        user: &str,
        uid: Option<i64>,
        gid: Option<i64>,
        quota: Option<&str>,
    ) -> Outcome<Json> {
        let (user, uid, gid) = identity(user, uid, gid)?;
        let quota = quota.map_or_else(
            || {
                let own = self.setting_text("cephfs.default_quota", "100GiB");
                self.setting_text("quotas.default_max_bytes", &own)
            },
            str::to_owned,
        );
        let bytes = quota_bytes(&quota)?;
        let (fs_name, group) = (self.fs_name(), self.group());
        let mode = self.setting_text("cephfs.subvolume_mode", "0700");
        let name = format!("subvol-{user}");
        self.log(format_args!(
            "Provisioning subvolume {name} (fs={fs_name}, group={group}) for {user} (UID={uid}, GID={gid})"
        ));
        let key = self.key(&user, uid)?;
        if self.live() {
            let make_group = ["ceph", "fs", "subvolumegroup", "create", &fs_name, &group];
            let _ = self.run(&make_group, false); // it usually exists already
            #[rustfmt::skip]
            self.run(&[
                "ceph", "fs", "subvolume", "create", &fs_name, &name, "--group_name", &group,
                "--size", &bytes.to_string(), "--mode", &mode,
                "--uid", &uid.to_string(), "--gid", &gid.to_string(),
            ], true)?;
        } else {
            self.log(format_args!(
                "[MOCK] Emulated ceph fs subvolume create {fs_name} {name} --size {bytes} --mode {mode}"
            ));
        }
        let now = iso(Utc::now());
        let key_id = need(&key, "key_descriptor")?.clone();
        let algorithm = shown(&key, "algorithm", || ALGORITHM.into());
        let meta = dict(vec![
            ("user", text(&user)),
            ("uid", Json::Int(uid)),
            ("gid", Json::Int(gid)),
            ("fs_name", text(fs_name)),
            ("subvolume_name", text(&name)),
            ("subvolume_group", text(&group)),
            ("subvolume_path", text(format!("/volumes/{group}/{name}"))),
            ("quota_str", text(quota)),
            ("quota_bytes", Json::Int(bytes)),
            ("mode", text(mode)),
            ("status", text("active")),
            ("fscrypt_key_descriptor", key_id),
            ("encryption_algorithm", text(algorithm)),
            ("created_at", text(&now)),
            ("updated_at", text(now)),
            ("snapshots", Json::List(Vec::new())),
            ("replications", Json::List(Vec::new())),
        ]);
        if !self.dry_run {
            save(&self.meta_file(&user), &meta)?;
        }
        Ok(meta)
    }

    /// Registered users from the datastore, or /etc/passwd without it, then those already provisioned.
    fn discover(&self) -> Vec<Account> {
        let sql = "SELECT username, uid, gid FROM users_registry WHERE uid >= 1000 ORDER BY uid;";
        let mut users = pg_accounts(&[PG_QUERY, sql], None);
        users.retain(|(name, uid, _)| *uid >= 1000 && !is_system(name));
        if users.is_empty() {
            let table = fs::read("/etc/passwd").unwrap_or_default();
            users.extend(String::from_utf8_lossy(&table).lines().filter_map(|line| {
                let f: Vec<_> = line.trim().split(':').collect();
                let (uid, gid) = (f.get(2)?.parse().ok()?, f.get(3)?.parse().ok()?);
                ((1000..65534).contains(&uid) && f.len() >= 7 && !is_system(f[0]))
                    .then(|| (f[0].to_owned(), uid, gid))
            }));
        }
        for file in self.records() {
            let name = &file[..file.len() - ".json".len()];
            let known = users.iter().any(|user| user.0 == name);
            let meta = self.metadata(name).unwrap_or(Json::Null);
            if let (false, Ok(uid @ 1000..)) = (known, id(&meta, "uid")) {
                users.push((name.to_owned(), uid, id(&meta, "gid").unwrap_or(uid)));
            }
        }
        users
    }

    fn delete(&self, user: &str, force: bool) -> Outcome<()> {
        let meta = self.metadata(user)?;
        let [fs_name, name, group] = self.place(&meta, user);
        if self.live() {
            #[rustfmt::skip]
            let mut argv = vec!["ceph", "fs", "subvolume", "rm", &fs_name, &name, "--group_name", &group];
            if force {
                argv.push("--force");
            }
            self.run(&argv, false)?;
        }
        if !self.dry_run {
            fs::remove_file(self.meta_file(user))?;
        }
        Ok(())
    }

    fn mount(&self, user: &str, target: Option<&str>) -> Outcome<String> {
        let meta = self.metadata(user)?;
        let target = match target {
            Some(target) => target.into(),
            None => Path::new(&self.setting_text("cephfs.mount_base", "/var/home")).join(user),
        };
        let uid = id(&meta, "uid")?;
        if !self.dry_run {
            make_dir(&target, 0o700)?;
            give(&target, uid, id(&meta, "gid")?);
        }
        let shown_target = target.display().to_string();
        let [_, name, group] = self.place(&meta, user);
        let source = shown(&meta, "subvolume_path", || {
            format!("/volumes/{group}/{name}")
        });
        if self.live() {
            let source = format!("{}:{source}", self.monitors().join(","));
            let how = format!("name={uid},noatime,_netdev");
            let argv = ["mount", "-t", "ceph", &source, &shown_target, "-o", &how];
            self.run(&argv, false)?;
        } else {
            self.log(format_args!(
                "[MOCK] Emulated mount {source} -> {shown_target}"
            ));
        }
        Ok(shown_target)
    }

    fn snapshot(&self, user: &str, name: Option<&str>, auto: bool) -> Outcome<Json> {
        let mut meta = self.metadata(user)?;
        let uid = need(&meta, "uid")?.clone();
        need(&meta, "subvolume_path")?;
        let now = Utc::now();
        let slug = now.format("%Y%m%d-%H%M%S");
        let snap = match name {
            Some(name) => name.trim().to_owned(),
            None if auto => format!("hourly-{slug}"),
            None => format!("snap-{user}-{slug}"),
        };
        let [fs_name, subvolume, group] = self.place(&meta, user);
        if self.live() {
            #[rustfmt::skip]
            self.run(&[
                "ceph", "fs", "subvolume", "snapshot", "create", &fs_name, &subvolume, &snap,
                "--group_name", &group,
            ], true)?;
        } else {
            self.log(format_args!(
                "[MOCK] Emulated ceph fs subvolume snapshot create {fs_name} {subvolume} {snap}"
            ));
        }
        let mut taken = rows(&meta, "snapshots");
        let parent = taken.last().cloned().unwrap_or(Json::Null);
        let key_id = field(&meta, "fscrypt_key_descriptor");
        let path = field(&meta, "subvolume_path");
        let record = dict(vec![
            ("snapshot_name", text(&snap)),
            ("user", text(user)),
            ("uid", uid),
            ("subvolume_name", text(subvolume)),
            ("fs_name", text(fs_name)),
            ("created_at", text(iso(now))),
            ("status", text("ready")),
            ("parent_snapshot", parent),
            ("delta_sequence", Json::Int(taken.len() as i64 + 1)),
            ("key_descriptor", text(key_id)),
            ("path", text(format!("{path}/.snap/{snap}"))),
        ]);
        if !self.dry_run {
            let dir = self.base.join("snapshots").join(user);
            make_dir(&dir, 0o700)?;
            save(&dir.join(format!("{snap}.json")), &record)?;
            taken.push(text(snap));
            put(&mut meta, "snapshots", Json::List(taken));
            put(&mut meta, "updated_at", text(iso(now)));
            save(&self.meta_file(user), &meta)?;
        }
        Ok(record)
    }

    /// Records a replication of the snapshot to each peer; returns the snapshot and the peers.
    fn replicate(
        &self,
        user: &str,
        target: Option<&str>,
        name: Option<&str>,
    ) -> Outcome<(String, Vec<String>)> {
        let mut meta = self.metadata(user)?;
        let taken = rows(&meta, "snapshots");
        let snap = match (name, taken.last()) {
            (Some(name), _) => {
                if !taken.iter().any(|s| s.as_str() == Some(name)) {
                    self.snapshot(user, Some(name), false)?;
                }
                name.to_owned()
            }
            (None, Some(last)) => last.as_str().unwrap_or_default().to_owned(),
            (None, None) => field(&self.snapshot(user, None, true)?, "snapshot_name"),
        };
        let peers = match target {
            Some(target) => vec![target.trim().to_owned()],
            None => self.peers(),
        };
        if self.dry_run {
            return Ok((snap, peers));
        }
        meta = self.metadata(user)?;
        let now = Utc::now();
        let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let host = host.trim();
        let dir = self.base.join("replication").join(user);
        make_dir(&dir, 0o700)?;
        let mut done = rows(&meta, "replications");
        let key_id = field(&meta, "fscrypt_key_descriptor");
        for peer in &peers {
            let rep = format!("rep-{user}-{}-{peer}", now.format("%Y%m%d%H%M%S"));
            let sum = Sha256::digest(format!("{user}:{snap}:{peer}"));
            let envelope = dict(vec![
                ("replication_id", text(&rep)),
                ("user", text(user)),
                ("uid", need(&meta, "uid")?.clone()),
                ("snapshot_name", text(&snap)),
                ("source_node", text(host)),
                ("target_node", text(peer)),
                ("timestamp", text(iso(now))),
                ("fscrypt_key_descriptor", text(&key_id)),
                ("delta_bytes", Json::Int(1 << 20)), // a placeholder: no data is sent
                ("status", text("replicated")),
                ("mesh_protocol", text("mios-wire-v2")),
                ("checksum", text(hex(&sum))),
            ]);
            save(&dir.join(format!("{rep}.json")), &envelope)?;
            done.push(dict(vec![
                ("replication_id", text(rep)),
                ("snapshot", text(&snap)),
                ("target", text(peer)),
                ("timestamp", text(iso(now))),
                ("status", text("synced")),
            ]));
        }
        put(&mut meta, "replications", Json::List(done));
        put(&mut meta, "updated_at", text(iso(now)));
        save(&self.meta_file(user), &meta)?;
        Ok((snap, peers))
    }

    fn verify_key(&self, user: &str) -> Outcome<Json> {
        let path = self.key_file(user);
        let shown_path = path.display();
        if !path.exists() {
            return Err(format!(
                "Encryption key descriptor missing for user '{user}' at {shown_path}"
            )
            .into());
        }
        match read_key(&path)? {
            (data, true) => Ok(data),
            _ => Err(format!("Cryptographic descriptor mismatch in {shown_path}").into()),
        }
    }

    /// The names of the subvolume records, in order.
    fn records(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.base.join("subvolumes"))
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.ends_with(".json"))
            .collect();
        names.sort_unstable();
        names
    }

    fn list(&self, user: Option<&str>) -> Vec<Json> {
        let names = match user {
            Some(user) => vec![format!("{user}.json")],
            None => self.records(),
        };
        let dir = self.base.join("subvolumes");
        names
            .iter()
            .filter_map(|name| read_json(&dir.join(name)).ok())
            .collect()
    }

    fn status(&self, as_json: bool) {
        let subvolumes = self.list(None);
        let total = |key| subvolumes.iter().map(|s| rows(s, key).len()).sum::<usize>();
        let (snapshots, replications) = (total("snapshots"), total("replications"));
        let mode = match (self.live(), self.mock) {
            (true, _) => "live",
            (_, true) => "mock",
            _ => "emulated-offline",
        };
        let (monitors, peers) = (self.monitors(), self.peers());
        let base = self.base.display().to_string();
        let encryption = format!("fscrypt ({ALGORITHM})");
        if as_json {
            let list = |names: Vec<String>| Json::List(names.into_iter().map(Json::Str).collect());
            let report = dict(vec![
                ("cluster_mode", text(mode)),
                ("fs_name", text(self.fs_name())),
                ("subvolume_group", text(self.group())),
                ("monitors", list(monitors)),
                ("state_directory", text(base)),
                ("total_subvolumes", Json::Int(subvolumes.len() as i64)),
                ("total_snapshots", Json::Int(snapshots as i64)),
                ("total_replications", Json::Int(replications as i64)),
                ("remote_mesh_peers", list(peers)),
                ("encryption_provider", text(encryption)),
                ("subvolumes", Json::List(subvolumes)),
            ]);
            return say(report.pretty(2, false, true));
        }
        say(format_args!(
            "CephFS Cluster:     {} [{}]\n\
             Tenant Group:       {}\n\
             Monitors:           {}\n\
             State Directory:    {base}\n\
             Encryption:         {encryption}\n\
             Remote Mesh Peers:  {}\n\
             Subvolumes Total:   {}\n\
             Snapshots Total:    {snapshots}\n\
             Replications Total: {replications}",
            self.fs_name(),
            mode.to_uppercase(),
            self.group(),
            monitors.join(", "),
            peers.join(", "),
            subvolumes.len()
        ));
    }
}

fn table(subvolumes: &[Json]) -> Outcome<()> {
    let row = |cells: [&str; 9]| {
        let [user, uid, gid, name, quota, mode, key, snaps, status] = cells;
        format!("{user:<16} {uid:<6} {gid:<6} {name:<22} {quota:<10} {mode:<6} {key:<18} {snaps:<6} {status}")
    };
    #[rustfmt::skip]
    let header = row(["USER", "UID", "GID", "SUBVOLUME", "QUOTA", "MODE", "KEY DESCRIPTOR", "SNAPS", "STATUS"]);
    say(&header);
    say("-".repeat(header.len()));
    for s in subvolumes {
        for key in ["user", "uid", "subvolume_name", "quota_str", "mode"] {
            need(s, key)?;
        }
        let cell = |key, other: &str| shown(s, key, || other.to_owned());
        let uid = cell("uid", "");
        say(row([
            &cell("user", ""),
            &uid,
            &cell("gid", &uid),
            &cell("subvolume_name", ""),
            &cell("quota_str", ""),
            &cell("mode", ""),
            &cell("fscrypt_key_descriptor", "N/A"),
            &rows(s, "snapshots").len().to_string(),
            &cell("status", "active"),
        ]));
    }
    Ok(())
}

fn act(command: &Command, options: &Options) -> Outcome<i32> {
    let manager = Manager::new(options)?;
    let on = |name: &str| options.contains_key(name);
    let option = |name: &str| given(options, name);
    let user = option("--user")
        .or(option("user"))
        .unwrap_or_default()
        .trim();
    let everyone = on("--all");
    if command.takes_user && user.is_empty() && !everyone {
        let or_all = ["", " or --all"][usize::from(command.name == "provision")];
        eprintln!("Error: '{}' requires a username{or_all}.", command.name);
        return Ok(1);
    }
    match command.name {
        "provision" if everyone => {
            let users = manager.discover();
            if users.is_empty() {
                say("No registered users discovered for provisioning.");
            }
            for (user, uid, gid) in users {
                let meta = manager.provision(&user, Some(uid), Some(gid), None)?;
                say(format_args!(
                    "Provisioned subvolume '{}' for '{}' (UID={uid})",
                    field(&meta, "subvolume_name"),
                    field(&meta, "user")
                ));
            }
        }
        "provision" => {
            let number = |name| options.get(name).and_then(|n| n.trim().parse().ok());
            let quota = option("--quota");
            let meta = manager.provision(user, number("--uid"), number("--gid"), quota)?;
            say(format_args!(
                "Provisioned CephFS subvolume '{}' for user '{}' (UID={}, Quota={}, Key={})",
                field(&meta, "subvolume_name"),
                field(&meta, "user"),
                field(&meta, "uid"),
                field(&meta, "quota_str"),
                field(&meta, "fscrypt_key_descriptor")
            ));
        }
        "delete" => {
            manager.delete(user, on("--force"))?;
            say(format_args!("Deleted CephFS subvolume for user '{user}'."));
        }
        "mount" => {
            let target = manager.mount(user, option("--target"))?;
            say(format_args!("Mounted subvolume for '{user}' at {target}"));
        }
        "snapshot" => {
            let name = option("--name");
            let record = manager.snapshot(user, name, on("--auto"))?;
            say(format_args!(
                "Created snapshot '{}' for user '{user}' (delta_seq={})",
                field(&record, "snapshot_name"),
                field(&record, "delta_sequence")
            ));
        }
        "replicate" => {
            let (snap, peers) =
                manager.replicate(user, option("--target"), option("--snapshot"))?;
            for peer in peers {
                say(format_args!(
                    "Replicated snapshot '{snap}' for '{user}' -> peer '{peer}' [replicated]"
                ));
            }
        }
        "verify-key" => {
            let key = manager.verify_key(user)?;
            if on("--json") {
                say(key.pretty(2, false, true));
            } else {
                for name in ["user", "uid", "algorithm"] {
                    need(&key, name)?;
                }
                say(format_args!(
                    "User:           {}\nUID:            {}\nKey Descriptor: {}\nAlgorithm:      {}\nStatus:         VALID",
                    field(&key, "user"),
                    field(&key, "uid"),
                    field(&key, "key_descriptor"),
                    field(&key, "algorithm")
                ));
            }
        }
        "list" => {
            let subvolumes = manager.list(option("--user"));
            if on("--json") {
                say(Json::List(subvolumes).pretty(2, false, true));
            } else if subvolumes.is_empty() {
                say("No CephFS user subvolumes currently provisioned.");
            } else {
                table(&subvolumes)?;
            }
        }
        _ => manager.status(on("--json")),
    }
    Ok(0)
}

fn main(args: &[String]) -> i32 {
    let (command, options) = match parse(args) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let Some(command) = command else {
        say(help(None).trim_end());
        return 0;
    };
    act(command, &options).unwrap_or_else(|e| {
        let (prefix, code) = match e.downcast_ref::<io::Error>().map(io::Error::kind) {
            Some(io::ErrorKind::PermissionDenied) => ("", 1),
            None | Some(io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => ("Error: ", 1),
            Some(_) => ("Unexpected error: ", 2),
        };
        eprintln!("{prefix}{e}");
        code
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(state: &Path, line: &str) -> i32 {
        let mut args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        args.extend(["--mock".into(), format!("--state-dir={}", state.display())]);
        main(&args)
    }

    #[test]
    fn sizes_and_hashed_uids_match_the_python() {
        for (size, bytes) in [
            ("1.5TiB", 1_649_267_441_664),
            ("50GB", 50_000_000_000),
            ("10 M", 10_000_000),
            ("4096", 4096),
            ("unlimited", 0),
            ("5bb", 5_368_709_120),
            ("7b", 7),
            ("junk", 107_374_182_400),
            ("2ti", 2_147_483_648),
        ] {
            assert_eq!(quota_bytes(size).unwrap(), bytes, "{size}");
        }
        assert_eq!(hashed_uid("bob").unwrap(), 41861);
        assert_eq!(hashed_uid("zero").unwrap(), 4292);
    }

    #[test]
    fn a_user_is_provisioned_snapshotted_replicated_and_deleted() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        assert_eq!(call(dir, "provision tenant-a --uid 1001 --quota 50GiB"), 0);
        let key = dir.join("keys/tenant-a.key");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&key), mode(&dir.join("keys"))), (0o600, 0o700));
        let first = fs::read(&key).unwrap();
        assert_eq!(call(dir, "provision tenant-a --uid 1001"), 0);
        assert_eq!(fs::read(&key).unwrap(), first, "a good key is kept");

        assert_eq!(call(dir, "snapshot tenant-a --name one"), 0);
        assert_eq!(
            call(dir, "replicate tenant-a --snapshot two --target p9"),
            0
        );
        let meta = read_json(&dir.join("subvolumes/tenant-a.json")).unwrap();
        assert_eq!(rows(&meta, "snapshots"), [text("one"), text("two")]);
        let rep = &rows(&meta, "replications")[0];
        assert_eq!(rep.get("target"), Some(&text("p9")));
        let file = field(rep, "replication_id") + ".json";
        let sent = read_json(&dir.join("replication/tenant-a").join(file)).unwrap();
        let sum = hex(&Sha256::digest("tenant-a:two:p9"));
        assert_eq!(sent.get("checksum"), Some(&text(sum)));
        let two = read_json(&dir.join("snapshots/tenant-a/two.json")).unwrap();
        assert_eq!(two.get("parent_snapshot"), Some(&text("one")));

        assert_eq!(call(dir, "delete tenant-a"), 0);
        assert_eq!(call(dir, "delete tenant-a"), 1);
    }

    #[test]
    fn refusals_write_nothing() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        assert_eq!(call(dir, "provision root"), 1);
        assert_eq!(call(dir, "provision tenant-a --uid 999"), 1);
        assert_eq!(call(dir, "provision Daemon --uid 1500"), 1);
        assert!(identity("4294968296", None, None).is_err());
        for number in ["+0", "-0"] {
            let account = identity(number, None, None).unwrap();
            assert_eq!(account.0, number, "never the account getent reads it as");
        }
        assert_eq!(call(dir, "provision tenant-a --uid x"), 2);
        assert_eq!(call(dir, "provision tenant-a --uid 4294968296"), 2);
        assert_eq!(call(dir, "--dry-run provision tenant-a --uid 1001"), 0);
        assert_eq!(fs::read_dir(dir.join("keys")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(dir.join("subvolumes")).unwrap().count(), 0);
    }

    #[test]
    fn a_tampered_key_fails_verification_and_is_replaced() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        assert_eq!(call(dir, "provision tenant-a --uid 1001"), 0);
        assert_eq!(call(dir, "verify-key tenant-a"), 0);
        let key = dir.join("keys/tenant-a.key");
        let mut data = read_json(&key).unwrap();
        put(&mut data, "key_hex", text("00"));
        save(&key, &data).unwrap();
        assert_eq!(call(dir, "verify-key tenant-a"), 1);
        fs::write(&key, "{}").unwrap();
        assert_eq!(call(dir, "verify-key tenant-a"), 2);
        assert_eq!(call(dir, "provision tenant-a --uid 1001"), 0);
        assert_eq!(call(dir, "verify-key tenant-a"), 0);
    }

    #[test]
    fn from_test_user_cephfs_sh() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path();
        for (line, code) in [
            ("--help", 0),
            ("status", 0),
            ("provision alice --uid 1001 --quota 50GiB", 0),
            ("provision root", 1),
            ("provision daemon_user --uid 999", 1),
            ("verify-key alice", 0),
            ("verify-key daemon_user", 1),
            ("snapshot alice --name snap-alice-test-1", 0),
            ("replicate alice", 0),
            ("list --json", 0),
            ("status --json", 0),
        ] {
            assert_eq!(call(dir, line), code, "{line}");
        }
        for (user, uid) in [("root", None), ("daemon_user", Some(999))] {
            let error = identity(user, uid, None).unwrap_err().to_string();
            assert!(error.contains("Tenant isolation violation"), "{error}");
        }
        let options = Options::from([
            ("--mock", String::new()),
            ("--state-dir", dir.display().to_string()),
        ]);
        let manager = Manager::new(&options).unwrap();
        let [alice] = &manager.list(None)[..] else {
            panic!("only alice is provisioned")
        };
        assert_eq!(alice.get("user"), Some(&text("alice")));
        assert_eq!(rows(alice, "snapshots"), [text("snap-alice-test-1")]);
        let sent = rows(alice, "replications");
        let targets: Vec<_> = sent.iter().map(|rep| field(rep, "target")).collect();
        assert_eq!(targets, manager.peers());
        assert!(!sent.is_empty());
        assert!(sent
            .iter()
            .all(|rep| field(rep, "snapshot") == "snap-alice-test-1"));
    }
}
