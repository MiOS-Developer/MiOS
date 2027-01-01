// AI-hint: Trusted USB keys: enrol, the key watch (locks screens on removal, powers off after the grace, 48-hour mesh rule from signed records), status, cancel, records; a failing guard does nothing.
// AI-related: usr/share/mios/mios.toml [security.keys] [security.keys.fido2], /etc/mios/keys/usb-rules.toml, usr/lib/systemd/system/mios-keys.service, etc/usbguard/IPCAccessControl.d/:mios-keys, usr/share/mios/quickshell/KeyWarning.qml, src/mios-rs/mios-runtime/src/shared/mios_fleet_peers.rs
//! Safety rules this program keeps (ADR-0033 D6):
//! * Every countdown runs on the boot clock (/proc/uptime). The wall clock is only shown, never used.
//! * Unreadable input, settings that do not parse, or a crash: nothing is locked or powered off, and every
//!   screen says that the key watch is not running.
//! * No power-off within boot_grace_min of boot, none in dry run, none with mios.keys=off on the kernel
//!   command line, and none before the last warning has been shown for its full time.
//! * It never touches sshd, tailscaled, the firewall or USBGuard's rules (only `enrol`, run by the owner,
//!   adds a rule).
//! * A removed key locks only screens (D5.1): console, Cockpit, SSH and a remote desktop that is already
//!   locked are spared until the shutdown.
//! * The keys' USB rules (serial and hash) live in usb_rules_file, root's and the owner's login's only.
use crate::{
    shared::{
        mios_credentials::base_view,
        mios_fleet_peers::{eligible_peer, load_policy},
    },
    support::{self, at as setting, Json, Outcome},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use mios_resolver::{layers::resolve_tier_dirs, ports::derive_ports};
use regex::Regex;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, IntoRawFd},
        unix::{
            fs::{chown, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicI32, Ordering},
        LazyLock,
    },
    time::{Duration, Instant, SystemTime},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-keys", main)];

/// ssh-keygen -Y signature namespace of presence records.
const NAMESPACE: &str = "mios-key-presence";
/// Relying party of the silent presence credential (not a sign-in credential).
const RP_ID: &str = "mios-key-presence";
const KINDS: [&str; 2] = ["fido2", "stick"];
const FIDO2: usize = 0;
/// Never a key, and its rule must stay (D6.6).
const NANOKVM: &str = "3346:1009";
/// userVerificationOptionalWithCredentialIDList: a silent assertion needs the ID.
const CRED_PROTECT: &str = "2";
/// How often the watch looks, between USBGuard events.
const TICK_S: f64 = 5.0;
const SAVE_S: f64 = 60.0;
/// A session that has not locked by then is ended (D5.1).
const LOCK_CONFIRM_S: f64 = 20.0;
/// shutdown.exe /t: Windows shows its own notice; shutdown.exe /a cancels it.
const WINDOWS_NOTICE_S: &str = "60";
/// Cancels and postpones a record carries on.
const EVENTS_KEPT: usize = 32;
const APPLIED_KEPT: usize = 1024;
const SAID_KEPT: usize = 256;
const MAX_USB_RULES: u64 = 65536;
/// Lock screens MiOS starts; a session with one running counts as locked.
const LOCKERS: [&str; 1] = ["hyprlock"];
const MARK: &str = "--mios-keys--";
const SYSTEM_PATH: [&str; 4] = ["/usr/bin", "/usr/sbin", "/bin", "/sbin"];
/// Read by the other machines over mesh SSH, so world-readable; no serial, no hash.
const RECORD: &str = "/var/lib/mios/key-presence/record.json";
const STATE: &str = "/var/lib/mios/key-presence/state.json";
const RUN_DIR: &str = "/run/mios-keys";
/// Read by the desktop (KeyWarning.qml) and `mios-keys status`.
const STATUS: &str = "/run/mios-keys/status.json";
const SOCKET: &str = "/run/mios-keys/control.sock";
/// The SSH login message.
const MOTD: &str = "/run/motd.d/50-mios-keys";
const PEM_HEAD: &str = "-----BEGIN PUBLIC KEY-----";
const PEM_TAIL: &str = "-----END PUBLIC KEY-----";

thread_local! {
    /// (MIOS_KEYS_ROOT, MIOS_KEYS_BIN), for tests: every file under a throwaway folder, every program a fake
    /// there. A fake that cannot run fails; it never falls through to the real program.
    static UNDER: RefCell<(String, String)> = RefCell::new(if cfg!(test) {
        ("/nonexistent".into(), "/nonexistent".into())
    } else {
        let env = |name| std::env::var(name).unwrap_or_default();
        (env("MIOS_KEYS_ROOT"), env("MIOS_KEYS_BIN"))
    });
}

fn at(path: &str) -> PathBuf {
    UNDER.with_borrow(|under| format!("{}{path}", under.0).into())
}

/// Whether this process may ask as root: never with fake programs.
fn as_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    !faked() && unsafe { libc::geteuid() } == 0
}

fn faked() -> bool {
    UNDER.with_borrow(|under| !under.1.is_empty())
}

fn program(name: &str) -> String {
    if name.starts_with('/') {
        return name.into();
    }
    if faked() {
        return UNDER.with_borrow(|under| format!("{}/{name}", under.1));
    }
    SYSTEM_PATH
        .iter()
        .map(|folder| format!("{folder}/{name}"))
        .find(|path| fs::metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
        .unwrap_or_else(|| format!("{}/{name}", SYSTEM_PATH[0]))
}

/// (exit code, stdout), or None when it could not run or did not end in time.
fn run(argv: &[&str], input: &str, seconds: u64) -> Option<(i32, String)> {
    let path = program(argv.first()?);
    let mut argv = argv.to_vec();
    argv[0] = &path;
    let limit = Duration::from_secs(seconds);
    let done = support::run(&argv, Some(input.as_bytes()), Some(limit)).ok()?;
    let stdout = String::from_utf8_lossy(&done.stdout).into_owned();
    (!done.timed_out).then_some((done.code, stdout))
}

const DROP: &str = "setpriv --reuid=nobody --regid=mios-keys --clear-groups --";

/// A USBGuard IPC call, as root with the rights of the mios-keys group only
/// (IPCAccessControl.d/:mios-keys): list and listen.
fn usbguard(verb: &str) -> Vec<String> {
    let mut argv = vec![program("usbguard"), verb.into()];
    if as_root() {
        argv.splice(..0, DROP.split(' ').map(str::to_owned));
        argv[0] = program("setpriv");
    }
    argv
}

/// stdout, only of a command that succeeded.
fn ask(argv: &[&str], input: &str, seconds: u64) -> Option<String> {
    run(argv, input, seconds)
        .filter(|done| done.0 == 0)
        .map(|done| done.1)
}

fn make_folder(folder: &Path) -> io::Result<()> {
    let mut make = DirBuilder::new();
    make.recursive(true).mode(0o755).create(folder)
}

fn write_file(path: &Path, content: &str, mode: u32, group: Option<u32>) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("/"));
    make_folder(folder)?;
    let mut file = tempfile::Builder::new()
        .prefix(".mios-keys.")
        .tempfile_in(folder)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    if group.is_some() {
        chown(file.path(), None, group)?; // before the group may read it, and before it has its name
    }
    file.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    file.persist(path)?;
    File::open(folder)?.sync_all()
}

/// Seconds on CLOCK_BOOTTIME: peers read the same file of each other (D7.2).
fn boot_clock() -> Outcome<f64> {
    let text = fs::read_to_string(at("/proc/uptime"))?;
    Ok(text.split_whitespace().next().unwrap_or_default().parse()?)
}

fn wall_clock() -> f64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0.0, |since| since.as_secs_f64())
}

/// Also true when the command line cannot be read: actions stay off.
fn kernel_off() -> bool {
    fs::read(at("/proc/cmdline")).map_or(true, |line| {
        String::from_utf8_lossy(&line)
            .split_whitespace()
            .any(|word| word == "mios.keys=off")
    })
}

fn on_wsl() -> bool {
    at("/proc/sys/fs/binfmt_misc/WSLInterop").exists() || at("/run/WSL").exists()
}

fn clock_text(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    if hours > 0 {
        format!("{hours} h {minutes:02} min")
    } else {
        format!("{minutes} min {:02} s", seconds % 60)
    }
}

fn say(text: &str) {
    let _ = writeln!(io::stdout(), "{text}");
}

fn warn(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

/// Say why and return the exit status.
fn refuse(text: &str) -> i32 {
    warn(text);
    1
}

/// What a machine does whose power-off is `held`.
fn powers(held: bool) -> &'static str {
    if held {
        "would power"
    } else {
        "powers"
    }
}

fn wall(text: &str) {
    run(&["wall"], &format!("MiOS key watch: {text}\n"), 10);
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

// ---- JSON

fn dict<'a>(rows: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn list(rows: &[impl ToString]) -> Json {
    Json::List(rows.iter().map(|row| Json::Str(row.to_string())).collect())
}

fn seconds(value: Option<f64>) -> Json {
    value.map_or(Json::Null, Json::Float)
}

fn number(value: Option<&Json>) -> Option<f64> {
    match value? {
        Json::Int(value) => Some(*value as f64),
        Json::Float(value) => Some(*value).filter(|value| value.is_finite()),
        _ => None,
    }
}

fn truth(value: Option<&Json>) -> bool {
    value == Some(&Json::Bool(true))
}

fn string<'a>(value: &'a Json, key: &str) -> &'a str {
    value.get(key).and_then(Json::as_str).unwrap_or_default()
}

fn rows<'a>(value: &'a Json, key: &str) -> &'a [Json] {
    match value.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn read_json(path: &str) -> Option<Json> {
    Json::parse(&fs::read_to_string(at(path)).ok()?).ok()
}

fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

// ---- settings

/// Vendor and host tiers only (root acts on them), strictly: a layer that exists but does not parse is an
/// error naming the file, never its content.
fn load_config() -> Result<Value, String> {
    let broken = |why| cut(&format!("the settings do not parse: {why}"), 300);
    let mut merged = base_view().map_err(broken)?;
    derive_ports(&mut merged);
    Ok(merged)
}

/// [security.keys], and what it needs from other tables.
#[derive(Default, serde::Deserialize)]
struct Settings {
    mode: String,
    presence: Vec<String>,
    machines: Vec<String>,
    witness: bool,
    removal_grace_min: u32,
    mesh_absence_h: u32,
    warn_before_min: Vec<u32>,
    boot_grace_min: u32,
    postpone_h: u32,
    exchange_interval_s: u32,
    max_record_age_s: u32,
    screen_types: Vec<String>,
    screen_services: Vec<String>,
    usb_rules_file: String,
    #[serde(default)]
    fido2: Credential,
    #[serde(default)]
    stick: Credential,
    /// The enrolled USB rule of each of KINDS, "" for none.
    #[serde(skip)]
    rules: [String; 2],
    #[serde(skip)]
    username: String,
    #[serde(skip)]
    owner: Option<u32>,
    /// The settings fragments of this host, where `enrol` writes.
    #[serde(skip)]
    host_d: PathBuf,
    #[serde(skip)]
    known_hosts: String,
    #[serde(skip)]
    mesh_identity: String,
    #[serde(skip)]
    ssh_port: i64,
    #[serde(skip)]
    host_key: String,
    /// The Windows host's tailscale, which a WSL guest asks: it runs no tailscaled itself.
    #[serde(skip)]
    wsl_tailscale: String,
    /// Recipe name -> its Windows command line.
    #[serde(skip)]
    windows: BTreeMap<&'static str, String>,
}

/// The presence credential, not a secret. An older `enrol` left the USB rule here too.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Credential {
    usb_rule: String,
    credential_id: String,
    public_key: String,
}

/// `[a-z0-9]` first, then those or one of `also`.
fn is_name(name: &str, also: &[u8]) -> bool {
    let plain = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = name.as_bytes();
    bytes.first().is_some_and(plain) && bytes.iter().all(|b| plain(b) || also.contains(b))
}

fn is_machine(name: &str) -> bool {
    is_name(name, b"-") && name.len() <= 63
}

/// kind -> the enrolled USB rule. Absent: nothing enrolled. A file someone other than its owner (root) may
/// change, or one that does not parse, is broken settings.
fn read_usb_rules(path: &Path) -> Result<[String; 2], String> {
    let broken = |why: &str| format!("{}: {why}", path.display());
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(broken(&format!("unreadable ({e})"))),
    };
    let info = file.metadata().map_err(|_| broken("unreadable"))?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if !info.is_file() || info.nlink() != 1 || info.uid() != me || info.mode() & 0o022 != 0 {
        return Err(broken("not a file only its owner may change"));
    }
    let mut raw = String::new();
    let read = file.take(MAX_USB_RULES).read_to_string(&mut raw);
    read.map_err(|_| broken("does not parse as TOML"))?;
    parse_usb_rules(&raw).map_err(|why| broken(&why))
}

fn parse_usb_rules(raw: &str) -> Result<[String; 2], String> {
    let data: toml::Table = raw.parse().map_err(|_| "does not parse as TOML")?;
    let mut rules = [String::new(), String::new()];
    for (kind, rule) in KINDS.iter().zip(&mut rules) {
        let Some(table) = data.get(*kind) else {
            continue;
        };
        let found = table
            .as_table()
            .map(|table| table.get("usb_rule").map(Value::as_str));
        match found {
            Some(None) => {}
            Some(Some(Some(found))) => *rule = found.into(),
            _ => return Err(format!("[{kind}].usb_rule must be a string")),
        }
    }
    Ok(rules)
}

/// Anything odd is an error, and then nothing is locked or powered off (D6.7).
/// `usb_rules`: these instead of usb_rules_file's. `legacy`: `enrol` takes a usb_rule an older enrol left in
/// the host tier, to move it to usb_rules_file.
fn settings(
    config: &Value,
    usb_rules: Option<[String; 2]>,
    legacy: bool,
) -> Result<Settings, String> {
    let keys = setting(config, "security.keys").ok_or("[security.keys] is missing")?;
    let read = keys.clone().try_into::<Settings>();
    // The whole text, not only the message: it also names the setting.
    let odd = |e: toml::de::Error| e.to_string().trim().replace('\n', " ");
    let mut s = read.map_err(|e| format!("[security.keys]: {}", odd(e)))?;
    let known = |kind: &String| KINDS.contains(&kind.as_str());
    let word = |name: &String| is_name(name, b"._-");
    let numbers = [
        ("removal_grace_min", s.removal_grace_min),
        ("mesh_absence_h", s.mesh_absence_h),
        ("boot_grace_min", s.boot_grace_min),
        ("postpone_h", s.postpone_h),
        ("exchange_interval_s", s.exchange_interval_s),
        ("max_record_age_s", s.max_record_age_s),
    ];
    if let Some((name, _)) = numbers.iter().find(|(_, number)| *number == 0) {
        return Err(format!("[security.keys]: {name} must be at least 1"));
    }
    let mut listed = HashSet::new();
    s.presence.retain(|kind| listed.insert(kind.clone()));
    s.warn_before_min.sort_by(|a, b| b.cmp(a));
    s.warn_before_min.dedup();
    let exchange = f64::from(s.exchange_interval_s);
    for (sound, why) in [
        (["off", "dry-run", "on"].contains(&s.mode.as_str()), "mode must be \"off\", \"dry-run\" or \"on\""),
        (!s.presence.is_empty() && s.presence.iter().all(known), "presence must list \"fido2\" and/or \"stick\""),
        (s.machines.iter().all(|name| is_machine(name)), "machines must be a list of machine names"),
        (!s.warn_before_min.contains(&0), "warn_before_min must be a list of minutes"),
        (s.warn_from() < s.limit(), "a warning in warn_before_min comes before the count even starts"),
        (
            s.grace() >= 3.0 * exchange,
            "removal_grace_min must leave a cancel from another machine time to arrive (3 exchanges)",
        ),
        (
            f64::from(s.max_record_age_s) >= 2.0 * exchange,
            "max_record_age_s must be at least two exchange intervals",
        ),
        (s.screen_types.iter().all(word), "screen_types must be a list of names"),
        (s.screen_services.iter().all(word), "screen_services must be a list of names"),
        (s.usb_rules_file.starts_with('/'), "usb_rules_file must be an absolute path"),
    ] {
        if !sound {
            return Err(format!("[security.keys]: {why}"));
        }
    }
    let old = [&mut s.fido2, &mut s.stick].map(|table| std::mem::take(&mut table.usb_rule));
    if let Some(kind) = old.iter().position(|rule| !rule.is_empty() && !legacy) {
        // Every login reads the settings: the serial and the hash belong in usb_rules_file.
        let (kind, path) = (KINDS[kind], &s.usb_rules_file);
        return Err(format!(
            "[security.keys.{kind}].usb_rule belongs in {path}: run sudo mios-keys enrol {kind} again"
        ));
    }
    s.rules = match usb_rules {
        Some(rules) => rules,
        None => read_usb_rules(&at(&s.usb_rules_file))?,
    };
    for (rule, old) in s.rules.iter_mut().zip(old) {
        if rule.is_empty() {
            *rule = old;
        }
    }
    let text = |path: &str| {
        let value = setting(config, path).and_then(Value::as_str);
        value.unwrap_or_default().to_owned()
    };
    s.username = text("identity.username");
    s.owner = account(&s.username).map(|(uid, _)| uid);
    s.host_d = resolve_tier_dirs(None).3;
    s.known_hosts = text("terminal.sessions.known_hosts_file");
    s.mesh_identity = text("terminal.sessions.mesh_identity_file");
    let port = setting(config, "ports.ssh");
    let port = port.and_then(|p| p.as_integer().or_else(|| p.as_str()?.parse().ok()));
    s.ssh_port = port.unwrap_or(22);
    let host_key = text("ssh.host_ca.host_key_file");
    s.host_key = host_key.strip_suffix(".pub").unwrap_or(&host_key).into();
    let cli = text("tailscale.status.windows_cli");
    if text("tailscale.status.wsl_source") == "windows-host" && cli.starts_with('/') {
        s.wsl_tailscale = cli;
    }
    let recipes = ["lock-screen", "shutdown", "run-powershell"];
    s.windows = recipes
        .map(|name| (name, text(&format!("recipes.{name}.windows"))))
        .into();
    s.check_keys()?;
    Ok(s)
}

impl Settings {
    fn check_keys(&self) -> Result<(), String> {
        for (kind, rule) in KINDS.iter().zip(&self.rules) {
            if !rule.is_empty() && !(rule.contains(&label(kind)) && parse_rule(rule).is_some()) {
                return Err(format!(
                    "[security.keys.{kind}].usb_rule is not an exact rule labelled {}",
                    label(kind)
                ));
            }
        }
        let credential = [&self.fido2.credential_id, &self.fido2.public_key];
        if !self.rules[FIDO2].is_empty() && credential.iter().any(|part| part.is_empty()) {
            return Err(
                "[security.keys.fido2] has a USB rule but no presence credential: enrol it again"
                    .into(),
            );
        }
        if credential.iter().any(|part| STANDARD.decode(part).is_err()) {
            return Err("[security.keys.fido2] credential is not base64".into());
        }
        Ok(())
    }

    fn grace(&self) -> f64 {
        f64::from(self.removal_grace_min) * 60.0
    }

    fn limit(&self) -> f64 {
        f64::from(self.mesh_absence_h) * 3600.0
    }

