// AI-hint: Makes Open WebUI's accounts the MiOS accounts: who the people are, their address and role there, the plan that makes it follow them, and its API and database to carry that out.
// AI-related: usr/lib/mios/mios_owui_accounts.py, usr/libexec/mios/mios-owui-accounts, usr/libexec/mios/mios-owui-signin, src/mios-rs/mios-runtime/src/shared/mios_access.rs
//! A person of MiOS is an enabled row of `account` in PostgreSQL (mios_access's signed copy while PostgreSQL does not
//! answer); the owner always is one. In Open WebUI each is <name>@[owui.accounts].email_domain, an administrator only when
//! MiOS says so. People sign in through mios-owui-signin, which sends the trusted header; its name is this machine's secret.
use super::{
    mios_access::{self, OWNER_UID},
    sqlite::{first, Sqlite},
};
use crate::support::{at, run, Json, Outcome};
use base64::Engine as _;
use mios_resolver::{emit, layers, merge, ports};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[];

const SQL: &str =
    "SELECT coalesce(jsonb_agg(jsonb_build_object('name', name, 'uid', uid, 'is_admin', is_admin) ORDER BY name), \
     '[]') FROM account WHERE kind = 'user' AND enabled AND name NOT LIKE 'mios-cli-%'";
/// Rows named so are the memory of a chat of the `mios` command, not a person.
const CHAT_PREFIX: &str = "mios-cli-";
const ROLES: [&str; 3] = ["admin", "user", "pending"];
const LIMIT: Duration = Duration::from_secs(15);

/// [owui.accounts] with what it needs from [identity], [network], [ports] and [security].
#[derive(Clone, Debug, serde::Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub enabled: bool,
    pub email_domain: String,
    pub role: String,
    pub others_role: String,
    pub default_role: String,
    pub signin_paths: Vec<String>,
    pub signin_secret: String,
    pub listen: String,
    #[serde(default)]
    pub portal_cookies: Vec<String>,
    pub tailnet_portal_paths: Vec<String>,
    pub people_map: String,
    pub database: String,
    pub backup_dir: String,
    pub backups: usize,
    pub owner: String,
    pub legacy_owner_email: String,
    /// Open WebUI itself, on loopback.
    pub url: String,
    /// This machine's own names: only a browser that asked one of them may be signed in by the kernel's answer.
    pub local_hosts: Vec<String>,
}

/// The vendor and host files, which only root writes: they say who is an administrator, so a person's own tier does not
/// count. A file that does not parse is left out.
pub fn host_config() -> toml::Value {
    let mut data = toml::Value::Table(toml::Table::new());
    for file in layers::resolve_layer_paths_below_user(None) {
        if let Some(layer) = fs::read_to_string(file).ok().and_then(|t| t.parse().ok()) {
            merge::deep_merge(&mut data, toml::Value::Table(layer));
        }
    }
    ports::derive_ports(&mut data);
    data
}

/// The settings in `data`, which is `host_config()`.
pub fn settings(data: &toml::Value) -> Outcome<Settings> {
    let get = |key: &str| at(data, key).ok_or_else(|| format!("mios.toml has no {key}"));
    let lower = |key: &str| {
        let text = at(data, key).and_then(toml::Value::as_str);
        text.unwrap_or_default().trim().to_lowercase()
    };
    let loopback = get("network.loopback")?.as_str().unwrap_or_default();
    let mut table = get("owui.accounts")?.clone();
    let cfg = table.as_table_mut().ok_or("[owui.accounts] is no table")?;
    let listen = cfg.get("listen").and_then(toml::Value::as_str);
    let listen = listen.filter(|text| !text.is_empty()).unwrap_or(loopback);
    let listen = emit::resolve_sole_reference(data, listen)?;
    if listen.contains("${") {
        return Err(format!("unresolved reference in {listen:?}").into());
    }
    let url = format!("http://{loopback}:{}", get("ports.open_webui_app")?);
    cfg.insert("listen".into(), listen.into());
    cfg.insert("url".into(), url.into());
    cfg.insert("owner".into(), lower("identity.username").into());
    cfg.insert("legacy_owner_email".into(), lower("identity.email").into());
    let hosts = at(data, "security.allowlist_hosts").and_then(toml::Value::as_array);
    let hosts = hosts.into_iter().flatten().filter_map(toml::Value::as_str);
    let hosts: Vec<_> = hosts.map(|h| h.to_lowercase().into()).collect();
    cfg.insert("local_hosts".into(), toml::Value::Array(hosts));
    let cfg: Settings = table
        .try_into()
        .map_err(|e: toml::de::Error| format!("[owui.accounts]: {}", e.message()))?;
    for (key, role) in [
        ("role", &cfg.role),
        ("others_role", &cfg.others_role),
        ("default_role", &cfg.default_role),
    ] {
        if !ROLES.contains(&role.as_str()) {
            let roles = ROLES.join(", ");
            return Err(format!("[owui.accounts].{key} must be one of {roles}").into());
        }
    }
    if cfg.role == "admin" || cfg.default_role == "admin" {
        return Err(
            "[owui.accounts]: only MiOS makes an administrator (the owner, or account.is_admin)"
                .into(),
        );
    }
    Ok(cfg)
}

pub fn email_for(name: &str, cfg: &Settings) -> String {
    format!("{}@{}", name.trim().to_lowercase(), cfg.email_domain)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub name: String,
    /// 0 while PostgreSQL has no user number for this person.
    pub uid: i64,
    pub is_admin: bool,
}

fn role_for<'a>(person: &Person, cfg: &'a Settings) -> &'a str {
    if person.uid == OWNER_UID || person.name == cfg.owner || person.is_admin {
        "admin"
    } else {
        &cfg.role
    }
}

