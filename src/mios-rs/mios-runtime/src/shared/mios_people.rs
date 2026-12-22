// AI-hint: The people of MiOS as mios.toml declares them ([users.<name>], checked against [accounts.people]) and the plan that makes the login database (the account table) follow them on this machine. No password is ever part of it.
// AI-related: usr/lib/mios/mios_people.py, usr/libexec/mios/mios-people, usr/libexec/mios/mios-first-password, usr/libexec/mios/mios-userdb-render, usr/share/mios/mios.toml [accounts.people] [users]
//! A person is a [users.<name>] entry of the vendor or host tier: only root decides who is a person, so
//! callers pass `mios_resolver::resolve_below_user`. The owner is [identity], never such an entry.
//! A declared person gets a row, a change updates it, and a person who is removed, switched off or not meant
//! for this machine is switched off. Only rows made from mios.toml are ever switched off, a row is never
//! deleted, a user number never changes once given, and the rows of the owner, services and programs are
//! never touched.
use super::mios_db_login::SHARED;
use crate::support::{at, run, Finished, Json, Outcome};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[];

/// The owner's user number on every machine.
pub const OWNER_UID: i64 = 1000;
/// `meta.source` of a row made from mios.toml.
const SOURCE: &str = "mios.toml";
/// Who the person is, then their MiOS AI rules.
#[rustfmt::skip]
const PERSON_KEYS: [&str; 9] =
    ["display", "uid", "admin", "machines", "os", "groups", "services", "enabled", "tailscale"];
#[rustfmt::skip]
const RULE_KEYS: [&str; 7] =
    ["allowed_verbs", "denied_verbs", "max_permission", "catalog_only", "email", "rpm_limit", "daily_budget"];
/// Without one of these in [accounts.people] nobody can be checked.
#[rustfmt::skip]
const NEEDED: [&str; 5] = ["uids", "targets", "admin_groups", "admin_services", "reserved_prefixes"];
const LIMIT: Duration = Duration::from_secs(15);
/// Every column but password_hash.
const SQL_ROWS: &str = "SELECT coalesce(jsonb_agg(jsonb_build_object('name', name, 'kind', kind, 'uid', uid, \
    'display', display, 'groups', groups, 'is_admin', is_admin, 'os_targets', os_targets, 'enabled', enabled, \
    'meta', meta) ORDER BY name), '[]') FROM account";
/// The guards are in the SQL too: no statement can reach the owner, a service or a program's row.
const GUARD: &str = "kind = 'user' AND coalesce(uid, 0) <> 1000 AND name <> $2::text AND NOT name LIKE ANY ($3::text[])";