    /// The most the count may be right after a postpone.
    fn postponed(&self) -> f64 {
        (self.limit() - f64::from(self.postpone_h) * 3600.0).max(0.0)
    }

    /// Seconds before the limit at which the first warning comes, 0 without warnings.
    fn warn_from(&self) -> f64 {
        self.warn_before_min
            .first()
            .map_or(0.0, |minutes| f64::from(*minutes) * 60.0)
    }
}

/// getent rather than getpwnam: a static binary has no NSS modules.
fn getent(args: &[&str]) -> Option<Vec<Vec<String>>> {
    let found = ask(&[&["getent"], args].concat(), "", 30)?;
    let row = |line: &str| line.split(':').map(str::to_owned).collect();
    Some(found.lines().map(row).collect())
}

/// (uid, gid) of the login `name`.
fn account(name: &str) -> Option<(u32, u32)> {
    let found = getent(&["passwd", "--", name]).filter(|_| !name.is_empty())?;
    let row = found
        .first()
        .filter(|row| row.len() > 3 && row[0] == name)?;
    Some((row[2].parse().ok()?, row[3].parse().ok()?))
}

/// The gid of `name`'s own group when no other account is in it, else None.
fn private_group(name: &str) -> Option<u32> {
    let (uid, gid) = account(name).filter(|(uid, _)| *uid != 0)?;
    let group = getent(&["group", "--", &gid.to_string()])?;
    let mut members = group.first()?.get(3)?.split(',');
    let own = |row: &Vec<String>| row.first().is_some_and(|other| other == name);
    let shared = |row: &Vec<String>| row.get(3) == Some(&gid.to_string()) && !own(row);
    let alone = members.all(|other| other.is_empty() || other == name)
        && !getent(&["passwd"])?.iter().any(shared);
    (alone && uid != 0).then_some(gid)
}

// ---- USBGuard rules as `usbguard list-devices` and `list-rules` print them

/// target, id and the quoted attributes of a rule for one kind of device.
type Rule = BTreeMap<String, String>;

fn label(kind: &str) -> String {
    format!("mios-key:{kind}")
}

/// None for conditions, sets and garbage.
fn parse_rule(rule: &str) -> Option<Rule> {
    // Constant patterns; the tests compile them.
    static HEAD: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"^\s*(allow|block|reject)\s+id\s+([0-9a-f]{4}:[0-9a-f]{4})").ok()
    });
    static ATTRIBUTE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^\s+(?:(serial|name|hash|parent-hash|via-port|with-connect-type|label)\s+",
            r#"("(?:[^"\\]|\\.)*")|(with-interface)\s+((?:[a-z-]+\s+)?\{[^}]*\}|\S+))"#
        ))
        .ok()
    });
    let head = HEAD.as_ref()?.captures(rule)?;
    let mut out = Rule::from([
        ("target".into(), head[1].into()),
        ("id".into(), head[2].into()),
    ]);
    let mut rest = rule[head[0].len()..].trim_end();
    while !rest.is_empty() {
        let found = ATTRIBUTE.as_ref()?.captures(rest)?;
        let (name, value) = (
            found.get(1).or(found.get(3))?,
            found.get(2).or(found.get(4))?,
        );
        out.insert(name.as_str().into(), value.as_str().into());
        rest = &rest[found[0].len()..];
    }
    Some(out)
}

/// The serial with its quotes; a key without one has serial "".
fn serial(device: &Rule) -> &str {
    device.get("serial").map_or("\"\"", String::as_str)
}

fn same_device(device: &Rule, rule: &Rule) -> bool {
    device["id"] == rule["id"]
        && rule.contains_key("hash")
        && device.get("hash") == rule.get("hash")
        && serial(device) == serial(rule)
}

/// Device number -> device.
fn list_devices(text: &str) -> BTreeMap<String, Rule> {
    let device = |line: &str| {
        let (number, rule) = line.trim_start().split_once(':')?;
        let numbered = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
        numbered.then(|| Some((number.to_owned(), parse_rule(rule)?)))?
    };
    text.lines().filter_map(device).collect()
}

/// The enrolled rule: id, serial (when the device has one), descriptor hash, and the label (D4.1).
fn exact_rule(device: &Rule, kind: &str) -> String {
    let serial = match serial(device) {
        "\"\"" => String::new(),
        serial => format!(" serial {serial}"),
    };
    let (id, hash, label) = (&device["id"], &device["hash"], label(kind));
    format!("allow id {id}{serial} hash {hash} label \"{label}\"")
}

// ---- FIDO2: the silent assertion with the presence credential (D4.2)

/// The hidraw paths of the FIDO2 keys with this `vendor:product`.
fn fido2_paths(id: &str) -> Option<Vec<String>> {
    let (vendor, product) = id.split_once(':')?;
    let wanted = format!("vendor=0x{vendor}, product=0x{product}");
    let listed = ask(&["fido2-token", "-L"], "", 15)?;
    let paths = listed.lines().filter_map(|line| {
        let (path, rest) = line.trim().split_once(char::is_whitespace)?;
        let found = rest.trim_start().to_lowercase().starts_with(&wanted);
        found.then(|| path.trim_end_matches(':').to_owned())
    });
    Some(paths.collect())
}

/// Some when the key holds the presence credential: an assertion without a touch, verified with its public
/// key. A key of the same model cannot answer it, so a copied USB identity does not count.
fn silent_assertion(device: &str, credential_id: &str, public_key: &str) -> Option<()> {
    let challenge = STANDARD.encode(random::<32>().ok()?);
    let query = format!("{challenge}\n{RP_ID}\n{credential_id}\n");
    let answer = ask(
        &["fido2-assert", "-G", "-t", "up=false", device],
        &query,
        15,
    )?;
    let answer: Vec<&str> = answer.lines().collect();
    let [_, _, data, signature, ..] = answer[..] else {
        return None;
    };
    let mut pem = tempfile::Builder::new();
    let pem = pem.suffix(".pem");
    let run_dir = at(RUN_DIR);
    let folder = if run_dir.is_dir() {
        run_dir
    } else {
        std::env::temp_dir()
    };
    let mut file = pem.tempfile_in(folder).ok()?;
    writeln!(file, "{PEM_HEAD}").ok()?;
    for line in public_key.as_bytes().chunks(64) {
        writeln!(file, "{}", String::from_utf8_lossy(line)).ok()?;
    }
    writeln!(file, "{PEM_TAIL}").ok()?;
    // Our own challenge, not the one the key echoes: a replayed answer does not verify.
    let answer = format!("{challenge}\n{RP_ID}\n{data}\n{signature}\n");
    let verify = ["fido2-assert", "-V", file.path().to_str()?, "es256"];
    ask(&verify, &answer, 15).map(drop)
}

// ---- signed records (D7.2): signed with the SSH host key, read over mesh SSH

/// Why a peer's record is not used: None when the peer or a tool did not answer, else what is wrong with it.
type Refused = Option<String>;

fn refused<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err(Some(why.into()))
}

fn verify(
    s: &Settings,
    name: &str,
    address: &str,
    payload: &str,
    signature: &str,
) -> Result<(), Refused> {
    let sound = |argv: &[&str], input: &str| match run(argv, input, 40).ok_or(None)? {
        (0, stdout) => Ok(stdout),
        _ => refused("not signed with the SSH host key this machine knows it by"),
    };
    // known_hosts keeps port 22 as the bare address and every other port as [address]:port.
    let host = match s.ssh_port {
        22 => address.to_owned(),
        port => format!("[{address}]:{port}"),
    };
    let hosts = sound(&["ssh-keygen", "-F", &host, "-f", &s.known_hosts], "")?;
    let known = hosts
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with(['#', '@']));
    let signers: String = known
        .map(|line| {
            let key: Vec<&str> = line.split_whitespace().skip(1).take(2).collect();
            format!("{name} {}\n", key.join(" "))
        })
        .collect();
    let folder = tempfile::tempdir().map_err(|_| None)?;
    let put = |file: &str, content: &str| {
        let path = folder.path().join(file);
        fs::write(&path, content).map_err(|_| None)?;
        Ok::<_, Refused>(path.to_string_lossy().into_owned())
    };
    let (signers, signature) = (put("signers", &signers)?, put("signature", signature)?);
    let check = ["ssh-keygen", "-Y", "verify", "-f", &signers, "-I", name];
    sound(
        &[&check[..], &["-n", NAMESPACE, "-s", &signature]].concat(),
        payload,
    )?;
    Ok(())
}

/// What `remote` prints on the peer, in one mesh SSH call as the owner's login.
fn read_peer(s: &Settings, address: &str, remote: &str) -> Option<String> {
    let (ssh, port) = (program("ssh"), s.ssh_port.to_string());
    let hosts = format!("GlobalKnownHostsFile={}", s.known_hosts);
    let mut argv = vec!["runuser", "-u", &s.username, "--", &ssh];
    let fixed =
        "BatchMode=yes ConnectTimeout=8 StrictHostKeyChecking=yes UserKnownHostsFile=/dev/null";
    for option in fixed.split(' ').chain([hosts.as_str()]) {
        argv.extend(["-o", option]);
    }
    argv.extend(["-p", &port, "-i", &s.mesh_identity, address, remote]);
    ask(&argv, "", 30)
}

/// (record, its age on the peer's own boot clock). It must be signed by that machine's host key, from its
/// current boot, and younger than max_record_age_s by its own clock (D7.3).
fn peer_record(s: &Settings, name: &str, address: &str) -> Result<(Json, f64), Refused> {
    let raw = read_peer(
        s,
        address,
        &format!("cat {RECORD}; echo; echo {MARK}; cat /proc/uptime; cat /proc/sys/kernel/random/boot_id"),
    )
    .ok_or(None)?;
    let (envelope, tail) = raw.split_once(&format!("\n{MARK}\n")).unwrap_or((&raw, ""));
    let tail: Vec<&str> = tail.split_whitespace().collect();
    let [uptime, _, peer_boot, ..] = tail[..] else {
        return refused("the answer has no uptime and boot ID");
    };
    let envelope = Json::parse(envelope).map_err(|e| Some(e.to_string()))?;
    let parts = ["payload", "signature"].map(|key| envelope.get(key).and_then(Json::as_str));
    let [Some(payload), Some(signature)] = parts else {
        return refused("not a signed record");
    };
    verify(s, name, address, payload, signature)?;
    let record = Json::parse(payload).map_err(|e| Some(e.to_string()))?;
    if string(&record, "machine") != name {
        return refused(format!("signed for {:?}", string(&record, "machine")));
    }
    if string(&record, "boot_id") != peer_boot {
        return refused("written before the machine last started");
    }
    let uptime = uptime
        .parse()
        .ok()
        .filter(|uptime: &f64| uptime.is_finite());
    let times = [
        number(record.get("count")),
        number(record.get("uptime")),
        uptime,
    ];
    let [Some(_), Some(written), Some(uptime)] = times.map(|time| time.filter(|time| *time >= 0.0))
    else {
        return refused("count or time is not a number");
    };
    let age = uptime - written;
    if !(0.0..=f64::from(s.max_record_age_s)).contains(&age) {
        return refused(format!("{} s old by its own clock", age as i64));
    }
    match record.get("events") {
        None => {}
        Some(Json::List(events)) if events.len() <= EVENTS_KEPT => {}
        _ => return refused("too many events"),
    }
    Ok((record, age))
}

#[derive(Default)]
struct Mesh {
    /// The named and owned machines that are online: name -> address.
    addresses: BTreeMap<String, String>,
    me: String,
    refused: Vec<String>,
}

fn mesh(s: &Settings) -> Outcome<Mesh> {
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let first = |name: &str| name.trim().split('.').next().unwrap_or_default().to_owned();
    let mut mesh = Mesh {
        me: first(&hostname),
        ..Mesh::default()
    };
    if s.machines.is_empty() {
        return Ok(mesh);
    }
    let cli = if on_wsl() && !s.wsl_tailscale.is_empty() {
        &s.wsl_tailscale
    } else {
        "tailscale"
    };
    let status = ask(&[cli, "status", "--json"], "", 15);
    let Some(status) = status.and_then(|status| Json::parse(&status).ok()) else {
        return Ok(mesh); // alone: it counts its own (D7.4)
    };
    // The policy is root's file, read from fixed paths a test cannot move.
    let tags = if cfg!(test) {
        BTreeSet::from(["tag:mios-blade".into()])
    } else {
        load_policy()?
    };
    let nobody = Json::Dict(Vec::new());
    let own = status.get("Self").unwrap_or(&nobody);
    let (me, tailnet) = string(own, "DNSName").split_once('.').unwrap_or_default();
    if !me.is_empty() {
        mesh.me = me.into();
    }
    let Some(Json::Dict(peers)) = status.get("Peer") else {
        return Ok(mesh);
    };
    for (_, peer) in peers {
        let (name, net) = string(peer, "DNSName").split_once('.').unwrap_or_default();
        if !s.machines.iter().any(|machine| machine == name) || !truth(peer.get("Online")) {
            continue;
        }
        if net != tailnet || !eligible_peer(own, peer, &tags) {
            mesh.refused
                .push(format!("{name}: not in this tailnet or not the owner's"));
            continue;
        }
        let addresses = rows(peer, "TailscaleIPs").iter().filter_map(Json::as_str);
        if let Some(address) = addresses.into_iter().find(|address| address.contains('.')) {
            mesh.addresses.insert(name.into(), address.into());
        }
    }
    Ok(mesh)
}

// ---- the watch

struct Peer {
    heard_wall: f64,
    answering: bool,
    /// What the status shows of its record.
    news: Vec<(&'static str, Json)>,
}

/// A logind session: its ID and the properties asked for.
type Session = (String, BTreeMap<String, String>);

/// The lock screens that run. A lock screen belongs to a session by its logind login scope or its
/// XDG_SESSION_ID, and only to a session of its own login: any process may name itself hyprlock and set any
/// environment, so another account's never makes the owner's screen look locked. Only one that belongs to no
/// session counts for its login's desktop on a seat (by uid), so a locked remote desktop never makes the
/// desktop on the seat look locked.
#[derive(Default)]
struct Lockers {
    uids: HashSet<u32>,
    owned: HashSet<(u32, String)>,
}

fn lockers() -> io::Result<Lockers> {
    // Only logind's own scope: a login may make "app.slice/session-2.scope" in its user manager.
    static SCOPE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?m)^0::/user\.slice/user-(\d+)\.slice/session-([A-Za-z0-9]+)\.scope(?:/|$)")
            .ok()
    });
    let mut found = Lockers::default();
    for entry in fs::read_dir(at("/proc"))?.flatten() {
        let read = |name: &str| fs::read(entry.path().join(name)).unwrap_or_default();
        if !LOCKERS.contains(&String::from_utf8_lossy(&read("comm")).trim()) {
            continue;
        }
        let Ok(uid) = fs::metadata(entry.path()).map(|info| info.uid()) else {
            continue;
        };
        let cgroup = read("cgroup");
        let cgroup = String::from_utf8_lossy(&cgroup);
        let scopes = SCOPE.iter().flat_map(|scope| scope.captures_iter(&cgroup));
        let mut own: Vec<String> = scopes
            .filter(|scope| scope[1].parse() == Ok(uid))
            .map(|scope| scope[2].to_owned())
            .collect();
        let environ = read("environ");
        let sessions = environ
            .split(|b| *b == 0)
            .filter_map(|item| item.strip_prefix(b"XDG_SESSION_ID="));
        own.extend(sessions.map(|sid| String::from_utf8_lossy(sid).into_owned()));
        if own.is_empty() {
            found.uids.insert(uid);
        }
        found.owned.extend(own.into_iter().map(|sid| (uid, sid)));
    }
    Ok(found)
}

/// Every logind session, or None when logind cannot be asked. `strict`: None also when one session cannot be
/// described; else that one is left out (it may have ended in between).
fn sessions(strict: bool) -> Option<Vec<Session>> {
    let listed = ask(&["loginctl", "list-sessions", "--no-legend"], "", 15)?;
    let mut out = Vec::new();
    for sid in listed
        .lines()
        .filter_map(|line| line.split_whitespace().next())
    {
        let mut show = vec!["loginctl", "show-session", sid];
        for property in "Class Service LockedHint Seat User Type".split(' ') {
            show.extend(["-p", property]);
        }
        match ask(&show, "", 15) {
            Some(text) => {
                let rows = text.lines().filter_map(|line| line.split_once('='));
                out.push((
                    sid.into(),
                    rows.map(|(k, v)| (k.into(), v.into())).collect(),
                ));
            }
            // It might be a screen: then every session is asked to lock (D5.1).
            None if strict => return None,
            None => {}
        }
    }
    Some(out)
}

fn locked((sid, p): &Session, lockers: &Lockers) -> bool {
    let property = |name| p.get(name).map_or("", String::as_str);
    if property("LockedHint") == "yes" {
        return true;
    }
    let Ok(uid) = property("User").parse() else {
        return false;
    };
    // hyprlock covers the seat.
    lockers.owned.contains(&(uid, sid.clone()))
        || (!property("Seat").is_empty() && lockers.uids.contains(&uid))
}

/// One machine's key watch. tick() is the whole decision; the loop around it only waits and listens.
#[derive(Default)]
struct Watch {
    s: Settings,
    me: String,
    boot: String,
    last: f64,
    /// Unknown until USBGuard has been read once.
    keyed: Option<bool>,
    keys: [bool; 2],
    blind: Option<&'static str>,
    blind_since: Option<f64>,
    count: f64,
    seen_on: String,
    seen_at_wall: f64,
    removal: Option<f64>,
    lock_check: Option<f64>,
    /// Minutes before the limit -> when that warning was given.
    warned: BTreeMap<u32, f64>,
    events: Vec<Json>,
    applied: Vec<String>,
    peers: BTreeMap<String, Peer>,
    refused: Vec<String>,
    notes: Vec<String>,
    said: HashSet<String>,
    fido2_ok: bool,
    fido2_seen: bool,
    fido2_retry: f64,
    /// Boot clock of the last accepted peer record.
    heard_at: Option<f64>,
    next_exchange: f64,
    next_save: f64,
    powering_off: bool,
    /// It powers off by the 48-hour rule.
    mesh_off: bool,
    /// The keys Windows sees, once it was asked.
    windows_seen: Option<Vec<&'static str>>,
    windows_scheduled: Option<bool>,
}

impl Watch {
    fn new(s: Settings, me: String, now: f64) -> Outcome<Self> {
        let boot = fs::read_to_string(at("/proc/sys/kernel/random/boot_id"))?;
        let mut watch = Watch {
            s,
            me,
            boot: boot.trim().into(),
            last: now,
            next_exchange: now,
            next_save: now + SAVE_S,
            ..Watch::default()
        };
        watch.restore();
        Ok(watch)
    }