/// The people and whether they are all of them. They are not when neither PostgreSQL nor the signed copy answered: then
/// only the owner is known, and nobody else may lose anything.
pub fn people(cfg: &Settings) -> (Vec<Person>, bool) {
    people_from(cfg, query, mios_access::load)
}

fn people_from(
    cfg: &Settings,
    database: impl FnOnce() -> Option<Vec<Json>>,
    signed_copy: impl FnOnce() -> Option<Vec<Json>>,
) -> (Vec<Person>, bool) {
    people_of(cfg, database().or_else(signed_copy))
}

fn people_of(cfg: &Settings, rows: Option<Vec<Json>>) -> (Vec<Person>, bool) {
    let complete = rows.is_some();
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for row in rows.iter().flatten() {
        let name = text(row, "name");
        if !mios_access::is_name(name)
            || row.get("enabled") == Some(&Json::Bool(false))
            || name.starts_with(CHAT_PREFIX)
            || !seen.insert(name)
        {
            continue;
        }
        out.push(Person {
            name: name.into(),
            uid: match row.get("uid") {
                Some(Json::Int(uid)) => *uid,
                _ => 0,
            },
            is_admin: row.get("is_admin") == Some(&Json::Bool(true)),
        });
    }
    if !cfg.owner.is_empty() && !seen.contains(cfg.owner.as_str()) {
        out.push(Person {
            name: cfg.owner.clone(),
            uid: OWNER_UID,
            is_admin: true,
        });
    }
    (out, complete)
}

/// The people from PostgreSQL, or None while it does not answer or does not know the owner yet.
fn query() -> Option<Vec<Json>> {
    let done = run(&[&mios_access::pg_query(), SQL], None, Some(LIMIT)).ok()?;
    if done.timed_out || done.code != 0 {
        return None;
    }
    match Json::parse(std::str::from_utf8(&done.stdout).ok()?).ok()? {
        Json::List(rows)
            if rows
                .iter()
                .any(|r| r.get("uid") == Some(&Json::Int(OWNER_UID))) =>
        {
            Some(rows)
        }
        _ => None,
    }
}

fn text<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or_default()
}

fn dict<const N: usize>(rows: [(&str, &str); N]) -> Json {
    Json::Dict(rows.map(|(k, v)| (k.into(), Json::Str(v.into()))).into())
}

fn put(row: &mut Json, key: &str, value: Json) {
    if let Json::Dict(fields) = row {
        match fields.iter_mut().find(|field| field.0 == key) {
            Some(field) => field.1 = value,
            None => fields.push((key.into(), value)),
        }
    }
}

/// One change to Open WebUI's accounts; `user` is the account as Open WebUI listed it.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// The owner's account from before becomes the owner's: same account, same chats.
    Rename {
        user: Json,
        email: String,
        name: String,
    },
    Create {
        email: String,
        name: String,
        role: String,
    },
    Role {
        user: Json,
        role: String,
    },
}

/// What the step does, for people.
impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Step::Rename { user, email, .. } => write!(
                f,
                "make {} the owner's account {email} (its chats stay with it)",
                text(user, "email")
            ),
            Step::Create { email, role, .. } => write!(f, "create {email} ({role})"),
            Step::Role { user, role } => {
                write!(f, "give {} the role {role}", text(user, "email"))
            }
        }
    }
}

/// The steps, and notes for people, that make Open WebUI's accounts follow the people of MiOS. Nothing is ever deleted:
/// an account that is no MiOS account only gets others_role and keeps its chats.
pub fn plan(
    persons: &[Person],
    users: &[Json],
    cfg: &Settings,
    complete: bool,
) -> (Vec<Step>, Vec<String>) {
    let (mut steps, mut notes) = (Vec::new(), Vec::new());
    let mut by_email: BTreeMap<String, Json> = users
        .iter()
        .map(|user| (text(user, "email").trim().to_lowercase(), user.clone()))
        .collect();
    let owner = email_for(&cfg.owner, cfg);
    let legacy =
        Some(&cfg.legacy_owner_email).filter(|email| **email != owner && !email.is_empty());
    if let Some(legacy) = legacy.filter(|email| by_email.contains_key(*email)) {
        if by_email.contains_key(&owner) {
            notes.push(format!(
                "Open WebUI has two accounts of the owner, {legacy} and {owner}; the chats of {legacy} stay with it. \
                 Nothing is changed there: move them by hand, then remove one of the two."
            ));
        } else if let Some(user) = by_email.remove(legacy) {
            let mut renamed = user.clone();
            put(&mut renamed, "email", Json::Str(owner.clone()));
            put(&mut renamed, "name", Json::Str(cfg.owner.clone()));
            by_email.insert(owner.clone(), renamed);
            steps.push(Step::Rename {
                user,
                email: owner,
                name: cfg.owner.clone(),
            });
        }
    }
    let wanted: BTreeMap<String, &Person> = persons
        .iter()
        .map(|p| (email_for(&p.name, cfg), p))
        .collect();
    for (email, person) in &wanted {
        let role = role_for(person, cfg);
        match by_email.get(email) {
            None => steps.push(Step::Create {
                email: email.clone(),
                name: person.name.clone(),
                role: role.into(),
            }),
            Some(user) if text(user, "role") != role => steps.push(Step::Role {
                user: user.clone(),
                role: role.into(),
            }),
            Some(_) => {}
        }
    }
    if !complete {
        notes.push(
            "PostgreSQL does not answer and there is no signed copy of its people: only the owner is known, so no \
             other account of Open WebUI is changed"
                .into(),
        );
        return (steps, notes);
    }
    for (email, user) in by_email {
        if !wanted.contains_key(&email)
            && Some(&email) != legacy
            && text(&user, "role") != cfg.others_role
        {
            steps.push(Step::Role {
                user,
                role: cfg.others_role.clone(),
            });
        }
    }
    (steps, notes)
}

