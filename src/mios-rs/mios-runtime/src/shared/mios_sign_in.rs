// AI-hint: The second factor of every MiOS sign-in, from [security.sign_in]: checks the settings, renders the PAM substack mios-second-factor, switches the listed services to it (reversibly) and writes the root-only code files PAM reads.
// AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-runtime/src/port/mios_credential.rs, usr/lib/pam.d/mios-second-factor, usr/lib/mios/pam/pam_mios_approve.c, usr/libexec/mios/mios-sign-in-helper, usr/lib/mios/agent-pipe/mios_pipe/approvals.py, src/mios-rs/mios-tests/src/security_accounts/sign_in.rs
//! The factor comes after the password, which pam_unix checks first (requisite), so nothing is asked anywhere before the
//! password is right. The substack decides by the calling service (PAM_SERVICE, which an `include` keeps):
//! - one that is not listed gets the password alone;
//! - one whose client has a single field reads "password followed by the code", else takes the field as the password
//!   and asks the owner's other screens without a number;
//! - any other asks for the key, then the code (an empty one asks the other screens), then an approval with a number.
//!
//! Mode "dry-run" asks the same and lets in, "on" refuses, "off" leaves every service as it was. system-auth,
//! password-auth, sudo and sshd are never touched.
use super::mios_credentials::{atomic, make_dir, quoted, random, CredentialError::Refused, Res};
use crate::support::{at, run, Json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    ops::RangeInclusive,
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[];

const SUBSTACK: &str = "mios-second-factor";
/// Ends a line this module added.
const MARK: &str = "# mios-sign-in";
/// Starts a line this module replaced, followed by the line as it was.
const WAS: &str = "#mios-sign-in was: ";
/// Credential IDs and public keys, no secret.
const AUTHFILE: &str = "/etc/mios/sign-in/u2f_keys";
/// Root 0700, one 0400 file per person.
pub const TOTP_DIR: &str = "/etc/mios/sign-in/totp";
/// The Portal's root-only socket.
pub const SOCKET: &str = "/run/mios-sign-in/sign-in.sock";
const HELPER_SOCKET: &str = "/run/mios-sign-in-person/helper.sock";
const HELPER: &str = "usr/libexec/mios/mios-sign-in-helper";
/// The code secrets as the Portal's account keeps them.
pub const STORE_DIR: &str = "/var/lib/mios/agent-pipe/second-factor/totp";
const MODULE: &str = "pam_mios_approve.so";
const MODULE_DIRS: [&str; 2] = ["usr/lib64/security", "usr/lib/security"];
const OWNER_UID: &str = "1000";
/// What PAM's code module checks.
pub const CODE_DIGITS: i64 = 6;
const MODES: [&str; 3] = ["off", "dry-run", "on"];
/// Each method and the PAM module it needs.
const METHODS: [(&str, &str); 3] = [
    ("fido2", "pam_u2f.so"),
    ("totp", "pam_google_authenticator.so"),
    ("approval", MODULE),
];

pub struct Service {
    pub name: &'static str,
    file: &'static str,
    /// The client sends one password field and shows no text, so no number and no separate code prompt.
    pub one_field: bool,
    /// The program runs as the person, so it reaches neither the code files nor the Portal's socket: the root helper
    /// (mios-sign-in-helper) answers it.
    pub as_person: bool,
}
const fn service(name: &'static str, file: &'static str, one: bool, person: bool) -> Service {
    Service {
        name,
        file,
        one_field: one,
        as_person: person,
    }
}
pub const PAM_SERVICES: [Service; 7] = [
    service("login", "etc/pam.d/login", false, false),
    service("greetd", "etc/pam.d/greetd", false, false),
    service("hyprlock", "etc/pam.d/hyprlock", false, true),
    service("cockpit", "etc/pam.d/cockpit", false, false),
    service("mios-rdp", "usr/lib/pam.d/mios-rdp", true, false),
    service("wayvnc", "usr/lib/pam.d/wayvnc", true, true),
    service(
        "mios-remote-login",
        "usr/lib/pam.d/mios-remote-login",
        false,
        false,
    ),
];
/// They use no PAM.
const OTHER_SERVICES: [&str; 2] = ["portal", "guacamole"];
const NEVER: &str =
    "system-auth password-auth sudo sudo-i su su-l sshd runuser runuser-l crond passwd";

/// `[security.sign_in]`, checked.
#[derive(Clone, Debug)]
pub struct Settings {
    pub mode: &'static str,
    pub services: Vec<String>,
    pub methods: Vec<&'static str>,
    pub approval_timeout_s: i64,
    pub approval_max_pending: i64,
    pub approval_without_number: bool,
    pub notify_connections: bool,
    pub period_s: i64,
    /// Periods on each side of now in which a code is right.
    pub window: i64,
    origin: String,
    user_presence: bool,
    pin: bool,
}

impl Settings {
    pub fn pam_services(&self) -> impl Iterator<Item = &'static Service> + '_ {
        let known = |name: &String| PAM_SERVICES.iter().find(|known| known.name == name);
        self.services.iter().filter_map(known)
    }
    fn has(&self, method: &str) -> bool {
        self.methods.contains(&method)
    }
}

/// `[security.sign_in]`. An error names the key: a sign-in setting that cannot be read never becomes a guess.
pub fn settings(data: &Value) -> Res<Settings> {
    let get = |key: &str| at(data, &format!("security.sign_in.{key}"));
    let bad = |key: &str, why: &str| Refused(format!("[security.sign_in].{key}: {why}"));
    let flag = |key: &str| {
        let value = get(key).and_then(Value::as_bool);
        value.ok_or_else(|| bad(key, "true or false"))
    };
    let whole = |key: &str, range: RangeInclusive<i64>, why: &str| {
        let value = get(key).and_then(Value::as_integer);
        value
            .filter(|n| range.contains(n))
            .ok_or_else(|| bad(key, why))
    };
    let names = |key: &str, why: &str| -> Res<Vec<&str>> {
        let list = get(key).and_then(Value::as_array);
        list.and_then(|list| list.iter().map(Value::as_str).collect())
            .ok_or_else(|| bad(key, why))
    };
    if !at(data, "security.sign_in").is_some_and(Value::is_table) {
        return Err(Refused("[security.sign_in] is missing".into()));
    }
    let mode = get("mode").and_then(Value::as_str);
    let mode = MODES.into_iter().find(|known| mode == Some(known));
    let mode = mode.ok_or_else(|| bad("mode", &format!("one of {}", MODES.join(", "))))?;
    let services = names("services", "a list of service names")?;
    let mut unknown = services.clone();
    unknown.retain(|name| {
        !OTHER_SERVICES.contains(name) && PAM_SERVICES.iter().all(|known| known.name != *name)
    });
    let mut never = unknown.clone();
    never.retain(|name| NEVER.split(' ').any(|known| known == *name));
    if !never.is_empty() {
        let why = "never get a second factor (ADR-0033 D2)";
        return Err(bad("services", &format!("{} {why}", never.join(", "))));
    }
    if !unknown.is_empty() {
        return Err(bad("services", &format!("unknown {}", unknown.join(", "))));
    }
    let known = METHODS.map(|method| method.0);
    let why = format!("a non-empty list of {}", known.join(", "));
    let asked = names("methods", &why)?;
    let methods: Vec<&str> = asked
        .iter()
        .filter_map(|name| known.into_iter().find(|known| known == name))
        .collect();
    let twice = (1..asked.len()).any(|i| asked[..i].contains(&asked[i]));
    if asked.is_empty() || twice || methods.len() != asked.len() {
        return Err(bad("methods", &why));
    }
    if flag("ssh_password")? {
        return Err(Refused(
            "[security.sign_in].ssh_password = true is not built: SSH keeps public keys only (ADR-0033 D2), \
             and sshd is never changed by MiOS's sign-in"
                .into(),
        ));
    }
    let digits = CODE_DIGITS..=CODE_DIGITS;
    whole(
        "totp.digits",
        digits,
        "PAM's code module checks 6 digits only",
    )?;
    let host = |c: char| matches!(c, 'a'..='z' | '0'..='9' | '.' | '-');
    let origin = get("fido2.origin").and_then(Value::as_str);
    let origin = origin.filter(|origin| {
        let name = origin.strip_prefix("pam://");
        name.is_some_and(|name| !name.is_empty() && name.chars().all(host))
    });
    if mode == "on" && !methods.contains(&"totp") {
        return Err(Refused(
            "[security.sign_in].mode = \"on\" needs \"totp\" in methods: the console and the NanoKVM can type a \
             code, nothing else (ADR-0033 D6.6)"
                .into(),
        ));
    }
    let period = "whole seconds from 15 to 120";
    let window = "from 0 to 4 periods on each side";
    let same = "pam://<name>, the same on every machine";
    Ok(Settings {
        mode,
        services: services.into_iter().map(String::from).collect(),
        methods,
        approval_timeout_s: whole(
            "approval_timeout_s",
            10..=600,
            "whole seconds from 10 to 600",
        )?,
        approval_max_pending: whole("approval_max_pending", 1..=20, "from 1 to 20")?,
        approval_without_number: flag("approval_without_number")?,
        notify_connections: flag("notify_connections")?,
        period_s: whole("totp.period_s", 15..=120, period)?,
        window: whole("totp.window", 0..=4, window)?,
        origin: origin.ok_or_else(|| bad("fido2.origin", same))?.to_owned(),
        user_presence: flag("fido2.user_presence")?,
        pin: flag("fido2.pin")?,
    })
}

/// The substack for these settings.
fn substack(s: &Settings) -> String {
    let row = |control: &str, module: &str| format!("auth   {control:<36} {module}\n");
    // The "-" keeps a missing module out of the log.
    let quiet = |control: &str, module: &str| format!("-auth  {control:<36} {module}\n");
    let head = format!(
        "#%PAM-1.0\n\
         # GENERATED by `mios-credential sign-in render` from mios.toml [security.sign_in] (ADR-0033 D2). Do not edit: re-render.\n\
         # mode = {}. Only services that include this substack AND are listed in services get a second factor;\n\
         # every other caller gets the password alone, as from system-auth. The first rule is always the password.\n",
        s.mode
    );
    let alone = row(
        "[success=done default=die]",
        "pam_unix.so try_first_pass nullok",
    );
    let named = |wanted: fn(&Service) -> bool| {
        let names: Vec<_> = s
            .pam_services()
            .filter(|x| wanted(x))
            .map(|x| x.name)
            .collect();
        names.join(":")
    };
    let listed = named(|_| true);
    if s.mode == "off" || listed.is_empty() {
        return head + &alone;
    }
    let of = |names: &str| format!("pam_succeed_if.so quiet service in {names}");
    let dry = s.mode == "dry-run";
    let totp = s.has("totp");
    let person = named(|x| x.as_person);
    let to_helper = if person.is_empty() {
        String::new()
    } else {
        format!(" person={person} person_socket={HELPER_SOCKET}")
    };
    let approve = |numbers: bool, ask: bool| {
        let module = format!(
            "{MODULE} socket={SOCKET} timeout={} numbers={}{to_helper}{}{}",
            s.approval_timeout_s,
            u8::from(numbers),
            if ask { "" } else { " ask=0" },
            if dry { " dry_run" } else { "" }
        );
        // PAM counts a missing module as a failure, so a dry run ignores one explicitly.
        if dry {
            let maybe = "[success=done module_unknown=ignore default=die]";
            quiet(maybe, &module)
        } else {
            row("[success=done default=die]", &module)
        }
    };
    let code = |forward: &str| {
        format!("pam_google_authenticator.so {forward}secret={TOTP_DIR}/${{USER}} user=root")
    };
    // Those services cannot read root's code files, and the module there may still ask: the helper checks the code.
    let helped = totp && !person.is_empty();
    let skip = row("[success=1 default=ignore]", &of(&person));
    let password = row("requisite", "pam_unix.so try_first_pass");
    let permit = row("[success=done default=die]", "pam_permit.so");
    let first = "[success=done default=ignore]";

    let key = format!(
        "pam_u2f.so origin={0} appid={0} authfile={AUTHFILE} userpresence={1} pinverification={2} cue",
        s.origin,
        u8::from(s.user_presence),
        u8::from(s.pin)
    );
    let only = |yes: bool, row: String| yes.then_some(row);

    // Several prompts: the first factor that succeeds ends the substack.
    let deny = row("requisite", "pam_deny.so");
    let many = [
        Some(password.clone()),
        only(s.has("fido2"), quiet(first, &key)),
        only(helped, skip.clone()),
        only(totp, quiet(first, &code(""))),
        only(helped, quiet(first, &format!("{MODULE} code{to_helper}"))),
        only(s.has("approval"), approve(true, true)),
        only(dry, approve(true, false)),
        Some(if dry { permit.clone() } else { deny }),
    ];
    let mut many: Vec<String> = many.into_iter().flatten().collect();

    // One field: "password123456", whose right code jumps over the middle to the password part, or the password alone
    // and then the approval without a number.
    let middle = 2 + usize::from(dry);
    let jump = |over: usize| format!("[success={over} default=ignore]");
    let with_code = quiet(&jump(middle + usize::from(helped)), &code("forward_pass "));
    let helper_code = format!("{MODULE} code forward_pass{to_helper}");
    let ask = s.has("approval") && s.approval_without_number;
    let one = [
        only(helped, skip),
        only(totp, with_code),
        only(helped, quiet(&jump(middle), &helper_code)),
        Some(password),
        Some(approve(false, ask)),
        only(dry, permit.clone()),
        only(totp, row("requisite", "pam_unix.so use_first_pass")),
        only(totp, permit),
    ];

    let mut rows = vec![head, row("[success=1 default=ignore]", &of(&listed)), alone];
    let single = named(|x| x.one_field);
    let several = s.pam_services().any(|x| !x.one_field);
    if several && !single.is_empty() {
        rows.push(row(&jump(many.len()), &of(&single)));
    }
    if several {
        rows.append(&mut many);
    }
    if !single.is_empty() {
        rows.extend(one.into_iter().flatten());
    }
    rows.concat()
}

/// The service's PAM file with its password line pointed at the substack when it is listed and the mode is not "off";
/// else exactly as it was before any change by this module.
fn switch_service(name: &str, text: &str, s: &Settings) -> Res<String> {
    let plain: String = text
        .split_inclusive('\n')
        .filter(|line| !line.trim_end().ends_with(MARK) || line.starts_with(WAS))
        .map(|line| line.strip_prefix(WAS).unwrap_or(line))
        .collect();
    if s.mode == "off" || s.pam_services().all(|listed| listed.name != name) {
        return Ok(plain);
    }
    let (mut out, mut done, mut session) = (String::new(), false, false);
    for line in plain.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        session |= matches!(words[..], ["session" | "-session", ..]);
        if let (
            false,
            ["auth" | "-auth", "include" | "substack", stack @ ("system-auth" | "password-auth" | "login")],
        ) = (done, &words[..])
        {
            out += &format!("auth       required     pam_env.so  {MARK}\n");
            out += &format!("auth       substack     {SUBSTACK}  {MARK}\n");
            if *stack == "login" {
                // login's own second auth rule
                out += &format!("auth       include      postlogin  {MARK}\n");
            }
            out += WAS;
            done = true;
        }
        out += line;
        out.push('\n');
    }
    if !done {
        return Err(Refused(format!(
            "{name}: its PAM file has no password line MiOS knows (auth include/substack system-auth, \
             password-auth or login); nothing was changed"
        )));
    }
    if s.notify_connections && session {
        out += &format!("-session   optional     {MODULE} notify socket={SOCKET}  {MARK}\n");
    }
    Ok(out)
}