    // -- state that survives a restart (D6.3) --
    fn restore(&mut self) {
        // Nothing saved, or unreadable: start at 0, which only makes a shutdown later.
        let Some(saved) = read_json(STATE) else {
            return;
        };
        let Some(count) = number(saved.get("count")).filter(|count| *count >= 0.0) else {
            return;
        };
        self.count = count;
        if string(&saved, "boot_id") == self.boot {
            // The service restarted: the boot clock went on meanwhile.
            self.count += (self.last - number(saved.get("uptime")).unwrap_or(self.last)).max(0.0);
            self.keyed = match saved.get("keyed") {
                Some(Json::Bool(keyed)) => Some(*keyed),
                _ => None,
            };
            if let Some(removal) = number(saved.get("removal")) {
                // The watch was down and every screen said so. It does not come back and power off in the
                // same second: the owner gets at least the time a cancel needs to arrive, with a warning.
                let removal = removal.max(self.last + 3.0 * f64::from(self.s.exchange_interval_s));
                self.removal = Some(removal);
                let left = clock_text(removal - self.last);
                self.note(&format!(
                    "the removal countdown goes on after a restart: {left} left"
                ));
                let powers = powers(!self.acting());
                wall(&format!(
                    "the key watch is running again and the trusted key is still not back. This machine {powers} off \
                     in {left} unless a key comes back or you cancel (mios-keys cancel)."
                ));
            }
        } else if truth(saved.get("mesh_off")) {
            // Started after the 48-hour shutdown: a full postpone_h from now, as a postpone gives, so the owner
            // who starts it without a key has the time to bring one or postpone again.
            self.count = self.count.min(self.s.postponed());
            let hours = self.s.postpone_h;
            self.note(&format!(
                "started after the 48-hour shutdown: no shutdown for {hours} h"
            ));
        }
        self.seen_on = cut(string(&saved, "seen_on"), 64);
        self.seen_at_wall = number(saved.get("seen_at_wall")).unwrap_or(0.0);
        let applied = rows(&saved, "applied").iter().filter_map(Json::as_str);
        self.applied = applied.map(str::to_owned).collect();
        let events = rows(&saved, "events").iter();
        self.events = events
            .filter(|event| event.get("id").is_some())
            .cloned()
            .collect();
    }

    fn save(&self, now: f64) -> io::Result<()> {
        let state = dict([
            ("boot_id", text(&self.boot)),
            ("uptime", Json::Float(now)),
            ("count", Json::Float(self.count)),
            ("keyed", self.keyed.map_or(Json::Null, Json::Bool)),
            ("removal", seconds(self.removal)),
            ("seen_on", text(&self.seen_on)),
            ("seen_at_wall", Json::Float(self.seen_at_wall)),
            ("applied", list(&self.applied)),
            ("events", Json::List(self.events.clone())),
            ("mesh_off", Json::Bool(self.powering_off && self.mesh_off)),
        ]);
        write_file(&at(STATE), &state.dumps(false, true), 0o600, None)
    }

    // -- what the owner sees --
    fn note(&mut self, text: &str) {
        self.notes.push(format!(
            "{} {text}",
            chrono::Local::now().format("%H:%M:%S")
        ));
        let extra = self.notes.len().saturating_sub(20);
        self.notes.drain(..extra);
        say(&format!("[mios-keys] {text}"));
    }

    fn note_once(&mut self, key: &str, text: &str) {
        if self.said.len() >= SAID_KEPT {
            self.said.clear(); // a peer chooses part of some keys
        }
        if self.said.insert(key.into()) {
            self.note(text);
        }
    }

    fn acting(&self) -> bool {
        self.s.mode == "on" && !kernel_off()
    }

    /// Why a power-off would not happen now.
    fn holds(&self, now: f64) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.s.mode == "dry-run" {
            reasons.push("dry run".into());
        }
        if kernel_off() {
            reasons.push("mios.keys=off on the kernel command line".into());
        }
        let boot_grace = f64::from(self.s.boot_grace_min) * 60.0;
        if now < boot_grace {
            reasons.push(format!("boot grace for {}", clock_text(boot_grace - now)));
        }
        reasons.extend(self.blind.map(str::to_owned));
        let deaf = self
            .heard_at
            .is_none_or(|heard| now - heard > f64::from(self.s.max_record_age_s));
        if (on_wsl() || !self.s.witness) && deaf {
            // Counting alone it would always reach the limit, also with the key in the next machine:
            // unreadable input, nothing happens (D6.7).
            reasons.push("this machine cannot see a key itself and hears no other machine".into());
        }
        reasons
    }

    // -- presence (D4.2, D4.3) --
    fn presence(&mut self, now: f64) {
        self.blind = self.look(now).err();
    }

    fn look(&mut self, now: f64) -> Result<(), &'static str> {
        if on_wsl() {
            self.keys = [false; 2]; // no USB in the guest; Windows is only asked for the warnings
            return Ok(());
        }
        let query = usbguard("list-devices");
        let query: Vec<&str> = query.iter().map(String::as_str).collect();
        let devices = list_devices(&ask(&query, "", 20).ok_or("USBGuard cannot be read")?);
        let rules = [0, 1].map(|kind| parse_rule(&self.s.rules[kind]));
        let [fido2, stick] = [0, 1].map(|kind: usize| {
            let allowed = |rule| {
                devices
                    .values()
                    .any(|d| same_device(d, rule) && d["target"] == "allow")
            };
            rules[kind].as_ref().filter(|rule| allowed(rule))
        });
        if let Some(rule) = fido2 {
            // Asked when it arrives, then it counts while USBGuard sees it: no flapping while pam_u2f uses it. A
            // key that did not answer (busy, a timeout) is asked again every exchange, so one miss does not leave
            // a plugged-in key uncounted until the 48 hours run out.
            if !self.fido2_seen || (!self.fido2_ok && now >= self.fido2_retry) {
                let paths = fido2_paths(&rule["id"]).ok_or("the FIDO2 tools cannot be run")?;
                let (id, key) = (&self.s.fido2.credential_id, &self.s.fido2.public_key);
                let answers = |path: &String| silent_assertion(path, id, key).is_some();
                self.fido2_ok = paths.iter().any(answers);
                if !self.fido2_ok {
                    self.fido2_retry = now + f64::from(self.s.exchange_interval_s);
                    self.note_once(
                        "fido2-clone",
                        "a key that looks like the FIDO2 key does not answer with its presence credential: not \
                         counted (asked again every exchange)",
                    );
                }
            }
        }
        self.fido2_seen = fido2.is_some();
        self.fido2_ok &= self.fido2_seen;
        self.keys = [self.fido2_ok, stick.is_some()];
        Ok(())
    }

    // -- removal (D5) --
    fn removed(&mut self, now: f64) -> io::Result<()> {
        self.removal = Some(now + self.s.grace());
        let acting = self.acting();
        if acting {
            self.lock_screens()?;
            self.lock_check = Some(now + LOCK_CONFIRM_S);
        } else {
            let holds = self.holds(now).join(", ");
            self.note(&format!(
                "key removed: would lock every screen now ({holds})"
            ));
        }
        let powers = powers(!acting);
        let grace = clock_text(self.s.grace());
        wall(&format!(
            "the trusted key was removed. This machine {powers} off in {grace} unless a key comes back or you cancel \
             (mios-keys cancel)."
        ));
        Ok(())
    }

    // -- screens (D5.1): only a screen a person can sit at is locked, or ended when it cannot lock --
    /// The desktops on a seat and the remote desktops of their own that are not locked, or None when logind cannot
    /// list the sessions.
    fn open_screens(&self, strict: bool) -> io::Result<Option<Vec<Session>>> {
        let Some(mut listed) = sessions(strict) else {
            return Ok(None);
        };
        let lockers = lockers()?;
        listed.retain(|session| {
            let property = |name| session.1.get(name).cloned().unwrap_or_default();
            property("Class") == "user"
                && (self.s.screen_types.contains(&property("Type"))
                    || self.s.screen_services.contains(&property("Service")))
                && !locked(session, &lockers)
        });
        Ok(Some(listed))
    }

    fn lock_screens(&mut self) -> io::Result<()> {
        let Some(open) = self.open_screens(true)? else {
            // LockSessions() asks all, and only screens can lock.
            let taken = ask(&["loginctl", "lock-sessions"], "", 15).is_some();
            self.note(if taken {
                "key removed: the sessions cannot be listed, every session was asked to lock"
            } else {
                "key removed: logind did not take the lock request"
            });
            return Ok(());
        };
        let mut asked = 0;
        for (sid, _) in open {
            if ask(&["loginctl", "lock-session", &sid], "", 15).is_some() {
                asked += 1;
            } else {
                self.note(&format!(
                    "logind did not take the lock request for session {sid}"
                ));
            }
        }
        self.note(&format!(
            "key removed: {asked} screen(s) asked to lock; console, Cockpit, SSH and locked remote desktops are left \
             as they are until the shutdown"
        ));
        Ok(())
    }

    /// A screen that did not lock is ended (D5.1). Every other session is spared until the shutdown.
    fn end_unlocked_sessions(&mut self) -> io::Result<()> {
        let Some(open) = self.open_screens(false)? else {
            self.note("cannot list the sessions to check that they locked");
            return Ok(());
        };
        for (sid, properties) in open {
            let ended = ask(&["loginctl", "terminate-session", &sid], "", 15).is_some();
            let service = properties.get("Service").filter(|name| !name.is_empty());
            let service = service.map_or("unknown", String::as_str);
            self.note(&if ended {
                format!("session {sid} ({service}) did not lock and was ended")
            } else {
                format!("session {sid} did not lock and could not be ended")
            });
        }
        Ok(())
    }

    // -- cancels and postpones (D6.2) --
    fn apply(&mut self, event: &Json) {
        let id = string(event, "id");
        let sound = id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !sound || self.applied.iter().any(|applied| applied == id) {
            return;
        }
        let by = cut(event.get("by").and_then(Json::as_str).unwrap_or("?"), 80);
        let kept = |key: &str| event.get(key).cloned().unwrap_or(Json::Null);
        self.applied.push(id.into());
        self.events.push(dict([
            ("id", text(id)),
            ("kind", kept("kind")),
            ("target", kept("target")),
            ("by", text(&by)),
        ]));
        let extra = self.applied.len().saturating_sub(APPLIED_KEPT);
        self.applied.drain(..extra);
        let extra = self.events.len().saturating_sub(EVENTS_KEPT);
        self.events.drain(..extra);
        let target = string(event, "target");
        match string(event, "kind") {
            "cancel" if target == "*" || target == self.me => {
                if self.removal.take().is_some() {
                    self.note(&format!("the removal shutdown was cancelled by {by}"));
                    wall(&format!(
                        "the removal shutdown of {} was cancelled by {by}.",
                        self.me
                    ));
                }
                if self.windows_scheduled == Some(true) {
                    // The 48-hour shutdown runs in Windows: abort it, and give postpone_h before the next.
                    let argv = self.windows_argv("shutdown", &[("delay_sec", "0")]);
                    if let Some(shutdown) = argv.first() {
                        run(&[shutdown, "/a"], "", 20);
                    }
                    self.windows_scheduled = Some(false);
                    self.powering_off = false;
                    self.count = self.count.min(self.s.postponed());
                    self.warned.clear();
                    self.note(&format!("the Windows shutdown was cancelled by {by}"));
                }
            }
            "postpone" => {
                if self.count > self.s.postponed() {
                    self.count = self.s.postponed();
                    self.warned.clear();
                }
                let left = clock_text(self.s.limit() - self.count);
                self.note(&format!(
                    "the 48-hour rule was postponed by {by}: no shutdown before {left}"
                ));
            }
            _ => {}
        }
    }

    fn request(&mut self, op: &Json, by: &str, now: f64) -> Outcome<String> {
        let target = match op.get("machine") {
            None | Some(Json::Null) => "*",
            Some(Json::Str(name)) if name.is_empty() || name == "*" => "*",
            Some(Json::Str(name)) if is_machine(name) => name,
            _ => return Ok("unknown machine".into()),
        };
        let postpone = truth(op.get("postpone"));
        let id: String = random::<8>()?.iter().map(|b| format!("{b:02x}")).collect();
        self.apply(&dict([
            ("id", text(id)),
            ("kind", text(if postpone { "postpone" } else { "cancel" })),
            ("target", text(target)),
            ("by", text(format!("{by} on {}", self.me))),
        ]));
        self.publish(now)?;
        let hours = self.s.postpone_h;
        Ok(match (postpone, target) {
            (true, _) => {
                format!("postponed on every machine: no 48-hour shutdown in the next {hours} h")
            }
            (_, "*") => "cancelled the removal shutdown of every machine".into(),
            _ => format!("cancelled the removal shutdown of {target}"),
        })
    }

    // -- the mesh (D7) --
    fn removal_left(&self, now: f64) -> Option<f64> {
        self.removal.map(|removal| (removal - now).max(0.0))
    }

    /// Write this machine's signed record. World-readable: the presence credential (not a secret), never a USB
    /// rule (serial, hash).
    fn publish(&mut self, now: f64) -> io::Result<()> {
        let credential = dict([
            ("credential_id", text(&self.s.fido2.credential_id)),
            ("public_key", text(&self.s.fido2.public_key)),
        ]);
        let payload = dict([
            ("v", Json::Int(1)),
            ("machine", text(&self.me)),
            ("boot_id", text(&self.boot)),
            ("uptime", Json::Float(now)),
            ("count", Json::Float(self.count)),
            (
                "keyed",
                Json::Bool(self.keyed == Some(true) && self.s.witness),
            ),
            ("seen_on", text(&self.seen_on)),
            ("mode", text(&self.s.mode)),
            ("events", Json::List(self.events.clone())),
            ("keys", dict([("fido2", credential)])),
            ("removal_left", seconds(self.removal_left(now))),
        ])
        .dumps(true, true);
        let sign = [
            "ssh-keygen",
            "-Y",
            "sign",
            "-f",
            &self.s.host_key,
            "-n",
            NAMESPACE,
        ];
        let Some(signature) = ask(&sign, &payload, 40) else {
            self.note_once(
                "nosign",
                "this machine's record cannot be signed (SSH host key)",
            );
            return Ok(());
        };
        let envelope = dict([("payload", text(payload)), ("signature", text(signature))]);
        write_file(&at(RECORD), &envelope.dumps(false, true), 0o644, None)
    }

    fn exchange(&mut self, now: f64) -> Outcome<()> {
        let mesh = mesh(&self.s)?;
        self.refused = mesh.refused;
        for peer in self.peers.values_mut() {
            peer.answering = false;
        }
        for (name, address) in &mesh.addresses {
            if *name == self.me {
                continue;
            }
            let (record, age) = match peer_record(&self.s, name, address) {
                Ok(heard) => heard,
                Err(None) => continue, // off or unreachable: its last news goes on counting (D6.5)
                Err(Some(why)) => {
                    let why = cut(&why, 200);
                    self.refused.push(format!("{name}: {why}"));
                    let key = format!("refused-{name}-{}", cut(&why, 40));
                    self.note_once(&key, &format!("refused the record of {name}: {why}"));
                    continue;
                }
            };
            self.heard_at = Some(now);
            let count = number(record.get("count")).unwrap_or(self.count) + age;
            if count < self.count {
                self.count = count;
                let seen_on =
                    Some(string(&record, "seen_on")).filter(|seen_on| !seen_on.is_empty());
                self.seen_on = cut(seen_on.unwrap_or(name), 64);
            }
            let kept = |key: &str| record.get(key).cloned().unwrap_or(Json::Null);
            let peer = Peer {
                heard_wall: wall_clock(),
                answering: true,
                news: vec![
                    ("keyed", Json::Bool(truth(record.get("keyed")))),
                    ("count", Json::Float(count)),
                    ("mode", kept("mode")),
                    ("removal_left", kept("removal_left")),
                ],
            };
            self.peers.insert(name.clone(), peer);
            for event in rows(&record, "events") {
                self.apply(event);
            }
        }
        Ok(self.publish(now)?)
    }

    // -- Windows, when MiOS runs in WSL (D9) --
    /// The words of `[recipes.<name>].windows` with its placeholders filled in, empty when it needs others.
    fn windows_argv(&mut self, name: &str, fill: &[(&str, &str)]) -> Vec<String> {
        let mut line = self.s.windows.get(name).cloned().unwrap_or_default();
        for (key, value) in fill {
            line = line.replace(&format!("{{{key}}}"), value);
        }
        if line.contains(['{', '}']) {
            let why = format!(
                "[recipes.{name}].windows has a placeholder this program does not fill: not used"
            );
            self.note_once(&format!("recipe-{name}"), &why);
            return Vec::new();
        }
        line.split_whitespace().map(str::to_owned).collect()
    }

    /// Whether Windows sees a key (USB ID and serial only: shown, never counted) (D9).
    fn windows_look(&mut self) {
        let argv = self.windows_argv("run-powershell", &[("cmd", "X")]);
        let mut found = Vec::new();
        for (kind, rule) in KINDS.into_iter().zip(&self.s.rules) {
            let (Some(rule), Some((_, shell))) = (parse_rule(rule), argv.split_last()) else {
                continue;
            };
            let id = rule["id"].to_uppercase().replace(':', "&PID_");
            // USBGuard's \xHH escapes are not JSON: then compare the text between the quotes.
            let quoted = serial(&rule);
            let plain = Json::parse(quoted)
                .ok()
                .and_then(|text| text.as_str().map(str::to_uppercase));
            let serial = plain.unwrap_or_else(|| quoted[1..quoted.len() - 1].to_uppercase());
            let query = format!(
                "Get-PnpDevice -PresentOnly | Where-Object InstanceId -like 'USB\\VID_{id}\\*' | ForEach-Object InstanceId"
            );
            let Some((_, listed)) = run(&with_query(shell, &query), "", 30) else {
                continue;
            };
            let same = |line: &str| {
                let instance = line.rsplit('\\').next().unwrap_or_default();
                !line.is_empty() && (serial.is_empty() || instance.to_uppercase() == serial)
            };
            if listed.lines().any(|line| same(line.trim())) {
                found.push(kind);
            }
        }
        self.windows_seen = Some(found);
    }

    // -- power off (D5.3, D7.6): poweroff, never suspend --
    fn power_off(&mut self, why: &str, mesh_off: bool, now: f64) -> Outcome<()> {
        let holds = self.holds(now);
        if !holds.is_empty() {
            let held = format!("would power off now ({why}); held: {}", holds.join(", "));
            self.note_once(&format!("would-{why}"), &held);
            if self.s.mode == "dry-run" && !mesh_off {
                self.removal = None; // shown once, then the countdown is over
            }
            return Ok(());
        }
        self.powering_off = true;
        self.mesh_off = mesh_off;
        self.note(&format!("powering off: {why}"));
        wall(&format!("powering off now: {why}."));
        self.publish(now)?; // the last record first (D6.5)
        self.save(now)?;
        if !on_wsl() {
            run(&["systemctl", "poweroff"], "", 60).ok_or("systemctl did not answer")?;
            return Ok(());
        }
        let lock = self.windows_argv("lock-screen", &[]);
        let shutdown = self.windows_argv("shutdown", &[("delay_sec", WINDOWS_NOTICE_S)]);
        for argv in [lock, shutdown].iter().filter(|argv| !argv.is_empty()) {
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            run(&argv, "", 30).ok_or("Windows did not answer")?;
        }
        self.windows_scheduled = Some(true);
        Ok(())
    }

    fn final_warning_shown(&self, now: f64) -> bool {
        self.s.warn_before_min.last().is_none_or(|last| {
            self.warned
                .get(last)
                .is_some_and(|given| now - given >= f64::from(*last) * 60.0)
        })
    }

    // -- one step --
    fn tick(&mut self, now: f64) -> Outcome<()> {
        // A boot clock never goes back; if one seems to, nothing is counted.
        let elapsed = (now - self.last).max(0.0);
        self.last = now;
        let was_blind = self.blind.is_some();
        self.presence(now);
        if let Some(blind) = self.blind {
            // A failing guard does nothing (D6.7): no countdown runs out, and every warning is given again
            // afterwards.
            if !was_blind {
                self.blind_since = Some(now);
                if self.removal.is_some() {
                    self.note("the removal countdown stopped");
                }
            }
            if self.blind_since.is_some_and(|since| now - since >= 60.0) {
                // Said once it lasts a minute: USBGuard starting after this service is not worth a message.
                self.blind_since = None;
                self.note(&format!("key watch is not running: {blind}"));
                wall(&format!(
                    "the key watch is not running ({blind}). Nothing is locked or powered off."
                ));
            }
            (self.removal, self.lock_check) = (None, None);
            self.warned.clear();
        } else {
            let counted = |kind: &str| self.s.presence.iter().any(|counted| counted == kind);
            let keyed = KINDS
                .iter()
                .zip(self.keys)
                .any(|(kind, here)| here && counted(kind));
            if self.keyed == Some(true) && !keyed {
                // An edge, never a state: a machine that starts without a key does not count down.
                self.removed(now)?;
            } else if keyed && self.removal.take().is_some() {
                self.note("a key came back: the removal countdown stopped");
                wall("a trusted key came back: the removal shutdown is off.");
            }
            self.keyed = Some(keyed);
        }
        if self.blind.is_none() && self.keyed == Some(true) && self.s.witness {
            self.count = 0.0;
            self.seen_on.clone_from(&self.me);
            self.seen_at_wall = wall_clock();
        } else {
            self.count += elapsed;
        }
        if now >= self.next_exchange {
            self.next_exchange = now + f64::from(self.s.exchange_interval_s);
            if on_wsl() {
                self.windows_look();
            }
            self.exchange(now)?;
        }
        if self.blind.is_none() {
            self.decide(now)?;
        }
        if now >= self.next_save {
            self.next_save = now + SAVE_S;
            self.save(now)?;
        }
        Ok(())
    }

    fn decide(&mut self, now: f64) -> Outcome<()> {
        let left = self.s.limit() - self.count;
        for minutes in self.s.warn_before_min.clone() {
            if left > f64::from(minutes) * 60.0 || self.warned.contains_key(&minutes) {
                continue;
            }
            self.warned.insert(minutes, now);
            let powers = powers(!self.holds(now).is_empty());
            let text = format!(
                "no trusted key seen for {}{}. Every machine {powers} off in {} unless a key is plugged in or you \
                 postpone (mios-keys cancel --postpone).",
                clock_text(self.count),
                self.last_on(),
                clock_text(left)
            );
            self.note(&text);
            wall(&text);
        }
        if left > self.s.warn_from() && !self.s.warn_before_min.is_empty() {
            self.warned.clear();
            self.said.retain(|key| !key.starts_with("would-48"));
        }
        if self.lock_check.is_some_and(|check| now >= check) {
            self.lock_check = None;
            if self.acting() {
                self.end_unlocked_sessions()?;
            }
        }
        if self.powering_off {
            return Ok(());
        }
        if self.removal.is_some_and(|removal| now >= removal) {
            self.power_off("key removed and not back", false, now)
        } else if left <= 0.0 && self.final_warning_shown(now) {
            self.power_off("48-hour rule: no trusted key seen on the mesh", true, now)
        } else {
            Ok(())
        }
    }

    fn last_on(&self) -> String {
        let seen_on = &self.seen_on;
        match self.peers.get(seen_on) {
            _ if seen_on.is_empty() => String::new(),
            Some(peer) if !peer.answering => {
                let heard =
                    chrono::DateTime::from_timestamp(peer.heard_wall as i64, 0).unwrap_or_default();
                let since = heard.with_timezone(&chrono::Local).format("%d %b %H:%M");
                format!(" (last on {seen_on}, which has not answered since {since})")
            }
            _ => format!(" (last on {seen_on})"),
        }
    }

    fn message(&self, now: f64) -> String {
        let left = self.s.limit() - self.count;
        let powers = match powers(!self.holds(now).is_empty()) {
            "powers" => "Powers",
            _ => "Would power",
        };
        let mut message = if let Some(blind) = self.blind {
            format!("Key watch is not running: {blind}.")
        } else if let Some(left) = self.removal_left(now) {
            format!(
                "Key removed. {powers} off in {} unless a key comes back.",
                clock_text(left)
            )
        } else if !self.s.warn_before_min.is_empty() && left <= self.s.warn_from() {
            let (count, left) = (clock_text(self.count), clock_text(left));
            format!(
                "No trusted key seen for {count}{}. {powers} off in {left}.",
                self.last_on()
            )
        } else {
            String::new()
        };
        if self
            .windows_seen
            .as_ref()
            .is_some_and(|seen| !seen.is_empty())
        {
            message.push_str(" Windows sees a trusted key (not counted).");
        }
        message.trim().into()
    }

    fn status(&self, now: f64) -> Json {
        let each = |of: &dyn Fn(usize) -> bool| {
            dict([0, 1].map(|kind| (KINDS[kind], Json::Bool(of(kind)))))
        };
        let peers = self.peers.iter().map(|(name, peer)| {
            let mut shown = peer.news.clone();
            shown.push(("heard_wall", Json::Float(peer.heard_wall)));
            shown.push(("answering", Json::Bool(peer.answering)));
            (name.as_str(), dict(shown))
        });
        let seen = self
            .windows_seen
            .as_ref()
            .map(|seen| ("keys_seen", list(seen)));
        let scheduled = self
            .windows_scheduled
            .map(|scheduled| ("scheduled", Json::Bool(scheduled)));
        dict([
            ("running", Json::Bool(self.blind.is_none())),
            ("reason", text(self.blind.unwrap_or_default())),
            ("mode", text(&self.s.mode)),
            ("machine", text(&self.me)),
            ("kernel_off", Json::Bool(kernel_off())),
            ("dry_run", Json::Bool(self.s.mode == "dry-run")),
            ("holds", list(&self.holds(now))),
            ("keyed", Json::Bool(self.keyed == Some(true))),
            ("keys", each(&|kind| self.keys[kind])),
            ("presence", list(&self.s.presence)),
            ("witness", Json::Bool(self.s.witness)),
            ("enrolled", each(&|kind| !self.s.rules[kind].is_empty())),
            ("removal_left_s", seconds(self.removal_left(now))),
            ("mesh_count_s", Json::Float(self.count)),
            ("mesh_limit_s", Json::Float(self.s.limit())),
            (
                "mesh_left_s",
                Json::Float((self.s.limit() - self.count).max(0.0)),
            ),
            ("warn_from_s", Json::Int(self.s.warn_from() as i64)),
            ("seen_on", text(&self.seen_on)),
            ("peers", dict(peers)),
            (
                "refused",
                list(&self.refused[self.refused.len().saturating_sub(10)..]),
            ),
            ("notes", list(&self.notes)),
            ("windows", dict(seen.into_iter().chain(scheduled))),
            ("message", text(self.message(now))),
            ("owner_uid", owner(self.s.owner)),
            ("updated_boot", Json::Float(now)),
            ("updated_wall", Json::Float(wall_clock())),
        ])
    }
}