#[derive(Debug)]
pub enum Refused {
    /// Open WebUI did not answer at all (not started yet, or restarting): a pass waits for the next one.
    NotAnswering(String),
    Because(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let (Refused::NotAnswering(why) | Refused::Because(why)) = self;
        f.write_str(why)
    }
}

impl std::error::Error for Refused {}

fn because<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err(Refused::Because(why.into()))
}

/// Open WebUI's own API on this machine, signed in through the trusted header like a person.
pub struct OpenWebUi {
    url: String,
    header: String,
    token: String,
    agent: ureq::Agent,
}

impl OpenWebUi {
    pub fn new(url: &str, header: &str) -> Self {
        // `support::http` would hand a loopback request, and the secret header, to http_proxy.
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(LIMIT))
            .proxy(None)
            .http_status_as_error(false)
            .redirect_auth_headers(ureq::config::RedirectAuthHeaders::SameHost)
            .build();
        OpenWebUi {
            url: url.trim_end_matches('/').into(),
            header: header.into(),
            token: String::new(),
            agent: agent.into(),
        }
    }

    /// The status and the JSON answer. An error status whose body is no JSON has Null.
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Json>,
        email: Option<&str>,
    ) -> Result<(u16, Json), Refused> {
        let ask = || -> Outcome<(u16, Vec<u8>)> {
            let mut request = ureq::http::Request::builder()
                .method(method)
                .uri(format!("{}{path}", self.url))
                .header("Content-Type", "application/json")
                .header("Accept", "application/json");
            if !self.token.is_empty() {
                request = request.header("Authorization", format!("Bearer {}", self.token));
            }
            if let Some(email) = email {
                // A header is Latin-1, as Open WebUI reads it.
                let email: Result<Vec<u8>, _> = email.chars().map(u8::try_from).collect();
                request = request.header(&self.header, email?);
            }
            let mut answer = match body {
                Some(body) => self.agent.run(request.body(body.dumps(false, true))?)?,
                None => self.agent.run(request.body(())?)?,
            };
            let bytes = answer.body_mut().with_config().limit(256 << 20);
            let bytes = bytes.read_to_vec()?;
            Ok((answer.status().as_u16(), bytes))
        };
        let silent = |why: &dyn fmt::Display| {
            Refused::NotAnswering(format!("Open WebUI does not answer at {}: {why}", self.url))
        };
        let (status, bytes) = ask().map_err(|e| silent(&e))?;
        let text = String::from_utf8_lossy(&bytes);
        match Json::parse(&text) {
            Ok(body) => Ok((status, body)),
            Err(_) if text.trim().is_empty() || !(200..300).contains(&status) => {
                Ok((status, Json::Null))
            }
            Err(_) => Err(silent(&"its answer is no JSON")),
        }
    }

    /// The features of /api/config, when it shows them.
    fn features(&self) -> Result<Option<Json>, Refused> {
        let (status, body) = self.call("GET", "/api/config", None, None)?;
        let features = body.get("features").filter(|f| matches!(f, Json::Dict(_)));
        Ok(features.filter(|_| status == 200).cloned())
    }

    /// Open WebUI must take the trusted header, and must not let anyone sign up: a sign-in through the header for an
    /// address it does not know would then make a new account.
    pub fn ready(&self) -> Result<(), Refused> {
        let Some(features) = self.features()? else {
            return because("Open WebUI did not show its settings (/api/config)");
        };
        if features.get("auth_trusted_header") != Some(&Json::Bool(true)) {
            return because(
                "Open WebUI does not take the MiOS sign-in yet (WEBUI_AUTH_TRUSTED_EMAIL_HEADER is not set)",
            );
        }
        if features.get("enable_signup") == Some(&Json::Bool(true)) {
            return because(
                "Open WebUI lets anyone sign up: switch that off in its admin settings first, else a sign-in through \
                 MiOS could make accounts",
            );
        }
        Ok(())
    }

    /// Signs in as the first of these that is one of `admins` (`admins_in`) and returns the session. Open WebUI makes an
    /// account for any name that comes through the trusted header, so a name it does not have yet is never tried.
    pub fn sign_in(&mut self, emails: &[&str], admins: &BTreeSet<String>) -> Result<Json, Refused> {
        for email in emails.iter().filter(|e| admins.contains(&e.to_lowercase())) {
            let form = dict([("email", ""), ("password", "")]);
            let path = "/api/v1/auths/signin";
            let (status, body) = self.call("POST", path, Some(&form), Some(email))?;
            let token = text(&body, "token");
            if status == 200 && !token.is_empty() && text(&body, "role") == "admin" {
                self.token = token.into();
                return Ok(body);
            }
        }
        let tried: Vec<_> = emails.iter().copied().filter(|e| !e.is_empty()).collect();
        because(format!(
            "Open WebUI signs in none of {} as an administrator through MiOS (is its trusted header set?)",
            tried.join(", ")
        ))
    }

    pub fn users(&self) -> Result<Vec<Json>, Refused> {
        for path in ["/api/v1/users/all", "/api/v1/users/?skip=0&limit=100000"] {
            let (status, body) = self.call("GET", path, None, None)?;
            let found = body.get("users").unwrap_or(&body);
            if let (200, Json::List(found)) = (status, found) {
                let known = found.iter().filter(|user| !text(user, "id").is_empty());
                return Ok(known.cloned().collect());
            }
        }
        because("Open WebUI did not list its accounts")
    }

    pub fn apply(&self, step: &Step) -> Result<(), Refused> {
        let picture = "/user.png";
        let update = |user: &Json, role: &str, name: &str, email: &str| {
            let kept = Some(text(user, "profile_image_url")).filter(|url| !url.is_empty());
            let form = dict([
                ("role", role),
                ("name", name),
                ("email", email),
                ("profile_image_url", kept.unwrap_or(picture)),
            ]);
            (format!("/api/v1/users/{}/update", text(user, "id")), form)
        };
        let (path, form) = match step {
            Step::Create { email, name, role } => {
                // Nobody signs in with it: Open WebUI only asks for one.
                let password = random_password()
                    .or_else(|e| because(format!("no random password for {email}: {e}")))?;
                let form = dict([
                    ("name", name),
                    ("email", email),
                    ("role", role),
                    ("profile_image_url", picture),
                    ("password", &password),
                ]);
                ("/api/v1/auths/add".into(), form)
            }
            Step::Rename { user, email, name } => update(user, "admin", name, email),
            Step::Role { user, role } => {
                update(user, role, text(user, "name"), text(user, "email"))
            }
        };
        let (status, body) = self.call("POST", &path, Some(&form), None)?;
        if status == 200 {
            return Ok(());
        }
        let detail = match body.get("detail") {
            None | Some(Json::Null) => String::new(),
            Some(Json::Str(detail)) => detail.clone(),
            Some(other) => other.dumps(false, true),
        };
        because(format!("Open WebUI refused to {step}: {status} {detail}").trim())
    }

    /// Open WebUI keeps ENABLE_SIGNUP and DEFAULT_USER_ROLE in its own database once they were saved, and then no longer
    /// reads them from its environment. Sets them back to what MiOS says; returns what to tell people.
    pub fn keep_defaults(&self, default_role: &str) -> Result<Option<String>, Refused> {
        let path = "/api/v1/auths/admin/config";
        let (status, mut form) = self.call("GET", path, None, None)?;
        if status != 200 || !matches!(form, Json::Dict(_)) {
            return Ok(Some("Open WebUI did not show its sign-up settings".into()));
        }
        let (mut names, mut set) = (Vec::new(), Vec::new());
        for (key, value, shown) in [
            ("ENABLE_SIGNUP", Json::Bool(false), "False"),
            (
                "DEFAULT_USER_ROLE",
                Json::Str(default_role.into()),
                default_role,
            ),
        ] {
            if form.get(key) != Some(&value) {
                put(&mut form, key, value);
                names.push(key);
                set.push(format!("{key} = {shown}"));
            }
        }
        if names.is_empty() {
            return Ok(None);
        }
        let (status, _) = self.call("POST", path, Some(&form), None)?;
        Ok(Some(if status == 200 {
            format!("set {}", set.join(", "))
        } else {
            format!("Open WebUI refused to set {}", names.join(", "))
        }))
    }
}