/// The file PAM's code module reads: the secret and the options of `[security.sign_in].totp`.
fn code_file(secret: &str, s: &Settings) -> Res<String> {
    let base32 = |b: u8| matches!(b, b'A'..=b'Z' | b'2'..=b'7');
    if !(16..=128).contains(&secret.len()) || !secret.bytes().all(base32) {
        return Err(Refused("a TOTP secret in the store is not base32".into()));
    }
    Ok(format!(
        "{secret}\n\" TOTP_AUTH\n\" STEP_SIZE {}\n\" WINDOW_SIZE {}\n\" DISALLOW_REUSE\n\" RATE_LIMIT 3 30\n",
        s.period_s,
        2 * s.window + 1
    ))
}

/// Whether a code file says what `want` says. PAM's module adds the codes already used and the recent attempts to two
/// of its lines; writing over them would let a used code open again.
fn same_code_file(have: &str, want: &str) -> bool {
    let same = |have: &str, want: &str| {
        let kept = have.strip_prefix(want).unwrap_or("x");
        let digits = |word: &str| !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit());
        kept.is_empty()
            || ["\" DISALLOW_REUSE", "\" RATE_LIMIT "]
                .iter()
                .any(|line| want.starts_with(line))
                && kept.starts_with(' ')
                && kept[1..].split(' ').all(digits)
    };
    have.lines().count() == want.lines().count()
        && have.lines().zip(want.lines()).all(|(h, w)| same(h, w))
}