fn owner(uid: Option<u32>) -> Json {
    uid.map_or(Json::Null, |uid| Json::Int(uid.into()))
}

/// The words of a PowerShell call with `query` in the place of its last word.
fn with_query<'a>(shell: &'a [String], query: &'a str) -> Vec<&'a str> {
    shell.iter().map(String::as_str).chain([query]).collect()
}

fn write_status(status: &Json) -> io::Result<()> {
    write_file(&at(STATUS), &status.dumps(true, true), 0o644, None)?;
    let [left, from] = ["mesh_left_s", "warn_from_s"].map(|key| number(status.get(key)));
    let message = string(status, "message");
    let shown = !truth(status.get("running"))
        || number(status.get("removal_left_s")).is_some()
        || left.unwrap_or(f64::INFINITY) <= from.unwrap_or(0.0);
    // The login message is a copy: failing to write it changes nothing.
    let _ = if shown && !message.is_empty() {
        write_file(
            &at(MOTD),
            &format!("MiOS key watch: {message}\n"),
            0o644,
            None,
        )
    } else {
        fs::remove_file(at(MOTD))
    };
    Ok(())
}

/// The status without a watch: off, or not running.
fn write_brief_status(
    running: bool,
    reason: &str,
    message: &str,
    owner_uid: Json,
) -> io::Result<()> {
    write_status(&dict([
        ("running", Json::Bool(running)),
        ("reason", text(reason)),
        ("message", text(message)),
        ("mode", text(if running { "off" } else { "" })),
        ("owner_uid", owner_uid),
        ("updated_wall", Json::Float(wall_clock())),
    ]))
}

/// D6.7: say it everywhere; lock and power off nothing.
fn not_running(reason: &str) {
    let message = format!("Key watch is not running: {reason}.");
    let _ = write_brief_status(false, reason, &message, Json::Null);
    warn(&format!("[mios-keys] {message}"));
}

// ---- commands

/// The uid of the process at the other end.
fn caller(conn: &UnixStream) -> Option<u32> {
    let mut who = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the pointers name a ucred and its size, both alive for the call.
    let got = unsafe {
        let into = std::ptr::from_mut(&mut who).cast();
        libc::getsockopt(
            conn.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            into,
            &mut size,
        )
    };
    (got == 0).then_some(who.uid)
}

/// One request from `mios-keys cancel`: the owner's login or root only. None: not answered.
fn serve(sock: &UnixListener, watch: &mut Watch, now: f64) -> Option<()> {
    let (mut conn, _) = sock.accept().ok()?;
    let limit = Some(Duration::from_secs(2));
    conn.set_read_timeout(limit).ok()?;
    conn.set_write_timeout(limit).ok()?;
    let uid = caller(&conn)?;
    let mut data = [0; 4096];
    let size = conn.read(&mut data).ok()?;
    let data = std::str::from_utf8(&data[..size]).ok()?;
    let op = Json::parse(if data.is_empty() { "{}" } else { data }).ok()?;
    let (ok, answer) = if uid != 0 && Some(uid) != watch.s.owner {
        (false, "only the owner can cancel".into())
    } else {
        let who = if uid == 0 {
            "root".into()
        } else {
            watch.s.username.clone()
        };
        (true, watch.request(&op, &who, now).ok()?)
    };
    let answer = dict([("ok", Json::Bool(ok)), ("text", text(answer))]);
    conn.write_all(answer.dumps(false, true).as_bytes()).ok()
}

/// Where a signal is written, so one that comes just before a wait still ends it.
static STOP: AtomicI32 = AtomicI32::new(-1);

extern "C" fn stop(_: libc::c_int) {
    // SAFETY: write is async-signal-safe, and the descriptor is never closed.
    unsafe { libc::write(STOP.load(Ordering::Relaxed), b"!".as_ptr().cast(), 1) };
}

/// `usbguard watch`, whose every line wakes the watch; ended with it.
struct Events(Child);

impl Events {
    fn start() -> Option<Self> {
        let argv = usbguard("watch");
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command.spawn().ok().map(Self)
    }

    fn fd(&self) -> i32 {
        self.0.stdout.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    /// Take what is there; false once it has ended.
    fn drain(&mut self) -> bool {
        let mut events = [0; 1 << 16];
        let read = self
            .0
            .stdout
            .as_mut()
            .map(|stdout| stdout.read(&mut events));
        matches!(read, Some(Ok(1..)))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn watch_loop() -> i32 {
    let Ok((stopped, wake)) = UnixStream::pair() else {
        return refuse("mios-keys: no descriptor for the stop signal");
    };
    STOP.store(wake.into_raw_fd(), Ordering::Relaxed);
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let handler = stop as extern "C" fn(libc::c_int);
        // SAFETY: the handler only writes to a descriptor.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
    match watching(&stopped) {
        Ok(()) => {
            not_running("stopped");
            0
        }
        // Nothing is locked or powered off, every screen says so.
        Err(e) => {
            not_running(&format!("it stopped after an error ({e})"));
            1
        }
    }
}

fn watching(stopped: &UnixStream) -> Outcome<()> {
    let mut watch: Option<Watch> = None;
    let mut events: Option<Events> = None;
    let mut sock: Option<UnixListener> = None;
    let (mut reload_at, mut listen_at) = (0.0, 0.0);
    make_folder(&at(RUN_DIR))?;
    loop {
        let now = boot_clock()?;
        if now >= reload_at {
            match load_config().and_then(|config| settings(&config, None, false)) {
                Ok(s) => {
                    reload_at = now + f64::from(s.exchange_interval_s);
                    if s.mode == "off" {
                        watch = None;
                        write_brief_status(true, "", "", owner(s.owner))?;
                    } else if let Some(watch) = &mut watch {
                        watch.s = s;
                    } else {
                        let me = mesh(&s)?.me;
                        watch = Some(Watch::new(s, me, now)?);
                    }
                }
                Err(broken) => {
                    not_running(&broken);
                    watch = None;
                    reload_at = now + 60.0;
                }
            }
        }
        let mut wait = TICK_S;
        if let Some(watch) = &mut watch {
            if sock.is_none() {
                let _ = fs::remove_file(at(SOCKET));
                sock = Some(UnixListener::bind(at(SOCKET))?);
                // Who may cancel is checked per request.
                fs::set_permissions(at(SOCKET), Permissions::from_mode(0o666))?;
            }
            if events.is_none() && now >= listen_at && !on_wsl() {
                events = Events::start();
            }
            watch.tick(now)?;
            write_status(&watch.status(now))?;
        } else {
            wait = reload_at - now;
            events = None;
            if sock.take().is_some() {
                let _ = fs::remove_file(at(SOCKET)); // nobody answers it now
            }
        }
        let fds = [
            sock.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            events.as_ref().map_or(-1, Events::fd),
            stopped.as_raw_fd(),
        ];
        let mut fds = fds.map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `fds` is an array of three, alive for the call. A signal interrupts it, and then `stopped` is ready.
        while unsafe { libc::poll(fds.as_mut_ptr(), 3, (wait * 1000.0).ceil() as i32) } < 0 {}
        if fds[2].revents != 0 {
            break;
        }
        if let (Some(sock), Some(watch), true) = (&sock, &mut watch, fds[0].revents != 0) {
            serve(sock, watch, boot_clock()?);
        }
        if fds[1].revents != 0 && !events.as_mut().is_some_and(Events::drain) {
            events = None; // USBGuard is down: not started again at once, every time
            listen_at = now + TICK_S;
        }
    }
    if let Some(watch) = &mut watch {
        let now = boot_clock()?;
        watch.publish(now)?;
        watch.save(now)?;
    }
    Ok(())
}

fn cmd_status(json: bool, with_bitlocker: bool) -> i32 {
    let Some(mut status) = read_json(STATUS) else {
        say("Key watch is not running (no status).");
        return 1;
    };
    let bitlocker = (with_bitlocker && on_wsl()).then(bitlocker);
    let running = truth(status.get("running"));
    if json {
        if let (Json::Dict(rows), Some(bitlocker)) = (&mut status, bitlocker) {
            rows.push(("bitlocker".into(), text(bitlocker)));
        }
        say(&status.pretty(2, true, true));
        return i32::from(!running);
    }
    let message = string(&status, "message");
    if !running {
        say(if message.is_empty() {
            "Key watch is not running."
        } else {
            message
        });
        return 1;
    }
    let mode = string(&status, "mode");
    if mode == "off" {
        say("Key watch is off on this machine ([security.keys].mode).");
        return 0;
    }
    let joined = |key: &str| {
        let rows: Vec<&str> = rows(&status, key).iter().filter_map(Json::as_str).collect();
        rows.join(", ")
    };
    let clock = |key: &str| clock_text(number(status.get(key)).unwrap_or(0.0));
    let dry = if truth(status.get("dry_run")) {
        " (nothing is locked or powered off)"
    } else {
        ""
    };
    say(&format!("Mode: {mode}{dry}"));
    let keys = status.get("keys");
    let plugged: Vec<&str> = KINDS
        .into_iter()
        .filter(|kind| truth(keys.and_then(|keys| keys.get(kind))))
        .collect();
    let plugged = if plugged.is_empty() {
        "none".into()
    } else {
        plugged.join(", ")
    };
    say(&format!(
        "Keys plugged in here: {plugged} (counted: {})",
        joined("presence")
    ));
    if number(status.get("removal_left_s")).is_some() {
        say(&format!(
            "Removal countdown: {} left",
            clock("removal_left_s")
        ));
    }
    let seen_on = match string(&status, "seen_on") {
        "" => String::new(),
        name => format!(" (last on {name})"),
    };
    let (count, left) = (clock("mesh_count_s"), clock("mesh_left_s"));
    say(&format!(
        "No key seen on the mesh for {count}; 48-hour rule in {left}{seen_on}"
    ));
    let holds = joined("holds");
    if !holds.is_empty() {
        say(&format!("Held: {holds}"));
    }
    if !message.is_empty() {
        say(message);
    }
    if let Some(bitlocker) = bitlocker {
        say(&format!("Windows drive C: BitLocker: {bitlocker}"));
    }
    0
}

/// BitLocker of C: as Windows reports it to the signed-in person, read-only (D9).
fn bitlocker() -> String {
    // The owner's login may not read usb_rules_file, and BitLocker does not need the keys' rules.
    let s =
        match load_config().and_then(|config| settings(&config, Some(Default::default()), false)) {
            Ok(s) => s,
            Err(broken) => return broken,
        };
    let shell: Vec<String> = s.windows["run-powershell"]
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let Some((_, shell)) = shell.split_last().filter(|(_, shell)| !shell.is_empty()) else {
        return "unknown ([recipes.run-powershell].windows is not set)".into();
    };
    let query = "(New-Object -ComObject Shell.Application).NameSpace('C:').Self.ExtendedProperty('System.Volume.BitLockerProtection')";
    let Some((_, value)) = run(&with_query(shell, query), "", 30) else {
        return "unknown (Windows did not answer)".into();
    };
    match value.trim() {
        "0" => "not encryptable",
        "1" => "on",
        "2" => "off",
        "3" => "encrypting",
        "4" => "decrypting",
        "5" => "suspended",
        "6" => "on (locked)",
        "8" => "waiting for activation",
        other => return format!("unknown ('{}')", cut(other, 20)),
    }
    .into()
}

fn cmd_cancel(machine: Option<&str>, postpone: bool) -> i32 {
    let request = dict([
        ("op", text("cancel")),
        (
            "machine",
            text(machine.filter(|name| !name.is_empty()).unwrap_or("*")),
        ),
        ("postpone", Json::Bool(postpone)),
    ]);
    let asked = || -> Outcome<Json> {
        let mut conn = UnixStream::connect(at(SOCKET))?;
        let limit = Some(Duration::from_secs(10));
        conn.set_read_timeout(limit)?;
        conn.set_write_timeout(limit)?;
        conn.write_all(request.dumps(false, true).as_bytes())?;
        let mut data = [0; 4096];
        let size = conn.read(&mut data)?;
        Json::parse(if size == 0 {
            "{}"
        } else {
            std::str::from_utf8(&data[..size])?
        })
    };
    let Ok(answer) = asked() else {
        return refuse(
            "Key watch is not running here: nothing to cancel on this machine. Cancel from another machine or the \
             Portal.",
        );
    };
    say(string(&answer, "text"));
    i32::from(!truth(answer.get("ok")))
}

fn cmd_records(raw: bool) -> i32 {
    let envelope = read_json(RECORD);
    let payload = envelope
        .as_ref()
        .and_then(|envelope| Json::parse(string(envelope, "payload")).ok());
    let (Some(envelope), Some(Json::Dict(mut own))) = (envelope, payload) else {
        return refuse("This machine has no record yet.");
    };
    if raw {
        say(&envelope.dumps(false, true));
        return 0;
    }
    own.retain(|(key, _)| key != "keys");
    let status = read_json(STATUS).unwrap_or(Json::Null);
    let heard = |key: &str, none: Json| status.get(key).cloned().unwrap_or(none);
    let out = dict([
        ("own", Json::Dict(own)),
        ("peers", heard("peers", dict([]))),
        ("refused", heard("refused", Json::List(Vec::new()))),
    ]);
    say(&out.pretty(2, true, true));
    0
}

// ---- enrol

fn toml_fragment(tables: &BTreeMap<&str, toml::Table>, prefix: &str, head: &str) -> String {
    let mut out = format!("# Written by `mios-keys enrol` (ADR-0033 D4). {head}\n");
    for (name, table) in tables.iter().filter(|(_, table)| !table.is_empty()) {
        out.push_str(&format!("\n[{prefix}{name}]\n"));
        for (key, value) in table {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), |v| text(v).dumps(false, false));
            out.push_str(&format!("{key} = {value}\n"));
        }
    }
    out
}

/// Write the keys of `s`: the presence credential to the host tier (every login reads it) when `credential`,
/// each USB rule to usb_rules_file, root:<the owner's private group> 0640, so the serial and the hash are
/// readable by the owner's login only. Returns the files written.
fn write_identity(s: &Settings, credential: bool) -> io::Result<Vec<String>> {
    let path = s.host_d.join("60-mios-keys.toml");
    let old = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| raw.parse().ok())
        .map(Value::Table);
    let mut tables = BTreeMap::new();
    for kind in KINDS {
        let table = old
            .as_ref()
            .and_then(|old| setting(old, &format!("security.keys.{kind}"))?.as_table());
        let mut table = table.cloned().unwrap_or_default();
        table.remove("usb_rule"); // never in the settings every login reads
        tables.insert(kind, table);
    }
    if credential {
        let part = |name: &str, value: &String| (name.to_owned(), Value::String(value.clone()));
        let table = [
            part("credential_id", &s.fido2.credential_id),
            part("public_key", &s.fido2.public_key),
        ];
        tables.insert(KINDS[FIDO2], table.into_iter().collect());
    }
    let mut written = Vec::new();
    // Also when only an old usb_rule was in it: that serial and hash must leave the file every login reads.
    if path.exists() || tables.values().any(|table| !table.is_empty()) {
        let head = "Not secrets: a credential ID and a public key.";
        write_file(
            &path,
            &toml_fragment(&tables, "security.keys.", head),
            0o644,
            None,
        )?;
        written.push(path.display().to_string());
    }
    let rules = KINDS
        .into_iter()
        .zip(&s.rules)
        .filter(|(_, rule)| !rule.is_empty())
        .map(|(kind, rule)| {
            let row = ("usb_rule".to_owned(), Value::String(rule.clone()));
            (kind, toml::Table::from_iter([row]))
        });
    let head = "The keys' USB rules: serial and hash, for root and the owner's login only.";
    let content = toml_fragment(&rules.collect(), "", head);
    let (target, group) = (at(&s.usb_rules_file), private_group(&s.username));
    write_file(
        &target,
        &content,
        if group.is_some() { 0o640 } else { 0o600 },
        group,
    )?;
    let alone = " (root only: the owner's login has no group of its own)";
    written.push(format!(
        "{}{}",
        target.display(),
        if group.is_some() { "" } else { alone }
    ));
    Ok(written)
}

