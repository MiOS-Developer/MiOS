// AI-hint: Makes Open WebUI's accounts the MiOS accounts: who the people are, their address and role there, the plan that makes it follow them, and its API and database to carry that out.
// AI-related: usr/lib/mios/mios_owui_accounts.py, usr/libexec/mios/mios-owui-accounts, usr/libexec/mios/mios-owui-signin, src/mios-rs/mios-runtime/src/shared/mios_access.rs
//! A person of MiOS is an enabled row of `account` in PostgreSQL (mios_access's signed copy while PostgreSQL does not
//! answer); the owner always is one. In Open WebUI each is <name>@[owui.accounts].email_domain, an administrator only when
//! MiOS says so. People sign in through mios-owui-signin, which sends the trusted header; its name is this machine's secret.
use super::mios_access::{self, OWNER_UID};
use crate::support::{at, run, Json, Outcome};
use base64::Engine as _;
use mios_resolver::{emit, layers, merge, ports};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    fs::{self, File},
    io::{self, BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    time::{Duration, Instant},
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
    let admins = |db: &Snapshot| {
        let mut found = BTreeSet::new();
        db.select("user", ["email", "role"], &mut |[email, role]| {
            let email = email.trim().to_lowercase();
            if role == "admin" && !email.is_empty() {
                found.insert(email);
            }
        })?;
        Ok(found)
    };
    Snapshot::read(Path::new(database), admins).or_else(|wrong| {
        because(format!(
            "Open WebUI's database {database} cannot be read ({wrong}): nobody is signed in"
        ))
    })
}

/// A consistent copy of Open WebUI's database, taken while Open WebUI writes, private to root. Returns its path; the
/// newest `keep` copies are kept (0 keeps all).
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
    let prefix = "webui.db.";
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%6fZ");
    let target = folder.join(format!("{prefix}{stamp}"));
    let mut new = fs::OpenOptions::new();
    let copy = new.write(true).create_new(true).mode(0o600).open(&target)?;
    if let Err(wrong) = Snapshot::read(Path::new(database), |db| db.copy_to(&copy)) {
        let _ = fs::remove_file(&target);
        return Err(format!("{database} cannot be copied: {wrong}").into());
    }
    let mut old: Vec<_> = fs::read_dir(folder)?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(prefix))
        .collect();
    old.sort_unstable();
    if keep > 0 {
        for name in &old[..old.len().saturating_sub(keep)] {
            fs::remove_file(folder.join(name))?;
        }
    }
    Ok(target.to_string_lossy().into_owned())
}

/// SQLite's locks, as its file format names them: (first byte, length).
const PENDING: (i64, i64) = (0x4000_0000, 1);
const RESERVED: (i64, i64) = (0x4000_0001, 1);
const SHARED: (i64, i64) = (0x4000_0002, 510);
const CHECKPOINT: (i64, i64) = (121, 1);
const LAST_READER: (i64, i64) = (127, 1);

fn flock(kind: libc::c_int, (start, len): (i64, i64)) -> libc::flock {
    // SAFETY: flock is plain numbers, for which zero is valid.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = kind as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    (lock.l_start, lock.l_len) = (start, len);
    lock
}