/// A new secret for a code app: 20 random bytes in base32.
pub fn new_secret() -> std::io::Result<String> {
    let symbols = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bytes: [u8; 20] = random()?;
    let groups = bytes.chunks(5).flat_map(|group| {
        let bits = group.iter().fold(0, |bits, b| bits << 8 | usize::from(*b));
        (0..8)
            .rev()
            .map(move |i| char::from(symbols[bits >> (5 * i) & 31]))
    });
    Ok(groups.collect())
}

/// Each person's secret in the Portal's store. A file that is a link, not a regular file or open to others is skipped.
fn store(dir: &Path) -> BTreeMap<String, String> {
    let secret = |person: &str| {
        let mut file = fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(format!("{person}.json")))
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
            return None;
        }
        let mut text = String::new();
        file.read_to_string(&mut text).ok()?;
        let row = Json::parse(&text).ok()?;
        let secret = row.get("secret").and_then(Json::as_str).map(String::from);
        matches!(row, Json::Dict(_)).then(|| secret.unwrap_or_default())
    };
    let known = |c: char| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-');
    let names = fs::read_dir(dir).into_iter().flatten().flatten();
    names
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let person = name.strip_suffix(".json")?;
            let sound = (1..=31).contains(&person.len())
                && person.starts_with(|c| matches!(c, 'a'..='z' | '_'))
                && person.chars().all(known);
            Some((person.to_owned(), sound.then(|| secret(person))??))
        })
        .collect()
}