fn random_password() -> io::Result<String> {
    let mut bytes = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// Open WebUI's address and a session of its administrator, for MiOS's own programs that configure it (they run as root).
/// While Open WebUI takes the MiOS sign-in, a password signs nobody in: they sign in as the owner through the trusted
/// header. Without it, what `password_sign_in` gives.
pub fn admin_session(
    password_sign_in: impl FnOnce() -> Outcome<(String, Json)>,
) -> Outcome<(String, Json)> {
    match settings(&host_config()) {
        Ok(cfg) => admin_session_of(&cfg, password_sign_in),
        Err(_) => password_sign_in(),
    }
}

pub(crate) fn admin_session_of(
    cfg: &Settings,
    password_sign_in: impl FnOnce() -> Outcome<(String, Json)>,
) -> Outcome<(String, Json)> {
    // Open WebUI takes the header whenever this machine has it, [owui.accounts].enabled or not; until it runs with it
    // (an update restarts it later), the password still signs in.
    let header = read_header_name(&cfg.signin_secret);
    if header.is_empty() {
        return password_sign_in();
    }
    let mut client = OpenWebUi::new(&cfg.url, &header);
    let features = client.features().ok().flatten();
    let takes = features.as_ref().and_then(|f| f.get("auth_trusted_header"));
    if takes != Some(&Json::Bool(true)) {
        return password_sign_in();
    }
    client.ready()?;
    let emails = [&*email_for(&cfg.owner, cfg), &cfg.legacy_owner_email];
    let session = client.sign_in(&emails, &admins_in(&cfg.database)?)?;
    Ok((cfg.url.clone(), session))
}

/// The addresses of Open WebUI's administrators, read from its database without changing it. Refused when it cannot be
/// read: nobody is signed in by guess.
pub fn admins_in(database: &str) -> Result<BTreeSet<String>, Refused> {
    // As Open WebUI compares the role: a collation of the column does not count.
    let admins =
        "SELECT email FROM user WHERE role = 'admin' COLLATE BINARY AND typeof(email) = 'text'";
    let read = owui(database).read(admins);
    match read {
        Ok(emails) => {
            let emails = first(&emails)
                .into_iter()
                .map(|email| email.trim().to_lowercase());
            Ok(emails.filter(|email| !email.is_empty()).collect())
        }
        Err(wrong) => because(format!(
            "Open WebUI's database {database} cannot be read ({wrong}): nobody is signed in"
        )),
    }
}

/// Open WebUI's database.
fn owui(database: &str) -> Sqlite<'_> {
    Sqlite {
        path: Path::new(database),
        wait: Duration::from_secs(30),
        limit: None,
    }
}

