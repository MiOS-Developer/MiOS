// AI-hint: Makes the Linux logins and own Portals of this machine follow the people in PostgreSQL; it only reports until [accounts].apply names "logins", and never changes the owner's login, a system account or an administrator's group.
// AI-related: src/mios-rs/mios-runtime/src/shared/mios_access.rs, mios-account-sync.service, usr/share/mios/mios.toml, account (pgvector table)
use crate::{
    shared::{
        mios_access::{self, Person, OWNER_UID},
        mios_credentials,
    },
    support::{at, run, standard_flags, Json, Outcome},
};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::Write,
    ops::RangeInclusive,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::Duration,
};

const DOC: &str = r#"Makes the Linux logins of this machine follow the people in PostgreSQL.

  mios-account-sync            one pass, which also compares the logins of Forge
  mios-account-sync --check    prints what a pass would change, and changes nothing
  mios-account-sync --daemon   a pass every 30 seconds; prints only what is new

Each pass also starts the own Portal (mios-portal-person@<login>.socket) of every person who is not an
administrator, has "portal" and a Linux login here, and stops it for everyone else ([desktop.portal.person]).

It changes nothing and prints what it would change, until the owner adds "logins" to
[accounts].apply in /etc/mios/mios.toml and the service may write /etc. The owner's login
(UID 1000) and the system accounts are never changed, whatever PostgreSQL says. Everyone
else who is not in PostgreSQL is blocked: the password, SSH keys and cron jobs stop working.
The groups of [accounts.people].admin_groups (wheel and the like) are never given or taken.
While PostgreSQL lets every program of this machine in without proof ([pgvector.signin].closed
is false), someone who is not an administrator gets no new login: it could make itself one
there ([accounts.people].logins_before_database_closed lets the owner allow it anyway)."#;

pub const TOOLS: &[crate::Tool] = &[("mios-account-sync", main)];

const PAUSE: Duration = Duration::from_secs(30);
/// A blocked login expired on day 1 of 1970.
const BLOCKED: &str = "1";
const DEFAULT_UIDS: RangeInclusive<i64> = 2000..=29999;
#[rustfmt::skip]
const DEFAULT_ADMIN_GROUPS: [&str; 10] = [
    "wheel", "sudo", "adm", "docker", "libvirt", "root", "shadow", "disk", "kmem", "S-1-5-32-544",
];
const DEFAULT_RESERVED_PREFIX: &str = "mios-cli-";
const PROTECTED_NAMES: [&str; 4] = ["root", "nobody", "nfsnobody", "mios"];

type Names = BTreeSet<String>;

/// Shows a line at once. The work goes on when nobody reads it.
fn say(text: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{text}").and_then(|()| out.flush());
}

/// What a login or group of Linux may be called.
fn is_posix(name: &str) -> bool {
    let rest = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-';
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name.bytes().all(rest)
}

/// What a pass needs from mios.toml (vendor and host tiers).
struct Rules {
    apply: bool,
    /// Logins nothing here may change: the built-in ones, [accounts].keep and the owner's.
    kept: Names,
    /// The groups PostgreSQL decides about, never an administrator's.
    groups: Names,
    admin_groups: Vec<String>,
    uids: RangeInclusive<i64>,
    reserved_prefixes: Vec<String>,
    /// PostgreSQL lets every local program in, so nobody who is not an administrator gets a new login.
    open_database: bool,
    portals: bool,
}

impl Rules {
    fn new(config: &toml::Value) -> Rules {
        let strings = |key: &str| -> Vec<String> {
            let list = at(config, key).and_then(toml::Value::as_array);
            let texts = list.into_iter().flatten().filter_map(toml::Value::as_str);
            texts.map(str::to_owned).collect()
        };
        let on = |key: &str| at(config, key).and_then(toml::Value::as_bool) == Some(true);
        let owner = at(config, "identity.username").and_then(toml::Value::as_str);
        let mut kept: Names = PROTECTED_NAMES.map(str::to_owned).into();
        kept.extend(strings("accounts.keep"));
        kept.extend(owner.map(|name| name.trim().to_owned()));
        let mut reserved_prefixes = strings("accounts.people.reserved_prefixes");
        if reserved_prefixes.is_empty() {
            reserved_prefixes.push(DEFAULT_RESERVED_PREFIX.into());
        }
        let ends = at(config, "accounts.people.uids").and_then(toml::Value::as_array);
        let ends: Vec<_> = ends
            .into_iter()
            .flatten()
            .map(toml::Value::as_integer)
            .collect();
        let mut rules = Rules {
            apply: strings("accounts.apply")
                .iter()
                .any(|what| what == "logins"),
            kept,
            groups: Names::new(),
            admin_groups: strings("accounts.people.admin_groups"),
            uids: match ends[..] {
                [Some(first), Some(last)]
                    if first > OWNER_UID && first <= last && last <= 65533 =>
                {
                    first..=last
                }
                _ => DEFAULT_UIDS,
            },
            reserved_prefixes,
            open_database: !on("pgvector.signin.closed")
                && !on("accounts.people.logins_before_database_closed"),
            portals: on("desktop.portal.person.enable"),
        };
        let mut groups = strings("accounts.groups");
        groups.retain(|group| rules.may_change(group));
        rules.groups = groups.into_iter().collect();
        rules
    }

    fn may_change(&self, group: &str) -> bool {
        is_posix(group) && !self.is_elevated(group)
    }

    fn is_elevated(&self, group: &str) -> bool {
        let named = self.admin_groups.iter().map(String::as_str);
        named
            .chain(DEFAULT_ADMIN_GROUPS)
            .any(|admin| admin.eq_ignore_ascii_case(group))
    }