/// Whether `root` is the running machine's own. An empty path is the working directory, as everywhere else here.
pub fn is_machine(root: &Path) -> bool {
    fs::canonicalize(root.join(".")).is_ok_and(|path| path == Path::new("/"))
}

/// The owner's account name in `root`'s user database.
fn owner(root: &Path) -> Option<String> {
    let named = |raw: &[u8]| {
        let text = String::from_utf8_lossy(raw).into_owned();
        text.lines().find_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            (fields.nth(1) == Some(OWNER_UID)).then(|| name.to_owned())
        })
    };
    let own = fs::read(root.join("etc/passwd")).ok();
    own.and_then(|raw| named(&raw)).or_else(|| {
        if !is_machine(root) {
            return None;
        }
        let argv = ["getent", "passwd", OWNER_UID];
        named(&run(&argv, None, Some(Duration::from_secs(30))).ok()?.stdout)
    })
}

/// A file's path, text and mode.
type Wanted = (PathBuf, String, u32);

/// PAM's code files, one per person of the store.
fn code_files(s: &Settings, root: &Path, from: &Path) -> Res<Vec<Wanted>> {
    if s.mode == "off" || !s.has("totp") {
        return Ok(Vec::new());
    }
    let dir = root.join(TOTP_DIR.trim_start_matches('/'));
    let people = store(from).into_iter();
    people
        .map(|(person, secret)| Ok((dir.join(person), code_file(&secret, s)?, 0o400)))
        .collect()
}

/// Write what differs, or with `check` only tell it; how many files that is.
fn sync(want: &[Wanted], root: &Path, check: bool, log: &dyn Fn(&str)) -> Res<usize> {
    let mut drift = 0;
    for (path, text, mode) in want {
        let secret = *mode == 0o400;
        if fs::read_to_string(path).is_ok_and(|have| {
            if secret {
                same_code_file(&have, text)
            } else {
                have == *text
            }
        }) {
            continue;
        }
        drift += 1;
        let shown = path.strip_prefix(root).unwrap_or(path).display();
        if check {
            log(&format!("{shown}: would change"));
            continue;
        }
        let dir = path.parent().unwrap_or(root);
        make_dir(dir, if secret { 0o700 } else { 0o755 })?;
        atomic(path, text, *mode, None)?;
        log(&format!("{shown}: written"));
    }
    Ok(drift)
}

/// Only PAM's code files, from the Portal's store; no PAM stack is touched. How many files differed.
pub fn render_codes(s: &Settings, root: &Path, check: bool, from: &Path) -> Res<usize> {
    sync(&code_files(s, root, from)?, root, check, &|_| ())
}

/// What "on" needs, so that nobody is locked out and no factor is skipped without a word.
fn refuse_unready(s: &Settings, root: &Path, from: &Path) -> Res<()> {
    let refuse = |why: String| Err(Refused(format!("mode = \"on\"{why}")));
    for method in &s.methods {
        let need = METHODS.iter().find(|known| known.0 == *method);
        let need = need.map_or("", |known| known.1);
        if !MODULE_DIRS
            .iter()
            .any(|dir| root.join(dir).join(need).exists())
        {
            return refuse(format!(
                " needs {need} installed for \"{method}\": without it that factor would be skipped without a word, \
                 and the console could be left with no way in"
            ));
        }
    }
    let Some(owner) = owner(root) else {
        return refuse(format!(
            ": this machine has no account {OWNER_UID}, so MiOS cannot tell whose code the console takes; nothing \
             was changed"
        ));
    };
    let person: Vec<_> = s
        .pam_services()
        .filter(|x| x.as_person)
        .map(|x| x.name)
        .collect();
    if !person.is_empty() && !root.join(HELPER).exists() {
        return refuse(format!(
            " with {}: they run as the person and need the root helper /{HELPER}, which is missing; nothing was \
             changed",
            person.join(", ")
        ));
    }
    if !store(from).contains_key(&owner) {
        return refuse(format!(
            ": {owner} has no code app set up for this machine (Portal page /portal/second-factor). Without it the \
             console and the NanoKVM would have no way in when no other screen can say yes; nothing was changed"
        ));
    }
    Ok(())
}