/// A consistent copy of Open WebUI's database, taken while Open WebUI writes, private to root. Returns its path; the
/// newest `keep` copies are kept (0 keeps all). One that is not complete has another name and does not count.
pub fn backup(database: &str, folder: &str, keep: usize) -> Outcome<String> {
    let folder = Path::new(folder);
    if let Some(parent) = folder.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    let (prefix, form) = ("webui.db.", "%Y%m%dT%H%M%S%6fZ");
    let now = chrono::Utc::now();
    let target = folder.join(format!("{prefix}{}", now.format(form)));
    let part = std::path::PathBuf::from(format!("{}.part", target.display()));
    // SQLite writes a journal beside the copy, and leaves it when the disk is full or this process dies.
    let journal = |copy: &Path| fs::remove_file(format!("{}-journal", copy.display()));
    let mut new = fs::OpenOptions::new();
    new.write(true).create_new(true).mode(0o600).open(&part)?;
    let copied = owui(database).copy_to(&part);
    if let Err(wrong) = copied {
        let _ = (fs::remove_file(&part), journal(&part));
        return Err(format!("{database} cannot be copied: {wrong}").into());
    }
    fs::rename(&part, &target)?;
    File::open(folder)?.sync_all()?;
    let made = |stamp: &str| chrono::NaiveDateTime::parse_from_str(stamp, form).ok();
    let mut old = Vec::new();
    for entry in fs::read_dir(folder)? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        let Some(stamp) = name.strip_prefix(prefix) else {
            continue;
        };
        if made(stamp).is_some() {
            old.push(name);
        } else if let Some(begun) = stamp.strip_suffix(".part").and_then(made) {
            // Another run may be busy with a newer one.
            if now.naive_utc() - begun > chrono::TimeDelta::days(1) {
                let left = folder.join(&name);
                let _ = (journal(&left), fs::remove_file(&left));
            }
        }
    }
    old.sort_unstable();
    if keep > 0 {
        for name in &old[..old.len().saturating_sub(keep)] {
            let _ = journal(&folder.join(name));
            fs::remove_file(folder.join(name))?;
        }
    }
    Ok(target.to_string_lossy().into_owned())
}

/// Writes {uid: address} for mios-owui-signin: whom the kernel's answer about a caller on this machine names.
pub fn write_people_map(path: &str, persons: &[Person], cfg: &Settings) -> Outcome<()> {
    let people = persons.iter().filter(|person| person.uid >= OWNER_UID);
    let rows = people.map(|p| (p.uid.to_string(), Json::Str(email_for(&p.name, cfg))));
    // Through a map, so that of two people with one number the later one counts.
    let rows: BTreeMap<_, _> = rows.collect();
    let text = Json::Dict(rows.into_iter().collect()).pretty(1, true, true) + "\n";
    let path = Path::new(path);
    let folder = path.parent().ok_or("the people map needs a folder")?;
    // Only root may change what is in it, whatever the umask.
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(folder)?;
    let mut file = tempfile::Builder::new()
        .prefix(".mios-write.")
        .suffix(".tmp")
        .tempfile_in(folder)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    file.persist(path)?;
    Ok(File::open(folder)?.sync_all()?)
}

/// What `write_people_map` wrote; nobody when it is not there or is damaged.
pub fn read_people_map(path: &str) -> HashMap<i64, String> {
    let read = || match Json::parse(&fs::read_to_string(path).ok()?).ok()? {
        Json::Dict(rows) => rows
            .into_iter()
            .map(|(uid, email)| Some((uid.trim().parse().ok()?, email.as_str()?.to_owned())))
            .collect(),
        _ => None,
    };
    read().unwrap_or_default()
}