    fn refuse_name(&self, name: &str, protected: &Names) -> Option<String> {
        if !is_posix(name) {
            return Some(format!("invalid POSIX account name {name:?}"));
        }
        if protected.contains(name) {
            return Some(format!("protected identity '{name}'"));
        }
        let mut prefixes = self.reserved_prefixes.iter();
        prefixes
            .find(|prefix| !prefix.is_empty() && name.starts_with(*prefix))
            .map(|prefix| format!("reserved prefix '{prefix}' on account name '{name}'"))
    }

    fn refuse_uid(&self, uid: i64) -> Option<String> {
        if uid <= OWNER_UID {
            return Some(format!("reserved or owner uid {uid}"));
        }
        let (first, last) = (self.uids.start(), self.uids.end());
        (!self.uids.contains(&uid))
            .then(|| format!("uid {uid} outside allowed range {first}..{last}"))
    }

    /// Why this person gets no login here, checked before any change is planned.
    fn refuse_person(&self, person: &Person, protected: &Names) -> Option<String> {
        let name = &person.name;
        self.refuse_name(name, protected)
            .or_else(|| self.refuse_uid(person.uid))
            .or_else(|| refuse_display(&person.display))
            .or_else(|| refuse_password(&person.password))
            .or_else(|| {
                let group = person
                    .groups
                    .iter()
                    .find(|group| !is_posix(group) || (!person.admin && self.is_elevated(group)))?;
                Some(format!(
                    "elevated group '{group}' refused for non-admin '{name}'"
                ))
            })
    }

    /// Why `change` must not reach `name`, whose user number is `uid` when the login exists. It asks
    /// again what the plan asked: this is the last check before a command runs as root.
    fn refuse_change(&self, name: &str, uid: Option<i64>, change: &Change) -> Option<String> {
        self.refuse_name(name, &self.kept)
            .or_else(|| uid.and_then(|uid| self.refuse_uid(uid)))
            .or_else(|| match change {
                Change::Create(uid, display) => {
                    self.refuse_uid(*uid).or_else(|| refuse_display(display))
                }
                Change::Password(hash) => refuse_password(hash),
                Change::Group(_, group) if !self.may_change(group) => {
                    Some(format!("refused elevated or invalid group '{group}'"))
                }
                _ => None,
            })
    }
}