/// Render the substack, switch the services and write the code files under `root`. On a running machine (`host`)
/// nothing under usr/ is written: PAM reads /etc/pam.d first, so an image update never brings back the vendor's mode
/// over the owner's. `sources` is where a service's packaged file is read when `root` has none yet. Returns whether
/// anything differed; with `check` nothing is written.
pub fn render(
    data: &Value,
    root: &Path,
    host: bool,
    check: bool,
    from: &Path,
    sources: Option<&Path>,
    log: &dyn Fn(&str),
) -> Res<bool> {
    let s = settings(data)?;
    if s.mode == "on" {
        refuse_unready(&s, root, from)?;
    }
    // In this order, and a write that fails stops there: no stack ever asks for a code file that is not there yet.
    let mut want = code_files(&s, root, from)?;
    let own = root.join("etc/pam.d");
    let shipped = root.join("usr/lib/pam.d");
    let dir = if host { &own } else { &shipped };
    want.push((dir.join(SUBSTACK), substack(&s), 0o644));
    for service in &PAM_SERVICES {
        let name = service.name;
        let mut path = root.join(service.file);
        if host && service.file.starts_with("usr/") {
            path = own.join(name);
            if !path.exists() {
                continue; // The image's file follows the substack.
            }
        }
        let text = match fs::read_to_string(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let packaged = sources.map(|dir| dir.join("etc/pam.d").join(name));
                let Some(packaged) = packaged.filter(|path| path.exists()) else {
                    if s.mode != "off" && s.pam_services().any(|listed| listed.name == name) {
                        log(&format!("{name}: no PAM file here, nothing to switch"));
                    }
                    continue;
                };
                fs::read_to_string(packaged)?
            }
            text => text?,
        };
        want.push((path, switch_service(name, &text, &s)?, 0o644));
    }
    let drift = sync(&want, root, check, log)? > 0;
    if s.mode == "off" {
        return Ok(drift);
    }
    let own = own_logins(data);
    let guacamole = |name: &String| name == "guacamole";
    if own.iter().any(guacamole) && s.services.iter().any(guacamole) {
        log(
            "guacamole: its file login has no second factor; from the tailnet it gets one behind the Portal \
             ([tailscale.serve.routes.guacamole].through_portal = true, ADR-0033 D1.4)",
        );
    }
    if !own.is_empty() {
        log(&format!(
            "served on the tailnet with a login of their own, which takes the password alone: {}. Until they trust \
             the Portal's sign-in (ADR-0033 D1.4) they are a way in without the second factor; switch their \
             [tailscale.serve.routes.<name>].enabled off in the host tier, or keep them knowingly",
            own.join(", ")
        ));
    }
    Ok(drift)
}

/// The tailnet routes this machine serves whose service asks for its own login, not the Portal's: each takes the
/// password without a second factor.
pub fn own_logins(data: &Value) -> Vec<String> {
    let routes = at(data, "tailscale.serve.routes").and_then(Value::as_table);
    let mut names: Vec<String> = routes
        .into_iter()
        .flatten()
        .filter(|(_, route)| {
            let on = |key: &str| route.get(key).and_then(Value::as_bool) == Some(true);
            on("enabled") && on("require_auth") && !on("front_door") && !on("through_portal")
        })
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names
}