/// The secret header's name, from its KEY=value file; "" when there is none.
pub fn read_header_name(path: &str) -> String {
    let file = fs::read_to_string(path).unwrap_or_default();
    let names = file.lines().filter_map(|line| {
        let value = line
            .trim()
            .strip_prefix("WEBUI_AUTH_TRUSTED_EMAIL_HEADER=")?;
        Some(value.trim()).filter(|name| !name.is_empty())
    });
    names.take(1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    const HEADER: &str = "X-MiOS-Signin-abab";

    fn cfg(folder: &Path, more: &str) -> Outcome<Settings> {
        let at = folder.display();
        let toml = format!(
            r#"
            network = {{ loopback = "127.0.0.1", bind_all = "0.0.0.0" }}
            identity = {{ username = " User", email = "MiOS@localhost" }}
            security = {{ allowlist_hosts = ["Box"] }}
            [ports]
            open_webui_app = 9
            [owui.accounts]
            enabled = true
            email_domain = "localhost"
            role = "user"
            others_role = "pending"
            default_role = "pending"
            signin_paths = []
            tailnet_portal_paths = []
            listen = "${{MIOS_NETWORK_BIND_ALL}}"
            signin_secret = "{at}/signin.env"
            people_map = "{at}/run/people.json"
            database = "{at}/webui.db"
            backup_dir = "{at}/copies"
            backups = 2
            "#
        );
        let mut data: toml::Value = toml::from_str(&toml).unwrap();
        merge::deep_merge(&mut data, toml::from_str(more).unwrap());
        settings(&data)
    }

    fn person(name: &str, uid: i64, is_admin: bool) -> Person {
        Person {
            name: name.into(),
            uid,
            is_admin,
        }
    }

    fn user(id: &str, email: &str, role: &str) -> Json {
        dict([("id", id), ("email", email), ("name", id), ("role", role)])
    }

    /// A stand-in for Open WebUI and what it was asked. Below /open it lets anyone sign up.
    fn server() -> (String, Arc<Mutex<Vec<String>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut line = format!("{} {}", request.method(), request.url());
                let (status, body): (u16, &str) = match line.as_str() {
                    "GET /api/config" => (
                        200,
                        r#"{"features":{"auth_trusted_header":true,"enable_signup":false}}"#,
                    ),
                    "GET /open/api/config" => (
                        200,
                        r#"{"features":{"auth_trusted_header":true,"enable_signup":true}}"#,
                    ),
                    "POST /api/v1/auths/signin" => {
                        (200, r#"{"token":"t","role":"admin","id":"k"}"#)
                    }
                    "GET /api/v1/users/?skip=0&limit=100000" => {
                        (200, r#"[{"id":"k"},{"id":""},3]"#)
                    }
                    "GET /api/v1/auths/admin/config" => (
                        200,
                        r#"{"ENABLE_SIGNUP":true,"X":1,"DEFAULT_USER_ROLE":"pending"}"#,
                    ),
                    "POST /api/v1/auths/admin/config"
                    | "POST /api/v1/auths/add"
                    | "POST /api/v1/users/x/update" => (200, "{}"),
                    "POST /api/v1/users/k/update" => {
                        (403, r#"{"detail":"only the primary admin"}"#)
                    }
                    _ => (404, "not found"),
                };
                for header in request.headers() {
                    let name = header.field.as_str().as_str();
                    if name.eq_ignore_ascii_case(HEADER)
                        || name.eq_ignore_ascii_case("authorization")
                    {
                        line += &format!(" [{}]", header.value);
                    }
                }
                line.push(' ');
                request.as_reader().read_to_string(&mut line).unwrap();
                seen.lock().unwrap().push(line);
                let answer = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(answer).unwrap();
            }
        });
        (url, log)
    }

    #[test]
    fn mios_decides_whose_accounts_there_are() {
        let folder = Path::new("/x");
        let found = cfg(folder, "").unwrap();
        for (found, wanted) in [
            (&found.owner, "user"),
            (&found.legacy_owner_email, "mios@localhost"),
            (&found.url, "http://127.0.0.1:9"),
            (&found.listen, "0.0.0.0"),
            (&found.local_hosts[0], "box"),
        ] {
            assert_eq!(found, wanted);
        }
        let only_mios =
            "[owui.accounts]: only MiOS makes an administrator (the owner, or account.is_admin)";
        for (wrong, why) in [
            ("role = 'admin'", only_mios),
            ("default_role = 'admin'", only_mios),
            (
                "others_role = 'owner'",
                "[owui.accounts].others_role must be one of admin, user, pending",
            ),
        ] {
            let refused = cfg(folder, &format!("[owui.accounts]\n{wrong}")).unwrap_err();
            assert_eq!(refused.to_string(), why, "{wrong}");
        }
        assert!(settings(&toml::Value::Table(toml::Table::new())).is_err());

        let cfg = found;
        let owner = person("user", 1000, true);
        assert_eq!(people_of(&cfg, None), (vec![owner.clone()], false));
        let rows = r#"[{"name":"ana","uid":1001},{"name":"Robert'); DROP","uid":1003},{"name":"bo","uid":null,
            "is_admin":true},{"name":"off","enabled":false},{"name":"mios-cli-2a","uid":1004},{"name":"ana"}]"#;
        let Json::List(rows) = Json::parse(rows).unwrap() else {
            panic!()
        };
        let (ana, bo) = (person("ana", 1001, false), person("bo", 0, true));
        let wanted = vec![ana.clone(), bo.clone(), owner.clone()];
        assert_eq!(people_of(&cfg, Some(rows)), (wanted, true));

        // The texts are what the Python's plan and describe gave.
        let steps = [
            "make mios@localhost the owner's account user@localhost (its chats stay with it)",
            "create ana@localhost (user)",
            "create bo@localhost (admin)",
            "give X@example.test the role pending",
        ];
        let persons = [owner, ana, bo];
        let stranger = user("x", "X@example.test", "admin");
        let second = user("n", "user@localhost", "admin");
        for (persons, other, complete, steps, note) in [
            (&persons[..], &stranger, true, &steps[..], ""),
            // Nobody but the owner is known, so nobody loses anything.
            (
                &persons[..1],
                &stranger,
                false,
                &steps[..1],
                "only the owner is known",
            ),
            (
                &persons[..1],
                &second,
                true,
                &[],
                "two accounts of the owner",
            ),
        ] {
            let users = [user("k", "mios@localhost", "admin"), other.clone()];
            let (found, notes) = plan(persons, &users, &cfg, complete);
            let found: Vec<_> = found.iter().map(Step::to_string).collect();
            assert_eq!(found, steps, "{note}");
            assert_eq!(notes.len(), usize::from(!note.is_empty()), "{note}");
            assert!(notes.iter().all(|found| found.contains(note)), "{notes:?}");
        }
    }

    #[test]
    fn accounts_change_through_the_api_and_its_database_is_copied() {
        let folder = tempfile::tempdir().unwrap();
        let mut cfg = cfg(folder.path(), "").unwrap();
        let mode = |path: &str| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        // The people map names only people with a login.
        assert!(read_people_map(&cfg.people_map).is_empty());
        let persons = [
            person("bo", 1002, true),
            person("user", 1000, true),
            person("ana", 0, false),
        ];
        write_people_map(&cfg.people_map, &persons, &cfg).unwrap();
        // What json.dumps(…, indent=1, sort_keys=True) gives.
        assert_eq!(
            fs::read_to_string(&cfg.people_map).unwrap(),
            "{\n \"1000\": \"user@localhost\",\n \"1002\": \"bo@localhost\"\n}\n"
        );
        assert_eq!(mode(&cfg.people_map), 0o644);
        assert_eq!(read_people_map(&cfg.people_map)[&1002], "bo@localhost");
        fs::write(&cfg.people_map, r#"{"1000":"a","x":"b"}"#).unwrap();
        assert!(read_people_map(&cfg.people_map).is_empty());

        // It signs in through the header, and only as a known administrator.
        let password = || Ok(("password".into(), Json::Null));
        let signed_in = |why: &str| {
            let (url, _) = admin_session_of(&cfg, password).unwrap();
            assert_eq!(url, "password", "{why}");
        };
        signed_in("no header");
        let line = format!("# x\nWEBUI_AUTH_TRUSTED_EMAIL_HEADER = no\nWEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER} \n");
        fs::write(&cfg.signin_secret, line).unwrap();
        signed_in("not up");
        let (url, log) = server();
        cfg.url = url;
        let last = || log.lock().unwrap().last().cloned().unwrap();
        let refused = admin_session_of(&cfg, password).unwrap_err().to_string();
        assert!(refused.contains("cannot be read") && refused.ends_with("nobody is signed in"));
        let asked = log.lock().unwrap().clone();
        assert!(!asked.iter().any(|line| line.starts_with("POST")));
        rusqlite::Connection::open(&cfg.database)
            .unwrap()
            .execute_batch(
                "CREATE TABLE user (email TEXT, role TEXT); INSERT INTO user VALUES ('mios@localhost', 'admin');",
            )
            .unwrap();
        let (url, session) = admin_session_of(&cfg, password).unwrap();
        assert_eq!((&url, text(&session, "id")), (&cfg.url, "k"));
        assert_eq!(
            last(),
            r#"POST /api/v1/auths/signin [mios@localhost] {"email": "", "password": ""}"#,
            "never as user@localhost, which would make an account"
        );

        let mut client = OpenWebUi::new(&url, HEADER);
        let nobody = client.sign_in(&["a@b", ""], &BTreeSet::new()).unwrap_err();
        assert!(nobody.to_string().contains("signs in none of a@b as"));
        client
            .sign_in(&["A@b"], &["a@b".to_owned()].into())
            .unwrap();
        assert_eq!(client.users().unwrap().len(), 1);
        assert_eq!(
            client.keep_defaults("pending").unwrap().unwrap(),
            "set ENABLE_SIGNUP = False"
        );
        assert_eq!(
            last(),
            r#"POST /api/v1/auths/admin/config [Bearer t] {"ENABLE_SIGNUP": false, "X": 1, "DEFAULT_USER_ROLE": "pending"}"#
        );
        let step = Step::Rename {
            user: user("k", "mios@localhost", "user"),
            email: "user@localhost".into(),
            name: "user".into(),
        };
        assert_eq!(
            client.apply(&step).unwrap_err().to_string(),
            "Open WebUI refused to make mios@localhost the owner's account user@localhost (its chats stay with it): \
             403 only the primary admin"
        );
        assert!(last().ends_with(
            r#" [Bearer t] {"role": "admin", "name": "user", "email": "user@localhost", "profile_image_url": "/user.png"}"#
        ));
        let down = OpenWebUi::new("http://127.0.0.1:9", HEADER).ready();
        assert!(matches!(down, Err(Refused::NotAnswering(_))));
        let open = OpenWebUi::new(&format!("{url}/open"), HEADER).ready();
        assert!(matches!(open, Err(Refused::Because(why)) if why.contains("lets anyone sign up")));
    }

    /// Where the people come from, and the form that makes an account or changes its role.
    #[test]
    fn from_test_mios_owui_accounts() {
        let cfg = cfg(Path::new("/x"), "").unwrap();
        let row = |name: &str| Some(vec![dict([("name", name)])]);
        let first = |(people, complete): (Vec<Person>, bool)| (people[0].name.clone(), complete);
        let ask = |database, copy| first(people_from(&cfg, || database, || copy));
        assert_eq!(ask(row("ana"), row("bo")), ("ana".into(), true));
        assert_eq!(ask(None, row("bo")), ("bo".into(), true));
        assert_eq!(ask(None, None), ("user".into(), false));

        let (url, log) = server();
        let client = OpenWebUi::new(&url, HEADER);
        let create = |name: &str, role: &str| Step::Create {
            email: format!("{name}@localhost"),
            name: name.into(),
            role: role.into(),
        };
        let role = Step::Role {
            user: user("x", "x@example.test", "admin"),
            role: "pending".into(),
        };
        for step in [create("ana", "user"), create("bo", "admin"), role] {
            client.apply(&step).unwrap();
        }
        let log = log.lock().unwrap();
        for (line, wanted) in log.iter().zip([
            r#"/api/v1/auths/add {"name": "ana", "email": "ana@localhost", "role": "user", "#,
            r#"/api/v1/auths/add {"name": "bo", "email": "bo@localhost", "role": "admin", "#,
            r#"/api/v1/users/x/update {"role": "pending", "name": "x", "email": "x@example.test", "#,
        ]) {
            assert!(line.contains(wanted), "{line}");
        }
        assert_eq!(log.len(), 3);
    }

    #[test]
    fn its_database_is_read_and_copied_with_its_log() {
        let folder = tempfile::tempdir().unwrap();
        let cfg = cfg(folder.path(), "").unwrap();
        let admins_of = |path: &str| admins_in(path).map(|a| a.into_iter().collect::<Vec<_>>());
        let admins = || admins_of(&cfg.database);
        let copy = || backup(&cfg.database, &cfg.backup_dir, 2);
        let copies = Path::new(&cfg.backup_dir);
        let count = || fs::read_dir(copies).unwrap().count();
        let beside = |suffix| format!("{}{suffix}", cfg.database);

        assert!(admins().is_err() && copy().is_err() && count() == 0);
        assert!(!Path::new(&cfg.database).exists());
        let owui = rusqlite::Connection::open(&cfg.database).unwrap();
        let sql = |script: &str| owui.execute_batch(script).unwrap();
        sql("CREATE TABLE user (id TEXT, email TEXT)");
        assert!(admins().unwrap_err().to_string().contains("no such column"));
        sql("ALTER TABLE user ADD role TEXT COLLATE NOCASE;
             INSERT INTO user VALUES ('1', 'mios@localhost', 'admin'), ('2', ' Bo@Localhost', 'admin'),
             ('3', 'ana@localhost', 'user'), ('4', NULL, 'admin'), ('5', ' ', 'admin'),
             ('6', x'6162', 'admin'), ('7', 'x@localhost', 'Admin'), ('8', 'y@localhost', NULL)");
        assert_eq!(admins().unwrap(), ["bo@localhost", "mios@localhost"]);

        // Open WebUI is in the middle of a change: what it has committed counts, also while it is only in the log.
        sql("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             UPDATE user SET role = 'user' WHERE id = '2'; UPDATE user SET role = 'admin' WHERE id = '3';
             BEGIN IMMEDIATE; DELETE FROM user");
        let now = ["ana@localhost", "mios@localhost"];
        assert_eq!(admins().unwrap(), now);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let oldest = copy().unwrap();
        assert_eq!((mode(copies), mode(Path::new(&oldest))), (0o700, 0o600));
        assert_eq!(count(), 1, "the copy needs no log");
        assert_eq!(admins_of(&oldest).unwrap(), now);
        copy().unwrap();
        copy().unwrap();
        assert!(count() == 2 && !Path::new(&oldest).exists());
        sql("ROLLBACK; PRAGMA journal_mode = DELETE");
        drop(owui);

        // A log that is there and cannot be read is not ignored, and half a database is none.
        let whole = fs::read(&cfg.database).unwrap();
        let mut logs = whole.clone();
        logs[18..20].fill(2);
        fs::write(&cfg.database, logs).unwrap();
        fs::create_dir(beside("-wal")).unwrap();
        assert!(admins().is_err() && copy().is_err());
        fs::remove_dir(beside("-wal")).unwrap();
        fs::write(&cfg.database, &whole[..whole.len() / 2]).unwrap();
        assert!(admins().is_err() && copy().is_err());
        fs::write(
            &cfg.database,
            "no database at all, but long enough to be read as one",
        )
        .unwrap();
        assert!(admins().is_err() && copy().is_err());

        // What a write left behind that was cut short stays for Open WebUI.
        fs::write(&cfg.database, &whole).unwrap();
        fs::write(beside("-journal"), "x").unwrap();
        assert_eq!(admins().unwrap(), now);
        assert_eq!(fs::read(beside("-journal")).unwrap(), b"x");
        assert_eq!(count(), 2, "no broken copy stays");
    }

    #[test]
    fn a_database_cut_short_or_with_a_log_out_of_reach_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("webui.db");
        let database = path.to_str().unwrap();
        let copies = folder.path().join("copies");
        let copy = || backup(database, copies.to_str().unwrap(), 2);
        let refused = |why: &str| {
            let said = [
                admins_in(database).unwrap_err().to_string(),
                copy().unwrap_err().to_string(),
            ];
            assert!(said.iter().all(|said| said.contains(why)), "{said:?}");
            assert_eq!(fs::read_dir(&copies).unwrap().count(), 0);
        };
        let owui = rusqlite::Connection::open(&path).unwrap();
        // The last page is the chats'.
        owui.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE user (email TEXT, role TEXT); CREATE TABLE chat (x);
             INSERT INTO user VALUES ('a@b', 'admin'); INSERT INTO chat VALUES ('one'), ('two');
             PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        let whole = fs::read(&path).unwrap();
        fs::write(&path, &whole[..whole.len() - 100]).unwrap();
        refused("malformed");
        fs::write(&path, &whole).unwrap();
        drop(owui);

        for suffix in ["-journal", "-wal", "-shm"] {
            let beside = PathBuf::from(format!("{database}{suffix}"));
            std::os::unix::fs::symlink(&beside, &beside).unwrap();
            refused(beside.to_str().unwrap());
            fs::remove_file(beside).unwrap();
        }
        assert!(copy().is_ok());
    }

    /// Runs itself again under a limit on the size of a file, which fails a copy as a full disk does.
    #[test]
    fn a_failed_copy_leaves_nothing_and_costs_no_good_one() {
        let name =
            "shared::mios_owui_accounts::tests::a_failed_copy_leaves_nothing_and_costs_no_good_one";
        if let Ok(folder) = std::env::var("MIOS_TEST_FULL_DISK") {
            let failed = backup(
                &format!("{folder}/webui.db"),
                &format!("{folder}/copies"),
                2,
            );
            assert!(failed.unwrap_err().to_string().contains("cannot be copied"));
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().to_str().unwrap();
        let (database, copies) = (format!("{dir}/webui.db"), format!("{dir}/copies"));
        let owui = rusqlite::Connection::open(&database).unwrap();
        // More than SQLite keeps in memory, so that it writes before the copy is complete.
        owui.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (randomblob(6000000))")
            .unwrap();
        let good = backup(&database, &copies, 2).unwrap();
        let there = || {
            let files = fs::read_dir(&copies).unwrap();
            let files = files.map(|file| file.unwrap().path().to_str().unwrap().to_owned());
            files.collect::<BTreeSet<_>>()
        };
        for _ in 0..2 {
            let limited = "trap '' XFSZ; ulimit -f 4096; exec \"$0\" --exact \"$1\"";
            let exe = std::env::current_exe().unwrap();
            let mut again = std::process::Command::new("sh");
            again.args(["-c", limited]).arg(exe).arg(name);
            let done = again.env("MIOS_TEST_FULL_DISK", dir).output().unwrap();
            let said = String::from_utf8_lossy(&done.stdout);
            assert!(done.status.success() && said.contains("1 passed"), "{said}");
            assert_eq!(there(), [good.clone()].into());
        }
        // What a killed pass leaves is no copy, and goes with the copy it is beside.
        let (beside, other) = (format!("{good}-journal"), format!("{copies}/webui.db.mine"));
        fs::write(&beside, "x").unwrap();
        fs::write(&other, "x").unwrap();
        // An unfinished copy never counts. It goes after a day: a newer one may still be written.
        let busy = format!("{copies}/webui.db.99990101T000000000000Z.part");
        fs::write(&busy, "x").unwrap();
        for end in ["", "-journal"] {
            let dead = format!("{copies}/webui.db.20200101T000000000000Z.part{end}");
            fs::write(dead, "x").unwrap();
        }
        let second = backup(&database, &copies, 2).unwrap();
        let kept = [good, beside, second.clone(), other.clone(), busy.clone()];
        assert_eq!(there(), kept.into());
        let third = backup(&database, &copies, 2).unwrap();
        assert_eq!(there(), [second, third, other, busy].into());
    }
}