struct Enrol<'a> {
    kind: Option<usize>,
    device: Option<&'a str>,
    wait: u64,
    copy: Option<&'a str>,
}

fn cmd_enrol(args: &Enrol) -> i32 {
    if !as_root() && !faked() {
        return refuse(
            "enrol adds a USBGuard rule and writes the host settings: run it with sudo.",
        );
    }
    // A USB rule an older enrol left in the host tier moves now.
    let s = match load_config().and_then(|config| settings(&config, None, true)) {
        Ok(s) => s,
        Err(broken) => return refuse(&format!("Not enrolled: {broken}")),
    };
    let done = match (args.copy, args.kind) {
        (Some(machine), _) => enrol_copy(s, machine),
        (None, Some(kind)) => enrol_key(s, kind, args),
        _ => {
            warn("Say which key: mios-keys enrol fido2, or mios-keys enrol stick.");
            return 2;
        }
    };
    done.map_or_else(|why| refuse(&why), |()| 0)
}

fn enrol_key(mut s: Settings, kind: usize, args: &Enrol) -> Result<(), String> {
    let (name, is_fido2) = (KINDS[kind], kind == FIDO2);
    let listed = || {
        let listed = ask(&["usbguard", "list-devices"], "", 40);
        listed
            .map(|listed| list_devices(&listed))
            .ok_or("USBGuard cannot be read: is it running?")
    };
    let before = listed()?;
    let mut device = args.device.and_then(|number| before.get(number)).cloned();
    if args.device.is_none() {
        let what = if is_fido2 { "FIDO2 key" } else { "USB stick" };
        say(&format!(
            "Plug in the {what} now (waiting {} s) ...",
            args.wait
        ));
        let begun = Instant::now();
        while device.is_none() && begun.elapsed() < Duration::from_secs(args.wait) {
            std::thread::sleep(Duration::from_secs(1));
            let mut new = listed()?;
            new.retain(|number, _| !before.contains_key(number));
            device = if new.len() == 1 {
                new.into_values().next()
            } else {
                None
            };
        }
    }
    let Some(device) = device.filter(|device| device.contains_key("hash")) else {
        return Err("No new USB device seen. Plug it in again, or name it with --device (usbguard list-devices).".into());
    };
    if device["id"] == NANOKVM {
        return Err("The NanoKVM is never a key.".into());
    }
    if !is_fido2 && serial(&device) == "\"\"" {
        return Err("This stick has no serial number, so it cannot be told apart from others. Use another stick.".into());
    }
    if parse_rule(&s.rules[1 - kind]).is_some_and(|other| same_device(&device, &other)) {
        return Err(format!(
            "This device is already enrolled as the {}.",
            KINDS[1 - kind]
        ));
    }
    if is_fido2 {
        let credential = make_credential(&device["id"]);
        (s.fido2.credential_id, s.fido2.public_key) =
            credential.map_err(|why| format!("Not enrolled: {why}"))?;
    }
    let rule = exact_rule(&device, name);
    let refused = "USBGuard did not take the rule: nothing was written.";
    if !ask(&["usbguard", "list-rules"], "", 40)
        .ok_or(refused)?
        .contains(&rule)
    {
        // mios-usb-approvals takes it to the other machines (D4.1).
        ask(&["usbguard", "append-rule", &rule], "", 40).ok_or(refused)?;
    }
    s.rules[kind].clone_from(&rule);
    let paths =
        write_identity(&s, is_fido2).map_err(|e| format!("The keys cannot be written: {e}"))?;
    say(&format!("Enrolled the {name}: {rule}"));
    say(&format!(
        "Written to {}. On each other machine: sudo mios-keys enrol --copy <this machine>",
        paths.join(", ")
    ));
    Ok(())
}

/// (credential ID, public key) of a new presence credential (D4.1). It asks for a touch, and the PIN on the
/// terminal.
fn make_credential(id: &str) -> Result<(String, String), &'static str> {
    let paths = fido2_paths(id).ok_or("the FIDO2 tools cannot be run")?;
    let [path] = &paths[..] else {
        return Err("plug in exactly one FIDO2 key of this kind");
    };
    let (Ok(client), Ok(user)) = (random::<32>(), random::<16>()) else {
        return Err("no random numbers");
    };
    let (client, user) = (STANDARD.encode(client), STANDARD.encode(user));
    say("Touch the key now.");
    let make = ["fido2-cred", "-M", "-c", CRED_PROTECT, path, "es256"];
    let check = ["fido2-cred", "-V", "-c", CRED_PROTECT, "es256"];
    let checked = ask(
        &make,
        &format!("{client}\n{RP_ID}\nmios-key\n{user}\n"),
        120,
    )
    .and_then(|made| ask(&check, &made, 30))
    .ok_or("the key did not make the credential")?;
    let checked: Vec<&str> = checked.lines().map(str::trim).collect();
    let [credential_id, PEM_HEAD, key @ ..] = &checked[..] else {
        return Err("the key's answer could not be read");
    };
    let public_key: String = key
        .iter()
        .filter(|line| **line != PEM_TAIL)
        .copied()
        .collect();
    if silent_assertion(path, credential_id, &public_key).is_none() {
        return Err("the new credential does not answer without a touch (the key may not support credProtect)");
    }
    Ok(((*credential_id).into(), public_key))
}

/// Take the key identity from another machine's signed record (the owner names the machine).
fn enrol_copy(mut s: Settings, machine: &str) -> Result<(), String> {
    if s.machines.is_empty() {
        s.machines.push(machine.into());
    }
    let found = mesh(&s).map_err(|e| e.to_string())?;
    let address = found.addresses.get(machine).ok_or_else(|| {
        format!("{machine} is not an online machine of [security.keys].machines.")
    })?;
    let (record, _) = peer_record(&s, machine, address).map_err(|why| {
        let why = why.unwrap_or_else(|| "it does not answer".into());
        format!("Refused the record of {machine}: {why}")
    })?;
    // The USB rules are not in the world-readable record: the owner's login may read the peer's
    // usb_rules_file, over the same mesh SSH with the peer's known host key.
    let file = mios_resolver::emit::emit_shell::shlex_quote(&s.usb_rules_file);
    let rules = read_peer(&s, address, &format!("cat {file}"));
    let rules = rules
        .and_then(|rules| parse_usb_rules(&rules).ok())
        .ok_or_else(|| {
            format!(
                "The USB rules of {machine} cannot be read ({}).",
                s.usb_rules_file
            )
        })?;
    let here = std::mem::replace(&mut s.rules, rules);
    let has_fido2 = !s.rules[FIDO2].is_empty();
    let credential = record.get("keys").and_then(|keys| keys.get(KINDS[FIDO2]));
    let part = |name| {
        credential
            .filter(|_| has_fido2)
            .map_or("", |c| string(c, name))
            .to_owned()
    };
    (s.fido2.credential_id, s.fido2.public_key) = (part("credential_id"), part("public_key"));
    s.check_keys()
        .map_err(|why| format!("Refused the keys of {machine}: {why}"))?;
    let copied: Vec<&str> = KINDS
        .into_iter()
        .zip(&s.rules)
        .filter(|(_, rule)| !rule.is_empty())
        .map(|(kind, _)| kind)
        .collect();
    if copied.is_empty() {
        return Err(format!("{machine} has no enrolled key."));
    }
    // A key only this machine has stays enrolled.
    for (rule, here) in s.rules.iter_mut().zip(here) {
        if rule.is_empty() {
            *rule = here;
        }
    }
    let paths =
        write_identity(&s, has_fido2).map_err(|e| format!("The keys cannot be written: {e}"))?;
    say(&format!(
        "Copied {} from {machine} to {}.",
        copied.join(", "),
        paths.join(", ")
    ));
    Ok(())
}

/// ExecStopPost: a watch that ended on its own (crash, kill) says so.
fn cmd_stopped() -> i32 {
    let result = std::env::var("SERVICE_RESULT").unwrap_or_else(|_| "success".into());
    if result != "success" {
        not_running(&format!("it stopped ({result})"));
    }
    0
}

const USAGE: &str = "usage: mios-keys [-h] {enrol,watch,status,cancel,records} ...";
const HELP: &str = "
MiOS trusted USB keys and the 48-hour mesh rule (ADR-0033).

  enrol [fido2|stick]  enrol the FIDO2 key or the USB stick (with the key in hand)
    --device DEVICE    USBGuard device number instead of plugging it in
    --wait WAIT        seconds to wait for the key (default: 120)
    --copy MACHINE     copy the enrolled keys from another machine's signed record
  watch                the service (mios-keys.service)
  status               what the key watch sees and would do
    --json
    --bitlocker        in WSL: also BitLocker's state of C:
  cancel               cancel a removal shutdown (any machine), or postpone the 48-hour rule
    --machine MACHINE  only this machine (default: every machine)
    --postpone         postpone the 48-hour rule on every machine by postpone_h
  records              this machine's signed record and what it heard from the others
    --raw";

fn main(args: &[String]) -> i32 {
    dispatch(args).unwrap_or_else(|why| {
        warn(&format!("{USAGE}\nmios-keys: error: {why}"));
        2
    })
}