/// Whether `text` can be a login name.
pub fn is_name(text: &str) -> bool {
    text.len() <= 31
        && text.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && text
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// [accounts.people] with what it needs from the rest of mios.toml.
pub struct Settings {
    uids: (i64, i64),
    targets: Vec<String>,
    admin_groups: Vec<String>,
    admin_services: Vec<String>,
    groups: Vec<String>,
    services: BTreeSet<String>,
    default_services: Vec<String>,
    reserved: BTreeSet<String>,
    pub reserved_prefixes: Vec<String>,
    pub owner: String,
}

fn text(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// Err when mios.toml cannot say who the people are: then nothing may change.
pub fn settings(data: &Value) -> Result<Settings, String> {
    let people = at(data, "accounts.people");
    let mut missing = NEEDED.to_vec();
    missing.retain(|key| people.and_then(|p| p.get(key)).is_none());
    if !missing.is_empty() {
        return Err(format!(
            "[accounts.people] has no {}: mios.toml cannot say who the people are",
            missing.join(", ")
        ));
    }
    let bound = |index| at(data, "accounts.people.uids")?.get(index)?.as_integer();
    let uids = match (bound(0), bound(1)) {
        (Some(first), Some(last)) if OWNER_UID < first && first <= last => (first, last),
        _ => {
            return Err(
                "[accounts.people].uids must be [first, last], both above the owner's 1000".into(),
            )
        }
    };
    let names = |key: &str| match at(data, key) {
        None => Ok(Vec::new()),
        Some(Value::Array(rows)) => Ok(rows.iter().map(|row| text(Some(row))).collect()),
        Some(_) => Err(format!(
            "{key} must be a list: mios.toml cannot say who the people are"
        )),
    };
    let tables = |key: &str| {
        let rows = at(data, key).and_then(Value::as_table);
        rows.into_iter().flatten().filter(|row| row.1.is_table())
    };
    let mut reserved =
        BTreeSet::from(["identity.name", "identity.admin_username"].map(|key| text(at(data, key))));
    reserved.extend(names("accounts.keep")?);
    reserved.extend(names("security.local_callers.accounts")?);
    reserved.extend(tables("pgvector.signin.roles").map(|role| text(role.1.get("account"))));
    let mut reserved_prefixes: Vec<String> = names("accounts.people.reserved_prefixes")?;
    reserved_prefixes.retain(|prefix| !prefix.is_empty());
    Ok(Settings {
        uids,
        targets: names("accounts.people.targets")?,
        admin_groups: names("accounts.people.admin_groups")?,
        admin_services: names("accounts.people.admin_services")?,
        groups: names("accounts.groups")?,
        services: tables("tailscale.services")
            .map(|row| row.0.clone())
            .collect(),
        default_services: names("accounts.new_person.services")?,
        reserved,
        reserved_prefixes,
        owner: text(at(data, "identity.username")).trim().to_lowercase(),
    })
}

impl Settings {
    fn is_program(&self, name: &str) -> bool {
        self.reserved_prefixes
            .iter()
            .any(|p| name.starts_with(p.as_str()))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub name: String,
    pub display: String,
    pub uid: i64,
    pub admin: bool,
    pub machines: Vec<String>,
    pub os: Vec<String>,
    pub groups: Vec<String>,
    pub services: Vec<String>,
    pub enabled: bool,
    pub tailscale: String,
}

fn is_tailscale(login: &str) -> bool {
    login.split_once('@').is_some_and(|(user, domain)| {
        !user.is_empty()
            && !user
                .contains(|c: char| c == '"' || c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
            && !domain.is_empty()
            && domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    })
}

fn check(fits: bool, why: &str) -> Result<(), String> {
    fits.then_some(()).ok_or_else(|| why.to_owned())
}

/// Err with the names that `known` refuses, between `before` and `after`.
fn check_all(
    names: &[String],
    known: impl Fn(&String) -> bool,
    before: &str,
    after: &str,
) -> Result<(), String> {
    let wrong: Vec<_> = names.iter().filter(|name| !known(name)).cloned().collect();
    check(
        wrong.is_empty(),
        &format!("{before} {}{after}", wrong.join(", ")),
    )
}

fn flag(entry: &toml::Table, key: &str, default: bool) -> Result<bool, String> {
    let given = entry.get(key).map_or(Some(default), Value::as_bool);
    given.ok_or_else(|| format!("{key} must be true or false"))
}

/// The names under `key`, each once.
fn list(entry: &toml::Table, key: &str, default: &[String]) -> Result<Vec<String>, String> {
    let Some(value) = entry.get(key) else {
        return Ok(default.to_vec());
    };
    let wrong = || format!("{key} must be a list of names");
    let mut names: Vec<String> = Vec::new();
    for name in value.as_array().ok_or_else(wrong)? {
        let name = name.as_str().ok_or_else(wrong)?.to_owned();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// One entry, checked; Err says why it is refused.
#[rustfmt::skip]
fn person(name: &str, entry: &toml::Table, cfg: &Settings) -> Result<Person, String> {
    check(is_name(name), "the name is no login name (a-z, 0-9, _ and -, at most 31 characters)")?;
    check(!cfg.is_program(name), "the name belongs to a program's rows ([accounts.people].reserved_prefixes)")?;
    check(!cfg.reserved.contains(name), "the name belongs to a service account")?;
    let mut keys: Vec<_> = entry.keys().cloned().collect();
    keys.sort_unstable();
    let known = |key: &String| PERSON_KEYS.contains(&key.as_str()) || RULE_KEYS.contains(&key.as_str());
    check_all(&keys, known, "unknown keys", "")?;
    let admin = flag(entry, "admin", false)?;
    let (first, last) = cfg.uids;
    let range = format!("[accounts.people].uids {first}..{last}");
    let uid = entry.get("uid").and_then(Value::as_integer);
    let uid = uid.ok_or_else(|| format!("no uid: give one from {range}"))?;
    check(uid != OWNER_UID, "uid 1000 is the owner's")?;
    check((first..=last).contains(&uid), &format!("uid {uid} is outside {range}"))?;
    let machines = list(entry, "machines", &["*".to_owned()])?;
    let os = list(entry, "os", &[])?;
    check_all(&os, |t| cfg.targets.contains(t), "os names", ", not in [accounts.people].targets")?;
    let groups = list(entry, "groups", &[])?;
    let services = list(entry, "services", &cfg.default_services)?;
    if !admin {
        let why = " make an administrator: that needs admin = true";
        check_all(&groups, |g| !cfg.admin_groups.contains(g), "groups", why)?;
        check_all(&services, |s| !cfg.admin_services.contains(s), "services", why)?;
    }
    let known = |g: &String| cfg.groups.contains(g) || cfg.admin_groups.contains(g);
    check_all(&groups, known, "groups", " are not in [accounts].groups")?;
    check_all(&services, |s| cfg.services.contains(s), "services", " are not in [tailscale.services]")?;
    let fits_windows = name.len() <= 20 || !os.iter().any(|t| t == "windows");
    check(fits_windows, "a local Windows account name has at most 20 characters")?;
    let enabled = flag(entry, "enabled", true)?;
    let tailscale = text(entry.get("tailscale"));
    let fits = tailscale.is_empty() || is_tailscale(&tailscale);
    check(fits, "tailscale must be the person's login on the tailnet (name@domain)")?;
    let unwanted = regex::Regex::new(r"[^\p{L}\p{N}_ .'-]").map_err(|e| e.to_string())?;
    let display = text(entry.get("display"));
    let mut display: String = unwanted.replace_all(&display, "").chars().take(64).collect();
    if display.is_empty() {
        display.push_str(name);
    }
    let name = name.to_owned();
    Ok(Person { name, display, uid, admin, machines, os, groups, services, enabled, tailscale })
}

/// The people of [users] and {name: why refused}. An entry that only holds MiOS AI rules is still a person and
/// needs the rest; a refused entry changes nothing anywhere until it is fixed.
pub fn declared(data: &Value, cfg: &Settings) -> (Vec<Person>, BTreeMap<String, String>) {
    let (mut people, mut refused) = (Vec::<Person>::new(), BTreeMap::new());
    let mut entries: Vec<_> = at(data, "users")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
        .collect();
    entries.sort_by_key(|entry| entry.0);
    for (name, entry) in entries {
        let Some(entry) = entry.as_table() else {
            refused.insert(name.clone(), "not a table".into());
            continue;
        };
        if name.trim().to_lowercase() == cfg.owner {
            let mut extra = PERSON_KEYS.to_vec();
            extra.retain(|key| entry.contains_key(*key));
            extra.sort_unstable();
            if !extra.is_empty() {
                let why = "the owner is [identity], not a person of [users]: remove ";
                refused.insert(name.clone(), format!("{why}{}", extra.join(", ")));
            }
            continue;
        }
        match person(name, entry, cfg) {
            Err(why) => {
                refused.insert(name.clone(), why);
            }
            Ok(person) => match people.iter().find(|known| known.uid == person.uid) {
                Some(Person {
                    name: first, uid, ..
                }) => {
                    refused.insert(name.clone(), format!("uid {uid} is also {first}'s"));
                    refused
                        .entry(first.clone())
                        .or_insert_with(|| format!("uid {uid} is also {name}'s"));
                }
                None => people.push(person),
            },
        }
    }
    people.retain(|person| !refused.contains_key(&person.name));
    (people, refused)
}

/// This machine's name on the tailnet, "" when Tailscale does not say. Never the kernel's hostname: the
/// tailnet's own name is the machine's name in MiOS.
pub fn this_machine() -> String {
    let ask = [
        "tailscale",
        "status",
        "--json",
        "--self=true",
        "--peers=false",
    ];
    match run(&ask, None, Some(Duration::from_secs(10))) {
        Ok(done) if done.code == 0 => machine_name(&String::from_utf8_lossy(&done.stdout)),
        _ => String::new(),
    }
}

fn machine_name(status: &str) -> String {
    let status = Json::parse(status).unwrap_or(Json::Null);
    let full = status
        .get("Self")
        .and_then(|own| own.get("DNSName"))
        .and_then(Json::as_str);
    let name = full
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if is_name(&name) {
        name
    } else {
        String::new()
    }
}

/// The people with an account on this machine, and {name: why} of those who cannot be placed because this
/// machine's name is unknown (their rows stay as they are). The rest are meant for other machines only.
pub fn for_machine<'a>(
    people: impl IntoIterator<Item = &'a Person>,
    machine: &str,
) -> (Vec<&'a Person>, BTreeMap<String, String>) {
    let (mut here, mut unknown) = (Vec::new(), BTreeMap::new());
    for person in people {
        if person
            .machines
            .iter()
            .any(|m| m == "*" || (!machine.is_empty() && m == machine))
        {
            here.push(person);
        } else if machine.is_empty() {
            let why = "this machine's name on the tailnet is not known now; ";
            unknown.insert(
                person.name.clone(),
                format!("{why}{}", person.machines.join(", ")),
            );
        }
    }
    (here, unknown)
}

fn os_targets(person: &Person) -> &'static str {
    let on = |target: &str| person.os.iter().any(|t| t == target);
    match (on("linux"), on("windows")) {
        (true, true) => "both",
        (true, false) => "linux",
        (false, true) => "windows",
        (false, false) => "none",
    }
}

type Columns = Vec<(&'static str, Json)>;

/// The columns decided for a person; `meta` keeps what others put there.
fn columns(person: &Person, meta: Option<&Json>) -> Columns {
    let mut fields = match meta {
        Some(Json::Dict(fields)) => fields.clone(),
        _ => Vec::new(),
    };
    if person.tailscale.is_empty() && meta.is_some_and(is_ours) {
        // mios.toml gave the login before: gone from there, gone here.
        fields.retain(|field| field.0 != "tailscale");
    }
    let mut set = |key: &str, value: Json| match fields.iter_mut().find(|field| field.0 == key) {
        Some(field) => field.1 = value,
        None => fields.push((key.into(), value)),
    };
    set(
        "services",
        Json::List(person.services.iter().cloned().map(Json::Str).collect()),
    );
    if !person.tailscale.is_empty() {
        set("tailscale", Json::Str(person.tailscale.clone()));
    }
    set("source", Json::Str(SOURCE.into()));
    let groups = Some(person.groups.join(",")).filter(|groups| !groups.is_empty());
    vec![
        ("display", Json::Str(person.display.clone())),
        ("uid", Json::Int(person.uid)),
        ("groups", groups.map_or(Json::Null, Json::Str)),
        ("is_admin", Json::Bool(person.admin)),
        ("os_targets", Json::Str(os_targets(person).into())),
        ("enabled", Json::Bool(true)),
        ("meta", Json::Dict(fields)),
    ]
}

fn is_ours(meta: &Json) -> bool {
    meta.get("source").and_then(Json::as_str) == Some(SOURCE)
}

/// Whether the row was made from mios.toml, or taken over for a [users.<name>] entry.
fn made(row: &Json) -> bool {
    row.get("meta").is_some_and(is_ours)
}

fn name_of(row: &Json) -> &str {
    row.get("name").and_then(Json::as_str).unwrap_or_default()
}

fn is_off(row: &Json) -> bool {
    row.get("enabled") == Some(&Json::Bool(false))
}

/// Whose row this is when it may never change.
fn untouchable(row: &Json, cfg: &Settings) -> Option<&'static str> {
    let name = name_of(row);
    if row
        .get("kind")
        .is_some_and(|k| *k != Json::Null && k.as_str() != Some("user"))
    {
        return Some("a service");
    }
    if row.get("uid") == Some(&Json::Int(OWNER_UID)) || name == cfg.owner {
        return Some("the owner");
    }
    cfg.is_program(name).then_some("a program's")
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step<'a> {
    Insert(&'a Person),
    /// Only the columns that differ.
    Update(&'a Person, Columns),
    Disable(String),
}

/// The steps that make the account table follow the people of this machine, and {name: why refused}.
/// `keep` names the entries that were refused or cannot be placed now: their rows stay as they are.
pub fn plan<'a>(
    people: &[&'a Person],
    rows: &[Json],
    cfg: &Settings,
    keep: &BTreeMap<String, String>,
) -> (Vec<Step<'a>>, BTreeMap<String, String>) {
    let (mut steps, mut refused) = (Vec::new(), BTreeMap::new());
    let by_name: BTreeMap<_, _> = rows
        .iter()
        .map(|row| (name_of(row), row))
        .filter(|row| !row.0.is_empty())
        .collect();
    for &person in people {
        let (name, uid) = (person.name.as_str(), person.uid);
        let row = by_name.get(name).copied();
        let holder = by_name
            .iter()
            .rfind(|other| other.1.get("uid") == Some(&Json::Int(uid)));
        let why = if let Some(whose) = row.and_then(|row| untouchable(row, cfg)) {
            format!("the login database has {name} as {whose} account")
        } else if let Some((other, _)) = holder.filter(|other| *other.0 != name) {
            format!(
                "uid {uid} is {other}'s in the login database, and a number is never given twice"
            )
        } else if let Some(Json::Int(has)) = row
            .and_then(|row| row.get("uid"))
            .filter(|has| **has != Json::Int(uid))
        {
            format!("{name} has uid {has} in the login database and keeps it: write uid = {has}")
        } else if row
            .is_some_and(|row| !made(row) && row.get("is_admin") == Some(&Json::Bool(true)))
            && !person.admin
        {
            // Perhaps the owner's own other account.
            format!(
                "the login database has {name} as an administrator that mios.toml did not make: \
                 write admin = true, or choose another name"
            )
        } else {
            let Some(row) = row else {
                steps.push(Step::Insert(person));
                continue;
            };
            let mut changes = columns(person, row.get("meta"));
            changes.retain(|(column, value)| row.get(column).unwrap_or(&Json::Null) != value);
            if !changes.is_empty() {
                steps.push(Step::Update(person, changes));
            }
            continue;
        };
        refused.insert(name.to_owned(), why);
    }
    for (name, row) in by_name {
        let known = people.iter().any(|p| p.name == name) || keep.contains_key(name);
        if !known && made(row) && !is_off(row) && untouchable(row, cfg).is_none() {
            steps.push(Step::Disable(name.to_owned()));
        }
    }
    (steps, refused)
}

/// The switched-on people's rows that mios.toml neither declares nor made. They are never switched off, only
/// reported, so that the owner declares each in [users.<name>] or switches it off.
pub fn others(rows: &[Json], cfg: &Settings, people: &[Person]) -> Vec<String> {
    let mut names = Vec::new();
    for row in rows {
        let name = name_of(row);
        let known = name.is_empty() || people.iter().any(|person| person.name == name);
        if !known && !made(row) && !is_off(row) && untouchable(row, cfg).is_none() {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    names
}

pub fn describe(step: &Step) -> String {
    match step {
        Step::Insert(person) => {
            let not = if person.admin { "" } else { "not an " };
            let services = match person.services.join(", ") {
                none if none.is_empty() => "none".into(),
                services => services,
            };
            let (name, uid, os) = (&person.name, person.uid, os_targets(person));
            format!("add {name} (uid {uid}, {not}administrator, os {os}, services {services})")
        }
        Step::Update(person, changes) => {
            let mut names: Vec<_> = changes.iter().map(|change| change.0).collect();
            names.sort_unstable();
            format!("update {}: {}", person.name, names.join(", "))
        }
        Step::Disable(name) => {
            format!("switch {name} off (not a person of this machine in mios.toml; the row stays)")
        }
    }
}

/// The value as the text PostgreSQL casts.
fn bound(value: Json) -> Json {
    match value {
        Json::Null | Json::Str(_) => value,
        other => Json::Str(other.dumps(true, true)),
    }
}

/// The statements for the steps, every value bound.
pub fn statements(steps: &[Step], cfg: &Settings) -> Vec<Json> {
    let prefixes: Vec<_> = cfg
        .reserved_prefixes
        .iter()
        .map(|p| {
            p.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
                + "%"
        })
        .map(|p| Json::Str(p).dumps(false, false))
        .collect();
    let programs = format!("{{{}}}", prefixes.join(","));
    let statement = |step: &Step| {
        let (Step::Insert(Person { name, .. })
        | Step::Update(Person { name, .. }, _)
        | Step::Disable(name)) = step;
        let mut params = [name, &cfg.owner, &programs]
            .map(|text| Json::Str(text.clone()))
            .to_vec();
        let sql = match step {
            Step::Insert(person) => {
                let given = columns(person, None)
                    .into_iter()
                    .filter(|column| column.0 != "enabled");
                params.extend(given.map(|column| bound(column.1)));
                "INSERT INTO account (name, kind, display, uid, groups, is_admin, os_targets, enabled, meta) \
                 SELECT $1::text, 'user', $4::text, $5::int, $6::text, $7::boolean, $8::text, true, $9::jsonb \
                 WHERE $1::text <> $2::text AND NOT $1::text LIKE ANY ($3::text[])"
                    .to_owned()
            }
            Step::Update(person, changes) => {
                params.push(bound(Json::Int(person.uid)));
                let mut changes = changes.clone();
                changes.sort_by_key(|change| change.0);
                let mut sets = Vec::new();
                for (column, value) in changes {
                    params.push(bound(value));
                    let cast = match column {
                        "uid" => "int",
                        "is_admin" | "enabled" => "boolean",
                        "meta" => "jsonb",
                        _ => "text",
                    };
                    sets.push(format!("{column} = ${}::{cast}", params.len()));
                }
                format!(
                    "UPDATE account SET {} WHERE name = $1::text AND {GUARD} AND (uid IS NULL OR uid = $4::int)",
                    sets.join(", ")
                )
            }
            Step::Disable(_) => {
                format!("UPDATE account SET enabled = false WHERE name = $1::text AND {GUARD}")
            }
        };
        Json::Dict(vec![
            ("sql".into(), Json::Str(sql)),
            ("params".into(), Json::List(params)),
        ])
    };
    steps.iter().map(statement).collect()
}

/// The mios-pg-query command that reaches an account table.
pub struct Database(pub(crate) Vec<String>);

impl Database {
    /// This machine's own database, with mios-pg-query's own login.
    pub fn own() -> Self {
        let program = std::env::var("MIOS_PG_QUERY_BIN");
        Self(vec![program.unwrap_or_else(|_| {
            "/usr/libexec/mios/mios-pg-query".into()
        })])
    }

    /// The account table the Portal reads: this machine's own, or with [shared_login] the shared login database.
    /// Its machine roles may not change account, so root asks this machine's server through its socket as the
    /// superuser. `data` must have its ports derived, as the resolver returns it.
    pub fn portal(data: &Value) -> Outcome<Self> {
        let own = Self::own();
        let machines = text(at(data, "shared_login.machines"));
        // No machines, whatever kind of empty value says so.
        if ["", "{}", "[]", "false", "0"].contains(&machines.as_str()) {
            return Ok(own);
        }
        let port = at(data, "ports.login_db").and_then(Value::as_integer);
        let port = port.ok_or("mios.toml has no [ports].login_db")?;
        let mut command = vec![
            "env".to_owned(),
            format!("MIOS_PGVECTOR_HOST={SHARED}/server"),
            format!("MIOS_PG_PORT={port}"),
            "MIOS_PGVECTOR_USER=postgres".into(),
            "MIOS_PGVECTOR_DB=login".into(),
        ];
        command.extend(own.0);
        Ok(Self(command))
    }

    /// Runs mios-pg-query; Err when it cannot start or does not end in time.
    pub fn query(&self, args: &[&str], input: Option<&[u8]>, limit: Duration) -> Outcome<Finished> {
        let command: Vec<_> = self
            .0
            .iter()
            .map(String::as_str)
            .chain(args.iter().copied())
            .collect();
        let done = run(&command, input, Some(limit))?;
        if done.timed_out {
            return Err(format!("no answer in {} seconds", limit.as_secs()).into());
        }
        Ok(done)
    }

    /// Whether this machine's server of the shared login database is a copy: only the machine in charge writes.
    pub fn is_copy(&self) -> bool {
        self.0.len() > 1
            && self
                .query(&["-At", "SELECT pg_is_in_recovery()"], None, LIMIT)
                .is_ok_and(|done| done.code == 0 && done.stdout.trim_ascii() == b"t")
    }

    /// Every row of the account table (no password), or None while PostgreSQL does not answer or does not know
    /// the owner yet: a database that is being set up must not switch anyone off.
    pub fn read_rows(&self) -> Option<Vec<Json>> {
        let done = self.query(&["-At", SQL_ROWS], None, LIMIT).ok()?;
        if done.code != 0 {
            return None;
        }
        match Json::parse(std::str::from_utf8(&done.stdout).ok()?).ok()? {
            Json::List(rows)
                if rows
                    .iter()
                    .any(|row| row.get("uid") == Some(&Json::Int(OWNER_UID))) =>
            {
                Some(rows)
            }
            _ => None,
        }
    }

    /// Runs the statements in one transaction; the values travel on stdin, never in the process list.
    pub fn write(&self, statements: Vec<Json>) -> Outcome<()> {
        if statements.is_empty() {
            return Ok(());
        }
        let input =
            Json::Dict(vec![("statements".into(), Json::List(statements))]).dumps(false, true);
        let done = self.query(
            &["--exec-json"],
            Some(input.as_bytes()),
            Duration::from_secs(30),
        )?;
        if done.code == 0 {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&done.stderr);
        let said = said.trim();
        let start = said.char_indices().rev().nth(299).map_or(0, |last| last.0);
        Err(said[start..].into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
        identity = { username = "User", name = "mios" }
        ports = { login_db = 8610 }
        [accounts]
        groups = ["video"]
        keep = ["mios-editor"]
        new_person = { services = ["portal"] }
        people = { uids = [2000, 2999], targets = ["linux", "windows"], admin_groups = ["wheel"], admin_services = ["ttyd"], reserved_prefixes = ["mios-cli_"] }
        [security.local_callers]
        accounts = ["mios-ai"]
        [pgvector.signin.roles]
        portal = { account = "mios-portal" }
        [tailscale.services]
        portal = {}
        ttyd = {}
        [users]
        anna = { uid = 2001, display = "Ann\u00e1 <x> \u0928\u093f", os = ["linux", "windows", "linux"], tailscale = "anna@example.com" }
        bert = { uid = 2002, admin = true, groups = ["wheel", "video"], services = ["ttyd"], machines = ["m1"] }
        carl = { uid = 2003, groups = ["wheel"] }
        dora = { uid = 2004 }
        emil = { uid = 2004 }
        fred = { uid = 2005, enabled = false }
        gina = { uid = 2006, machines = ["m2"] }
        hans = { uid = 2007, os = ["windows"] }
        ida = { uid = 2008 }
        jan = { uid = 2009 }
        kim = { uid = 2010 }
        mios-ai = { uid = 2011 }
        mios-cli_1 = { uid = 2012 }
        mios-portal = { uid = 2013 }
        user = { denied_verbs = ["x"] }
        zoe = { uid = 1000, password = "x" }"#;

    const ROWS: &str = r#"[
        {"name":"user","kind":"user","uid":1000,"is_admin":true,"enabled":true,"meta":null},
        {"name":"carl","kind":"user","uid":2003,"enabled":true,"meta":{"source":"mios.toml"}},
        {"name":"fred","kind":"user","uid":2005,"enabled":true,"meta":{"source":"mios.toml"}},
        {"name":"gina","kind":"user","uid":2006,"enabled":false,"meta":{"source":"mios.toml"}},
        {"name":"hans","kind":"user","uid":2007,"display":"H","groups":null,"is_admin":false,"os_targets":"windows",
         "enabled":false,"meta":{"x":1,"source":"mios.toml","tailscale":"old@example.com","services":["portal"]}},
        {"name":"ida","kind":"service","uid":null,"enabled":true,"meta":null},
        {"name":"jan","kind":"user","uid":2050,"enabled":true,"meta":null},
        {"name":"kim","kind":"user","uid":null,"is_admin":true,"enabled":true,"meta":null},
        {"name":"mios-cli_7","kind":"user","uid":null,"enabled":true,"meta":{"source":"mios.toml"}},
        {"name":"old","kind":"user","uid":2060,"enabled":true,"meta":{"services":[]}}]"#;

    fn data() -> Value {
        CONFIG.parse::<toml::Table>().unwrap().into()
    }

    fn rows() -> Vec<Json> {
        match Json::parse(ROWS).unwrap() {
            Json::List(rows) => rows,
            other => panic!("{other:?}"),
        }
    }

    fn lines(refused: &BTreeMap<String, String>) -> Vec<String> {
        refused
            .iter()
            .map(|(name, why)| format!("{name}: {why}"))
            .collect()
    }

    #[test]
    fn declared_people_and_their_plan_are_what_the_python_gave() {
        let cfg = settings(&data()).unwrap();
        let (people, refused) = declared(&data(), &cfg);
        assert_eq!(
            lines(&refused),
            [
                "carl: groups wheel make an administrator: that needs admin = true",
                "dora: uid 2004 is also emil's",
                "emil: uid 2004 is also dora's",
                "mios-ai: the name belongs to a service account",
                "mios-cli_1: the name belongs to a program's rows ([accounts.people].reserved_prefixes)",
                "mios-portal: the name belongs to a service account",
                "zoe: unknown keys password",
            ]
        );
        assert_eq!(people[0].display, "Ann\u{e1} x \u{928}");

        // Without this machine's name nobody meant for one machine is placed, or switched off.
        assert_eq!(
            lines(&for_machine(&people, "").1),
            [
                "bert: this machine's name on the tailnet is not known now; m1",
                "gina: this machine's name on the tailnet is not known now; m2",
            ]
        );
        let (here, unknown) = for_machine(people.iter().filter(|p| p.enabled), "m1");
        assert!(unknown.is_empty());
        let (steps, conflicts) = plan(&here, &rows(), &cfg, &refused);
        assert_eq!(
            lines(&conflicts),
            [
                "ida: the login database has ida as a service account",
                "jan: jan has uid 2050 in the login database and keeps it: write uid = 2050",
                "kim: the login database has kim as an administrator that mios.toml did not make: \
                 write admin = true, or choose another name",
            ]
        );
        assert_eq!(
            steps.iter().map(describe).collect::<Vec<_>>(),
            [
                "add anna (uid 2001, not an administrator, os both, services portal)",
                "add bert (uid 2002, administrator, os none, services ttyd)",
                "update hans: display, enabled, meta",
                "switch fred off (not a person of this machine in mios.toml; the row stays)",
            ]
        );
        assert_eq!(others(&rows(), &cfg, &people), ["old"]);

        let statements = statements(&steps, &cfg);
        let programs = r#""{\"mios-cli\\\\_%\"}""#;
        let params: Vec<_> = statements
            .iter()
            .map(|s| s.get("params").unwrap().dumps(false, true))
            .collect();
        assert_eq!(
            params,
            [
                format!(
                    r#"["anna", "user", {programs}, "Ann\u00e1 x \u0928", "2001", null, "false", "both", "{{\"services\": [\"portal\"], \"source\": \"mios.toml\", \"tailscale\": \"anna@example.com\"}}"]"#
                ),
                format!(
                    r#"["bert", "user", {programs}, "bert", "2002", "wheel,video", "true", "none", "{{\"services\": [\"ttyd\"], \"source\": \"mios.toml\"}}"]"#
                ),
                format!(
                    r#"["hans", "user", {programs}, "2007", "hans", "true", "{{\"services\": [\"portal\"], \"source\": \"mios.toml\", \"x\": 1}}"]"#
                ),
                format!(r#"["fred", "user", {programs}]"#),
            ]
        );
        for statement in &statements {
            let sql = statement.get("sql").and_then(Json::as_str).unwrap();
            assert!(
                sql.contains("name <> $2::text AND NOT name LIKE ANY ($3::text[])")
                    || sql.ends_with(
                        "WHERE $1::text <> $2::text AND NOT $1::text LIKE ANY ($3::text[])"
                    )
            );
        }
        assert_eq!(
            statements[3].get("sql").and_then(Json::as_str),
            Some(
                format!("UPDATE account SET enabled = false WHERE name = $1::text AND {GUARD}")
                    .as_str()
            )
        );
        assert_eq!(
            statements[2].get("sql").and_then(Json::as_str),
            Some(
                "UPDATE account SET display = $5::text, enabled = $6::boolean, meta = $7::jsonb \
                 WHERE name = $1::text AND kind = 'user' AND coalesce(uid, 0) <> 1000 AND name <> $2::text \
                 AND NOT name LIKE ANY ($3::text[]) AND (uid IS NULL OR uid = $4::int)"
            )
        );
    }

    #[test]
    fn every_wrong_entry_is_refused_with_the_reason_the_python_gave() {
        let mut data = data();
        let cfg = settings(&data).unwrap();
        for (name, entry, why) in [
            ("a", "uid = 2001", None),
            (
                "Anna",
                "uid = 2001",
                Some("the name is no login name (a-z, 0-9, _ and -, at most 31 characters)"),
            ),
            (
                "a",
                "uid = 2001\nadmin = 1",
                Some("admin must be true or false"),
            ),
            (
                "a",
                "",
                Some("no uid: give one from [accounts.people].uids 2000..2999"),
            ),
            (
                "a",
                "uid = true",
                Some("no uid: give one from [accounts.people].uids 2000..2999"),
            ),
            ("a", "uid = 1000", Some("uid 1000 is the owner's")),
            (
                "a",
                "uid = 1999",
                Some("uid 1999 is outside [accounts.people].uids 2000..2999"),
            ),
            (
                "a",
                "uid = 3000",
                Some("uid 3000 is outside [accounts.people].uids 2000..2999"),
            ),
            (
                "a",
                "uid = 2001\nmachines = 'm1'",
                Some("machines must be a list of names"),
            ),
            (
                "a",
                "uid = 2001\nos = ['macos']",
                Some("os names macos, not in [accounts.people].targets"),
            ),
            (
                "a",
                "uid = 2001\ngroups = ['nope']",
                Some("groups nope are not in [accounts].groups"),
            ),
            (
                "a",
                "uid = 2001\nservices = ['ttyd']",
                Some("services ttyd make an administrator: that needs admin = true"),
            ),
            (
                "a",
                "uid = 2001\nservices = ['nope']",
                Some("services nope are not in [tailscale.services]"),
            ),
            ("abcdefghijklmnopqrstu", "uid = 2001", None),
            (
                "abcdefghijklmnopqrstu",
                "uid = 2001\nos = ['windows']",
                Some("a local Windows account name has at most 20 characters"),
            ),
            (
                "a",
                "uid = 2001\nenabled = 'yes'",
                Some("enabled must be true or false"),
            ),
            (
                "a",
                "uid = 2001\ntailscale = 'a b@c'",
                Some("tailscale must be the person's login on the tailnet (name@domain)"),
            ),
            (
                "a",
                "uid = 2001\ntailscale = 'a@b@c'",
                Some("tailscale must be the person's login on the tailnet (name@domain)"),
            ),
            (
                "user",
                "uid = 2001\nadmin = true",
                Some("the owner is [identity], not a person of [users]: remove admin, uid"),
            ),
        ] {
            let entry: toml::Table = entry.parse().unwrap();
            data["users"] = toml::Table::from_iter([(name.to_owned(), entry.into())]).into();
            let (people, refused) = declared(&data, &cfg);
            assert_eq!(refused.get(name).map(String::as_str), why, "{name}");
            assert_eq!(people.len(), usize::from(why.is_none()), "{name}");
        }
    }

    #[test]
    fn owners_administrators_and_taken_numbers_are_left_alone() {
        let cfg = settings(&data()).unwrap();
        let (people, _) = declared(&data(), &cfg);
        let person = |name: &str| people.iter().find(|p| p.name == name).unwrap();
        let ask = |people: &[&Person], row: &str| {
            let rows = [Json::parse(row).unwrap()];
            let (steps, refused) = plan(people, &rows, &cfg, &BTreeMap::new());
            let steps: Vec<_> = steps.iter().map(describe).collect();
            (steps, lines(&refused))
        };
        for row in [
            r#"{"name":"x","kind":"user","uid":1000,"meta":{"source":"mios.toml"}}"#,
            r#"{"name":"user","kind":"user","uid":null,"meta":{"source":"mios.toml"}}"#,
        ] {
            assert_eq!(ask(&[], row), (vec![], vec![]), "{row}");
        }
        let taken =
            "anna: uid 2001 is old's in the login database, and a number is never given twice";
        let row = r#"{"name":"old","kind":"user","uid":2001,"enabled":false,"meta":null}"#;
        assert_eq!(
            ask(&[person("anna")], row),
            (vec![], vec![taken.to_owned()])
        );
        let row = r#"{"name":"bert","kind":"user","uid":null,"is_admin":true,"enabled":true,"meta":null}"#;
        let update = "update bert: display, groups, meta, os_targets, uid";
        assert_eq!(
            ask(&[person("bert")], row),
            (vec![update.to_owned()], vec![])
        );
    }

    #[test]
    fn a_file_without_the_schema_or_with_a_wrong_type_names_nobody() {
        let mut data = data();
        data["accounts"]["people"]["admin_groups"] = "wheel".into();
        assert!(settings(&data).is_err());
        data["accounts"]["people"] = toml::Table::new().into();
        assert_eq!(
            settings(&data).err().unwrap(),
            "[accounts.people] has no uids, targets, admin_groups, admin_services, reserved_prefixes: \
             mios.toml cannot say who the people are"
        );
    }

    #[test]
    fn the_machine_is_its_tailnet_name() {
        let status = r#"{"Self":{"DNSName":"MiOS-b550.example.ts.net.","HostName":"other"}}"#;
        assert_eq!(machine_name(status), "mios-b550");
        assert_eq!(machine_name("not json"), "");
    }

    #[test]
    fn the_shared_database_is_asked_as_its_superuser_and_failures_change_nothing() {
        let mut data = data();
        assert_eq!(Database::portal(&data).unwrap().0.len(), 1);
        for empty in ["machines = {}", "machines = []"] {
            let login: toml::Table = empty.parse().unwrap();
            data.as_table_mut()
                .unwrap()
                .insert("shared_login".into(), login.into());
            assert_eq!(Database::portal(&data).unwrap().0.len(), 1);
        }
        let shared = format!("{CONFIG}\n[shared_login.machines]\nm1 = '127.0.0.1'");
        data = shared.parse::<toml::Table>().unwrap().into();
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("query");
        let database = |body: &str| {
            std::fs::write(&script, body).unwrap();
            let mut command = Database::portal(&data).unwrap().0;
            command.pop();
            command.extend(["sh".into(), script.to_string_lossy().into_owned()]);
            Database(command)
        };
        let login = "echo \"$MIOS_PGVECTOR_HOST|$MIOS_PG_PORT|$MIOS_PGVECTOR_USER|$MIOS_PGVECTOR_DB|$*\" >&2; cat >&2; exit 1";
        let statement = Json::Dict(vec![("sql".into(), Json::Str("SELECT 1".into()))]);
        assert_eq!(
            database(login).write(vec![statement]).unwrap_err().to_string(),
            "/var/lib/mios/login/server|8610|postgres|login|--exec-json\n{\"statements\": [{\"sql\": \"SELECT 1\"}]}"
        );
        assert!(database("exit 1").write(Vec::new()).is_ok());
        assert!(database("echo t").is_copy());
        assert!(!database("echo f").is_copy());
        assert_eq!(
            database(&format!("echo '{ROWS}'")).read_rows(),
            Some(rows())
        );
        assert_eq!(
            database(&format!("echo '{ROWS}'; exit 1")).read_rows(),
            None
        );
        assert_eq!(
            database(r#"echo '[{"name":"anna","uid":2001}]'"#).read_rows(),
            None
        );
        assert_eq!(
            Database(vec!["/nonexistent/query".into()]).read_rows(),
            None
        );
    }
}