/// Takes a shared lock, waiting for a writer as long as Python's sqlite3 was told to.
fn share(file: &File, range: (i64, i64)) -> io::Result<()> {
    let end = Instant::now() + Duration::from_secs(30);
    let lock = flock(libc::F_RDLCK, range);
    loop {
        // SAFETY: the descriptor is open and `lock` lives through the call.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &lock) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        let busy = [libc::EAGAIN, libc::EACCES, libc::EINTR];
        if !error
            .raw_os_error()
            .is_some_and(|code| busy.contains(&code))
            || Instant::now() > end
        {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A steady read-only view of an SQLite file with its committed write-ahead log. It keeps SQLite's own shared locks, so
/// no rollback-mode write and no checkpoint changes the file meanwhile, and the log only grows.
struct Snapshot {
    file: File,
    /// Whether the file keeps a write-ahead log.
    logs: bool,
    wal: Option<File>,
    index: Option<File>,
    /// The log's head when the view was made: another one means the log began again.
    head: Option<[u8; 32]>,
    /// Page number to its newest committed place in the log.
    frames: HashMap<usize, u64>,
    pages: Option<usize>,
    page: usize,
    usable: usize,
}

impl Snapshot {
    fn read<T>(path: &Path, mut work: impl FnMut(&Snapshot) -> Outcome<T>) -> Outcome<T> {
        for _ in 0..5 {
            let view = Snapshot::open(path)?;
            let done = work(&view);
            // Without its index nobody had the log open, so nothing kept a new writer from starting.
            let started = view.logs && view.index.is_none() && beside(path, "-shm").exists();
            if !started && view.head == view.wal.as_ref().and_then(log_head) {
                return done;
            }
        }
        Err("it keeps changing".into())
    }

    fn open(path: &Path) -> Outcome<Snapshot> {
        let file = File::open(path)?;
        share(&file, PENDING)?;
        share(&file, SHARED)?;
        let unlock = flock(libc::F_UNLCK, PENDING);
        // SAFETY: as in `share`.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &unlock) };
        let mut start = [0; 100];
        file.read_exact_at(&mut start, 0)?;
        if !start.starts_with(b"SQLite format 3\0") {
            return Err("file is not a database".into());
        }
        if let Some(journal) = open_beside(path, "-journal")? {
            let mut writer = flock(libc::F_WRLCK, RESERVED);
            // SAFETY: as in `share`; the kernel writes who holds the lock into `writer`.
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_GETLK, &mut writer) };
            let mut first = [0];
            let live = journal.read_exact_at(&mut first, 0).is_ok() && first != [0];
            if live && writer.l_type == libc::F_UNLCK as libc::c_short {
                return Err("a write was cut short and is not rolled back yet".into());
            }
        }
        let page = match be(&start, 16, 2)? {
            1 => 65536,
            size => size,
        };
        let usable = page.saturating_sub(start[20].into());
        if usable < 480 {
            return Err("file is not a database".into());
        }
        let (mut wal, mut index) = (None, None);
        let logs = start[19] == 2;
        if logs {
            index = open_beside(path, "-shm")?;
            if let Some(index) = &index {
                share(index, CHECKPOINT)?;
                share(index, LAST_READER)?;
            }
            wal = open_beside(path, "-wal")?;
        }
        let mut view = Snapshot {
            file,
            logs,
            head: wal.as_ref().and_then(log_head),
            wal,
            index,
            frames: HashMap::new(),
            pages: None,
            page,
            usable,
        };
        view.index_log()?;
        // SQLite's own number of pages; older versions left it out or let it go stale.
        let stated = if start[24..28] == start[92..96] {
            be(&start, 28, 4)?
        } else {
            0
        };
        let last = view.frames.keys().max().copied().unwrap_or(0);
        let there = (view.file.metadata()?.len() as usize / page).max(last);
        if there < view.pages.unwrap_or(stated) {
            return Err("database disk image is malformed".into());
        }
        Ok(view)
    }

    /// Finds the committed pages of the log: each frame has the head's salts and continues its checksum.
    fn index_log(&mut self) -> Outcome<()> {
        let (Some(head), Some(wal)) = (self.head, &self.wal) else {
            return Ok(());
        };
        let big = head[3] & 1 == 1;
        let sum = |(mut a, mut b): (u32, u32), data: &[u8]| {
            let word = |w: &[u8]| match (w.try_into().unwrap_or_default(), big) {
                (w, true) => u32::from_be_bytes(w),
                (w, false) => u32::from_le_bytes(w),
            };
            for pair in data.as_chunks::<8>().0 {
                a = a.wrapping_add(word(&pair[..4])).wrapping_add(b);
                b = b.wrapping_add(word(&pair[4..])).wrapping_add(a);
            }
            (a, b)
        };
        let stated = |bytes: &[u8], at| -> Outcome<(u32, u32)> {
            Ok((be(bytes, at, 4)? as u32, be(bytes, at + 4, 4)? as u32))
        };
        let mut running = sum((0, 0), &head[..24]);
        if be(&head, 0, 4)? & !1 != 0x377f_0682
            || be(&head, 8, 4)? != self.page
            || running != stated(&head, 24)?
        {
            return Ok(());
        }
        // Only what is there now: a busy writer could add faster than this reads.
        let mut log = BufReader::with_capacity(1 << 16, wal.take(wal.metadata()?.len()));
        log.read_exact(&mut [0; 32])?;
        let (mut frame, mut place, mut open) = (vec![0; 24 + self.page], 32 + 24, Vec::new());
        while log.read_exact(&mut frame).is_ok() {
            running = sum(sum(running, &frame[..8]), &frame[24..]);
            if frame[8..16] != head[16..24] || running != stated(&frame, 16)? {
                break;
            }
            open.push((be(&frame, 0, 4)?, place));
            place += frame.len() as u64;
            let pages = be(&frame, 4, 4)?;
            if pages != 0 {
                self.pages = Some(pages);
                self.frames.extend(open.drain(..));
            }
        }
        Ok(())
    }

    fn copy_to(&self, mut target: &File) -> Outcome<()> {
        target.set_len(0)?;
        io::Seek::rewind(&mut target)?;
        io::copy(&mut &self.file, &mut target)?;
        for number in self.frames.keys() {
            target.write_all_at(&self.load(*number)?, ((number - 1) * self.page) as u64)?;
        }
        if let Some(pages) = self.pages {
            target.set_len((pages * self.page) as u64)?;
        }
        Ok(target.sync_all()?)
    }

    fn load(&self, number: usize) -> Outcome<Vec<u8>> {
        let mut bytes = vec![0; self.page];
        let before = number
            .checked_sub(1)
            .ok_or("database disk image is malformed")?;
        match (self.frames.get(&number), &self.wal) {
            (Some(place), Some(wal)) => wal.read_exact_at(&mut bytes, *place)?,
            _ => self
                .file
                .read_exact_at(&mut bytes, (before * self.page) as u64)?,
        }
        Ok(bytes)
    }

    /// The text of these columns of every row; "" for NULL and for what is no text.
    fn select<const N: usize>(
        &self,
        table: &str,
        columns: [&str; N],
        each: &mut dyn FnMut([&str; N]),
    ) -> Outcome<()> {
        // 1 is UTF-8.
        if be(&self.load(1)?, 56, 4)? != 1 {
            return Err("its text is not UTF-8".into());
        }
        let mut found = None;
        self.rows(1, &mut |row| {
            if let [Json::Str(kind), Json::Str(name), _, Json::Int(root), Json::Str(sql)] = row {
                if kind == "table" && name.eq_ignore_ascii_case(table) {
                    found = Some((*root as usize, sql.clone()));
                }
            }
        })?;
        let (root, sql) = found.ok_or_else(|| format!("no such table: {table}"))?;
        let names = column_names(&sql);
        let mut places = [0; N];
        for (place, column) in places.iter_mut().zip(columns) {
            let named = names.iter().position(|n| n.eq_ignore_ascii_case(column));
            *place = named.ok_or_else(|| format!("no such column: {column}"))?;
        }
        self.rows(root, &mut |row| {
            each(places.map(|i| row.get(i).and_then(Json::as_str).unwrap_or_default()))
        })
    }

    fn rows(&self, root: usize, each: &mut dyn FnMut(&[Json])) -> Outcome<()> {
        let (mut pages, mut visited) = (vec![root], HashSet::new());
        while let Some(number) = pages.pop() {
            let page = self.load(number)?;
            let base = if number == 1 { 100 } else { 0 };
            let cells = be(&page, base + 3, 2)?;
            // An inner page points to its children, a leaf holds the rows.
            let pointers = match page[base] {
                5 if visited.insert(number) => base + 12,
                13 => base + 8,
                _ => return Err("database disk image is malformed".into()),
            };
            for i in 0..cells {
                let cell = be(&page, pointers + 2 * i, 2)?;
                if page[base] == 5 {
                    pages.push(be(&page, cell, 4)?);
                } else {
                    each(&record(&self.payload(&page, cell)?)?);
                }
            }
            if page[base] == 5 {
                pages.push(be(&page, base + 8, 4)?);
            }
        }
        Ok(())
    }

    fn payload(&self, page: &[u8], mut at: usize) -> Outcome<Vec<u8>> {
        let size = varint(page, &mut at)?;
        varint(page, &mut at)?; // the row's number
        let (most, least) = (self.usable - 35, (self.usable - 12) * 32 / 255 - 23);
        let spill = least + size.saturating_sub(least) % (self.usable - 4);
        let local = match size {
            size if size <= most => size,
            _ if spill <= most => spill,
            _ => least,
        };
        let short = "database disk image is malformed";
        let mut data = page.get(at..at + local).ok_or(short)?.to_vec();
        let mut next = if local < size {
            be(page, at + local, 4)?
        } else {
            0
        };
        while data.len() < size {
            let more = self.load(next)?;
            next = be(&more, 0, 4)?;
            data.extend_from_slice(&more[4..self.usable.min(4 + size - data.len())]);
        }
        Ok(data)
    }
}

fn beside(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// The file beside the database, or None when there is none. One that is there and cannot be read is an error: without
/// it the database would look older than it is.
fn open_beside(path: &Path, suffix: &str) -> Outcome<Option<File>> {
    match File::open(beside(path, suffix)) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", beside(path, suffix).display()).into()),
    }
}

fn log_head(wal: &File) -> Option<[u8; 32]> {
    let mut head = [0; 32];
    wal.read_exact_at(&mut head, 0).ok().map(|()| head)
}

/// The big-endian number of up to eight bytes at `at`.
fn be(bytes: &[u8], at: usize, len: usize) -> Outcome<usize> {
    let bytes = bytes
        .get(at..at + len)
        .ok_or("database disk image is malformed")?;
    Ok(bytes.iter().fold(0, |n, b| n << 8 | usize::from(*b)))
}

fn varint(bytes: &[u8], at: &mut usize) -> Outcome<usize> {
    let mut value = 0;
    for last in [false, false, false, false, false, false, false, false, true] {
        let byte = be(bytes, *at, 1)?;
        *at += 1;
        if last {
            value = value << 8 | byte;
        } else {
            value = value << 7 | byte & 0x7f;
        }
        if last || byte < 0x80 {
            break;
        }
    }
    // Every number read here is a size or a type, so a larger one is damage and must not overflow.
    if value > 1 << 31 {
        return Ok(0);
    }
    Ok(value)
}

/// The values of a row that this module needs: whole numbers and text; anything else is Null.
fn record(data: &[u8]) -> Outcome<Vec<Json>> {
    let mut head = 0;
    let end = varint(data, &mut head)?;
    let (mut place, mut row) = (end, Vec::new());
    while head < end {
        let kind = varint(data, &mut head)?;
        let len = match kind {
            0 | 8..=11 => 0,
            1..=4 => kind,
            5 => 6,
            6 | 7 => 8,
            _ => (kind - 12) / 2,
        };
        let bytes = data
            .get(place..place + len)
            .ok_or("database disk image is malformed")?;
        place += len;
        row.push(match kind {
            1..=4 => Json::Int(be(bytes, 0, len)? as i64),
            9 => Json::Int(1),
            _ if kind >= 13 && kind % 2 == 1 => {
                Json::Str(String::from_utf8_lossy(bytes).into_owned())
            }
            _ => Json::Null,
        });
    }
    Ok(row)
}

/// The first word of every part of a CREATE TABLE: the columns come first and in the order of a row's values.
fn column_names(sql: &str) -> Vec<String> {
    let (mut depth, mut quoted, mut parts) = (0, None, vec![String::new()]);
    let mut text = sql.chars().peekable();
    while let Some(mut c) = text.next() {
        if quoted.is_none() && (c, text.peek()) == ('-', Some(&'-')) {
            text.by_ref().find(|c| *c == '\n');
            c = ' ';
        } else if quoted.is_none() && (c, text.peek()) == ('/', Some(&'*')) {
            text.next();
            while text.next().is_some_and(|c| c != '*') || text.peek().is_some_and(|c| *c != '/') {}
            text.next();
            c = ' ';
        }
        match (quoted, c) {
            (Some(end), _) if end == c => quoted = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quoted = Some(c),
            (None, '[') => quoted = Some(']'),
            (None, '(') => {
                depth += 1;
                if depth == 1 {
                    continue;
                }
            }
            (None, ')') => depth -= 1,
            (None, ',') if depth == 1 => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(part) = parts.last_mut().filter(|_| depth > 0) {
            part.push(c);
        }
    }
    let name = |part: &String| {
        let word = part.split_whitespace().next().unwrap_or_default();
        word.trim_matches(['"', '`', '[', ']']).to_owned()
    };
    parts.iter().map(name).collect()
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
    use std::sync::{Arc, Mutex};

    type Sparse = (usize, &'static [(usize, &'static str)]);
    /// Accounts as SQLite wrote them with 512-byte pages, an overflowing row and an inner page; the log makes Bo a user
    /// and Ana an administrator, and adds a column.
    #[rustfmt::skip]
    const DATABASE: Sparse = (4096, &[(0, "53514c69746520666f726d617420330002000202004020200000000200000008"), (38, "00000000000100000004"), (54, "000000000001"), (90, "000000000002002e9d980d01f80002012f00012f01cf"), (298, "0000000000811d010717151501821d7461626c65757365727573657202435245415445205441424c452022757365722220280a092269642220564152434841522832353529204e4f54204e554c4c2c200a096e6f746520544558542044454641554c54202827612c6227292c20656d61696c205641524348415228323535292c20726f6c65205641524348415228323535292c205052494d415259204b4559202869642929270206173b150100696e64657873716c6974655f6175746f696e6465785f757365725f3175736572030000000800000000050000000201f6000000000801fb01f6"), (661, "0000000000813002060f8238291731"), (821, "000000000020426f404c6f63616c486f73742061646d696e813001060f8238291730"), (1000, "00000000006d696f73406c6f6361000000070400000006020a0000000501e30001fb01f501ef01e901e3"), (1502, "000000000005030f01340505030f01330405030f01320305030f01310204030f093000000005"), (2538, "0000000000616e61406c6f63616c686f7374757365720d00000002009a00014d009a"), (2709, "0000000000813002060f8238291731"), (2869, "000000000020426f404c6f63616c486f73742061646d696e813001060f8238291730"), (3048, "00000000006d696f73406c6f63616c686f737461646d696e0d0000000200130000c50013"), (3086, "0000000000812f04060f8238231b33"), (3246, "000000000078406c6f63616c686f737470656e64696e678a2c03060f9434271532"), (3578, "0000000000040d00000001015b00015b"), (3926, "0000000000812205060f8238001734"), (4086, "000000000061646d696e")]);
    #[rustfmt::skip]
    const LOG: Sparse = (3784, &[(0, "377f0682002de2180000020000000001bc94cff1d791ad73c79a97cff422014b0000000100000000bc94cff1d791ad73a86dbfe5dfe2d78253514c69746520666f726d61742033000200020200402020000000020000000a00000004000000020000000100000004"), (110, "000000000001"), (146, "000000000002002e9d980d01f80002012f00012f01cf"), (354, "0000000000811d010717151501821d7461626c65757365727573657202435245415445205441424c452022757365722220280a092269642220564152434841522832353529204e4f54204e554c4c2c200a096e6f746520544558542044454641554c54202827612c6227292c20656d61696c205641524348415228323535292c20726f6c65205641524348415228323535292c205052494d415259204b4559202869642929270206173b150100696e64657873716c6974655f6175746f696e6465785f757365725f31757365720300000008"), (566, "00000000000400000000bc94cff1d791ad73e69319f807232bf5"), (594, "00000000000100000005"), (1102, "00000000000600000000bc94cff1d791ad73559c10e2f7357c9e0d00000002009b00014d009b"), (1277, "000000000081812f02060f8238291531"), (1438, "000000000020426f404c6f63616c486f73742075736572813001060f8238291730"), (1616, "00000000006d696f73406c6f63616c686f737461646d696e0000000700000000bc94cff1d791ad7327e50b3244709a710d000000020012000012014e"), (1677, "00000000008a2d03060f9434271732"), (1992, "000000000009812f04060f8238231b33"), (2153, "000000000078406c6f63616c686f737470656e64696e670000000900000000bc94cff1d791ad73889c3adb22028e170000000a"), (2710, "00000000000a0000000abc94cff1d791ad73918ecceb02f5aae8"), (3225, "0000000000616e61406c6f63616c686f737461646d696e000000010000000abc94cff1d791ad7391b23a529cd946f553514c69746520666f726d61742033000200020200402020000000020000000a00000004000000020000000200000004"), (3326, "000000000001"), (3362, "000000000002002e9d980d01f80002012500012501cf"), (3560, "0000000000812701071715150182317461626c65757365727573657202435245415445205441424c452022757365722220280a092269642220564152434841522832353529204e4f54204e554c4c2c200a096e6f746520544558542044454641554c54202827612c6227292c20656d61696c205641524348415228323535292c20726f6c65205641524348415228323535292c2062696f20544558542c205052494d415259204b4559202869642929270206173b150100696e64657873716c6974655f6175746f696e6465785f757365725f3175736572030000000800000000")]);
    const HEADER: &str = "X-MiOS-Signin-abab";

    fn unpack((size, parts): Sparse) -> Vec<u8> {
        let mut bytes = vec![0; size];
        for (at, hex) in parts {
            for i in 0..hex.len() / 2 {
                bytes[at + i] = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
            }
        }
        bytes
    }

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

    fn told(steps: &[Step]) -> Vec<String> {
        steps.iter().map(Step::to_string).collect()
    }

    #[test]
    fn only_mios_makes_an_administrator() {
        let folder = Path::new("/x");
        let found = cfg(folder, "").unwrap();
        assert_eq!(
            [
                &*found.owner,
                &found.legacy_owner_email,
                &found.url,
                &found.listen,
                &found.local_hosts[0]
            ],
            [
                "user",
                "mios@localhost",
                "http://127.0.0.1:9",
                "0.0.0.0",
                "box"
            ]
        );
        for wrong in [
            "role = 'admin'",
            "default_role = 'admin'",
            "others_role = 'owner'",
        ] {
            assert!(
                cfg(folder, &format!("[owui.accounts]\n{wrong}")).is_err(),
                "{wrong}"
            );
        }
        assert!(settings(&toml::Value::Table(toml::Table::new())).is_err());
    }

    #[test]
    fn people_come_from_rows_and_the_owner_always() {
        let cfg = cfg(Path::new("/x"), "").unwrap();
        let owner = person("user", 1000, true);
        assert_eq!(people_of(&cfg, None), (vec![owner.clone()], false));
        let rows = r#"[{"name":"ana","uid":1001},{"name":"Robert'); DROP","uid":1003},{"name":"bo","uid":null,
            "is_admin":true},{"name":"off","enabled":false},{"name":"mios-cli-2a","uid":1004},{"name":"ana"}]"#;
        let Json::List(rows) = Json::parse(rows).unwrap() else {
            panic!()
        };
        let wanted = vec![person("ana", 1001, false), person("bo", 0, true), owner];
        assert_eq!(people_of(&cfg, Some(rows)), (wanted, true));
    }

    // The texts are what the Python's plan and describe gave.
    #[test]
    fn the_plan_follows_mios_and_deletes_nothing() {
        let cfg = cfg(Path::new("/x"), "").unwrap();
        let persons = [
            person("user", 1000, true),
            person("ana", 1001, false),
            person("bo", 1002, true),
        ];
        let before = user("k", "mios@localhost", "admin");
        let stranger = user("x", "X@example.test", "admin");
        let (steps, notes) = plan(&persons, &[before.clone(), stranger.clone()], &cfg, true);
        assert_eq!(
            told(&steps),
            [
                "make mios@localhost the owner's account user@localhost (its chats stay with it)",
                "create ana@localhost (user)",
                "create bo@localhost (admin)",
                "give X@example.test the role pending",
            ]
        );
        assert!(notes.is_empty());

        let (steps, notes) = plan(&persons[..1], &[before.clone(), stranger], &cfg, false);
        assert_eq!((steps.len(), notes.len()), (1, 1), "nobody loses anything");
        let both = [before, user("n", "user@localhost", "admin")];
        let (steps, notes) = plan(&persons[..1], &both, &cfg, true);
        assert!(steps.is_empty() && notes[0].contains("two accounts of the owner"));
    }

    /// A stand-in for Open WebUI: what it was asked, and `answer` to it.
    fn server(answer: fn(&str) -> (u16, &'static str)) -> (String, Arc<Mutex<Vec<String>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut line = format!("{} {}", request.method(), request.url());
                let (status, body) = answer(&line);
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

    fn healthy(line: &str) -> (u16, &'static str) {
        match line {
            "GET /api/config" => (
                200,
                r#"{"features":{"auth_trusted_header":true,"enable_signup":false}}"#,
            ),
            "POST /api/v1/auths/signin" => (200, r#"{"token":"t","role":"admin","id":"k"}"#),
            "GET /api/v1/users/?skip=0&limit=100000" => (200, r#"[{"id":"k"},{"id":""},3]"#),
            "GET /api/v1/auths/admin/config" => (
                200,
                r#"{"ENABLE_SIGNUP":true,"X":1,"DEFAULT_USER_ROLE":"pending"}"#,
            ),
            "POST /api/v1/auths/admin/config" => (200, "{}"),
            "POST /api/v1/users/k/update" => (403, r#"{"detail":"only the primary admin"}"#),
            _ => (404, "not found"),
        }
    }

    #[test]
    fn it_signs_in_through_the_header_only_as_a_known_administrator() {
        let folder = tempfile::tempdir().unwrap();
        let mut cfg = cfg(folder.path(), "").unwrap();
        let password = || Ok(("password".into(), Json::Null));
        assert_eq!(
            admin_session_of(&cfg, password).unwrap().0,
            "password",
            "no header"
        );
        let line = format!("# x\nWEBUI_AUTH_TRUSTED_EMAIL_HEADER = no\nWEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER} \n");
        fs::write(&cfg.signin_secret, line).unwrap();
        cfg.url = "http://127.0.0.1:9".into();
        assert_eq!(
            admin_session_of(&cfg, password).unwrap().0,
            "password",
            "not up"
        );

        let (url, log) = server(healthy);
        cfg.url = url;
        let refused = admin_session_of(&cfg, password).unwrap_err().to_string();
        assert!(refused.contains("cannot be read") && refused.ends_with("nobody is signed in"));
        assert!(!log
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("POST")));

        fs::write(&cfg.database, unpack(DATABASE)).unwrap();
        let (url, session) = admin_session_of(&cfg, password).unwrap();
        assert_eq!((url, text(&session, "id")), (cfg.url.clone(), "k"));
        let last = log.lock().unwrap().last().cloned().unwrap();
        let wanted = r#"POST /api/v1/auths/signin [mios@localhost] {"email": "", "password": ""}"#;
        assert_eq!(
            last, wanted,
            "never as user@localhost, which would make an account"
        );
    }

    #[test]
    fn changes_go_through_its_api() {
        let (url, log) = server(healthy);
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
        let last = log.lock().unwrap().last().cloned().unwrap();
        let form = r#"{"ENABLE_SIGNUP": false, "X": 1, "DEFAULT_USER_ROLE": "pending"}"#;
        assert_eq!(
            last,
            format!("POST /api/v1/auths/admin/config [Bearer t] {form}")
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
        let last = log.lock().unwrap().last().cloned().unwrap();
        assert!(last.ends_with(
            r#" [Bearer t] {"role": "admin", "name": "user", "email": "user@localhost", "profile_image_url": "/user.png"}"#
        ));
        let down = OpenWebUi::new("http://127.0.0.1:9", HEADER).ready();
        assert!(matches!(down, Err(Refused::NotAnswering(_))));
        let (url, _) = server(|_| {
            (
                200,
                r#"{"features":{"auth_trusted_header":true,"enable_signup":true}}"#,
            )
        });
        let open = OpenWebUi::new(&url, HEADER).ready().unwrap_err();
        assert!(matches!(open, Refused::Because(why) if why.contains("lets anyone sign up")));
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

        let (url, log) = server(|_| (200, "{}"));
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
        let admins = || admins_in(&cfg.database).map(|found| found.into_iter().collect::<Vec<_>>());
        fs::write(&cfg.database, unpack(DATABASE)).unwrap();
        assert_eq!(admins().unwrap(), ["bo@localhost", "mios@localhost"]);
        let mut log = unpack(LOG);
        fs::write(format!("{}-wal", cfg.database), &log).unwrap();
        assert_eq!(admins().unwrap(), ["ana@localhost", "mios@localhost"]);

        let copies = Path::new(&cfg.backup_dir);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let copy = backup(&cfg.database, &cfg.backup_dir, 2).unwrap();
        assert_eq!((mode(copies), mode(Path::new(&copy))), (0o700, 0o600));
        let whole: Vec<_> = admins_in(&copy).unwrap().into_iter().collect();
        assert_eq!(
            whole,
            ["ana@localhost", "mios@localhost"],
            "the copy needs no log"
        );
        for _ in 0..2 {
            backup(&cfg.database, &cfg.backup_dir, 2).unwrap();
        }
        assert!(fs::read_dir(copies).unwrap().count() == 2 && !Path::new(&copy).exists());

        // A torn commit is none.
        let end = log.len() - 1;
        log[60] ^= 1;
        log.truncate(end);
        fs::write(format!("{}-wal", cfg.database), &log).unwrap();
        assert_eq!(admins().unwrap(), ["bo@localhost", "mios@localhost"]);

        // A log that is there and cannot be read is not ignored, and half a database is none.
        let wal = format!("{}-wal", cfg.database);
        fs::remove_file(&wal).unwrap();
        std::os::unix::fs::symlink(&wal, &wal).unwrap();
        assert!(admins().is_err());
        fs::remove_file(&wal).unwrap();
        fs::write(&cfg.database, &unpack(DATABASE)[..3584]).unwrap();
        assert!(admins().is_err() && backup(&cfg.database, &cfg.backup_dir, 2).is_err());
        fs::write(&cfg.database, unpack(DATABASE)).unwrap();

        fs::write(format!("{}-journal", cfg.database), "x").unwrap();
        assert!(admins().unwrap_err().to_string().contains("cut short"));
        assert!(backup(&cfg.database, &cfg.backup_dir, 2).is_err());
        assert_eq!(
            fs::read_dir(copies).unwrap().count(),
            2,
            "no broken copy stays"
        );
    }

    #[test]
    fn columns_are_found_past_comments_and_quotes() {
        let sql = "CREATE TABLE \"user\" /* (x) */ (id TEXT DEFAULT 'a,/*' /* a, **/, -- it's, b\n [name] \
                   NUMERIC(1, 2), \"email\" TEXT, role TEXT, UNIQUE (email))";
        assert_eq!(column_names(sql)[..4], ["id", "name", "email", "role"]);
    }

    #[test]
    fn the_people_map_names_only_people_with_a_login() {
        let folder = tempfile::tempdir().unwrap();
        let cfg = cfg(folder.path(), "").unwrap();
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
        let mode = fs::metadata(&cfg.people_map).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        assert_eq!(read_people_map(&cfg.people_map)[&1002], "bo@localhost");
        fs::write(&cfg.people_map, r#"{"1000":"a","x":"b"}"#).unwrap();
        assert!(read_people_map(&cfg.people_map).is_empty());
    }
}