fn dispatch(args: &[String]) -> Result<i32, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        say(&format!("{USAGE}\n{HELP}"));
        return Ok(0);
    }
    let (command, rest) = args.split_first().ok_or("a command is required")?;
    // The options that take a value, then those that do not.
    let (valued, plain): (&[&str], &[&str]) = match command.as_str() {
        "enrol" => (&["--device", "--wait", "--copy"], &[]),
        "status" => (&[], &["--json", "--bitlocker"]),
        "cancel" => (&["--machine"], &["--postpone"]),
        "records" => (&[], &["--raw"]),
        "watch" | "stopped" => (&[], &[]),
        _ => return Err(format!("invalid command: {command:?}")),
    };
    let (mut given, mut kind) = (BTreeMap::new(), None);
    let mut rest = rest.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        let (name, joined) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        if valued.contains(&name) {
            let value = joined.or_else(|| rest.next().filter(|value| !value.starts_with('-')));
            given.insert(name, value.ok_or_else(|| format!("{name} needs a value"))?);
        } else if plain.contains(&arg) {
            given.insert(name, "");
        } else if command == "enrol" && kind.is_none() && KINDS.contains(&arg) {
            kind = KINDS.iter().position(|kind| *kind == arg);
        } else {
            return Err(format!("unrecognized argument: {arg:?}"));
        }
    }
    let has = |name: &str| given.contains_key(name);
    let value = |name: &str| given.get(name).copied().filter(|value| !value.is_empty());
    Ok(match command.as_str() {
        "enrol" => {
            let wait = given.get("--wait").map_or(Ok(120), |wait| wait.parse());
            let wait = wait.map_err(|_| "--wait needs a whole number")?;
            cmd_enrol(&Enrol {
                kind,
                device: value("--device"),
                wait,
                copy: value("--copy"),
            })
        }
        "status" => cmd_status(has("--json"), has("--bitlocker")),
        "cancel" => cmd_cancel(value("--machine"), has("--postpone")),
        "records" => cmd_records(has("--raw")),
        "watch" => watch_loop(),
        _ => cmd_stopped(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mios_resolver::merge::deep_merge;

    const STICK: &str = r#"allow id 0781:5581 serial "4C53\"01" name "a \"serial\" x" hash "SSS=" parent-hash "P=" via-port "1-5" with-interface { 03:00:00 08:06:50 } with-connect-type "hotplug""#;
    const FIDO: &str =
        r#"allow id 1050:0407 serial "" name "K" hash "FFF=" with-interface 03:00:00"#;
    const STICK_RULE: &str =
        r#"allow id 0781:5581 serial "4C53\"01" hash "SSS=" label "mios-key:stick""#;
    const FIDO_RULE: &str = r#"allow id 1050:0407 hash "FFF=" label "mios-key:fido2""#;
    /// Written by the Python program, and the SSH host key it signed with.
    const PEER_RECORD: &str = r#"{"payload": "{\"boot_id\": \"boot-1\", \"count\": 1010.0, \"events\": [], \"keyed\": false, \"keys\": {\"fido2\": {\"credential_id\": \"Y3JlZGVudGlhbC1vZi10aGUtb3duZXI=\", \"public_key\": \"cHVibGljLWtleS1vZi10aGUtY3JlZGVudGlhbA==\"}}, \"machine\": \"vm\", \"mode\": \"dry-run\", \"removal_left\": null, \"seen_on\": \"vm\", \"uptime\": 2086.0, \"v\": 1}", "signature": "-----BEGIN SSH SIGNATURE-----\nU1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgqVZJAaduY+cwMgobwQDty+cmW5\nr6E2NphGxya5hSPlYAAAARbWlvcy1rZXktcHJlc2VuY2UAAAAAAAAABnNoYTUxMgAAAFMA\nAAALc3NoLWVkMjU1MTkAAABAAsVckUzqlFPH0U21nlIKY7L4WreJLjbrzGPIW83TpyiNKL\nEWf2ARp8J8PxEVwHkpuIturKcgDuNAYsTJfalSAw==\n-----END SSH SIGNATURE-----\n"}"#;
    const PEER_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKlWSQGnbmPnMDIKG8EA7cvnJlua+hNjaYRscmuYUj5W";

    /// Every program the watch may start. $D is the machine's folder.
    const FAKES: [(&str, &str); 14] = [
        (
            "usbguard",
            r#"log; [ -e $D/down ] && exit 1; case "$1" in list-rules) cat $D/rules ;; append-rule) echo "$2" >> $D/rules ;; watch) exec sleep 3600 ;; *) cat $D/devices ;; esac"#,
        ),
        (
            "loginctl",
            r#"log; case "$1" in list-sessions) for f in $D/sessions/*; do echo "${f##*/} 1000 user"; done ;; show-session) cat "$D/sessions/$2" ;; esac"#,
        ),
        ("systemctl", "log"),
        ("wall", r#"set -- "$(cat)"; log"#),
        (
            "getent",
            r#"case "$*" in passwd|"passwd -- user") cat $D/$1 ;; "group -- "*) cat $D/group ;; *) exit 2 ;; esac"#,
        ),
        (
            "fido2-token",
            "echo '/dev/hidraw7: vendor=0x1050, product=0x0407 (K)'",
        ),
        (
            "fido2-assert",
            r#"read c; read r; read a; case "$*" in -G*) [ ! -e $D/clone ] && printf "$c\n$r\nDATA\nSIG $c\n" ;; *) read s; [ "$s" = "SIG $c" ] ;; esac"#,
        ),
        (
            "fido2-cred",
            r#"log; case "$1" in -M) cat ;; *) read made; [ -n "$made" ] && printf 'Y3JlZGVudGlhbA==\n-----BEGIN PUBLIC KEY-----\na2V5\n-----END PUBLIC KEY-----\n' ;; esac"#,
        ),
        (
            "runuser",
            r#"while [ "$1" != "--" ]; do shift; done; shift; exec "$@""#,
        ),
        (
            "ssh",
            r#"for a; do to=$last; last=$a; done; P=$D/../$to; [ -e $P/off ] && exit 255; case "$last" in "cat /etc/"*) cat "$P${last#cat }"; exit ;; esac; cat $P/var/lib/mios/key-presence/record.json; echo; echo --mios-keys--; cat $P/proc/uptime $P/proc/sys/kernel/random/boot_id"#,
        ),
        ("tailscale", "cat $D/tailscale.json"),
        ("rundll32.exe", "log"),
        ("shutdown.exe", "log"),
        (
            "powershell.exe",
            r#"case "$*" in *'VID_0781&PID_5581'*) printf 'USB\\VID_0781&PID_5581\\4c53"01\r\n' ;; esac"#,
        ),
    ];

    /// One machine: its own root, fake programs, host key and boot clock. Its folder is named by its address.
    struct Node {
        dir: PathBuf,
        now: f64,
        watch: Watch,
    }

    impl Node {
        /// `keys` go over the shipped [security.keys].
        fn new(fleet: &Path, name: &str, uptime: f64, keys: &str) -> Self {
            let dir = fleet.join(address(name));
            for folder in [
                "proc/sys/kernel/random",
                "proc/1",
                "bin",
                "sessions",
                "run/motd.d",
            ] {
                fs::create_dir_all(dir.join(folder)).unwrap();
            }
            for (fake, script) in FAKES {
                let path = dir.join("bin").join(fake);
                let head = "#!/bin/sh\nD=${0%/bin/*}\nlog() { echo \"${0##*/} $*\" >> $D/log; }\n";
                let script = script
                    .replace("; log", "; log \"$@\"")
                    .replace("log;", "log \"$@\";");
                let script = if script == "log" {
                    "log \"$@\"".into()
                } else {
                    script
                };
                fs::write(&path, format!("{head}{script}\n")).unwrap();
                fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
            }
            std::os::unix::fs::symlink("/usr/bin/ssh-keygen", dir.join("bin/ssh-keygen")).unwrap();
            let host = dir.join("host");
            let made = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
                .arg(&host)
                .status();
            assert!(made.unwrap().success());
            let key = fs::read_to_string(dir.join("host.pub")).unwrap();
            let known = fleet.join("known_hosts");
            let all = fs::read_to_string(&known).unwrap_or_default();
            fs::write(&known, format!("{all}[{}]:8100 {key}", address(name))).unwrap();
            // SAFETY: neither has preconditions.
            let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
            for (file, content) in [
                ("proc/cmdline", "quiet"),
                ("proc/sys/kernel/random/boot_id", "boot-1\n"),
                ("proc/uptime", "1 1"),
                ("log", ""),
                ("rules", ""),
                ("passwd", &format!("user:x:{uid}:{gid}::/:/bin/sh\n")),
                ("group", &format!("user:x:{gid}:\n")),
                ("sessions/3", "Class=user\nService=login\nSeat=seat0\nUser=0\nType=tty\n"),
                ("sessions/4", "Class=user\nService=greetd\nSeat=seat0\nUser=77\nType=wayland\n"),
                ("sessions/5", "Class=user\nService=mios-remote-login\nSeat=\nUser=77\nType=tty\nLockedHint=yes\n"),
            ] {
                fs::write(dir.join(file), content).unwrap();
            }
            let mut node = Node {
                dir,
                now: uptime,
                watch: Watch::default(),
            };
            node.start(name, keys);
            node
        }

        fn start(&mut self, name: &str, keys: &str) {
            self.here();
            let mut s = settings(&config(&self.dir, keys), Some(rules()), false).unwrap();
            s.fido2 = credential();
            self.watch = Watch::new(s, name.into(), self.now).unwrap();
        }

        fn here(&self) {
            let dir = self.dir.display();
            UNDER.set((dir.to_string(), format!("{dir}/bin")));
        }

        fn plug(&self, keys: &str) {
            let mut devices =
                "1: allow id 1d6b:0002 serial \"\" hash \"H=\" with-interface 09:00:00\n"
                    .to_owned();
            for (key, device) in [("stick", STICK), ("fido2", FIDO)] {
                if keys.contains(key) {
                    devices.push_str(&format!("{}: {device}\n", devices.len()));
                }
            }
            fs::write(self.dir.join("devices"), devices).unwrap();
            for flag in ["down", "clone"] {
                let _ = fs::remove_file(self.dir.join(flag));
                if keys.contains(flag) {
                    fs::write(self.dir.join(flag), "").unwrap();
                }
            }
        }

        fn noted(&self, text: &str) -> bool {
            self.watch.notes.iter().any(|note| note.contains(text))
        }

        /// Off, and started again.
        fn reboot(&mut self, name: &str, keys: &str) {
            fs::write(self.dir.join("proc/sys/kernel/random/boot_id"), "boot-2").unwrap();
            self.now = 20.0;
            self.start(name, keys);
        }

        fn count(&self, line: &str) -> usize {
            fs::read_to_string(self.dir.join("log"))
                .unwrap()
                .matches(line)
                .count()
        }

        fn offs(&self) -> usize {
            self.count("systemctl poweroff") + self.count("shutdown.exe /s /t 60")
        }
    }

    /// Every clock moves first, so a peer's uptime is its current time when read; then each machine looks.
    fn advance(nodes: &mut [&mut Node], seconds: f64, step: f64) {
        for _ in 0..(seconds / step).round() as usize {
            for node in nodes.iter_mut() {
                node.now += step;
                fs::write(
                    node.dir.join("proc/uptime"),
                    format!("{:.2} 0.00\n", node.now),
                )
                .unwrap();
            }
            for node in nodes.iter_mut() {
                node.here();
                node.watch.tick(node.now).unwrap();
            }
        }
    }

    fn address(name: &str) -> String {
        let last = name.bytes().last().unwrap();
        format!("100.64.0.{last}")
    }

    fn rules() -> [String; 2] {
        [FIDO_RULE.into(), STICK_RULE.into()]
    }

    fn credential() -> Credential {
        Credential {
            usb_rule: String::new(),
            credential_id: STANDARD.encode("credential"),
            public_key: STANDARD.encode("key"),
        }
    }

    fn shipped(path: &str) -> String {
        let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        fs::read_to_string(Path::new(repo).join(path)).unwrap()
    }

    /// The shipped settings with `keys` over [security.keys].
    fn config(dir: &Path, keys: &str) -> Value {
        static SHIPPED: LazyLock<Value> = LazyLock::new(|| {
            let shipped: toml::Table = shipped("usr/share/mios/mios.toml").parse().unwrap();
            let kept = shipped.into_iter().filter(|(name, _)| name == "security");
            Value::Table(kept.collect())
        });
        let mut config = SHIPPED.clone();
        let over = format!(
            r#"
            identity.username = "user"
            ports.ssh = 8100
            terminal.sessions.known_hosts_file = "{dir}/../known_hosts"
            ssh.host_ca.host_key_file = "{dir}/host.pub"
            recipes.lock-screen.windows = "{dir}/bin/rundll32.exe user32.dll,LockWorkStation"
            recipes.shutdown.windows = "{dir}/bin/shutdown.exe /s /t {{delay_sec}}"
            recipes.run-powershell.windows = "{dir}/bin/powershell.exe -Command {{cmd}}"
            [security.keys]
            {fido2}
            {keys}"#,
            dir = dir.display(),
            fido2 = if keys.contains("fido2") {
                String::new()
            } else {
                let Credential {
                    credential_id,
                    public_key,
                    ..
                } = credential();
                format!("fido2 = {{ credential_id = \"{credential_id}\", public_key = \"{public_key}\" }}")
            },
        );
        deep_merge(&mut config, Value::Table(over.parse().unwrap()));
        config
    }

    #[test]
    fn odd_settings_rules_and_devices_are_refused_and_every_failure_is_said() {
        // The service runs in a process of its own: signals and settings files are the whole process's.
        if let Ok(dir) = std::env::var("MIOS_TEST_ROOT") {
            UNDER.set((dir.clone(), format!("{dir}/bin")));
            let args = std::env::var("MIOS_TEST_ARGS").unwrap();
            let args: Vec<String> = args.split(' ').map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let dir = Path::new("/x");
        let vendor = config(dir, "");
        let vendor = vendor["security"]["keys"].as_table().unwrap().clone();
        let expected = r#"
            mode = "off"
            presence = ["fido2", "stick"]
            machines = []
            witness = true
            removal_grace_min = 15
            mesh_absence_h = 48
            warn_before_min = [1440, 720, 360, 60, 10]
            boot_grace_min = 30
            postpone_h = 24
            exchange_interval_s = 60
            max_record_age_s = 600
            screen_types = ["wayland", "x11", "mir"]
            screen_services = ["greetd", "mios-remote-login"]
            usb_rules_file = "/etc/mios/keys/usb-rules.toml"
        "#;
        let plain = vendor.clone().into_iter().filter(|(_, v)| !v.is_table());
        assert_eq!(
            plain.collect::<toml::Table>(),
            expected.parse::<toml::Table>().unwrap()
        );
        // Every login reads the settings: the presence credential is there, a USB rule never.
        let all: toml::Table = shipped("usr/share/mios/mios.toml").parse().unwrap();
        let empty = "credential_id = \"\"\npublic_key = \"\"";
        assert_eq!(
            all["security"]["keys"]["fido2"],
            Value::Table(empty.parse().unwrap())
        );
        assert!(!vendor.contains_key("stick"));
        // The service ships off, as root, hardened; its group may only list and listen; the NanoKVM stays allowed.
        assert_eq!(
            all["units"]["mios-keys.service"]["enable"].as_bool(),
            Some(false)
        );
        let lines = |path: &str| -> Vec<String> {
            let text = shipped(path);
            let kept = text.lines().map(str::trim).filter(|line| !line.is_empty());
            kept.filter(|line| !line.starts_with('#'))
                .map(str::to_owned)
                .collect()
        };
        let preset = lines("usr/lib/systemd/system-preset/90-mios.preset");
        assert!(preset.contains(&"disable mios-keys.service".into()));
        assert!(!preset.contains(&"enable mios-keys.service".into()));
        let unit = lines("usr/lib/systemd/system/mios-keys.service");
        for row in [
            "ExecStart=/usr/libexec/mios/mios-keys watch",
            // Strict leaves these writable: the records, the status and the login message.
            "ProtectSystem=strict",
            "StateDirectory=mios/key-presence",
            "RuntimeDirectory=mios-keys motd.d",
            "PrivateTmp=yes",
            "NoNewPrivileges=yes",
            "ProtectKernelModules=yes",
            "RestrictRealtime=yes",
        ] {
            assert!(unit.contains(&row.into()), "{row}");
        }
        assert!(!unit.iter().any(|row| row.starts_with("User=")));
        assert_eq!(
            lines("etc/usbguard/IPCAccessControl.d/:mios-keys"),
            ["Devices=list,listen"]
        );
        assert!(lines("etc/usbguard/rules.conf").contains(&"allow id 3346:1009".into()));
        let shell = shipped("usr/share/mios/quickshell/Config.qml");
        assert_eq!(shell.matches("\"KeyWarning.qml\"").count(), 1);

        let shipped = settings(&config(dir, ""), Some(rules()), false).unwrap();
        assert_eq!(
            (shipped.mode.as_str(), shipped.warn_from()),
            ("off", 1440.0 * 60.0)
        );
        for (keys, usb_rules) in [
            ("mode = \"maybe\"", rules()),
            ("presence = []", rules()),
            ("presence = [\"phone\"]", rules()),
            ("removal_grace_min = 0", rules()),
            ("removal_grace_min = 2", rules()),
            ("removal_grace_min = -5", rules()),
            ("warn_before_min = [3000]", rules()),
            ("max_record_age_s = 60", rules()),
            ("witness = \"no\"", rules()),
            ("machines = [\"Bad Name\"]", rules()),
            ("exchange_interval_s = 1.5", rules()),
            ("screen_types = \"wayland\"", rules()),
            ("screen_services = [\"Bad Name\"]", rules()),
            ("usb_rules_file = \"keys.toml\"", rules()),
            ("", [FIDO_RULE.into(), "allow with-interface 08:*:*".into()]),
            ("", [STICK_RULE.into(), String::new()]),
            (
                "fido2 = { credential_id = \"\", public_key = \"\" }",
                rules(),
            ),
            (
                "fido2 = { credential_id = \"?\", public_key = \"?\" }",
                rules(),
            ),
            // Every login reads the settings, so the serial never belongs there.
            (
                "stick = { usb_rule = 'allow id 0781:5581' }",
                Default::default(),
            ),
            (
                "fido2 = { usb_rule = 'allow id 1050:0407', credential_id = \"YQ==\", public_key = \"YQ==\" }",
                Default::default(),
            ),
        ] {
            // Refused, and the owner is told which setting it is.
            let why = settings(&config(dir, keys), Some(usb_rules), false).err();
            let name = keys.split(' ').next().unwrap();
            assert!(
                why.as_ref().is_some_and(|why| why.contains(name)),
                "{keys}: {why:?}"
            );
            if keys.contains("usb_rule =") {
                assert!(why.unwrap().contains("/etc/mios/keys/usb-rules.toml"));
            }
        }
        assert!(settings(&Value::Table(toml::Table::new()), Some(rules()), false).is_err());

        let devices = list_devices(&format!(
            "5: {STICK}\n6: {FIDO}\n7: allow id 0781:5581 if localtime(00:00)\n"
        ));
        let numbers: Vec<_> = devices.keys().map(String::as_str).collect();
        assert_eq!(numbers, ["5", "6"]);
        assert_eq!(exact_rule(&devices["5"], "stick"), STICK_RULE);
        assert_eq!(exact_rule(&devices["6"], "fido2"), FIDO_RULE);
        let enrolled = parse_rule(STICK_RULE).unwrap();
        assert!(same_device(&devices["5"], &enrolled));
        let other = Rule::from_iter(
            devices["5"]
                .clone()
                .into_iter()
                .chain([("hash".into(), "\"X\"".into())]),
        );
        assert!(!same_device(&other, &enrolled));

        let file = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(
            read_usb_rules(&file.path().with_extension("missing")),
            Ok(Default::default())
        );
        for (mode, content, found) in [
            (
                0o640,
                format!("[stick]\nusb_rule = {STICK_RULE:?}\n"),
                Some(STICK_RULE),
            ),
            (0o660, String::new(), None),
            (0o646, String::new(), None),
            (0o640, "[stick\n".into(), None),
            (0o640, "[stick]\nusb_rule = 5\n".into(), None),
        ] {
            fs::write(file.path(), content).unwrap();
            fs::set_permissions(file.path(), Permissions::from_mode(mode)).unwrap();
            let read = read_usb_rules(file.path()).ok();
            assert_eq!(
                read.as_ref().map(|rules| rules[1].as_str()),
                found,
                "{mode:o}"
            );
        }
        for (args, code) in [
            (&["bogus"][..], 2),
            (&["enrol", "phone"], 2),
            (&["cancel"], 1),
            (&["records"], 1),
        ] {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(main(&args), code, "{args:?}");
        }
        keys_are_enrolled_for_the_owner_alone();
        the_service_says_when_it_is_not_running();
    }

    fn keys_are_enrolled_for_the_owner_alone() {
        let folder = tempfile::tempdir().unwrap();
        let node = Node::new(folder.path(), "mios-a", 2100.0, "");
        // The owner's group counts only when no other account is in it.
        for (passwd, group, private) in [
            ("user:x:1000:50::/:/bin/sh\n", "g:x:50:\n", Some(50)),
            ("user:x:1000:50::/:/bin/sh\n", "g:x:50:user\n", Some(50)),
            ("user:x:1000:50::/:/bin/sh\n", "g:x:50:guest\n", None),
            (
                "user:x:1000:50::/:/bin/sh\nother:x:1002:50::/:/bin/sh\n",
                "g:x:50:\n",
                None,
            ),
            ("user:x:1000:50::/:/bin/sh\n", "", None),
            ("", "g:x:50:\n", None),
        ] {
            fs::write(node.dir.join("passwd"), passwd).unwrap();
            fs::write(node.dir.join("group"), group).unwrap();
            assert_eq!(private_group("user"), private, "{passwd}{group}");
        }

        // SAFETY: getegid has no preconditions.
        let gid = unsafe { libc::getegid() };
        let (rules_file, settings_file) = (
            node.dir.join("etc/mios/keys/usb-rules.toml"),
            node.dir.join("mios.d/60-mios-keys.toml"),
        );
        let private = format!("user:x:1000:{gid}::/:/bin/sh\n");
        let shared = format!("{private}other:x:1001:{gid}::/:/bin/sh\n");
        fs::write(node.dir.join("group"), format!("user:x:{gid}:\n")).unwrap();
        let enrol = |kind: usize, keys: &str, passwd: &str| {
            fs::write(node.dir.join("passwd"), passwd).unwrap();
            let mut s = settings(&config(&node.dir, keys), None, true)?;
            s.host_d = node.dir.join("mios.d");
            let args = Enrol {
                kind: Some(kind),
                device: Some("5"),
                wait: 0,
                copy: None,
            };
            enrol_key(s, kind, &args)
        };
        let only = |device: &str| {
            let hub = "1: allow id 1d6b:0002 serial \"\" hash \"H=\" with-interface 09:00:00";
            fs::write(node.dir.join("devices"), format!("{hub}\n5: {device}\n")).unwrap();
        };
        let nothing = "fido2 = { credential_id = \"\", public_key = \"\" }";

        // The NanoKVM and a stick without a serial number are never keys.
        for (device, why) in [
            (STICK.replace("0781:5581", NANOKVM), "never a key"),
            (STICK.replace("\"4C53\\\"01\"", "\"\""), "no serial number"),
        ] {
            only(&device);
            assert!(enrol(1, nothing, &private).unwrap_err().contains(why));
            assert_eq!(node.count("append-rule"), 0);
        }
        assert!(!rules_file.exists() && !settings_file.exists());

        // The stick: one exact rule, for the owner's own group only, and never in the settings.
        only(STICK);
        for (passwd, mode) in [(&private, 0o640), (&shared, 0o600)] {
            assert_eq!(enrol(1, nothing, passwd), Ok(()));
            assert_eq!(read_usb_rules(&rules_file).unwrap()[1], STICK_RULE);
            let info = fs::metadata(&rules_file).unwrap();
            assert_eq!((info.mode() & 0o777, info.gid()), (mode, gid));
        }
        assert_eq!(node.count(&format!("usbguard append-rule {STICK_RULE}")), 1);
        assert!(!settings_file.exists());

        // The FIDO2 key: a credential that answers without a touch, in the settings; its rule is not.
        only(FIDO);
        assert_eq!(enrol(0, nothing, &private), Ok(()));
        assert_eq!(node.count("fido2-cred -M -c 2 /dev/hidraw7 es256"), 1);
        assert_eq!(read_usb_rules(&rules_file), Ok(rules()));
        let public = || -> Value {
            let text = fs::read_to_string(&settings_file).unwrap();
            assert!(!text.contains("usb_rule") && !text.contains("4C53"));
            Value::Table(text.parse().unwrap())
        };
        let enrolled = format!(
            "[fido2]\ncredential_id = {:?}\npublic_key = {:?}",
            credential().credential_id,
            credential().public_key
        );
        assert_eq!(
            public()["security"]["keys"],
            Value::Table(enrolled.parse().unwrap())
        );

        // Rules an older enrol left in the host tier: the watch refuses them there, and enrol moves them.
        let old_stick = format!("stick = {{ usb_rule = '{STICK_RULE}' }}");
        let old = format!(
            "fido2 = {{ usb_rule = '{FIDO_RULE}', credential_id = \"YQ==\", public_key = \"YQ==\" }}\n{old_stick}"
        );
        for (keys, moved) in [
            (&old, rules()),
            (&old_stick, [String::new(), STICK_RULE.into()]),
        ] {
            fs::write(&settings_file, format!("[security.keys]\n{keys}\n")).unwrap();
            fs::remove_file(&rules_file).unwrap();
            assert!(settings(&config(&node.dir, keys), None, false).is_err());
            only(STICK);
            assert_eq!(enrol(1, keys, &private), Ok(()));
            assert_eq!(read_usb_rules(&rules_file), Ok(moved));
            public();
        }
        // An empty rule, once the vendor's default, names no device.
        let read = settings(
            &config(&node.dir, "stick = { usb_rule = \"\" }"),
            None,
            false,
        );
        assert_eq!(read.unwrap().rules[1], STICK_RULE);
    }

    fn the_service_says_when_it_is_not_running() {
        let folder = tempfile::tempdir().unwrap();
        let node = Node::new(folder.path(), "mios-a", 5000.0, "");
        node.plug("");
        let path = |file: &str| node.dir.join(file);
        let put = |file: &str, content: &str| {
            // At once: the service may be reading it.
            fs::create_dir_all(path(file).parent().unwrap()).unwrap();
            fs::write(path("new"), content).unwrap();
            fs::set_permissions(path("new"), Permissions::from_mode(0o640)).unwrap();
            fs::rename(path("new"), path(file)).unwrap();
        };
        let vendor = toml::to_string(&config(&node.dir, "mode = \"on\"")).unwrap();
        put("vendor.toml", &vendor);
        let rules = format!("[stick]\nusb_rule = '{STICK_RULE}'\n");
        put("etc/mios/keys/usb-rules.toml", &rules);
        let child = |args: &str| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            let name = "odd_settings_rules_and_devices_are_refused_and_every_failure_is_said";
            command
                .args(["--exact", "--nocapture"])
                .arg(format!("port::mios_keys::tests::{name}"))
                .env_clear()
                .env("PATH", std::env::var("PATH").unwrap())
                .env("MIOS_TEST_ROOT", &node.dir)
                .env("MIOS_VENDOR_TOML", path("vendor.toml"))
                .env("MIOS_VENDOR_TOML_D", path("none"))
                .env("MIOS_HOST_TOML", path("host.toml"))
                .env("MIOS_HOST_TOML_D", path("none"))
                .env("MIOS_TEST_ARGS", args)
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            command
        };
        // Waits for the thing itself, however slow the machine is.
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let begun = Instant::now();
            while !done() {
                assert!(begun.elapsed() < Duration::from_secs(120), "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let status = || {
            let read = fs::read_to_string(path("run/mios-keys/status.json"));
            read.ok().and_then(|text| Json::parse(&text).ok())
        };
        let running =
            |wanted: bool| move |status: &Json| status.get("running") == Some(&Json::Bool(wanted));
        let socket = path("run/mios-keys/control.sock");
        // Asked over the socket, it wakes, whether it can still answer or not.
        let wake = || {
            if let Ok(mut conn) = UnixStream::connect(&socket) {
                let _ = conn.write_all(b"{}");
                let _ = conn.read_to_end(&mut Vec::new());
            }
        };

        let broken = "[security.keys]\nmode = \"whenever\"\n";
        for (host, breaks, code, reason) in [
            (broken, "", 0, "mode must be"),
            ("[security.keys\nmode = \"on\"\n", "", 0, "do not parse"),
            ("", "settings", 0, "mode must be"),
            ("", "clock", 1, "it stopped after an error"),
        ] {
            put("host.toml", host);
            put("proc/uptime", "5000.00 1.00\n");
            let _ = fs::remove_file(path("run/mios-keys/status.json"));
            let mut service = child("watch").spawn().unwrap();
            if host.is_empty() {
                until("runs", &|| status().is_some_and(|s| running(true)(&s)));
                assert!(socket.exists());
            }
            match breaks {
                "settings" => {
                    // Nobody answers a cancel now, so the socket goes: one left waiting there would wake the loop
                    // for ever.
                    put("host.toml", broken);
                    put("proc/uptime", "6000.00 1.00\n");
                    wake();
                    until("the socket is closed", &|| !socket.exists());
                }
                "clock" => {
                    fs::remove_file(path("proc/uptime")).unwrap();
                    wake();
                    until("ended", &|| {
                        fs::read_to_string(path("run/motd.d/50-mios-keys"))
                            .is_ok_and(|motd| motd.contains("after an error"))
                    });
                }
                _ => {}
            }
            until(reason, &|| status().is_some_and(|s| running(false)(&s)));
            let said = status().unwrap();
            let message = string(&said, "message");
            assert!(
                message.contains("Key watch is not running") && message.contains(reason),
                "{message}"
            );
            until("the login text says so", &|| {
                fs::read_to_string(path("run/motd.d/50-mios-keys"))
                    .is_ok_and(|motd| motd.contains("not running"))
            });
            if code == 0 {
                // SAFETY: the child is ours and not yet waited for.
                unsafe { libc::kill(service.id() as i32, libc::SIGTERM) };
            }
            assert_eq!(service.wait().unwrap().code(), Some(code), "{reason}");
            assert_eq!(node.count("systemctl") + node.count("lock-session"), 0);
        }

        // The owner's login sees BitLocker although it may not read the keys' rules.
        fs::create_dir_all(path("proc/sys/fs/binfmt_misc/WSLInterop")).unwrap();
        fs::set_permissions(
            path("etc/mios/keys/usb-rules.toml"),
            Permissions::from_mode(0o666),
        )
        .unwrap();
        put("host.toml", "");
        put(
            "run/mios-keys/status.json",
            "{\"running\": true, \"mode\": \"on\"}",
        );
        let done = child("status --bitlocker").output().unwrap();
        let said = String::from_utf8(done.stdout).unwrap();
        assert!(said.contains("BitLocker: unknown ('')"), "{said}");
    }

    #[test]
    fn the_watch_locks_and_powers_off_only_as_the_rules_say() {
        std::thread::scope(|scope| {
            for part in [
                one_machine_follows_the_table,
                screens_only_are_locked_or_ended,
                the_count_survives_and_warns_first,
                the_mesh_loses_its_key,
                odd_records_stop_no_removal,
                machines_answer_each_other,
            ] {
                scope.spawn(part);
            }
        });
    }

    // Machines on the mesh, which take only signed and fresh records of each other.
    const KEYS: &str = "mode = \"on\"\nmachines = [\"mios-a\", \"mios-b\", \"mios-c\", \"vm\"]\nmesh_absence_h = 3\nwarn_before_min = [60, 10]\nexchange_interval_s = 300\nmax_record_age_s = 900\npostpone_h = 2\n";
    const ON: &str = "mode = \"on\"";

    fn machines(fleet: &Path) -> [Node; 3] {
        ["mios-a", "mios-b", "mios-c"].map(|name| {
            let peers: Vec<Json> = ["mios-a", "mios-b", "mios-c", "vm"]
                .iter()
                .filter(|peer| **peer != name)
                .map(|name| peer(name, "9"))
                .collect();
            let peers = peers
                .into_iter()
                .enumerate()
                .map(|(i, peer)| (i.to_string(), peer))
                .collect();
            let status = dict([("Self", peer(name, "9")), ("Peer", Json::Dict(peers))]);
            let node = Node::new(fleet, name, 2100.0, KEYS);
            fs::write(node.dir.join("tailscale.json"), status.dumps(false, true)).unwrap();
            node.plug("");
            node
        })
    }

    fn one_machine_follows_the_table() {
        type Case<'a> = (
            &'a str,
            &'a str,
            &'a str,
            f64,
            &'a [(f64, &'a str)],
            [usize; 4],
        );
        // name, settings, kernel command line, uptime, (seconds, keys plugged in at their end),
        // [lock-session, lock-sessions, terminate-session, poweroff]
        let cases: &[Case] = &[
            (
                "removed",
                ON,
                "",
                2100.0,
                &[
                    (5.0, "stick fido2"),
                    (5.0, "fido2"),
                    (5.0, ""),
                    (25.0, ""),
                    (840.0, ""),
                ],
                [1, 0, 1, 0],
            ),
            (
                "not back",
                ON,
                "",
                2100.0,
                &[(5.0, "stick"), (5.0, ""), (900.0, ""), (5.0, "")],
                [1, 0, 1, 1],
            ),
            (
                "came back",
                ON,
                "",
                2100.0,
                &[
                    (5.0, "stick"),
                    (5.0, ""),
                    (450.0, "stick"),
                    (900.0, "stick"),
                ],
                [1, 0, 1, 0],
            ),
            (
                "never there",
                ON,
                "",
                2100.0,
                &[(5.0, ""), (2000.0, "")],
                [0, 0, 0, 0],
            ),
            (
                "dry run",
                "mode = \"dry-run\"",
                "",
                2100.0,
                &[(5.0, "stick"), (5.0, ""), (1000.0, "")],
                [0, 0, 0, 0],
            ),
            (
                "dry run of 48 hours",
                "mode = \"dry-run\"",
                "",
                2100.0,
                &[(5.0, ""), (176_400.0, ""), (600.0, "")],
                [0, 0, 0, 0],
            ),
            // The silent question cannot be asked: not counted, and no crash.
            (
                "no fido2 tool",
                ON,
                "",
                2100.0,
                &[(5.0, "fido2 toolless"), (5.0, ""), (1000.0, "")],
                [0, 0, 0, 0],
            ),
            (
                "kernel switch",
                ON,
                "x mios.keys=off",
                2100.0,
                &[(5.0, "stick"), (5.0, ""), (1000.0, "")],
                [0, 0, 0, 0],
            ),
            (
                "boot grace",
                ON,
                "",
                60.0,
                &[(5.0, "stick"), (5.0, ""), (1000.0, "")],
                [1, 0, 1, 0],
            ),
            (
                "boot grace over",
                ON,
                "",
                60.0,
                &[(5.0, "stick"), (5.0, ""), (1000.0, ""), (800.0, "")],
                [1, 0, 1, 1],
            ),
            (
                "usbguard down",
                ON,
                "",
                2100.0,
                &[
                    (5.0, "stick"),
                    (5.0, "down"),
                    (1000.0, "down"),
                    (5.0, "down"),
                ],
                [0, 0, 0, 0],
            ),
            (
                "copied usb identity",
                ON,
                "",
                2100.0,
                &[(5.0, "fido2 clone"), (5.0, ""), (1000.0, "")],
                [0, 0, 0, 0],
            ),
            (
                "busy once",
                ON,
                "",
                2100.0,
                &[(5.0, "fido2 clone"), (60.0, "fido2"), (5.0, ""), (5.0, "")],
                [1, 0, 0, 0],
            ),
            (
                "clock goes back",
                ON,
                "",
                2100.0,
                &[(5.0, ""), (-500.0, "")],
                [0, 0, 0, 0],
            ),
            // The last warning is always shown for its full time.
            (
                "49 hours at once",
                ON,
                "",
                2100.0,
                &[(5.0, ""), (176_400.0, ""), (570.0, "")],
                [0, 0, 0, 0],
            ),
            (
                "48-hour rule",
                ON,
                "",
                2100.0,
                &[(5.0, ""), (176_400.0, ""), (600.0, "")],
                [0, 0, 0, 1],
            ),
            (
                "logind silent",
                ON,
                "",
                2100.0,
                &[(5.0, "stick"), (5.0, "no session")],
                [0, 1, 0, 0],
            ),
        ];
        let folder = tempfile::tempdir().unwrap();
        for (name, keys, cmdline, uptime, steps, wanted) in cases {
            let mut node = Node::new(
                &folder.path().join(name.replace(' ', "-")),
                "mios-a",
                *uptime,
                keys,
            );
            fs::write(node.dir.join("proc/cmdline"), cmdline).unwrap();
            for (seconds, plugged) in *steps {
                node.plug(plugged);
                if plugged.contains("toolless") {
                    fs::remove_file(node.dir.join("bin/fido2-assert")).unwrap();
                }
                if *plugged == "no session" {
                    fs::write(
                        node.dir.join("bin/loginctl"),
                        "#!/bin/sh\necho \"loginctl $*\" >> ${0%/bin/*}/log\nexit 1",
                    )
                    .unwrap();
                }
                advance(&mut [&mut node], *seconds, *seconds);
            }
            let did = [
                "lock-session 4",
                "lock-sessions",
                "terminate-session 4",
                "systemctl poweroff",
            ];
            assert_eq!(
                did.map(|line| node.count(line)),
                *wanted,
                "{name}: {:?}",
                node.watch.notes
            );
            for spared in [
                "lock-session 3",
                "lock-session 5",
                "terminate-session 3",
                "terminate-session 5",
            ] {
                assert_eq!(node.count(spared), 0, "{name}: {spared}");
            }
            let status = node.watch.status(node.now);
            assert_eq!(
                truth(status.get("running")),
                *name != "usbguard down",
                "{name}"
            );
            // Hours pass here in milliseconds of the wall clock: only the boot clock counts.
            let noted = match *name {
                "dry run" => &[
                    "would lock every screen now",
                    "would power off now (key removed",
                ][..],
                "dry run of 48 hours" => &["would power off now (48-hour rule"],
                "copied usb identity" => &["does not answer with its presence credential"],
                _ => &[],
            };
            for note in noted {
                assert!(node.noted(note), "{name}: {:?}", node.watch.notes);
            }
            let message = string(&status, "message");
            assert_eq!(
                message.contains("Key watch is not running"),
                *name == "usbguard down",
                "{name}"
            );
            assert!(*name != "dry run of 48 hours" || message.starts_with("No trusted key seen"));
            match *name {
                // Counted from the answer it gave when it was asked again.
                "busy once" => assert_eq!(node.watch.count, 10.0),
                "clock goes back" => assert_eq!(node.watch.count, 5.0),
                _ => {}
            }
            // Only what the watch may start: it never changes USB rules, and only ever powers off.
            for line in fs::read_to_string(node.dir.join("log")).unwrap().lines() {
                let allowed = [
                    "usbguard list-devices",
                    "loginctl ",
                    "systemctl poweroff",
                    "wall ",
                ];
                assert!(
                    allowed.iter().any(|it| line.starts_with(it)),
                    "{name}: {line}"
                );
            }
        }
        // A program that does not end in time is not a crash either.
        let node = Node::new(&folder.path().join("slow"), "mios-a", 2100.0, ON);
        assert_eq!(run(&["usbguard", "watch"], "", 0), None);
        drop(node);
    }

    fn screens_only_are_locked_or_ended() {
        // Every kind of session: only an open screen is asked to lock, and ended when it does not. The program names,
        // user and type are logind's; greetd's autologin does not name its type.
        let folder = tempfile::tempdir().unwrap();
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let mut node = Node::new(&folder.path().join("sessions"), "mios-a", 2100.0, ON);
        let locker = |node: &Node, pid: u32, cgroup: &str, environ: &str| {
            let proc = node.dir.join(format!("proc/{pid}"));
            fs::create_dir(&proc).unwrap();
            for (file, content) in [
                ("comm", "hyprlock\n"),
                ("cgroup", cgroup),
                ("environ", environ),
            ] {
                fs::write(proc.join(file), content).unwrap();
            }
        };
        for (sid, class, service, locked, seat, kind) in [
            ("2", "user", "greetd", "yes", "seat0", "wayland"),
            ("3", "user", "login", "no", "seat0", "tty"),
            ("4", "user", "greetd", "no", "seat0", "wayland"),
            ("5", "user", "cockpit", "no", "", "web"),
            ("6", "user", "mios-remote-login", "no", "", "tty"),
            ("7", "user", "mios-remote-login", "no", "", "tty"),
            ("8", "user", "mios-remote-login", "no", "", "tty"),
            ("9", "user", "sshd", "no", "", "tty"),
            ("c1", "greeter", "greetd", "no", "seat0", "wayland"),
            ("10", "user", "greetd", "no", "seat0", "tty"),
        ] {
            let user = if class == "user" { me } else { 980 };
            let session = format!(
                "Class={class}\nService={service}\nLockedHint={locked}\nSeat={seat}\nUser={user}\nType={kind}\n"
            );
            fs::write(node.dir.join("sessions").join(sid), session).unwrap();
        }
        // Remote desktop 6 is locked already, which says nothing about the same login's desktop on the seat.
        let scope = format!("0::/user.slice/user-{me}.slice/session-6.scope\n");
        locker(&node, 60, &scope, "");
        let asked = |node: &Node, what: &str| {
            let log = fs::read_to_string(node.dir.join("log")).unwrap();
            let lines = log.lines().filter_map(|line| line.strip_prefix(what));
            BTreeSet::from_iter(lines.map(str::to_owned))
        };
        let set = |sids: &[&str]| BTreeSet::from_iter(sids.iter().map(|sid| sid.to_string()));
        for keys in ["stick fido2", "fido2", ""] {
            assert_eq!(asked(&node, "loginctl lock-session "), set(&[]));
            node.plug(keys);
            advance(&mut [&mut node], 5.0, 5.0);
        }
        assert_eq!(
            asked(&node, "loginctl lock-session "),
            set(&["4", "7", "8", "10"])
        );
        // The desktop on the seat and remote desktop 8 lock now.
        locker(&node, 61, "", "");
        locker(&node, 62, "", "HOME=/home/user\0XDG_SESSION_ID=8\0");
        advance(&mut [&mut node], 30.0, 5.0);
        assert_eq!(asked(&node, "loginctl terminate-session "), set(&["7"]));
        advance(&mut [&mut node], 840.0, 60.0);
        assert_eq!(asked(&node, "loginctl terminate-session "), set(&["7"]));
        assert_eq!(node.offs(), 0);
        advance(&mut [&mut node], 60.0, 60.0);
        assert_eq!(node.offs(), 1);

        // A session logind cannot describe might be the desktop: every session is asked to lock, and one it can
        // describe that did not lock is still ended.
        let mut node = Node::new(&folder.path().join("undescribed"), "mios-a", 2100.0, ON);
        fs::remove_file(node.dir.join("sessions/4")).unwrap();
        std::os::unix::fs::symlink("/nonexistent", node.dir.join("sessions/4")).unwrap();
        let remote =
            "Class=user\nService=mios-remote-login\nLockedHint=no\nSeat=\nUser=77\nType=tty\n";
        fs::write(node.dir.join("sessions/7"), remote).unwrap();
        for (keys, seconds) in [("stick", 5.0), ("", 5.0), ("", 30.0)] {
            node.plug(keys);
            advance(&mut [&mut node], seconds, 5.0);
        }
        assert_eq!(node.count("loginctl lock-sessions"), 1);
        assert_eq!(asked(&node, "loginctl terminate-session "), set(&["7"]));
    }

    fn the_count_survives_and_warns_first() {
        // The count goes on after a restart, with the time in between, and after a reboot without it.
        let folder = tempfile::tempdir().unwrap();
        let mut node = Node::new(&folder.path().join("restart"), "mios-a", 2100.0, "");
        node.plug("");
        advance(&mut [&mut node], 3600.0, 600.0);
        node.watch.save(node.now).unwrap();
        node.now += 120.0;
        node.start("mios-a", "");
        assert_eq!(node.watch.count, 3720.0);
        node.watch.save(node.now).unwrap();
        node.reboot("mios-a", "");
        assert_eq!(node.watch.count, 3720.0);
        for saved in ["{\"count\": \"NaN\"", "{\"count\": \"NaN\"}", ""] {
            fs::write(at(STATE), saved).unwrap();
            node.start("mios-a", "");
            assert_eq!(node.watch.count, 0.0, "{saved}");
        }

        // A lone machine warns at every step and powers off after 48 hours, not before.
        let mut node = Node::new(&folder.path().join("lone"), "mios-a", 2100.0, ON);
        node.plug("");
        for (seconds, step, warnings, offs) in [
            (172_800.0 - 1500.0, 5710.0, 4, 0),
            (1500.0 - 60.0, 60.0, 5, 0),
            (720.0, 60.0, 5, 1),
        ] {
            advance(&mut [&mut node], seconds, step);
            assert_eq!(
                (node.count("no trusted key seen for"), node.offs()),
                (warnings, offs)
            );
        }
        // A removal shutdown late in the count gives the next start no postpone.
        let mut node = Node::new(&folder.path().join("late"), "mios-a", 2100.0, ON);
        for (keys, seconds) in [("stick", 5.0), ("", 5.0), ("", 169_200.0)] {
            node.plug(keys);
            advance(&mut [&mut node], seconds, seconds);
        }
        assert_eq!(node.offs(), 1);
        let count = node.watch.count;
        node.reboot("mios-a", ON);
        assert_eq!(node.watch.count, count);

        // A running lock screen counts only for its own session, or for its login's seat when it names none.
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let scope = |path: &str| format!("0::/user.slice/user-{uid}.slice/{path}.scope\n");
        for (user, cgroup, environ, asked) in [
            (uid, scope("session-4"), "", 0),
            (uid, scope("session-9"), "", 1),
            (uid, scope("user@.service/app.slice/session-9"), "", 0),
            (uid, String::new(), "A=b\0XDG_SESSION_ID=4\0", 0),
            (uid, String::new(), "XDG_SESSION_ID=9", 1),
            (uid + 1, String::new(), "XDG_SESSION_ID=4", 1),
            (uid + 1, scope("session-4"), "", 1),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let mut node = Node::new(folder.path(), "mios-a", 2100.0, ON);
            let session = format!("Class=user\nService=greetd\nSeat=seat0\nUser={user}\n");
            fs::create_dir(node.dir.join("proc/50")).unwrap();
            for (file, content) in [
                ("sessions/4", session.as_str()),
                ("proc/50/comm", "hyprlock\n"),
                ("proc/50/cgroup", &cgroup),
                ("proc/50/environ", environ),
            ] {
                fs::write(node.dir.join(file), content).unwrap();
            }
            for keys in ["stick", ""] {
                node.plug(keys);
                advance(&mut [&mut node], 5.0, 5.0);
            }
            assert_eq!(
                node.count("lock-session 4"),
                asked,
                "{user} {cgroup}{environ}"
            );
        }
        // After the shutdown by the 48-hour rule, a start without a key gets postpone_h.
        let mut node = Node::new(&folder.path().join("again"), "mios-a", 2100.0, ON);
        node.plug("");
        advance(&mut [&mut node], 177_000.0, 88_500.0);
        advance(&mut [&mut node], 600.0, 600.0);
        assert_eq!(node.offs(), 1);
        node.reboot("mios-a", ON);
        assert_eq!(node.watch.count, 24.0 * 3600.0);
        assert!(node.noted("no shutdown for 24 h"));
        advance(&mut [&mut node], 85_500.0, 8550.0);
        assert_eq!(node.offs(), 1);
        // Then the rule holds again, with its last warning first.
        advance(&mut [&mut node], 1800.0, 60.0);
        assert_eq!(node.offs(), 2);
        // A restart past the removal deadline leaves time for a cancel first.
        node.watch.removal = Some(30.0);
        node.watch.save(20.0).unwrap();
        node.now = 5000.0;
        node.start("mios-a", ON);
        assert_eq!(node.watch.removal, Some(5180.0));
        assert_eq!(node.count("the key watch is running again"), 1);
        advance(&mut [&mut node], 175.0, 25.0);
        assert_eq!(node.offs(), 2);
        advance(&mut [&mut node], 5.0, 5.0);
        assert_eq!(node.offs(), 3);
        // A postpone means postpone_h from now, and never less than was left.
        const SHORT: &str =
            "mode = \"on\"\nmesh_absence_h = 3\nwarn_before_min = [60, 10]\npostpone_h = 2\n";
        let mut node = Node::new(&folder.path().join("postpone"), "mios-a", 2100.0, SHORT);
        node.plug("");
        for (seconds, count) in [(1800.0, 1800.0), (3600.0, 3600.0)] {
            advance(&mut [&mut node], seconds, 600.0);
            let postpone = dict([("postpone", Json::Bool(true))]);
            node.watch.request(&postpone, "user", node.now).unwrap();
            assert_eq!(node.watch.count, count);
        }
    }

    fn the_mesh_loses_its_key() {
        // The key is in a machine that goes off: it counts as not seen, and the others say where it was.
        let folder = tempfile::tempdir().unwrap();
        let [mut a, mut b, mut c] = machines(folder.path());
        b.plug("stick");
        advance(&mut [&mut a, &mut b, &mut c], 3600.0, 300.0);
        fs::write(b.dir.join("off"), "").unwrap();
        advance(&mut [&mut a, &mut c], 3600.0, 300.0);
        assert!((a.watch.count - 3600.0).abs() <= 300.0, "{}", a.watch.count);
        let last_on = a.watch.last_on();
        assert!(
            last_on.contains("(last on mios-b, which has not answered since"),
            "{last_on}"
        );
        advance(&mut [&mut a, &mut c], 10_800.0, 300.0);
        assert_eq!([a.offs(), b.offs(), c.offs()], [1, 0, 1]);
        // What the others can read names no USB device and no password; the presence credential is not a secret.
        let record =
            fs::read_to_string(a.dir.join("var/lib/mios/key-presence/record.json")).unwrap();
        for secret in ["4C53", "SSS=", "FFF=", "password"] {
            assert!(!record.contains(secret), "{secret}");
        }
        assert!(record.contains(&credential().credential_id));

        // A machine that hears nobody powers off alone.
        let folder = tempfile::tempdir().unwrap();
        let [mut a, mut b, mut c] = machines(folder.path());
        b.plug("stick");
        fs::remove_file(a.dir.join("tailscale.json")).unwrap();
        advance(&mut [&mut a, &mut b, &mut c], 11_700.0, 300.0);
        assert_eq!([a.offs(), b.offs(), c.offs()], [1, 0, 0]);
        assert!(c.watch.count <= 300.0, "{}", c.watch.count);

        // With no key anywhere every machine powers off at the limit, not before.
        let folder = tempfile::tempdir().unwrap();
        let [mut a, mut b, mut c] = machines(folder.path());
        for (seconds, step, offs) in [(10_200.0, 600.0, 0), (480.0, 480.0, 0), (900.0, 300.0, 1)] {
            advance(&mut [&mut a, &mut b, &mut c], seconds, step);
            assert_eq!([a.offs(), b.offs(), c.offs()], [offs; 3]);
        }
    }

    fn odd_records_stop_no_removal() {
        // Neither an old cancel nor one its machine did not sign stops a removal; a record from before its machine
        // last started is not read with the new clock.
        let folder = tempfile::tempdir().unwrap();
        let [mut a, mut b, mut c] = machines(folder.path());
        c.here();
        c.watch.request(&dict([]), "user", c.now).unwrap();
        advance(&mut [&mut a, &mut b, &mut c], 300.0, 300.0);
        assert_eq!(a.watch.applied.len(), 1);
        for keys in ["stick", ""] {
            a.plug(keys);
            advance(&mut [&mut a, &mut b, &mut c], 5.0, 5.0);
        }
        let record = b.dir.join("var/lib/mios/key-presence/record.json");
        let real = fs::read_to_string(&record).unwrap();
        let cancel = dict([
            ("id", text("1111111111111111")),
            ("kind", text("cancel")),
            ("target", text("*")),
            ("by", text("x")),
        ]);
        fs::write(c.dir.join("off"), "").unwrap();
        plant(&record, &real, "events", Json::List(vec![cancel]), &c);
        let before = a.watch.count;
        advance(&mut [&mut a], 600.0, 300.0);
        assert!(a
            .watch
            .refused
            .iter()
            .any(|why| why.starts_with("mios-b: not signed")));
        fs::write(&record, real).unwrap();
        fs::write(b.dir.join("proc/sys/kernel/random/boot_id"), "boot-2\n").unwrap();
        fs::write(b.dir.join("proc/uptime"), "5.00 0.00\n").unwrap();
        advance(&mut [&mut a], 360.0, 180.0);
        let old = "mios-b: written before the machine last started";
        assert!(
            a.watch.refused.iter().any(|why| why.starts_with(old)),
            "{:?}",
            a.watch.refused
        );
        assert!(a.watch.count > before);
        assert_eq!(a.offs(), 1);
    }

    fn machines_answer_each_other() {
        let folder = tempfile::tempdir().unwrap();
        let fleet = folder.path();
        let [mut a, mut b, mut c] = machines(fleet);
        // A record the Python program wrote is taken.
        let vm = fleet.join(address("vm"));
        fs::create_dir_all(vm.join("var/lib/mios/key-presence")).unwrap();
        fs::create_dir_all(vm.join("proc/sys/kernel/random")).unwrap();
        fs::write(
            vm.join("var/lib/mios/key-presence/record.json"),
            PEER_RECORD,
        )
        .unwrap();
        fs::write(vm.join("proc/uptime"), "2100.00 1.00\n").unwrap();
        fs::write(vm.join("proc/sys/kernel/random/boot_id"), "boot-1\n").unwrap();
        let known = fs::read_to_string(fleet.join("known_hosts")).unwrap();
        fs::write(
            fleet.join("known_hosts"),
            format!("{known}[{}]:8100 {PEER_KEY}\n", address("vm")),
        )
        .unwrap();
        a.here();
        let (record, age) = peer_record(&a.watch.s, "vm", &address("vm")).unwrap();
        assert_eq!((number(record.get("count")), age), (Some(1010.0), 14.0));
        // Its keys are copied from there, but not once the record is too old.
        let copy = |uptime: &str| {
            fs::write(vm.join("proc/uptime"), uptime).unwrap();
            let mut s = settings(&config(&a.dir, KEYS), None, true).unwrap();
            (s.host_d, s.fido2) = (a.dir.join("mios.d"), Credential::default());
            enrol_copy(s, "vm")
        };
        let theirs =
            format!("[stick]\nusb_rule = '{STICK_RULE}'\n[fido2]\nusb_rule = '{FIDO_RULE}'\n");
        let (rules_file, settings_file) = (
            a.dir.join("etc/mios/keys/usb-rules.toml"),
            a.dir.join("mios.d/60-mios-keys.toml"),
        );
        fs::create_dir_all(vm.join("etc/mios/keys")).unwrap();
        fs::write(vm.join("etc/mios/keys/usb-rules.toml"), theirs).unwrap();
        assert!(copy("4000.00 1.00\n")
            .unwrap_err()
            .contains("old by its own clock"));
        assert!(!rules_file.exists() && !settings_file.exists());
        assert_eq!(copy("2100.00 1.00\n"), Ok(()));
        assert_eq!(read_usb_rules(&rules_file), Ok(rules()));
        // For root the fake owner is root, who never gets a group's rights.
        // SAFETY: geteuid has no preconditions.
        let private = if unsafe { libc::geteuid() } == 0 {
            0o600
        } else {
            0o640
        };
        assert_eq!(fs::metadata(&rules_file).unwrap().mode() & 0o777, private);
        let public = fs::read_to_string(&settings_file).unwrap();
        assert!(
            public.contains("Y3JlZGVudGlhbC1vZi10aGUtb3duZXI=") && !public.contains("usb_rule")
        );
        // A key only this machine has stays enrolled.
        let theirs = format!("[stick]\nusb_rule = '{STICK_RULE}'\n");
        fs::write(vm.join("etc/mios/keys/usb-rules.toml"), theirs).unwrap();
        assert_eq!(copy("2100.00 1.00\n"), Ok(()));
        assert_eq!(read_usb_rules(&rules_file), Ok(rules()));
        fs::write(vm.join("off"), "").unwrap();

        // News of a key spreads; once its machine is off, it counts as not seen.
        b.plug("stick");
        advance(&mut [&mut a, &mut b, &mut c], 1200.0, 300.0);
        assert!(
            a.watch.count < 900.0 && c.watch.count < 900.0,
            "{:?}",
            a.watch.refused
        );
        assert_eq!(a.watch.seen_on, "mios-b");

        // Whatever is planted as mios-b's record, the count of mios-a goes on.
        let path = b.dir.join("var/lib/mios/key-presence/record.json");
        let real = fs::read_to_string(&path).unwrap();
        let now = b.now;
        let events = Json::List(vec![
            dict([
                ("id", text("1111111111111111")),
                ("kind", text("postpone"))
            ]);
            40
        ]);
        for (key, value, signer, why) in [
            (
                "keyed",
                Json::Bool(true),
                &a,
                "not signed with the SSH host key",
            ),
            ("machine", text("mios-c"), &b, "signed for \"mios-c\""),
            (
                "uptime",
                Json::Float(now - 1000.0),
                &b,
                "old by its own clock",
            ),
            (
                "uptime",
                Json::Float(now + 1000.0),
                &b,
                "old by its own clock",
            ),
            (
                "boot_id",
                text("boot-0"),
                &b,
                "written before the machine last started",
            ),
            ("count", Json::Int(-5), &b, "not a number"),
            ("events", events, &b, "too many events"),
        ] {
            plant(&path, &real, key, value, signer);
            a.here();
            let refused = peer_record(&a.watch.s, "mios-b", &address("mios-b"))
                .unwrap_err()
                .unwrap();
            assert!(refused.contains(why), "{refused}");
        }
        fs::write(&path, "{".repeat(50_000)).unwrap();
        a.here();
        assert!(peer_record(&a.watch.s, "mios-b", &address("mios-b")).is_err());
        fs::write(&path, real).unwrap();

        // A cancel from another machine stops a removal shutdown, once: not a later one.
        b.plug("");
        advance(&mut [&mut a, &mut b, &mut c], 5.0, 5.0);
        c.here();
        let answer = c
            .watch
            .request(&dict([("machine", text("mios-b"))]), "user", c.now)
            .unwrap();
        assert_eq!(answer, "cancelled the removal shutdown of mios-b");
        advance(&mut [&mut a, &mut b, &mut c], 900.0, 300.0);
        assert_eq!((b.offs(), b.watch.removal), (0, None));
        assert!(b
            .watch
            .notes
            .iter()
            .any(|note| note.contains("cancelled by user on mios-c")));

        // A postpone reaches every machine and is applied once; then each powers off at its limit.
        advance(&mut [&mut a, &mut b, &mut c], 8400.0, 600.0);
        a.here();
        a.watch
            .request(&dict([("postpone", Json::Bool(true))]), "user", a.now)
            .unwrap();
        advance(&mut [&mut a, &mut b, &mut c], 6600.0, 600.0);
        assert_eq!([a.offs(), b.offs(), c.offs()], [0, 0, 0]);
        advance(&mut [&mut a, &mut b, &mut c], 1500.0, 300.0);
        assert_eq!([a.offs(), b.offs(), c.offs()], [1, 1, 1]);

        // In WSL: Windows sees a key, which does not count. Only a machine that hears another shuts Windows down,
        // and a cancel over the socket stops it.
        for (heard, offs) in [(false, 0), (true, 1)] {
            c.now = 2100.0;
            let _ = fs::remove_file(c.dir.join("log"));
            fs::write(c.dir.join("log"), "").unwrap();
            let _ = fs::remove_file(c.dir.join("var/lib/mios/key-presence/state.json"));
            fs::create_dir_all(c.dir.join("proc/sys/fs/binfmt_misc/WSLInterop")).unwrap();
            c.start("mios-c", &format!("{KEYS}witness = false"));
            if !heard {
                fs::rename(c.dir.join("tailscale.json"), c.dir.join("gone")).unwrap();
                advance(&mut [&mut c], 12_000.0, 1200.0);
                fs::rename(c.dir.join("gone"), c.dir.join("tailscale.json")).unwrap();
            } else {
                a.watch.powering_off = true;
                advance(&mut [&mut a, &mut c], 12_000.0, 600.0);
            }
            assert_eq!(
                (c.offs(), c.count("rundll32.exe"), c.count("usbguard")),
                (offs, offs, 0),
                "{:?}",
                c.watch.notes
            );
            assert!(c
                .watch
                .message(c.now)
                .ends_with("Windows sees a trusted key (not counted)."));
            if !heard {
                let alone = "this machine cannot see a key itself and hears no other machine";
                assert!(c.watch.holds(c.now).contains(&alone.into()));
                assert!(c.watch.message(c.now).contains("Would power off"));
            }
        }
        make_folder(&at(RUN_DIR)).unwrap();
        let sock = UnixListener::bind(at(SOCKET)).unwrap();
        // Only root and the owner may cancel, by the uid the kernel gives. As root the client takes each uid on its own
        // thread; an ordinary login can only play itself.
        let ask_it = |c: &mut Node, uid: u32| {
            let under = UNDER.with_borrow(Clone::clone);
            let client = std::thread::spawn(move || {
                UNDER.set(under);
                // SAFETY: the raw call changes this thread alone, which ends here.
                unsafe { libc::syscall(libc::SYS_setresuid, uid, uid, uid) };
                cmd_cancel(None, false)
            });
            serve(&sock, &mut c.watch, c.now).unwrap();
            client.join().unwrap()
        };
        let mut fleet_folder = c.dir.clone();
        while fleet_folder.starts_with(fleet) {
            fs::set_permissions(&fleet_folder, Permissions::from_mode(0o755)).unwrap();
            fleet_folder.pop();
        }
        fs::set_permissions(at(SOCKET), Permissions::from_mode(0o666)).unwrap();
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let owner = if me == 0 { 65534 } else { me };
        c.watch.s.owner = Some(owner + 1);
        assert_eq!((ask_it(&mut c, owner), c.count("shutdown.exe /a")), (1, 0));
        c.watch.s.owner = Some(owner);
        assert_eq!((ask_it(&mut c, owner), c.count("shutdown.exe /a")), (0, 1));
        // Not again at once: the cancel gave the next one postpone_h.
        fs::write(a.dir.join("proc/uptime"), format!("{} 0\n", a.now)).unwrap();
        advance(&mut [&mut a, &mut c], 600.0, 300.0);
        assert_eq!(c.offs(), 1);
        if me == 0 {
            c.watch.windows_scheduled = Some(true);
            assert_eq!((ask_it(&mut c, 0), c.count("shutdown.exe /a")), (0, 2));
        }
    }

    /// `real` with one value changed, signed by `signer`.
    fn plant(record: &Path, real: &str, key: &str, value: Json, signer: &Node) {
        let payload = Json::parse(string(&Json::parse(real).unwrap(), "payload")).unwrap();
        let Json::Dict(mut rows) = payload else {
            panic!()
        };
        rows.push((key.into(), value));
        let forged = Json::Dict(rows).dumps(false, true);
        signer.here();
        let host_key = &signer.watch.s.host_key;
        let sign = ["ssh-keygen", "-Y", "sign", "-f", host_key, "-n", NAMESPACE];
        let signature = ask(&sign, &forged, 9).unwrap();
        let envelope = dict([("payload", text(forged)), ("signature", text(signature))]);
        fs::write(record, envelope.dumps(false, true)).unwrap();
    }

    fn peer(name: &str, user: &str) -> Json {
        dict([
            ("DNSName", text(format!("{name}.example.ts.net."))),
            ("UserID", text(user)),
            ("Tags", list(&["tag:mios-blade"])),
            ("TailscaleIPs", list(&["fd7a::1".to_owned(), address(name)])),
            ("Online", Json::Bool(true)),
        ])
    }
}