/// One question to the Portal over `socket`: the first line of its answer, or "" without one.
pub fn ask_portal(socket: &Path, path: &str, form: &[(&str, &str)], wait: Duration) -> String {
    let ask = || {
        // A connect to a socket whose queue is full has no time limit of its own.
        let (done, connected) = std::sync::mpsc::channel();
        let socket = socket.to_owned();
        std::thread::spawn(move || done.send(UnixStream::connect(socket)));
        let mut portal = connected.recv_timeout(wait).ok()?.ok()?;
        portal.set_read_timeout(Some(wait)).ok()?;
        portal.set_write_timeout(Some(wait)).ok()?;
        let form = form
            .iter()
            .map(|(key, value)| format!("{key}={}", quoted(value)));
        let form = form.collect::<Vec<_>>().join("&");
        // Version 1.0: the answer comes whole, never in chunks.
        let request = format!(
            "POST {path} HTTP/1.0\r\nHost: localhost\r\nAccept: text/plain\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
            form.len()
        );
        portal.write_all(request.as_bytes()).ok()?;
        let mut answer = BufReader::new(portal).take(1 << 17);
        let line = |from: &mut dyn BufRead| {
            let mut raw = Vec::new();
            from.read_until(b'\n', &mut raw).ok()?;
            Some(
                String::from_utf8_lossy(&raw)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned(),
            )
        };
        if line(&mut answer)?.split(' ').nth(1) != Some("200") {
            return None;
        }
        let mut length = 1 << 16;
        loop {
            let header = line(&mut answer)?;
            match header.split_once(':') {
                None => break,
                Some((name, value)) if name.eq_ignore_ascii_case("content-length") => {
                    length = value.trim().parse().ok()?;
                }
                Some(_) => {}
            }
        }
        line(&mut answer.take(length))
    };
    ask().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// The vendor's `[security.sign_in]` with `changes` on top.
    fn data(changes: &str) -> Value {
        let mut all: Value = r#"
[tailscale.serve.routes]
code_server = { enabled = true, require_auth = true }
gated = { enabled = true, require_auth = true, through_portal = true }
portal = { enabled = true, require_auth = true, front_door = true }
unused = { enabled = false, require_auth = true }
[security.sign_in]
mode = "off"
services = ["login", "greetd", "hyprlock", "cockpit", "mios-rdp", "wayvnc", "mios-remote-login", "portal"]
methods = ["fido2", "totp", "approval"]
ssh_password = false
approval_timeout_s = 60
approval_max_pending = 3
approval_without_number = true
notify_connections = true
totp = { digits = 6, period_s = 30, window = 1 }
fido2 = { origin = "pam://mios", user_presence = true, pin = false }"#
            .parse()
            .unwrap();
        let changes = format!("[security.sign_in]\n{changes}").parse().unwrap();
        mios_resolver::merge::deep_merge(&mut all, changes);
        all
    }
    fn refusal<T>(result: Res<T>) -> String {
        result.err().map(|e| e.to_string()).unwrap_or_default()
    }

    /// Every expected text and digest is what the Python gave for the same settings.
    #[test]
    fn settings_become_the_same_stacks_or_are_refused() {
        let build = |changes: &str| settings(&data(changes)).unwrap();
        let on = build("mode = 'on'\nservices = ['login', 'wayvnc']");
        let all = "mode = 'dry-run'\nservices = ['login', 'hyprlock', 'mios-rdp', 'wayvnc']";
        let one = "mode = 'on'\nservices = ['mios-rdp']\nmethods = ['totp', 'approval']\n\
                   approval_without_number = false";
        for (changes, digest) in [
            (all, "cf8cfabe5ab1013e"),
            (one, "e8ea9aa884f32fd9"),
            (
                "mode = 'on'\nservices = ['greetd']\nmethods = ['totp']",
                "311813255ff6dab0",
            ),
            (
                "mode = 'dry-run'\nservices = ['wayvnc']\nmethods = ['approval']",
                "dbaba1bd3b469ea9",
            ),
            ("mode = 'on'\nservices = ['portal']", "cb961f1c35ccf71a"),
            ("", "eb340eb54cccef1a"),
        ] {
            let text = substack(&build(changes));
            let got = format!("{:x}", Sha256::digest(&text));
            assert_eq!(&got[..16], digest, "{changes}\n{text}");
        }
        let text = substack(&on);
        let rows: Vec<&str> = text.lines().skip(4).collect();
        let helper = "person=wayvnc person_socket=/run/mios-sign-in-person/helper.sock";
        assert_eq!(
            rows[2],
            "auth   [success=7 default=ignore]           pam_succeed_if.so quiet service in wayvnc"
        );
        assert_eq!(rows[8], format!("auth   [success=done default=die]           pam_mios_approve.so socket=/run/mios-sign-in/sign-in.sock timeout=60 numbers=1 {helper}"));
        assert_eq!(
            rows[9],
            "auth   requisite                            pam_deny.so"
        );
        assert_eq!(rows[12], format!("-auth  [success=2 default=ignore]           pam_mios_approve.so code forward_pass {helper}"));

        let before = "# own\n-auth  include login\nsession include login\n";
        let switched = switch_service("wayvnc", before, &on).unwrap();
        assert_eq!(
            switched,
            "# own\n\
             auth       required     pam_env.so  # mios-sign-in\n\
             auth       substack     mios-second-factor  # mios-sign-in\n\
             auth       include      postlogin  # mios-sign-in\n\
             #mios-sign-in was: -auth  include login\n\
             session include login\n\
             -session   optional     pam_mios_approve.so notify socket=/run/mios-sign-in/sign-in.sock  # mios-sign-in\n"
        );
        assert_eq!(switch_service("wayvnc", &switched, &on).unwrap(), switched);
        for (name, s) in [("wayvnc", &build("")), ("greetd", &on)] {
            assert_eq!(switch_service(name, &switched, s).unwrap(), before);
        }
        let refused = refusal(switch_service("login", "auth required pam_unix.so\n", &on));
        assert!(refused.starts_with("login: its PAM file has no password line"));

        for (changes, want) in [
            ("mode = 'maybe'", "mode: one of off, dry-run, on"),
            (
                "mode = 'on'\nmethods = ['fido2']",
                "mode = \"on\" needs \"totp\"",
            ),
            (
                "services = ['sudo', 'x', 'passwd']",
                "services: sudo, passwd never get",
            ),
            ("services = ['x', 'y']", "services: unknown x, y"),
            ("services = [1]", "services: a list of service names"),
            ("methods = []", "methods: a non-empty list"),
            ("methods = ['totp', 'totp']", "methods: a non-empty list"),
            (
                "methods = ['x']",
                "methods: a non-empty list of fido2, totp, approval",
            ),
            ("ssh_password = true", "ssh_password = true is not built"),
            (
                "approval_timeout_s = 9",
                "approval_timeout_s: whole seconds",
            ),
            (
                "approval_max_pending = true",
                "approval_max_pending: from 1 to 20",
            ),
            (
                "notify_connections = 1",
                "notify_connections: true or false",
            ),
            ("totp.digits = 8", "totp.digits: PAM's code module"),
            ("totp.period_s = 121", "totp.period_s: whole seconds"),
            ("totp.window = 5", "totp.window: from 0 to 4"),
            ("fido2.origin = 'pam://A'", "fido2.origin: pam://<name>"),
        ] {
            let got = refusal(settings(&data(changes)));
            let key = got.strip_prefix("[security.sign_in].").unwrap_or(&got);
            assert!(key.starts_with(want), "{changes}: {got}");
        }
        for never in ["sudo", "sshd", "system-auth"] {
            let got = refusal(settings(&data(&format!("services = ['{never}']"))));
            assert!(got.contains("never get a second factor"), "{never}: {got}");
        }
        let none = Value::Table(Default::default());
        assert_eq!(refusal(settings(&none)), "[security.sign_in] is missing");
    }

    /// The image's own files are what the shipped settings give, and those ask for the password alone.
    #[test]
    fn the_shipped_stacks_are_off_and_every_mode_keeps_the_password_first() {
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
        let read = |path: &str| fs::read_to_string(repo.join(path)).unwrap();
        let shipped: Value = read("usr/share/mios/mios.toml").parse().unwrap();
        let with = |changes: &str| {
            let mut all = shipped.clone();
            let changes = format!("[security.sign_in]\n{changes}").parse().unwrap();
            mios_resolver::merge::deep_merge(&mut all, changes);
            settings(&all).unwrap()
        };
        let vendor = with("");
        assert_eq!(vendor.mode, "off");
        assert_eq!(
            read(&format!("usr/lib/pam.d/{SUBSTACK}")),
            substack(&vendor)
        );
        // Listed as shipped, hyprlock and wayvnc too: the root helper answers there.
        let on = with("mode = 'on'");
        assert!(on.pam_services().any(|service| service.as_person));
        for name in ["greetd", "mios-rdp", "wayvnc", "mios-remote-login"] {
            let file = PAM_SERVICES
                .iter()
                .find(|known| known.name == name)
                .unwrap()
                .file;
            let text = read(file);
            assert_eq!(
                switch_service(name, &text, &vendor).unwrap(),
                text,
                "{file}"
            );
            assert!(!text.contains(SUBSTACK) && !text.contains(MODULE), "{file}");
            let on = with(&format!("mode = 'on'\nservices = ['{name}']"));
            let switched = switch_service(name, &text, &on).unwrap();
            assert!(switched.contains(SUBSTACK), "{file}");
            assert_eq!(
                switch_service(name, &switched, &vendor).unwrap(),
                text,
                "{file}"
            );
        }
        let mut never = vec![
            "usr/lib/pam.d/system-auth".into(),
            "usr/lib/pam.d/password-auth".into(),
        ];
        let mut folders = vec![PathBuf::from("usr/lib/ssh"), "etc/ssh".into()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(repo.join(&folder)).into_iter().flatten() {
                let entry = entry.unwrap();
                let path = folder.join(entry.file_name());
                match entry.path().is_dir() {
                    true => folders.push(path),
                    false => never.push(path),
                }
            }
        }
        assert!(never.len() > 2, "no sshd settings");
        for path in never {
            let text = String::from_utf8_lossy(&fs::read(repo.join(&path)).unwrap()).into_owned();
            assert!(
                !text.contains(SUBSTACK) && !text.contains(MODULE),
                "{}",
                path.display()
            );
        }

        for mode in MODES {
            let text = substack(&with(&format!(
                "mode = '{mode}'\nservices = ['login', 'mios-rdp']"
            )));
            for open in ["nouserok", "alwaysok"] {
                assert!(!text.contains(open), "{mode}: {open}");
            }
            assert_eq!(text.contains("dry_run"), mode == "dry-run", "{mode}");
            if mode == "off" {
                continue;
            }
            for part in [
                "origin=pam://mios",
                "appid=pam://mios",
                "authfile=/etc/mios/sign-in/u2f_keys",
                "userpresence=1",
                "pinverification=0",
                " cue",
                "secret=/etc/mios/sign-in/totp/${USER} user=root",
            ] {
                assert!(text.contains(part), "{mode}: {part}");
            }
            let rows: Vec<&str> = text.lines().filter(|row| !row.starts_with('#')).collect();
            let factor = |row: &&str| METHODS.iter().any(|method| row.contains(method.1));
            let first = rows.iter().position(factor).unwrap();
            let passwords = rows[..first]
                .iter()
                .filter(|row| row.contains("pam_unix"))
                .count();
            assert!(
                passwords == 2 && rows[3].contains("requisite"),
                "{mode}: {text}"
            );
        }

        // What the tailnet reaches with a login of its own takes the password alone.
        let own = own_logins(&shipped);
        assert!(!own.contains(&"portal".to_owned()));
        let routes = &shipped["tailscale"]["serve"]["routes"];
        assert!(own
            .iter()
            .all(|name| routes[name]["require_auth"].as_bool() == Some(true)));
    }

    #[test]
    fn a_machine_is_rendered_whole_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let (root, from) = (dir.path().join("root"), dir.path().join("store"));
        let put = |path: &Path, text: &str, mode: u32| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let read = |path: &str| fs::read_to_string(root.join(path)).unwrap_or_default();
        let said = std::cell::RefCell::new(Vec::new());
        let go = |changes: &str, check: bool| {
            said.take();
            let log = |line: &str| said.borrow_mut().push(line.to_owned());
            render(&data(changes), &root, true, check, &from, None, &log)
        };
        let login = "auth       substack     system-auth\nsession include x\n";
        let vendor = "auth include password-auth\n";
        put(&root.join("etc/pam.d/login"), login, 0o644);
        put(&root.join("usr/lib/pam.d/mios-rdp"), vendor, 0o644);

        // "on" is refused, with nothing written, until each thing it needs is there.
        let on = "mode = 'on'\nservices = ['login', 'mios-rdp', 'wayvnc']";
        let secret = "ABCDEFGHIJKLMNOP";
        let modules = root.join("usr/lib64/security");
        let store_row = format!("{{\"secret\": \"{secret}\", \"since\": 1}}");
        let anna = from.join("anna.json");
        for (want, path, text) in [
            ("needs pam_u2f.so installed", modules.join("pam_u2f.so"), ""),
            (
                "needs pam_google_authenticator.so",
                modules.join("pam_google_authenticator.so"),
                "",
            ),
            (
                "needs pam_mios_approve.so",
                root.join("usr/lib/security/pam_mios_approve.so"),
                "",
            ),
            (
                "this machine has no account 1000",
                root.join("etc/passwd"),
                "root:x:0:0::/:/bin/sh\nanna:x:1000:1000::/home/anna:/bin/sh\n",
            ),
            ("with wayvnc: they run as the person", root.join(HELPER), ""),
            ("anna has no code app", anna.clone(), &store_row),
        ] {
            let got = refusal(go(on, false));
            assert!(got.contains(want), "{got}");
            put(&path, text, 0o600);
        }
        fs::set_permissions(&anna, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(
            refusal(go(on, false)).contains("no code app"),
            "a store file open to others"
        );
        assert!(
            !root.join("etc/pam.d/mios-second-factor").exists() && read("etc/pam.d/login") == login
        );
        fs::set_permissions(&anna, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&anna, from.join("user.json")).unwrap();
        assert!(
            refusal(go(on, false)).contains("no code app"),
            "a code app of another name than the owner's"
        );
        fs::rename(from.join("user.json"), &anna).unwrap();
        std::os::unix::fs::symlink(&anna, from.join("bob.json")).unwrap();
        put(&from.join("carl.json"), "not json", 0o600);

        assert!(go(on, true).unwrap() && !root.join("etc/mios").exists());
        assert!(go(on, false).unwrap());
        let own = "served on the tailnet with a login of their own, which takes the password alone: code_server.";
        let mut lines = said.take();
        assert!(lines.pop().unwrap().starts_with(own));
        assert_eq!(
            lines,
            [
                "etc/mios/sign-in/totp/anna: written",
                "etc/pam.d/mios-second-factor: written",
                "etc/pam.d/login: written",
            ]
        );
        let code = "etc/mios/sign-in/totp/anna";
        let mode = |path: &str| fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o777;
        let text = "ABCDEFGHIJKLMNOP\n\" TOTP_AUTH\n\" STEP_SIZE 30\n\" WINDOW_SIZE 3\n\
                    \" DISALLOW_REUSE\n\" RATE_LIMIT 3 30\n";
        assert_eq!(read(code), text);
        assert_eq!(
            [code, "etc/mios/sign-in/totp", "etc/pam.d/login"].map(mode),
            [0o400, 0o700, 0o644]
        );
        assert_eq!(
            fs::read_dir(root.join(code).parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        assert!(
            read("etc/pam.d/login").contains(SUBSTACK) && read("usr/lib/pam.d/mios-rdp") == vendor
        );

        let stack = read("etc/pam.d/mios-second-factor");
        assert!(stack.contains("pam_deny.so") && stack.contains("person=wayvnc person_socket="));

        // What PAM's module noted in the file is kept; anything else is drift.
        let used = text
            .replace("REUSE\n", "REUSE 590 591\n")
            .replace("3 30\n", "3 30 17 18\n");
        for (held, drift) in [
            (used.replace("STEP_SIZE 30", "STEP_SIZE 31"), true),
            (used, false),
        ] {
            fs::remove_file(root.join(code)).unwrap();
            put(&root.join(code), &held, 0o400);
            assert_eq!(go(on, true).unwrap(), drift, "{held}");
        }
        assert!(!go(on, false).unwrap() && read(code).contains("590"));
        assert!(go("", false).unwrap() && read("etc/pam.d/login") == login);
        // Off asks the password alone of everybody, and nothing under /usr was written. The machine's own copy of an
        // image stack is switched where it is.
        assert!(!read("etc/pam.d/mios-second-factor").contains("pam_succeed_if"));
        assert!(!root.join("usr/lib/pam.d/mios-second-factor").exists());
        put(&root.join("etc/pam.d/mios-rdp"), vendor, 0o644);
        assert!(go("mode = 'dry-run'", false).unwrap());
        assert!(read("etc/pam.d/mios-rdp").contains(SUBSTACK));
        assert!(
            read("etc/pam.d/mios-second-factor").contains("person=hyprlock:wayvnc person_socket=")
        );
        assert!(go("", false).unwrap() && read("etc/pam.d/mios-rdp") == vendor);
        assert_eq!(read("usr/lib/pam.d/mios-rdp"), vendor);
        assert_eq!(fs::read_dir(root.join("usr/lib/pam.d")).unwrap().count(), 1);

        // A code file that cannot be written stops the run before any stack asks for it.
        fs::remove_dir_all(root.join("etc/mios")).unwrap();
        put(&root.join("etc/mios/sign-in/totp"), "not a folder", 0o600);
        assert!(go(on, false).is_err() && read("etc/pam.d/login") == login);
        put(&anna, "{\"secret\": \"short\"}", 0o600);
        assert_eq!(
            refusal(go(on, false)),
            "a TOTP secret in the store is not base32"
        );

        let new = new_secret().unwrap();
        assert!(new.len() == 32 && code_file(&new, &settings(&data("")).unwrap()).is_ok());
    }
}