/// What useradd, /etc/passwd or a shell would misread, and what does not print.
static UNSAFE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"^-|[:,=\\";$`|\&<>\p{C}\p{Z}&&[^ ]]"#).ok());

/// Whether others may see this name. Any other printable one passes: the login of a refused person is closed.
fn refuse_display(display: &str) -> Option<String> {
    let fine = display.chars().count() <= 128
        && UNSAFE
            .as_ref()
            .is_some_and(|unsafe_text| !unsafe_text.is_match(display));
    (!fine).then(|| {
        let mark = if display.contains('\'') { '"' } else { '\'' };
        let shown = display.escape_debug().to_string().replace("\\'", "'");
        format!("unsafe display/GECOS {mark}{shown}{mark}")
    })
}

fn refuse_password(hash: &str) -> Option<String> {
    (!hash.is_empty() && !mios_access::is_password(hash))
        .then(|| "invalid password hash format".into())
}

/// The only things that can happen to a login.
#[derive(Debug, PartialEq)]
enum Change {
    Create(i64, String),
    /// The day the login expires: BLOCKED, or "" for never.
    Expire(&'static str),
    Password(String),
    /// -a (add) or -d (remove), and the group.
    Group(&'static str, String),
    EndSessions,
    StartPortal,
    StopPortal,
}

impl Change {
    /// The command, and what it reads: a password as an argument would show in the process list.
    fn command(&self, name: &str) -> (Vec<String>, Option<String>) {
        let own = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect();
        let portal = |kind| format!("mios-portal-person@{name}.{kind}");
        match self {
            Change::Create(uid, display) => {
                let uid = uid.to_string();
                (
                    own(&["useradd", "-m", "-U", "-u", &uid, "-c", display, name]),
                    None,
                )
            }
            Change::Expire(day) => (own(&["usermod", "-e", day, name]), None),
            Change::Password(hash) => (own(&["chpasswd", "-e"]), Some(format!("{name}:{hash}\n"))),
            Change::Group(flag, group) => (own(&["gpasswd", flag, name, group]), None),
            Change::EndSessions => (own(&["loginctl", "terminate-user", name]), None),
            Change::StartPortal => (own(&["systemctl", "start", &portal("socket")]), None),
            Change::StopPortal => {
                let terminal = format!("mios-ttyd-person@{name}.service");
                let (socket, service) = (portal("socket"), portal("service"));
                (
                    own(&["systemctl", "stop", &socket, &service, &terminal]),
                    None,
                )
            }
        }
    }
}

/// One line of the report, and the change it stands for, if any.
#[derive(Debug, PartialEq)]
struct Step {
    what: String,
    name: String,
    change: Option<Change>,
}

fn step(what: String, name: &str, change: impl Into<Option<Change>>) -> Step {
    Step {
        what,
        name: name.to_owned(),
        change: change.into(),
    }
}

struct Login {
    name: String,
    uid: i64,
    shell: String,
}

/// The records of passwd or group. getent asks every source of nsswitch.conf; a static binary would see
/// only the file. None: there is no record `key`.
fn records(table: &str, key: Option<&str>) -> Outcome<Option<Vec<Vec<String>>>> {
    let mut command = vec!["getent", table];
    command.extend(key);
    let done = run(&command, None, None).map_err(|e| format!("getent: {e}"))?;
    match done.code {
        0 => {}
        2 if key.is_some() => return Ok(None),
        code => return Err(format!("getent {table}: exit status {code}").into()),
    }
    let text = String::from_utf8_lossy(&done.stdout);
    let fields = |line: &str| line.split(':').map(str::to_owned).collect();
    Ok(Some(text.lines().map(fields).collect()))
}

fn logins(key: Option<&str>) -> Outcome<Vec<Login>> {
    let rows = records("passwd", key)?.unwrap_or_default();
    let login = |row: Vec<String>| match &row[..] {
        [name, _, uid, _, _, _, shell] => Ok(Login {
            name: name.clone(),
            uid: uid.parse()?,
            shell: shell.clone(),
        }),
        _ => Err("getent passwd: a record without seven fields".into()),
    };
    rows.into_iter().map(login).collect()
}

/// What this machine has now.
struct Machine {
    logins: Vec<Login>,
    /// {login: (password hash, expiry day)}
    passwords: HashMap<String, (String, String)>,
    /// {group: its logins}
    members: BTreeMap<String, Names>,
    /// The logins that packages declare for themselves, such as the one of Podman machines.
    packaged: Names,
}

impl Machine {
    fn read() -> Outcome<Machine> {
        let shadow = read("/etc/shadow".as_ref())?;
        let mut packaged = Names::new();
        for path in files("/usr/lib/sysusers.d", "conf")?
            .into_iter()
            .chain(files("/etc/sysusers.d", "conf")?)
        {
            packaged.extend(sysusers(&read(&path)?));
        }
        let groups = records("group", None)?.unwrap_or_default();
        Ok(Machine {
            logins: logins(None)?,
            passwords: passwords(&shadow),
            members: groups.into_iter().filter_map(members).collect(),
            packaged,
        })
    }
}

fn read(path: &Path) -> Outcome<String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()).into())
}

/// The visible files of a drop-in folder that may not exist, dangling links included.
fn files(folder: impl AsRef<Path>, extension: &str) -> Outcome<Vec<PathBuf>> {
    let folder = folder.as_ref();
    let entries = match fs::read_dir(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(|e| format!("{}: {e}", folder.display()))?,
    };
    let mut paths = entries
        .map(|entry| Ok(entry?.path()))
        .collect::<Outcome<Vec<_>>>()?;
    paths.retain(|path| {
        path.extension().is_some_and(|e| e == extension)
            && !path
                .file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
    });
    Ok(paths)
}

fn passwords(shadow: &str) -> HashMap<String, (String, String)> {
    let fields = shadow
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>());
    fields
        .filter(|f| f.len() > 7)
        .map(|f| (f[0].to_owned(), (f[1].to_owned(), f[7].to_owned())))
        .collect()
}

fn members(row: Vec<String>) -> Option<(String, Names)> {
    let names = row.get(3)?.split(',').filter(|name| !name.is_empty());
    Some((row[0].clone(), names.map(str::to_owned).collect()))
}

fn sysusers(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let kind = words.next()?;
        kind.starts_with('u')
            .then(|| words.next().map(str::to_owned))?
    })
}

/// The owner's login and the system accounts.
fn owners(logins: &[Login]) -> impl Iterator<Item = String> + '_ {
    logins
        .iter()
        .filter(|login| login.uid <= OWNER_UID)
        .map(|login| login.name.clone())
}

/// The changes that make the logins follow the people.
fn plan(people: &[Person], machine: &Machine, rules: &Rules) -> Vec<Step> {
    let owners: Names = owners(&machine.logins).collect();
    let protected: Names = [&rules.kept, &machine.packaged, &owners]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let all: BTreeSet<&str> = machine.logins.iter().map(|l| l.name.as_str()).collect();
    let have: BTreeMap<&str, &Login> = machine
        .logins
        .iter()
        .filter(|login| {
            rules.uids.contains(&login.uid) && rules.refuse_name(&login.name, &protected).is_none()
        })
        .map(|login| (login.name.as_str(), login))
        .collect();
    let mut taken: BTreeSet<i64> = machine.logins.iter().map(|login| login.uid).collect();
    let now = |name: &str| {
        let entry = machine.passwords.get(name);
        entry.map_or(("", ""), |(hash, expiry)| (hash.as_str(), expiry.as_str()))
    };
    let mut steps = Vec::new();
    let mut follow = BTreeSet::new();
    for person in people.iter().filter(|person| person.linux) {
        let (name, uid) = (person.name.as_str(), person.uid);
        if (1..=OWNER_UID).contains(&uid) || owners.contains(name) {
            continue;
        }
        if let Some(reason) = rules.refuse_person(person, &protected) {
            steps.push(step(format!("refuse '{name}': {reason}"), name, None));
            continue;
        }
        match have.get(name) {
            Some(login) if login.uid != uid => {
                let what = format!(
                    "refuse {name}: database uid {uid} does not match existing uid {}",
                    login.uid
                );
                steps.push(step(what, name, None));
                continue;
            }
            Some(_) => {}
            None if rules.open_database && !person.admin => {
                let what = format!(
                    "not create {name}: this machine's PostgreSQL lets every program in without proof \
                     ([pgvector.signin].closed is false), so a login of someone who is not an administrator \
                     could make itself one"
                );
                steps.push(step(what, name, None));
                continue;
            }
            None if taken.contains(&uid) || all.contains(name) => {
                let what = format!("not create {name}: the name or the number {uid} is taken here");
                steps.push(step(what, name, None));
                continue;
            }
            None => {
                let create = Change::Create(uid, person.display.clone());
                steps.push(step(format!("create the login {name}"), name, create));
                taken.insert(uid);
            }
        }
        follow.insert(name);
        let (hash, expiry) = now(name);
        if expiry == BLOCKED {
            steps.push(step(
                format!("let {name} in again"),
                name,
                Change::Expire(""),
            ));
        }
        if !person.password.is_empty() && person.password != hash {
            let what = format!("give {name} the password in PostgreSQL");
            steps.push(step(what, name, Change::Password(person.password.clone())));
        }
        for (group, members) in &machine.members {
            let wanted = person.groups.contains(group);
            if rules.groups.contains(group) && wanted != members.contains(name) {
                let (verb, flag) = if wanted {
                    ("add", "-a")
                } else {
                    ("remove", "-d")
                };
                let what = format!("{verb} {name}: group {group}");
                steps.push(step(what, name, Change::Group(flag, group.clone())));
            }
        }
    }
    for (name, login) in have {
        let shell = login.shell.rsplit('/').next();
        if follow.contains(name)
            || matches!(shell, Some("nologin" | "false"))
            || now(name).1 == BLOCKED
        {
            continue;
        }
        let what = format!("block {name}: PostgreSQL gives no login");
        steps.push(step(what, name, Change::Expire(BLOCKED)));
        if Path::new(&format!("/run/user/{}", login.uid)).is_dir() {
            steps.push(step(
                format!("end the sessions of {name}"),
                name,
                Change::EndSessions,
            ));
        }
    }
    steps
}

/// Starts the own Portal of each person who is not an administrator, has "portal" in PostgreSQL and a
/// login here with the same number; stops it for everyone else. `active`: whose socket runs now.
fn portal_plan(people: &[Person], logins: &[Login], active: &Names, rules: &Rules) -> Vec<Step> {
    let protected: Names = rules.kept.iter().cloned().chain(owners(logins)).collect();
    let allowed = |name: &str| rules.refuse_name(name, &protected).is_none();
    let numbers: HashMap<&str, i64> = logins.iter().map(|l| (l.name.as_str(), l.uid)).collect();
    let wanted = people.iter().filter(|person| {
        rules.portals
            && person.linux
            && !person.admin
            && person.services.contains("portal")
            && allowed(&person.name)
            && rules.refuse_uid(person.uid).is_none()
            && numbers.get(person.name.as_str()) == Some(&person.uid)
    });
    let wanted: BTreeSet<&str> = wanted.map(|person| person.name.as_str()).collect();
    let active: BTreeSet<&str> = active
        .iter()
        .map(String::as_str)
        .filter(|n| allowed(n))
        .collect();
    let start = wanted.difference(&active).map(|name| {
        step(
            format!("start the Portal of {name}"),
            name,
            Change::StartPortal,
        )
    });
    let stop = active.difference(&wanted).map(|name| {
        step(
            format!("stop the Portal of {name}"),
            name,
            Change::StopPortal,
        )
    });
    start.chain(stop).collect()
}

/// The logins whose own Portal socket runs now.
fn active_portals() -> Outcome<Names> {
    #[rustfmt::skip]
    let list = [
        "systemctl", "list-units", "--plain", "--no-legend", "--state=active,activating,failed",
        "mios-portal-person@*.socket",
    ];
    let done = run(&list, None, None).map_err(|e| format!("systemctl: {e}"))?;
    let text = String::from_utf8_lossy(&done.stdout);
    let units = text
        .lines()
        .filter_map(|line| line.split_whitespace().next());
    let names = units.filter_map(|unit| {
        unit.strip_prefix("mios-portal-person@")?
            .strip_suffix(".socket")
    });
    Ok(names.map(str::to_owned).collect())
}

/// Every change of a login runs here; false: it was refused and no command ran. A refusal or a failed
/// command does not stop the others.
fn change_login(name: &str, change: &Change, rules: &Rules) -> Outcome<bool> {
    let uid = logins(Some(name))?.first().map(|login| login.uid);
    if let Some(reason) = rules.refuse_change(name, uid, change) {
        say(&format!("Refused for {name}: {reason}"));
        return Ok(false);
    }
    let (command, input) = change.command(name);
    let failed = |e| format!("{}: {e}", command[0]);
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::inherit()
        })
        .spawn()
        .map_err(failed)?;
    if let Some((mut pipe, input)) = child.stdin.take().zip(input) {
        let _ = pipe.write_all(input.as_bytes()); // the exit status tells whether it was read
    }
    let status = child.wait().map_err(failed)?;
    if !status.success() {
        let code = status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(0));
        say(&format!(
            "{} failed for {name} (exit status {code})",
            command[0]
        ));
    }
    Ok(true)
}

/// Carries the steps out, if `really`, and returns their lines of the report.
fn follow(steps: Vec<Step>, really: bool, rules: &Rules) -> Outcome<Vec<String>> {
    for step in steps.iter().filter(|_| really) {
        if let Some(change) = &step.change {
            change_login(&step.name, change, rules)?;
        }
    }
    let mood = if really { "" } else { "would " };
    Ok(steps
        .iter()
        .map(|step| format!("{mood}{}", step.what))
        .collect())
}

/// One pass: what it did or would do, and the people it followed. `check`: change nothing.
fn sync(rules: &Rules, check: bool) -> Outcome<(Vec<String>, Vec<Person>)> {
    let rows: Vec<Json> = match mios_access::from_database() {
        Some(rows) => {
            if let Err(e) = mios_access::save(&rows) {
                say(&format!(
                    "The signed copy of the people was not renewed: {e}"
                ));
            }
            rows
        }
        None => match mios_access::load() {
            Some(rows) => rows,
            None => {
                let line = "PostgreSQL does not answer and there is no signed copy of its people: nothing changes";
                return Ok((vec![line.into()], Vec::new()));
            }
        },
    };
    let people = mios_access::people(&rows);
    // SAFETY: a constant C string.
    let writable = unsafe { libc::access(c"/etc".as_ptr(), libc::W_OK) } == 0;
    let steps = plan(&people, &Machine::read()?, rules);
    let mut lines = follow(steps, !check && rules.apply && writable, rules)?;
    let portals = portal_plan(&people, &logins(None)?, &active_portals()?, rules);
    lines.extend(follow(portals, !check, rules)?);
    Ok((lines, people))
}

/// Forge keeps logins of its own. They are only compared.
fn forge_logins(people: &[Person], config: &toml::Value) -> Outcome<Vec<String>> {
    let listed = mios_credentials::forge_cli(config, &["admin", "user", "list"], None)?;
    if listed.code != 0 {
        return Ok(vec!["Forge does not answer".into()]);
    }
    let owner = mios_credentials::surface_user("forge", config)?.to_lowercase();
    Ok(compare_forge(
        people,
        &String::from_utf8_lossy(&listed.stdout),
        owner,
    ))
}

fn compare_forge(people: &[Person], table: &str, owner: String) -> Vec<String> {
    let named = |pick: fn(&Person) -> bool| -> Names {
        people
            .iter()
            .filter(|person| pick(person))
            .map(|person| person.name.clone())
            .collect()
    };
    let mut skip = named(|person| person.uid <= OWNER_UID);
    skip.insert(owner);
    let want = &named(|person| person.services.contains("forge")) - &skip;
    let have: Names = table
        .lines()
        .filter_map(|row| {
            let mut words = row.split_whitespace();
            let id = words.next()?;
            id.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| words.next().map(str::to_lowercase))?
        })
        .filter(|name| !skip.contains(name))
        .collect();
    let give = want
        .difference(&have)
        .map(|name| format!("would give {name} a login on Forge"));
    let block = have
        .difference(&want)
        .map(|name| format!("would block {name} on Forge: PostgreSQL gives no access"));
    give.chain(block).collect()
}

/// The vendor and host tiers. One that is there but cannot be read is an error: without it a login the
/// owner keeps would be blocked.
fn config() -> Outcome<toml::Value> {
    let (vendor, vendor_folder, host, host_folder, ..) =
        mios_resolver::layers::resolve_tier_dirs(None);
    let mut layers = vec![vendor, host];
    layers.extend(files(vendor_folder, "toml")?);
    layers.extend(files(host_folder, "toml")?);
    layers.retain(|path| path.symlink_metadata().is_ok());
    if let Some(path) = layers.iter().find(|path| !path.is_file()) {
        return Err(format!("{}: not a regular file", path.display()).into());
    }
    if layers.is_empty() {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    Ok(mios_resolver::resolve_below_user(None)?)
}

fn report(lines: &[String], nothing: &str) {
    say(&if lines.is_empty() {
        nothing.to_owned()
    } else {
        lines.join("\n")
    });
}

fn once(check: bool) -> Outcome<()> {
    let config = config()?;
    let (lines, people) = sync(&Rules::new(&config), check)?;
    report(&lines, "Nothing to change");
    report(
        &forge_logins(&people, &config)?,
        "Nothing to change on Forge",
    );
    Ok(())
}

fn daemon() -> Outcome<()> {
    let rules = Rules::new(&config()?);
    let mut last = None;
    loop {
        // A pass that fails stops there; the next one tries again.
        let lines =
            sync(&rules, false).map_or_else(|e| vec![format!("pass failed: {e}")], |done| done.0);
        if last.as_ref() != Some(&lines) {
            report(&lines, "Nothing to change");
            last = Some(lines);
        }
        std::thread::sleep(PAUSE);
    }
}

fn main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-account-sync", DOC, args) {
        return code;
    }
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    if !matches!(words[..], [] | ["--daemon"] | ["--check"]) {
        say(DOC);
        return if words == ["-h"] { 0 } else { 2 };
    }
    // SAFETY: it takes nothing and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("mios-account-sync reads /etc/shadow: run it with sudo");
        return 1;
    }
    let done = if words == ["--daemon"] {
        daemon()
    } else {
        once(words == ["--check"])
    };
    done.map_or_else(
        |e| {
            eprintln!("mios-account-sync: {e}");
            1
        },
        |()| 0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: &str = r#"
        [accounts]
        apply = ["logins"]
        groups = ["video", "render", "wheel", "Docker"]
        keep = ["mios-editor"]
        [pgvector.signin]
        closed = true
        [desktop.portal.person]
        enable = true
        [identity]
        username = " user ""#;
    const ROWS: &str = r#"[
      {"name":"user","uid":1000,"os_targets":"both","password_hash":"$6$db$x"},
      {"name":"anna","uid":2001,"display":"Ann\u00e1 O'N","os_targets":"both","groups":"video,docker","is_admin":true,"password_hash":"$6$salt$anna","meta":{"services":["forge","portal"]}},
      {"name":"bob","uid":2002,"os_targets":"both","groups":"render","password_hash":"$6$b$b","meta":{"services":["portal"]}},
      {"name":"carl","uid":2003,"os_targets":"linux","password_hash":"$6$c$new","meta":{"services":["portal"]}},
      {"name":"newp","uid":2020,"os_targets":"both","password_hash":"$6$c$new"},
      {"name":"wrong","uid":70000,"os_targets":"both"},
      {"name":"nouid","uid":null,"os_targets":"both"},
      {"name":"elev","uid":2021,"groups":"docker","os_targets":"both"},
      {"name":"dash","uid":2022,"display":"-o'x","os_targets":"both"},
      {"name":"mios-cli-1","uid":2023,"os_targets":"both"},
      {"name":"pkg","uid":2004,"os_targets":"both"},
      {"name":"twin","uid":2005,"os_targets":"both","is_admin":true},
      {"name":"gone","uid":2007,"os_targets":"both"},
      {"name":"none","uid":2030,"os_targets":"none"}]"#;

    fn rules(text: &str) -> Rules {
        Rules::new(&toml::from_str(text).unwrap())
    }

    fn everyone() -> Vec<Person> {
        let Json::List(rows) = Json::parse(ROWS).unwrap() else {
            panic!()
        };
        mios_access::people(&rows)
    }

    fn machine() -> Machine {
        let login = |(name, uid, shell): &(&str, i64, &str)| Login {
            name: name.to_string(),
            uid: *uid,
            shell: shell.to_string(),
        };
        let group = |row: &str| members(row.split(':').map(str::to_owned).collect());
        let sh = "/bin/bash";
        #[rustfmt::skip]
        let logins = [
            ("root", 0, sh), ("user", 1000, sh), ("mios-editor", 2100, sh), ("bob", 2002, sh), ("carl", 2003, sh),
            ("pkg", 2004, sh), ("nolog", 2005, "/usr/sbin/nologin"), ("gone", 2006, sh), ("dora", 2010, sh),
        ];
        Machine {
            logins: logins.iter().map(login).collect(),
            passwords: passwords(
                "bob:$6$b$b:1::::::\ncarl:$6$c$old:1:::::1:\ngone:!:1:::::1:\nshort:x\n",
            ),
            members: [
                "wheel:x:10:user",
                "video:x:11:user,dora",
                "render:x:12:carl",
            ]
            .into_iter()
            .filter_map(group)
            .collect(),
            packaged: sysusers("u pkg 2004\n# u bob\nu! never\ng dora\n").collect(),
        }
    }

    fn lines(steps: &[Step]) -> Vec<&str> {
        steps.iter().map(|step| step.what.as_str()).collect()
    }

    /// The lines and commands of the Python for the same people and the same machine.
    #[test]
    fn logins_follow_the_people() {
        let steps = plan(&everyone(), &machine(), &rules(ON));
        assert_eq!(
            lines(&steps),
            [
                "create the login anna",
                "give anna the password in PostgreSQL",
                "add anna: group video",
                "add bob: group render",
                "let carl in again",
                "give carl the password in PostgreSQL",
                "remove carl: group render",
                "create the login newp",
                "give newp the password in PostgreSQL",
                "refuse 'wrong': uid 70000 outside allowed range 2000..29999",
                "refuse 'nouid': reserved or owner uid 0",
                "refuse 'elev': elevated group 'docker' refused for non-admin 'elev'",
                "refuse 'dash': unsafe display/GECOS \"-o'x\"",
                "refuse 'mios-cli-1': reserved prefix 'mios-cli-' on account name 'mios-cli-1'",
                "refuse 'pkg': protected identity 'pkg'",
                "not create twin: the name or the number 2005 is taken here",
                "refuse gone: database uid 2007 does not match existing uid 2006",
                "block dora: PostgreSQL gives no login",
            ]
        );
        let commands: Vec<_> = steps
            .iter()
            .filter_map(|step| Some(step.change.as_ref()?.command(&step.name)))
            .map(|(command, input)| (command.join(" "), input.unwrap_or_default()))
            .collect();
        let quiet = |command: &str| (command.to_owned(), String::new());
        assert_eq!(
            commands,
            [
                quiet("useradd -m -U -u 2001 -c Ann\u{e1} O'N anna"),
                ("chpasswd -e".into(), "anna:$6$salt$anna\n".into()),
                quiet("gpasswd -a anna video"),
                quiet("gpasswd -a bob render"),
                quiet("usermod -e  carl"),
                ("chpasswd -e".into(), "carl:$6$c$new\n".into()),
                quiet("gpasswd -d carl render"),
                quiet("useradd -m -U -u 2020 -c  newp"),
                ("chpasswd -e".into(), "newp:$6$c$new\n".into()),
                quiet("usermod -e 1 dora"),
            ]
        );
    }

    #[test]
    fn an_open_database_gives_only_administrators_a_new_login() {
        let steps = plan(&everyone(), &machine(), &rules("[accounts]"));
        let what = lines(&steps);
        assert!(what.contains(&"create the login anna"));
        assert!(what
            .iter()
            .any(|line| line.starts_with("not create newp: this machine's PostgreSQL")));
        // Without [accounts].keep nothing protects this one.
        assert!(what.contains(&"block mios-editor: PostgreSQL gives no login"));
    }

    #[test]
    fn a_new_person_may_come_before_the_database_is_closed_and_without_a_password() {
        let person = Person {
            name: "gaboo".into(),
            uid: 2050,
            linux: true,
            ..Person::default()
        };
        let changes = |settings: &str| -> Vec<Change> {
            let steps = plan(std::slice::from_ref(&person), &machine(), &rules(settings));
            let own = steps.into_iter().filter(|step| step.name == "gaboo");
            own.filter_map(|step| step.change).collect()
        };
        let create = || [Change::Create(2050, String::new())];
        assert_eq!(changes("[pgvector.signin]\nclosed = true"), create());
        assert_eq!(
            changes("[accounts.people]\nlogins_before_database_closed = true"),
            create()
        );
        assert_eq!(
            changes("[accounts.people]\nlogins_before_database_closed = false"),
            []
        );
    }

    #[test]
    fn portals_run_for_people_with_a_login_only() {
        let active = ["carl", "old", "user"].map(str::to_owned).into();
        let steps = portal_plan(&everyone(), &machine().logins, &active, &rules(ON));
        assert_eq!(
            lines(&steps),
            ["start the Portal of bob", "stop the Portal of old"]
        );
        let stop = Change::StopPortal.command("old").0.join(" ");
        assert_eq!(
            stop,
            "systemctl stop mios-portal-person@old.socket mios-portal-person@old.service \
             mios-ttyd-person@old.service"
        );
        let off = portal_plan(&everyone(), &machine().logins, &active, &rules(""));
        assert_eq!(
            lines(&off),
            ["stop the Portal of carl", "stop the Portal of old"]
        );
    }

    #[test]
    fn the_last_check_refuses_what_no_plan_may_ask() {
        let rules = rules(ON);
        let refused = |name, uid, change| rules.refuse_change(name, uid, &change).is_some();
        for name in [
            "user",
            "root",
            "mios",
            "mios-editor",
            "mios-cli-1",
            "-o",
            "a:b",
            "a\nb",
            "",
        ] {
            assert!(refused(name, None, Change::Expire(BLOCKED)), "{name:?}");
        }
        assert!(refused("anna", Some(1000), Change::Expire(BLOCKED)));
        assert!(refused("anna", Some(983), Change::StartPortal));
        assert!(refused("anna", None, Change::Create(0, String::new())));
        assert!(refused("anna", None, Change::Create(2001, "a:0:0".into())));
        assert!(refused(
            "anna",
            Some(2001),
            Change::Password("$6$a$b\nroot:$6$a$b".into())
        ));
        for group in ["wheel", "docker", "root", "S-1-5-32-544", "a b"] {
            assert!(
                refused("anna", Some(2001), Change::Group("-a", group.into())),
                "{group}"
            );
        }
        assert!(!refused(
            "anna",
            Some(2001),
            Change::Group("-a", "video".into())
        ));
        assert_eq!(rules.groups, ["render", "video"].map(str::to_owned).into());
    }

    /// Without the check this would run, or fail to start, a command for a login that does not exist.
    #[test]
    fn a_refused_change_runs_no_command() {
        let ran = change_login("mios-cli-1", &Change::EndSessions, &rules(ON));
        assert!(!ran.unwrap());
    }

    /// Every person here is new, has a number that is free, and only one thing wrong.
    #[test]
    fn a_person_with_an_unsafe_value_gets_no_command() {
        let open = "[accounts]\ngroups = [\"video\", \"wheel\", \"root\"]\n[pgvector.signin]\nclosed = true";
        let mut rules = rules(open);
        let alice = Person {
            name: "alice".into(),
            uid: 2050,
            display: "Alice Example".into(),
            linux: true,
            password: "$6$rounds=5000$saltsalt$abcdefghijklmnop".into(),
            ..Person::default()
        };
        let changes = |person: &Person, rules: &Rules| {
            let steps = plan(std::slice::from_ref(person), &machine(), rules);
            let own = steps.into_iter().filter(|step| step.name == person.name);
            own.filter(|step| step.change.is_some()).count()
        };
        assert_eq!(changes(&alice, &rules), 2, "a login and its password");

        #[rustfmt::skip]
        let numbers = [0, -1, 500, 1000, 1001, 1999, 30000, 65534, 4294967295];
        for uid in numbers {
            let person = Person {
                uid,
                ..alice.clone()
            };
            assert_eq!(changes(&person, &rules), 0, "{uid}");
        }
        for uid in ["true", "false", "\"2050\"", "null", "2050.0"] {
            let row = format!(r#"[{{"name":"alice","uid":{uid},"os_targets":"both"}}]"#);
            let Json::List(rows) = Json::parse(&row).unwrap() else {
                panic!()
            };
            let person = mios_access::people(&rows).remove(0);
            assert_eq!(changes(&person, &rules), 0, "{uid}");
        }

        let long = "a".repeat(33);
        #[rustfmt::skip]
        let names = [
            "", "-p", "--uid=0", "../root", "alice/bob", "alice\\bob", "alice:x:0", "alice\nroot", "Alice", &long,
            "root", "mios", "nobody", "nfsnobody", "mios-cli-1234", "alice bob",
        ];
        for name in names {
            let person = Person {
                name: name.into(),
                ..alice.clone()
            };
            assert_eq!(changes(&person, &rules), 0, "{name:?}");
        }

        #[rustfmt::skip]
        let displays = [
            "Alice:x:0:0", "Alice,Room1", "Alice\nroot:x:0:0", "-o", "Alice;id", "a=b", "a\\b", "a\"b", "$HOME", "`id`",
            "a|b", "a&b", "a<b", "a>b", "a\tb", "a\u{7f}", "a\u{200b}b", "a\u{378}b", "a\u{2028}b", "a\u{a0}b", &"a".repeat(129),
        ];
        for display in displays {
            let person = Person {
                display: display.into(),
                ..alice.clone()
            };
            assert_eq!(changes(&person, &rules), 0, "{display:?}");
        }

        let hash = &alice.password;
        for password in [
            &format!("{hash}\nroot:{hash}"),
            &format!("{hash}:extra"),
            "not-a-crypt-hash",
        ] {
            let person = Person {
                password: password.into(),
                ..alice.clone()
            };
            assert_eq!(changes(&person, &rules), 0, "{password:?}");
        }

        #[rustfmt::skip]
        let groups = [
            "wheel", "sudo", "adm", "docker", "libvirt", "root", "shadow", "disk", "kmem", "S-1-5-32-544",
            "-a", "--wheel", "audio:x:0", "a/b", "bad\nwheel", "",
        ];
        for group in groups {
            // Even a list of groups that would let it through does not.
            rules.groups.insert(group.into());
            let person = Person {
                groups: [group.to_owned()].into(),
                ..alice.clone()
            };
            assert_eq!(changes(&person, &rules), 0, "{group:?}");
        }
    }

    #[test]
    fn an_ordinary_name_keeps_its_login() {
        #[rustfmt::skip]
        let names = ["", "Zoë Nuñez", "Zoe\u{308}", "Sam (work)", "李雷", "Ann O'Connor-Li", "क्षितिज", &"a".repeat(128)];
        for name in names {
            assert_eq!(refuse_display(name), None, "{name:?}");
        }
    }

    /// The owner, the system accounts and the logins the owner keeps, whatever PostgreSQL says.
    #[test]
    fn the_owner_and_system_accounts_are_left_alone() {
        let rules = rules(ON);
        let login = |name: &str, uid| Login {
            name: name.into(),
            uid,
            shell: "/bin/bash".into(),
        };
        let machine = Machine {
            logins: vec![
                login("root", 0),
                login("mios", 983),
                login("user", 1000),
                login("mios-editor", 2099),
                login("nobody", 65534),
            ],
            passwords: passwords("user:$6$own$x:1:::::1:\n"),
            members: BTreeMap::from([("video".into(), ["user".to_owned()].into())]),
            packaged: Names::new(),
        };
        assert_eq!(plan(&[], &machine, &rules), []);
        for (name, uid) in [
            ("user", 1000),
            ("other", 1000),
            ("user", 2001),
            ("mios", 2001),
            ("root", 0),
            ("svc", 500),
        ] {
            let person = Person {
                name: name.into(),
                uid,
                linux: true,
                password: "$6$db$x".into(),
                ..Person::default()
            };
            assert_eq!(plan(&[person], &machine, &rules), [], "{name} {uid}");
        }
        let kept = Person {
            name: "mios-editor".into(),
            uid: 2099,
            linux: true,
            ..Person::default()
        };
        let steps = plan(&[kept], &machine, &rules);
        assert_eq!(
            lines(&steps),
            ["refuse 'mios-editor': protected identity 'mios-editor'"]
        );
        assert_eq!(steps[0].change, None);
    }

    #[test]
    fn it_only_reports_until_the_owner_names_logins() {
        assert!(rules(ON).apply);
        for text in [
            "",
            "[accounts]\napply = []",
            "[accounts]\napply = [\"image\"]",
        ] {
            assert!(!rules(text).apply, "{text}");
        }
        let rules = rules(ON);
        let steps = plan(&everyone(), &machine(), &rules);
        let said = follow(steps, false, &rules).unwrap();
        assert!(said.contains(&"would create the login anna".into()));
        assert!(said.contains(&"would block dora: PostgreSQL gives no login".into()));
        assert!(said.iter().all(|line| line.starts_with("would ")));
    }

    #[test]
    fn the_shipped_settings_protect_the_administrators_groups() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let rules = rules(&fs::read_to_string(path).unwrap());
        assert!(!rules.apply);
        assert_eq!(rules.uids, 2000..=29999);
        assert!(rules.kept.contains("mios-editor"));
        #[rustfmt::skip]
        let groups = ["wheel", "sudo", "adm", "docker", "libvirt", "root", "shadow", "S-1-5-32-544"];
        for group in groups {
            assert!(
                !rules.groups.contains(group) && rules.is_elevated(group),
                "{group}"
            );
        }
    }

    #[test]
    fn a_portal_needs_its_right_and_a_login_of_the_same_number() {
        let person = |name: &str, uid, services: &[&str], admin| Person {
            name: name.into(),
            uid,
            linux: true,
            admin,
            services: services.iter().map(|name| name.to_string()).collect(),
            ..Person::default()
        };
        let people = [
            person("gaboo", 2000, &["portal"], false),
            person("anna", 2001, &["forge"], false),
            person("boss", 2002, &["portal"], true),
            person("user", 1000, &["portal"], false),
            person("ghost", 2003, &["portal"], false),
            person("moved", 2004, &["portal"], false),
            person("lowuid", 1500, &["portal"], false),
            person("../root", 2005, &["portal"], false),
        ];
        #[rustfmt::skip]
        let numbers = [
            ("gaboo", 2000), ("anna", 2001), ("boss", 2002), ("user", 1000), ("moved", 2999), ("lowuid", 1500),
            ("../root", 2005),
        ];
        let logins = numbers.map(|(name, uid)| Login {
            name: name.into(),
            uid,
            shell: "/bin/bash".into(),
        });
        let active = ["anna", "old", "../evil", "root"].map(str::to_owned).into();
        let steps = portal_plan(&people, &logins, &active, &rules(ON));
        assert_eq!(
            lines(&steps),
            [
                "start the Portal of gaboo",
                "stop the Portal of anna",
                "stop the Portal of old"
            ]
        );
        assert_eq!(
            Change::StartPortal.command("gaboo").0,
            ["systemctl", "start", "mios-portal-person@gaboo.socket"]
        );
        let active = ["gaboo".to_owned()].into();
        let off = portal_plan(&people, &logins, &active, &rules("[accounts]"));
        assert_eq!(lines(&off), ["stop the Portal of gaboo"]);
    }

    #[test]
    fn a_wrong_range_of_numbers_falls_back() {
        for uids in [
            "[1000, 3000]",
            "[3000, 2000]",
            "[2000, 70000]",
            "[2000]",
            "2000",
        ] {
            let rules = rules(&format!("[accounts.people]\nuids = {uids}"));
            assert_eq!(rules.uids, DEFAULT_UIDS, "{uids}");
        }
        assert_eq!(
            rules("[accounts.people]\nuids = [3000, 4000]").uids,
            3000..=4000
        );
    }

    #[test]
    fn forge_is_compared() {
        let table = "ID Username Email\n1 mios m@x true\n2 user u true\n3 Bob b true\n";
        assert_eq!(
            compare_forge(&everyone(), table, "mios".into()),
            [
                "would give anna a login on Forge",
                "would block bob on Forge: PostgreSQL gives no access"
            ]
        );
    }
}
