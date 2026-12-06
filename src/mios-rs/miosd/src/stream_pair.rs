// AI-hint: miosd stream: pairs Moonlight clients with a host's Sunshine through Sunshine's own local API ([remote.sunshine]), so no one opens Sunshine's web UI -- `login` claims a Sunshine that has no login yet with one MiOS generates into secrets.env (0600 root, never printed; `--show` is the explicit root retrieval), `pair` submits the PIN Moonlight shows (GET /api/pin lists the waiting clients, POST /api/pin answers one) on this host or, from its WSL guest, on the Windows host through interop. Every request reaches the API client on stdin (curl --config -), never an argv, a log or a URL.
// AI-related: usr/share/mios/mios.toml [remote.sunshine] [remote.sunshine.windows] [units."mios-sunshine-login.service"], src/mios-rs/miosd/src/sessions.rs, tools/native/mios-service-core/src/remote_avail.rs, usr/share/containers/systemd/users/mios-sunshine.container, usr/share/doc/mios/manual/ch80-hardware-video-encoding.md
// AI-functions: Side::from_doc, Curl::config, ensure_login, pair, SecretsFile::read, SecretsFile::upsert, generate_password, run, pair_here
//! Sunshine's API, as the latest release documents it: HTTP basic auth on every call except
//! the first login of an unclaimed host (POST /api/password while no login exists; any other
//! call then redirects to /welcome); GET /api/pin lists the pending pairing requests as
//! `{"pairings":[{"id","name","address"}]}` and POST /api/pin `{"pairing_id","pin","name"}`
//! answers one with `{"status":bool}`. A release without the pending list takes `{"pin","name"}`.
//! A request without Origin or Referer is not a browser's, so it needs no CSRF token.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value as Json};
use toml::Value;

/// The [ports] key a Blade's Sunshine serves its web UI and API on (Sunshine's port + 1).
const WEB_PORT_KEY: &str = "sunshine_web";
/// Bound on reaching the API at all; pairing itself may take [remote.sunshine].pair_timeout_s.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Sunshine's [streaming.hosts] surface (its Quadlet's name): a host serves it where it holds
/// [streaming].capability.
const STREAM_HOST: &str = "mios-sunshine";

fn at<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(doc, |value, part| value.get(part))
}

fn text(doc: &Value, key: &str) -> Result<String, String> {
    at(doc, key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("{key} must be a non-empty string"))
}

fn number(doc: &Value, key: &str, range: std::ops::RangeInclusive<i64>) -> Result<i64, String> {
    at(doc, key)
        .and_then(Value::as_integer)
        .filter(|n| range.contains(n))
        .ok_or_else(|| {
            format!(
                "{key} must be an integer in {}..={}",
                range.start(),
                range.end()
            )
        })
}

/// A secrets.env key name: what the resolver and every consumer accept.
fn key_ok(key: &str) -> bool {
    key.starts_with("MIOS_")
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Which Sunshine a call reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// This host's own (a Blade's user-scope mios-sunshine, host network).
    Here,
    /// The Windows host of this WSL guest, through interop on Windows' loopback.
    Windows,
}

/// One Sunshine as the SSOT describes it, resolved for this host.
#[derive(Clone, Debug)]
pub struct Side {
    pub place: Place,
    /// How messages name it: "this host" / "the Windows host".
    pub label: String,
    /// https://localhost:<web port>
    pub base: String,
    pub client: PathBuf,
    pub user_key: String,
    pub password_key: String,
    pub username: String,
    pub password_length: usize,
    pub pair_timeout: Duration,
    pub client_name: String,
    /// <root>/<[paths].etc_dir>/secrets.env
    pub secrets: PathBuf,
}

impl Side {
    pub fn from_doc(doc: &Value, root: &Path, place: Place) -> Result<Self, String> {
        let table = match place {
            Place::Here => "remote.sunshine",
            Place::Windows => "remote.sunshine.windows",
        };
        let user_key = text(doc, &format!("{table}.username_key"))?;
        let password_key = text(doc, &format!("{table}.password_key"))?;
        if !key_ok(&user_key) || !key_ok(&password_key) || user_key == password_key {
            return Err(format!(
                "[{table}] username_key and password_key must be two MIOS_* secrets.env keys"
            ));
        }
        let client = PathBuf::from(text(doc, &format!("{table}.api_client"))?);
        if !client.is_absolute() {
            return Err(format!("[{table}].api_client must be an absolute path"));
        }
        let port = match place {
            Place::Here => mios_service_core::remote_avail::port_of(doc, WEB_PORT_KEY)?,
            // The Windows host runs Sunshine at its own base port ([ports].sunshine, unshifted, as
            // Get-MiOS.ps1 opens it); the web UI sits web_offset above it.
            Place::Windows => {
                let base = number(doc, "ports.sunshine", 1..=65535)?;
                let offset = number(doc, "remote.sunshine.web_offset", -1000..=1000)?;
                u16::try_from(base + offset)
                    .ok()
                    .filter(|p| *p > 0)
                    .ok_or("[ports].sunshine + [remote.sunshine].web_offset is not a port")?
            }
        };
        let username = text(doc, "remote.sunshine.username")?;
        if username.contains(':')
            || username
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("[remote.sunshine].username must be one word without ':'".into());
        }
        let etc = text(doc, "paths.etc_dir")?;
        if !etc.starts_with('/') {
            return Err("[paths].etc_dir must be absolute".into());
        }
        Ok(Self {
            place,
            label: match place {
                Place::Here => "this host".into(),
                Place::Windows => "the Windows host".into(),
            },
            base: format!("https://localhost:{port}"),
            client,
            user_key,
            password_key,
            username,
            password_length: usize::try_from(number(
                doc,
                "remote.sunshine.password_length",
                16..=128,
            )?)
            .unwrap_or(32),
            pair_timeout: Duration::from_secs(
                number(doc, "remote.sunshine.pair_timeout_s", 5..=300)?.unsigned_abs(),
            ),
            client_name: text(doc, "remote.sunshine.client_name")?,
            secrets: root.join(etc.trim_start_matches('/')).join("secrets.env"),
        })
    }

    pub fn curl(&self) -> Curl {
        Curl {
            program: self.client.clone(),
            base: self.base.clone(),
            windows: self.place == Place::Windows,
            max_time: self.pair_timeout + CONNECT_TIMEOUT,
        }
    }

    pub fn store(&self) -> KeyStore {
        KeyStore {
            file: SecretsFile {
                path: self.secrets.clone(),
            },
            user_key: self.user_key.clone(),
            password_key: self.password_key.clone(),
        }
    }
}

// ------------------------------------------------------------------ the API client

/// Sunshine's web/API login. Its Debug never shows the password.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Login {{ user: {:?}, password: <redacted> }}", self.user)
    }
}

#[derive(Debug)]
pub struct Request<'a> {
    pub method: &'static str,
    pub path: &'static str,
    pub body: Option<Json>,
    pub login: Option<&'a Login>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// Nothing answers: Sunshine is not running there (yet).
    Unreachable(String),
    Failed(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Unreachable(why) | ApiError::Failed(why) => f.write_str(why),
        }
    }
}

impl From<String> for ApiError {
    fn from(why: String) -> Self {
        ApiError::Failed(why)
    }
}

/// One Sunshine API, as the pairing logic sees it (curl in production, a mock in tests).
pub trait Api {
    fn call(&self, request: &Request) -> Result<Response, ApiError>;
}

/// curl's config-file quoting: the value in double quotes, `\` and `"` escaped, control
/// characters as their escapes.
fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The API client: curl (Windows' own curl.exe through interop for the Windows host), reading
/// the whole request -- URL, method, login, body -- from stdin, so its argv is only `--config -`.
#[derive(Clone, Debug)]
pub struct Curl {
    pub program: PathBuf,
    pub base: String,
    /// Windows' curl.exe (Schannel): revocation is never checked for Sunshine's self-signed cert.
    pub windows: bool,
    pub max_time: Duration,
}

impl Curl {
    /// The argv after the program: nothing but "read the request from stdin".
    pub const ARGV: [&'static str; 2] = ["--config", "-"];

    /// The request as the config text curl reads on stdin.
    pub fn config(&self, request: &Request) -> Result<String, String> {
        let mut lines = vec![
            format!("url = {}", quote(&format!("{}{}", self.base, request.path))),
            format!("request = {}", quote(request.method)),
            "silent".to_owned(),
            "show-error".to_owned(),
            // Sunshine's certificate is its own self-signed one, on loopback only.
            "insecure".to_owned(),
            format!("connect-timeout = {}", CONNECT_TIMEOUT.as_secs()),
            format!("max-time = {}", self.max_time.as_secs().max(1)),
            format!("write-out = {}", quote("\n%{http_code}")),
        ];
        if self.windows {
            lines.push("ssl-no-revoke".to_owned());
        }
        if let Some(login) = request.login {
            if login.user.contains(':')
                || format!("{}{}", login.user, login.password)
                    .chars()
                    .any(char::is_control)
            {
                return Err("a Sunshine login is printable text and its name has no ':'".into());
            }
            lines.push(format!(
                "user = {}",
                quote(&format!("{}:{}", login.user, login.password))
            ));
        }
        if let Some(body) = &request.body {
            lines.push(format!(
                "header = {}",
                quote("Content-Type: application/json")
            ));
            lines.push(format!("data-raw = {}", quote(&body.to_string())));
        }
        let mut config = lines.join("\n");
        config.push('\n');
        Ok(config)
    }

    /// Split curl's stdout into the body and the status write-out appended to it.
    pub fn parse(stdout: &str) -> Option<Response> {
        let (body, code) = stdout.rsplit_once('\n')?;
        let status = code.trim().parse::<u16>().ok().filter(|s| *s > 0)?;
        Some(Response {
            status,
            body: body.to_owned(),
        })
    }
}

/// Run `program args` with `input` on its stdin, to completion or `deadline`.
fn run_fed(
    program: &Path,
    args: &[&str],
    input: &[u8],
    deadline: Instant,
) -> Result<(i32, String, String), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => break None,
        }
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{} timed out", program.display()));
    };
    Ok((
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned(),
        String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned(),
    ))
}

fn is_connect_timeout(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("failed to connect")
        || lower.contains("connection timed out")
        || lower.contains("connection timeout")
        || lower.contains("could not connect to server")
}

impl Api for Curl {
    fn call(&self, request: &Request) -> Result<Response, ApiError> {
        let config = self.config(request)?;
        let deadline = Instant::now() + self.max_time + CONNECT_TIMEOUT;
        let (code, stdout, stderr) =
            run_fed(&self.program, &Self::ARGV, config.as_bytes(), deadline)?;
        // 7: nothing accepted the connection; 28 during connect phase happens on
        // WSL2 mirrored loopback / dropped SYN instead of immediate ECONNREFUSED.
        if code == 7 || (code == 28 && is_connect_timeout(&stderr)) {
            return Err(ApiError::Unreachable(format!(
                "nothing answers at {}: Sunshine is not running there",
                self.base
            )));
        }
        if code != 0 {
            let why = stderr.lines().last().unwrap_or("").trim().to_owned();
            return Err(ApiError::Failed(format!(
                "{} {} failed (curl exit {code}){}",
                request.method,
                request.path,
                if why.is_empty() {
                    String::new()
                } else {
                    format!(": {why}")
                }
            )));
        }
        Curl::parse(&stdout).ok_or_else(|| {
            ApiError::Failed(format!(
                "{} {}: no HTTP status",
                request.method, request.path
            ))
        })
    }
}

/// `{"status": true}`; a release that wrote its JSON through a string tree says `"true"`.
fn status_of(body: &str) -> Option<bool> {
    match serde_json::from_str::<Json>(body).ok()?.get("status")? {
        Json::Bool(status) => Some(*status),
        Json::String(status) => status.parse().ok(),
        _ => None,
    }
}

/// Sunshine's own error text of a refused call (never a credential), bounded and printable.
fn error_of(body: &str) -> String {
    serde_json::from_str::<Json>(body)
        .ok()
        .and_then(|j| j.get("error").and_then(Json::as_str).map(str::to_owned))
        .map(|e| clean(&e, 200))
        .filter(|e| !e.is_empty())
        .map(|e| format!(": {e}"))
        .unwrap_or_default()
}

/// Text a remote side chose (a client name, an address): printable and bounded.
fn clean(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

// ------------------------------------------------------------------ secrets.env

/// <[paths].etc_dir>/secrets.env: KEY=value lines, 0600, owned by the caller (root).
#[derive(Clone, Debug)]
pub struct SecretsFile {
    pub path: PathBuf,
}

impl SecretsFile {
    /// The keys that hold a value; an absent file holds none. A file others may read, or one
    /// another user owns, is refused as its consumers refuse it (Law 11).
    pub fn read(&self) -> Result<BTreeMap<String, String>, String> {
        use std::os::unix::fs::MetadataExt;
        let meta = match std::fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(format!("{}: {e}", self.path.display())),
        };
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", self.path.display()));
        }
        if meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
            return Err(format!(
                "{} must be mode 0600 and owned by this user (root); it is {:04o}, uid {}",
                self.path.display(),
                meta.mode() & 0o7777,
                meta.uid()
            ));
        }
        let raw = std::fs::read_to_string(&self.path)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        let mut out = BTreeMap::new();
        for line in raw.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                if !value.is_empty() {
                    out.insert(key.trim().to_owned(), value.to_owned());
                }
            }
        }
        Ok(out)
    }

    /// Set `pairs` (bare-safe values only), keeping every other line, atomically and 0600.
    pub fn upsert(&self, pairs: &[(&str, &str)]) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        for (key, value) in pairs {
            if !key_ok(key)
                || value.is_empty()
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-@+/=,:".contains(&b))
            {
                return Err(format!("{key}: refusing a value that is not bare-safe"));
            }
        }
        self.read()?;
        let old = std::fs::read_to_string(&self.path).unwrap_or_default();
        let mut lines: Vec<String> = old
            .lines()
            .filter(|line| {
                !pairs.iter().any(|(key, _)| {
                    line.trim_start()
                        .strip_prefix(key)
                        .is_some_and(|rest| rest.trim_start().starts_with('='))
                })
            })
            .map(str::to_owned)
            .collect();
        lines.extend(pairs.iter().map(|(key, value)| format!("{key}={value}")));
        let mut body = lines.join("\n");
        body.push('\n');
        let dir = self
            .path
            .parent()
            .ok_or_else(|| format!("{} has no directory", self.path.display()))?;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let temp = dir.join(format!(".secrets.env.mios-stream-{}", std::process::id()));
        let _ = std::fs::remove_file(&temp);
        let write = || -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(body.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temp, &self.path)
        };
        write().map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("{}: {e}", self.path.display())
        })
    }
}

/// Where MiOS keeps one Sunshine's login: two keys of secrets.env.
pub trait Store {
    fn load(&self) -> Result<Option<Login>, String>;
    fn save(&self, login: &Login) -> Result<(), String>;
    /// "KEY_USER/KEY_PASSWORD in <file>": names only.
    fn describe(&self) -> String;
}

#[derive(Clone, Debug)]
pub struct KeyStore {
    pub file: SecretsFile,
    pub user_key: String,
    pub password_key: String,
}

impl Store for KeyStore {
    fn load(&self) -> Result<Option<Login>, String> {
        let keys = self.file.read()?;
        match (keys.get(&self.user_key), keys.get(&self.password_key)) {
            (Some(user), Some(password)) => Ok(Some(Login {
                user: user.clone(),
                password: password.clone(),
            })),
            (None, None) => Ok(None),
            _ => Err(format!(
                "only one of {} is set: set both, or neither so MiOS generates them",
                self.describe()
            )),
        }
    }
    fn save(&self, login: &Login) -> Result<(), String> {
        self.file.upsert(&[
            (self.user_key.as_str(), login.user.as_str()),
            (self.password_key.as_str(), login.password.as_str()),
        ])
    }
    fn describe(&self) -> String {
        format!(
            "{}/{} in {}",
            self.user_key,
            self.password_key,
            self.file.path.display()
        )
    }
}

/// `length` characters of [A-Za-z0-9] from the kernel CSPRNG (unbiased: rejection sampling).
pub fn generate_password(length: usize) -> Result<String, String> {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut urandom =
        std::fs::File::open("/dev/urandom").map_err(|e| format!("/dev/urandom: {e}"))?;
    let mut out = String::with_capacity(length);
    let mut buf = [0u8; 64];
    while out.len() < length {
        urandom
            .read_exact(&mut buf)
            .map_err(|e| format!("/dev/urandom: {e}"))?;
        for b in buf {
            // 248 = 4 * 62: bytes above it would favour the first letters.
            if b < 248 && out.len() < length {
                out.push(ALPHABET[usize::from(b % 62)] as char);
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ login and pairing

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// Sunshine already holds MiOS's login.
    Present,
    /// Sunshine had none and now holds MiOS's; `generated` = MiOS created it just now.
    Claimed { generated: bool },
}

fn list_clients<'a>(login: Option<&'a Login>) -> Request<'a> {
    Request {
        method: "GET",
        path: "/api/clients/list",
        body: None,
        login,
    }
}

/// Make Sunshine at `place` hold MiOS's login: one it already holds, or -- where it has none
/// yet -- the stored one or a fresh one (saved before Sunshine ever sees it). A login someone
/// else set is reported and never overwritten.
pub fn ensure_login(
    api: &dyn Api,
    store: &dyn Store,
    fresh: &dyn Fn() -> Result<Login, String>,
    place: &str,
) -> Result<(Claim, Login), ApiError> {
    let stored = store.load()?;
    let probe = api.call(&list_clients(stored.as_ref()))?;
    match probe.status {
        200 => stored.map(|login| (Claim::Present, login)).ok_or_else(|| {
            ApiError::Failed(format!(
                "Sunshine on {place} answered its API without a login; nothing was changed"
            ))
        }),
        // No login yet: Sunshine sends every call to its /welcome page.
        301 | 302 | 303 | 307 | 308 => {
            let (login, generated) = match stored {
                Some(login) => (login, false),
                None => {
                    let login = fresh()?;
                    store.save(&login)?;
                    (login, true)
                }
            };
            let set = api.call(&Request {
                method: "POST",
                path: "/api/password",
                body: Some(json!({
                    "newUsername": login.user,
                    "newPassword": login.password,
                    "confirmNewPassword": login.password,
                })),
                login: None,
            })?;
            if set.status != 200 || status_of(&set.body) != Some(true) {
                return Err(ApiError::Failed(format!(
                    "Sunshine on {place} did not take MiOS's login (HTTP {}{})",
                    set.status,
                    error_of(&set.body)
                )));
            }
            let check = api.call(&list_clients(Some(&login)))?;
            if check.status != 200 {
                return Err(ApiError::Failed(format!(
                    "Sunshine on {place} took MiOS's login but then refused it (HTTP {})",
                    check.status
                )));
            }
            Ok((Claim::Claimed { generated }, login))
        }
        401 => Err(ApiError::Failed(match stored {
            Some(_) => format!(
                "Sunshine on {place} refuses the login in {}: it was set or changed outside MiOS; put Sunshine's current login there (as root). Nothing was changed",
                store.describe()
            ),
            None => format!(
                "Sunshine on {place} already has a login MiOS did not set: put it in {} (as root) to pair through MiOS. Nothing was changed",
                store.describe()
            ),
        })),
        403 => Err(ApiError::Failed(format!(
            "Sunshine on {place} refuses its API from its own loopback (origin_web_ui_allowed)"
        ))),
        other => Err(ApiError::Failed(format!(
            "Sunshine's API on {place} answered HTTP {other}{}",
            error_of(&probe.body)
        ))),
    }
}

/// A client waiting to pair (GET /api/pin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub id: String,
    pub name: String,
    pub address: String,
}

fn pending_of(body: &str) -> Option<Vec<Pending>> {
    let json: Json = serde_json::from_str(body).ok()?;
    let list = json.get("pairings")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|p| {
                let field = |k: &str| p.get(k).and_then(Json::as_str).map(|v| clean(v, 128));
                Some(Pending {
                    id: field("id")?,
                    name: field("name").unwrap_or_default(),
                    address: field("address").unwrap_or_default(),
                })
            })
            .collect(),
    )
}

fn pin_ok(pin: &str) -> bool {
    pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())
}

fn name_ok(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
}

fn pairing_id_ok(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The outcome of a PIN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    pub name: String,
}

/// Validate a pair request's own inputs before anything is sent.
pub fn check_request(
    pin: &str,
    name: Option<&str>,
    pairing_id: Option<&str>,
) -> Result<(), String> {
    if !pin_ok(pin) {
        return Err("a Moonlight PIN is the 4 digits Moonlight shows while it pairs".into());
    }
    if name.is_some_and(|n| !name_ok(n)) {
        return Err("a client name is 1 to 128 bytes of printable text".into());
    }
    if pairing_id.is_some_and(|id| !pairing_id_ok(id)) {
        return Err("a pairing id is the 32 hexadecimal characters Sunshine lists".into());
    }
    Ok(())
}

/// Submit `pin` to Sunshine at `place` for the waiting client (`pairing_id`, else the only one).
pub fn pair(
    api: &dyn Api,
    login: &Login,
    pin: &str,
    name: Option<&str>,
    pairing_id: Option<&str>,
    default_name: &str,
    place: &str,
) -> Result<Paired, ApiError> {
    check_request(pin, name, pairing_id)?;
    let verdict = |response: Response, name: String| -> Result<Paired, ApiError> {
        match (response.status, status_of(&response.body)) {
            (200, Some(true)) => Ok(Paired { name }),
            (200, _) => Err(ApiError::Failed(format!(
                "Sunshine on {place} did not pair: the PIN was wrong, pairing was cancelled in Moonlight, or it timed out. Start pairing in Moonlight again and enter the new PIN"
            ))),
            (401, _) => Err(ApiError::Failed(format!(
                "Sunshine on {place} refuses MiOS's login: run `miosd stream login` there"
            ))),
            (status, _) => Err(ApiError::Failed(format!(
                "Sunshine on {place} refused the PIN (HTTP {status}{})",
                error_of(&response.body)
            ))),
        }
    };
    let listed = api.call(&Request {
        method: "GET",
        path: "/api/pin",
        body: None,
        login: Some(login),
    })?;
    if listed.status == 401 {
        return verdict(listed, String::new());
    }
    let pending = (listed.status == 200)
        .then(|| pending_of(&listed.body))
        .flatten();
    let Some(pending) = pending else {
        // A release without the pending list (GET /api/pin is not routed): one request at a time.
        if !matches!(listed.status, 200 | 404 | 405) {
            return verdict(listed, String::new());
        }
        if pairing_id.is_some() {
            return Err(ApiError::Failed(format!(
                "Sunshine on {place} lists no pending requests (an older release): it pairs the waiting client without --pairing-id"
            )));
        }
        let name = name.unwrap_or(default_name).to_owned();
        let response = api.call(&Request {
            method: "POST",
            path: "/api/pin",
            body: Some(json!({"pin": pin, "name": name})),
            login: Some(login),
        })?;
        return verdict(response, name);
    };
    let chosen = match pairing_id {
        Some(id) => pending
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(id))
            .ok_or_else(|| {
                ApiError::Failed(format!(
                    "no Moonlight client {id} is waiting to pair with Sunshine on {place}"
                ))
            })?,
        None => match pending.as_slice() {
            [one] => one,
            [] => {
                return Err(ApiError::Failed(format!(
                    "no Moonlight client is waiting to pair with Sunshine on {place}: in Moonlight, add the host and select it to start pairing, then enter the PIN it shows"
                )))
            }
            many => {
                let listed: Vec<String> = many
                    .iter()
                    .map(|p| format!("{} ({}, {})", p.id, p.name, p.address))
                    .collect();
                return Err(ApiError::Failed(format!(
                    "{} Moonlight clients are waiting to pair with Sunshine on {place}; name one with --pairing-id: {}",
                    many.len(),
                    listed.join("; ")
                )));
            }
        },
    };
    let name = name
        .map(str::to_owned)
        .or_else(|| Some(chosen.name.clone()).filter(|n| name_ok(n)))
        .unwrap_or_else(|| default_name.to_owned());
    let response = api.call(&Request {
        method: "POST",
        path: "/api/pin",
        body: Some(json!({"pairing_id": chosen.id, "pin": pin, "name": name})),
        login: Some(login),
    })?;
    verdict(response, name)
}

// ------------------------------------------------------------------ the verbs

#[derive(clap::Subcommand, Debug, Clone)]
pub enum Action {
    /// Make a Sunshine hold MiOS's API login: claim one that has none with a login generated into
    /// secrets.env (root only, never printed). Never overwrites a login someone else set.
    Login {
        #[arg(long, default_value = "/")]
        root: PathBuf,
        /// The Windows host of this WSL guest (through interop) instead of this host.
        #[arg(long, conflicts_with = "auto")]
        windows: bool,
        /// Every Sunshine this host reaches: its own where it holds [streaming].capability, its
        /// Windows host's on a WSL guest; none = nothing to do (mios-sunshine-login.service).
        #[arg(long)]
        auto: bool,
        /// Print the stored login (explicit local retrieval; root only, nothing else is changed).
        #[arg(long, conflicts_with = "auto")]
        show: bool,
    },
    /// Pair a Moonlight client: start pairing in Moonlight, then give the PIN it shows.
    Pair(Box<PairArgs>),
}

#[derive(clap::Args, Debug, Clone)]
pub struct PairArgs {
    #[arg(long, default_value = "/")]
    pub root: PathBuf,
    /// The host whose Sunshine pairs (its selector name, MagicDNS name or address); none = this host.
    #[arg(long, conflicts_with = "windows")]
    pub host: Option<String>,
    /// The Windows host of this WSL guest (through interop).
    #[arg(long)]
    pub windows: bool,
    /// The 4-digit PIN Moonlight shows.
    #[arg(long)]
    pub pin: String,
    /// The name Sunshine lists the client under (default: the name the client sent).
    #[arg(long)]
    pub name: Option<String>,
    /// Which waiting client, when several are (GET /api/pin lists them).
    #[arg(long)]
    pub pairing_id: Option<String>,
}

fn doc(root: &Path) -> Result<Value, String> {
    mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// What a re-run as root that already reported its own failure returns: nothing more to say.
pub const REPORTED: &str = "";

/// The Sunshine logins live in root's secrets.env: run this verb again as root through sudo
/// (non-interactive; MiOS's wheel policy needs no password). Its output is the caller's; a
/// failure it printed itself comes back as [`REPORTED`].
fn as_root(doc: &Value, args: &[String]) -> Result<(), String> {
    let sudo = text(doc, "terminal.remote_login.sudo")?;
    let allowed = Command::new(&sudo)
        .args(["-n", "--", "/usr/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !allowed {
        return Err(format!(
            "the Sunshine login lives in root's secrets.env: run `sudo miosd {}`",
            args.join(" ")
        ));
    }
    let exe = std::env::current_exe().map_err(|e| format!("miosd: {e}"))?;
    let status = Command::new(&sudo)
        .arg("-n")
        .arg("--")
        .arg(exe)
        .args(args)
        .status()
        .map_err(|e| format!("{sudo}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(REPORTED.into())
    }
}

/// Is this a WSL guest whose Windows side is reachable through interop?
fn wsl_interop() -> bool {
    mios_service_core::remote_avail::HostFacts::probe(Path::new("/sys"), Path::new("/proc")).wsl
}

/// The Sunshines `--auto` reaches from this host.
fn auto_places(doc: &Value, root: &Path) -> Vec<Place> {
    let mut places = Vec::new();
    if mios_service_core::remote_avail::stream_blocker(root, doc, STREAM_HOST).is_none() {
        places.push(Place::Here);
    }
    let windows_install =
        at(doc, "remote.sunshine.windows.install").and_then(Value::as_bool) == Some(true);
    let client = at(doc, "remote.sunshine.windows.api_client")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    if windows_install && client.is_some_and(|c| c.is_file()) && wsl_interop() {
        places.push(Place::Windows);
    }
    places
}

fn login_one(doc: &Value, root: &Path, place: Place) -> Result<String, ApiError> {
    let side = Side::from_doc(doc, root, place)?;
    let username = side.username.clone();
    let length = side.password_length;
    let fresh = move || -> Result<Login, String> {
        Ok(Login {
            user: username.clone(),
            password: generate_password(length)?,
        })
    };
    let store = side.store();
    let (claim, _) = ensure_login(&side.curl(), &store, &fresh, &side.label)?;
    Ok(match claim {
        Claim::Present => format!("Sunshine on {} holds MiOS's API login ({})", side.label, store.describe()),
        Claim::Claimed { generated: true } => format!(
            "Sunshine on {} had no login: it now holds the one MiOS generated into {} (never printed; `sudo miosd stream login --show` retrieves it)",
            side.label,
            store.describe()
        ),
        Claim::Claimed { generated: false } => format!(
            "Sunshine on {} had no login: it now holds the one in {}",
            side.label,
            store.describe()
        ),
    })
}

/// Pair on this host (or its Windows host): as root, ensure the login, then submit the PIN.
pub fn pair_here(args: &PairArgs) -> Result<String, String> {
    check_request(&args.pin, args.name.as_deref(), args.pairing_id.as_deref())?;
    let doc = doc(&args.root)?;
    if !is_root() {
        let mut argv = vec![
            "stream".to_owned(),
            "pair".to_owned(),
            "--root".to_owned(),
            args.root.display().to_string(),
            "--pin".to_owned(),
            args.pin.clone(),
        ];
        if args.windows {
            argv.push("--windows".into());
        }
        if let Some(name) = &args.name {
            argv.extend(["--name".into(), name.clone()]);
        }
        if let Some(id) = &args.pairing_id {
            argv.extend(["--pairing-id".into(), id.clone()]);
        }
        as_root(&doc, &argv)?;
        return Ok(String::new());
    }
    let place = if args.windows {
        Place::Windows
    } else {
        Place::Here
    };
    let side = Side::from_doc(&doc, &args.root, place)?;
    let username = side.username.clone();
    let length = side.password_length;
    let fresh = move || -> Result<Login, String> {
        Ok(Login {
            user: username.clone(),
            password: generate_password(length)?,
        })
    };
    let api = side.curl();
    let (_, login) =
        ensure_login(&api, &side.store(), &fresh, &side.label).map_err(|e| e.to_string())?;
    let paired = pair(
        &api,
        &login,
        &args.pin,
        args.name.as_deref(),
        args.pairing_id.as_deref(),
        &side.client_name,
        &side.label,
    )
    .map_err(|e| e.to_string())?;
    Ok(format!(
        "Paired {} with Sunshine on {}: open Desktop in Moonlight",
        paired.name, side.label
    ))
}

pub fn run(action: Action) -> Result<(), String> {
    match action {
        Action::Login {
            root,
            windows,
            auto,
            show,
        } => {
            let doc = doc(&root)?;
            let places = if auto {
                auto_places(&doc, &root)
            } else if windows {
                vec![Place::Windows]
            } else {
                vec![Place::Here]
            };
            if show {
                // Explicit retrieval only: as root, never through sudo on the caller's behalf.
                if !is_root() {
                    return Err(
                        "`miosd stream login --show` prints a credential: run it as root (sudo)"
                            .into(),
                    );
                }
                let side = Side::from_doc(&doc, &root, places[0])?;
                return match side.store().load()? {
                    Some(login) => {
                        println!("{}={}", side.user_key, login.user);
                        println!("{}={}", side.password_key, login.password);
                        Ok(())
                    }
                    None => Err(format!("no login is stored in {}", side.store().describe())),
                };
            }
            if places.is_empty() {
                println!("no Sunshine is reached from this host: nothing to claim");
                return Ok(());
            }
            if !is_root() {
                let mut argv = vec![
                    "stream".to_owned(),
                    "login".to_owned(),
                    "--root".to_owned(),
                    root.display().to_string(),
                ];
                if auto {
                    argv.push("--auto".into());
                } else if windows {
                    argv.push("--windows".into());
                }
                return as_root(&doc, &argv);
            }
            let mut failed = Vec::new();
            for place in places {
                match login_one(&doc, &root, place) {
                    Ok(line) => println!("{line}"),
                    // Not running yet (a user-scope Sunshine starts with the session): retried.
                    Err(ApiError::Unreachable(why)) => {
                        println!("{why}; the login is claimed once it answers")
                    }
                    Err(ApiError::Failed(why)) => failed.push(why),
                }
            }
            if failed.is_empty() {
                Ok(())
            } else {
                Err(failed.join("; "))
            }
        }
        Action::Pair(args) => {
            let line = match &args.host {
                Some(host) => crate::sessions::pair_on_host(&args, host)?,
                None => pair_here(&args)?,
            };
            if !line.is_empty() {
                println!("{line}");
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    /// Obviously fake credentials: never a real login.
    const FAKE_USER: &str = "fixture-user";
    const FAKE_PASSWORD: &str = "FixturePassword0000000000000000x";
    const PENDING_ID: &str = "0123456789abcdef0123456789abcdef";

    fn fake() -> Login {
        Login {
            user: FAKE_USER.into(),
            password: FAKE_PASSWORD.into(),
        }
    }

    /// A Sunshine API as the latest release behaves: no login -> 307 to /welcome until
    /// POST /api/password claims it; basic auth on everything else; the pending list.
    struct MockSunshine {
        login: RefCell<Option<Login>>,
        pending: Vec<(String, String, String)>,
        pin: &'static str,
        legacy: bool,
        calls: RefCell<Vec<String>>,
        paired: RefCell<Vec<Json>>,
    }

    impl MockSunshine {
        fn new(login: Option<Login>) -> Self {
            Self {
                login: RefCell::new(login),
                pending: vec![(PENDING_ID.into(), "iPhone".into(), "100.64.0.105".into())],
                pin: "4321",
                legacy: false,
                calls: RefCell::new(Vec::new()),
                paired: RefCell::new(Vec::new()),
            }
        }
        fn reply(status: u16, body: Json) -> Result<Response, ApiError> {
            Ok(Response {
                status,
                body: body.to_string(),
            })
        }
    }

    impl Api for MockSunshine {
        fn call(&self, r: &Request) -> Result<Response, ApiError> {
            self.calls.borrow_mut().push(format!(
                "{} {} auth={}",
                r.method,
                r.path,
                r.login.is_some()
            ));
            let current = self.login.borrow().clone();
            if r.method == "POST" && r.path == "/api/password" {
                let body = r.body.clone().unwrap();
                if current.is_some() {
                    return Self::reply(
                        400,
                        json!({"status": false, "error": "Invalid Current Credentials"}),
                    );
                }
                *self.login.borrow_mut() = Some(Login {
                    user: body["newUsername"].as_str().unwrap().into(),
                    password: body["newPassword"].as_str().unwrap().into(),
                });
                return Self::reply(200, json!({"status": true}));
            }
            let Some(current) = current else {
                return Self::reply(307, json!({}));
            };
            if r.login != Some(&current) {
                return Self::reply(401, json!({"status": false, "error": "Unauthorized"}));
            }
            match (r.method, r.path) {
                ("GET", "/api/clients/list") => {
                    Self::reply(200, json!({"named_certs": [], "status": true}))
                }
                ("GET", "/api/pin") if self.legacy => Self::reply(404, json!({})),
                ("GET", "/api/pin") => Self::reply(
                    200,
                    json!({"pairings": self.pending.iter().map(|(id, name, address)| json!({"id": id, "name": name, "address": address})).collect::<Vec<_>>()}),
                ),
                ("POST", "/api/pin") => {
                    let body = r.body.clone().unwrap();
                    self.paired.borrow_mut().push(body.clone());
                    let paired = body["pin"] == self.pin;
                    // An older release wrote its JSON through a string tree: "true"/"false".
                    if self.legacy {
                        Self::reply(200, json!({"status": paired.to_string()}))
                    } else {
                        Self::reply(200, json!({"status": paired}))
                    }
                }
                _ => Self::reply(404, json!({})),
            }
        }
    }

    struct MemStore(RefCell<Option<Login>>, RefCell<u32>);

    impl Store for MemStore {
        fn load(&self) -> Result<Option<Login>, String> {
            Ok(self.0.borrow().clone())
        }
        fn save(&self, login: &Login) -> Result<(), String> {
            *self.0.borrow_mut() = Some(login.clone());
            *self.1.borrow_mut() += 1;
            Ok(())
        }
        fn describe(&self) -> String {
            "MIOS_SUNSHINE_WEB_USER/MIOS_SUNSHINE_WEB_PASSWORD in /etc/mios/secrets.env".into()
        }
    }

    fn fresh() -> Result<Login, String> {
        Ok(fake())
    }

    #[test]
    fn an_unclaimed_sunshine_is_claimed_with_a_login_saved_first() {
        let api = MockSunshine::new(None);
        let store = MemStore(RefCell::new(None), RefCell::new(0));
        let (claim, login) = ensure_login(&api, &store, &fresh, "this host").unwrap();
        assert_eq!(claim, Claim::Claimed { generated: true });
        assert_eq!(login, fake());
        assert_eq!(*store.1.borrow(), 1, "saved before Sunshine saw it");
        assert_eq!(api.login.borrow().as_ref(), Some(&fake()));
        assert_eq!(
            *api.calls.borrow(),
            [
                "GET /api/clients/list auth=false",
                "POST /api/password auth=false",
                "GET /api/clients/list auth=true"
            ]
        );
        // Again: it holds MiOS's login, nothing is generated or set.
        let (claim, _) = ensure_login(&api, &store, &fresh, "this host").unwrap();
        assert_eq!(claim, Claim::Present);
        assert_eq!(*store.1.borrow(), 1);
        // A reinstalled Sunshine takes the stored login back without a new one.
        *api.login.borrow_mut() = None;
        let (claim, _) = ensure_login(&api, &store, &fresh, "this host").unwrap();
        assert_eq!(claim, Claim::Claimed { generated: false });
        assert_eq!(*store.1.borrow(), 1);
    }

    #[test]
    fn a_login_someone_else_set_is_never_overwritten() {
        let theirs = Login {
            user: "operator".into(),
            password: "fixture-theirs".into(),
        };
        let api = MockSunshine::new(Some(theirs.clone()));
        let none = MemStore(RefCell::new(None), RefCell::new(0));
        let why = ensure_login(&api, &none, &fresh, "this host").unwrap_err();
        assert!(
            matches!(&why, ApiError::Failed(w) if w.contains("did not set") && w.contains("Nothing was changed")),
            "{why}"
        );
        let stale = MemStore(RefCell::new(Some(fake())), RefCell::new(0));
        let why = ensure_login(&api, &stale, &fresh, "this host").unwrap_err();
        assert!(
            why.to_string()
                .contains("refuses the login in MIOS_SUNSHINE_WEB_USER"),
            "{why}"
        );
        assert_eq!(*none.1.borrow() + *stale.1.borrow(), 0);
        assert_eq!(api.login.borrow().as_ref(), Some(&theirs));
        assert!(!api
            .calls
            .borrow()
            .iter()
            .any(|c| c.contains("/api/password")));
    }

    #[test]
    fn the_pin_answers_the_only_waiting_client_under_its_own_name() {
        let api = MockSunshine::new(Some(fake()));
        let paired = pair(&api, &fake(), "4321", None, None, "Moonlight", "mios-b550").unwrap();
        assert_eq!(paired.name, "iPhone");
        assert_eq!(
            api.paired.borrow()[0],
            json!({"pairing_id": PENDING_ID, "pin": "4321", "name": "iPhone"})
        );
        let renamed = pair(
            &api,
            &fake(),
            "4321",
            Some("Living room"),
            Some(PENDING_ID),
            "Moonlight",
            "x",
        )
        .unwrap();
        assert_eq!(renamed.name, "Living room");
        // A wrong PIN is Sunshine's {"status":false}: say how to retry.
        let why = pair(&api, &fake(), "0000", None, None, "Moonlight", "mios-b550").unwrap_err();
        assert!(
            why.to_string().contains("Start pairing in Moonlight again"),
            "{why}"
        );
    }

    #[test]
    fn no_or_several_waiting_clients_say_what_to_do() {
        let mut api = MockSunshine::new(Some(fake()));
        api.pending.clear();
        let why = pair(&api, &fake(), "4321", None, None, "Moonlight", "mios-1").unwrap_err();
        assert!(why.to_string().contains("start pairing"), "{why}");
        api.pending = vec![
            (PENDING_ID.into(), "iPhone".into(), "100.64.0.105".into()),
            (
                "fedcba9876543210fedcba9876543210".into(),
                "TV\u{7}".into(),
                "100.64.0.104".into(),
            ),
        ];
        let why = pair(&api, &fake(), "4321", None, None, "Moonlight", "mios-1")
            .unwrap_err()
            .to_string();
        assert!(
            why.contains("2 Moonlight clients")
                && why.contains("--pairing-id")
                && why.contains("(TV, 100.64.0.104)"),
            "{why}"
        );
        let why = pair(
            &api,
            &fake(),
            "4321",
            None,
            Some("ffffffffffffffffffffffffffffffff"),
            "M",
            "mios-1",
        )
        .unwrap_err();
        assert!(why.to_string().contains("is waiting"), "{why}");
        assert!(api.paired.borrow().is_empty(), "nothing was submitted");
        // Inputs are refused before anything is sent.
        for (pin, name, id) in [
            ("12345", None, None),
            ("12a4", None, None),
            ("1234", Some(""), None),
            ("1234", None, Some("xyz")),
        ] {
            assert!(pair(&api, &fake(), pin, name, id, "M", "mios-1").is_err());
        }
    }

    #[test]
    fn an_older_sunshine_without_the_pending_list_takes_the_pin_and_name() {
        let mut api = MockSunshine::new(Some(fake()));
        api.legacy = true;
        let paired = pair(&api, &fake(), "4321", None, None, "Moonlight", "mios-1").unwrap();
        assert_eq!(paired.name, "Moonlight");
        assert_eq!(
            api.paired.borrow()[0],
            json!({"pin": "4321", "name": "Moonlight"})
        );
        assert!(pair(&api, &fake(), "4321", None, Some(PENDING_ID), "M", "mios-1").is_err());
        // Its "false" is a refusal, not a success.
        let why = pair(&api, &fake(), "0000", None, None, "Moonlight", "mios-1").unwrap_err();
        assert!(why.to_string().contains("did not pair"), "{why}");
    }

    #[test]
    fn every_request_rides_on_stdin_and_never_in_the_argv() {
        let curl = Curl {
            program: "/usr/bin/curl".into(),
            base: "https://localhost:47990".into(),
            windows: false,
            max_time: Duration::from_secs(33),
        };
        let login = fake();
        let config = curl
            .config(&Request {
                method: "POST",
                path: "/api/pin",
                body: Some(json!({"name": "a \"quoted\" \\ name"})),
                login: Some(&login),
            })
            .unwrap();
        assert!(Curl::ARGV.iter().all(|a| !a.contains(FAKE_PASSWORD)));
        assert_eq!(Curl::ARGV, ["--config", "-"]);
        assert!(config.contains(&format!("user = \"{FAKE_USER}:{FAKE_PASSWORD}\"\n")));
        assert!(config.contains("url = \"https://localhost:47990/api/pin\"\n"));
        assert!(config.contains("insecure\n") && config.contains("max-time = 33\n"));
        assert!(config.contains("write-out = \"\\n%{http_code}\"\n"));
        assert!(
            config.contains(r#"data-raw = "{\"name\":\"a \\\"quoted\\\" \\\\ name\"}""#),
            "{config}"
        );
        assert!(!config.contains("ssl-no-revoke"));
        let windows = Curl {
            windows: true,
            ..curl.clone()
        };
        assert!(windows
            .config(&list_clients(None))
            .unwrap()
            .contains("ssl-no-revoke\n"));
        let bad = Login {
            user: "a:b".into(),
            password: "x".into(),
        };
        assert!(curl.config(&list_clients(Some(&bad))).is_err());
        assert_eq!(
            Curl::parse("{\"status\":true}\n200"),
            Some(Response {
                status: 200,
                body: "{\"status\":true}".into()
            })
        );
        assert_eq!(Curl::parse("\n000"), None);
        assert!(
            format!("{login:?}").contains("<redacted>")
                && !format!("{login:?}").contains(FAKE_PASSWORD)
        );
    }

    /// A one-shot HTTP mock on loopback; returns what curl sent.
    fn serve_once(reply: &'static str) -> (u16, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                seen.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&seen).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if seen.len() >= end + 4 + length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&seen).into_owned()
        });
        (port, handle)
    }

    #[test]
    fn curl_sends_basic_auth_and_json_without_browser_headers() {
        let (port, sent) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":true}",
        );
        let curl = Curl {
            program: "curl".into(),
            base: format!("http://127.0.0.1:{port}"),
            windows: false,
            max_time: Duration::from_secs(5),
        };
        let login = fake();
        let response = curl
            .call(&Request {
                method: "POST",
                path: "/api/pin",
                body: Some(json!({"pairing_id": PENDING_ID, "pin": "4321", "name": "iPhone"})),
                login: Some(&login),
            })
            .unwrap();
        assert_eq!(
            response,
            Response {
                status: 200,
                body: "{\"status\":true}".into()
            }
        );
        let request = sent.join().unwrap();
        let auth = mios_service_core::remote_avail::b64_encode(
            format!("{FAKE_USER}:{FAKE_PASSWORD}").as_bytes(),
        );
        assert!(
            request.starts_with("POST /api/pin HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(
            request.contains(&format!("Authorization: Basic {auth}\r\n")),
            "{request}"
        );
        assert!(
            request.contains("Content-Type: application/json\r\n"),
            "{request}"
        );
        assert!(
            request.ends_with(
                &json!({"pairing_id": PENDING_ID, "pin": "4321", "name": "iPhone"}).to_string()
            ),
            "{request}"
        );
        // Not a browser: no Origin or Referer, so Sunshine asks for no CSRF token.
        assert!(
            !request.to_ascii_lowercase().contains("\r\norigin:")
                && !request.to_ascii_lowercase().contains("\r\nreferer:")
        );
        // Nothing listening: unreachable, not a failure.
        let gone = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let curl = Curl {
            base: format!("http://127.0.0.1:{gone}"),
            ..curl
        };
        assert!(matches!(
            curl.call(&list_clients(None)),
            Err(ApiError::Unreachable(_))
        ));
    }

    #[test]
    fn curl_connect_timeout_exit_28_is_unreachable_but_operation_timeout_fails() {
        let dir = tempfile::tempdir().unwrap();
        let connect_sh = dir.path().join("curl-connect-28.sh");
        std::fs::write(
            &connect_sh,
            "#!/bin/sh\ncat >/dev/null\necho 'curl: (28) Failed to connect to localhost port 47990 after 1002 ms: Could not connect to server' >&2\nexit 28\n",
        )
        .unwrap();
        std::fs::set_permissions(&connect_sh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let connect_curl = Curl {
            program: connect_sh,
            base: "https://localhost:47990".into(),
            windows: false,
            max_time: Duration::from_secs(1),
        };
        assert!(matches!(
            connect_curl.call(&list_clients(None)),
            Err(ApiError::Unreachable(_))
        ));

        let op_sh = dir.path().join("curl-op-28.sh");
        std::fs::write(
            &op_sh,
            "#!/bin/sh\ncat >/dev/null\necho 'curl: (28) Operation timed out after 5001 milliseconds with 0 bytes received' >&2\nexit 28\n",
        )
        .unwrap();
        std::fs::set_permissions(&op_sh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let op_curl = Curl {
            program: op_sh,
            base: "https://localhost:47990".into(),
            windows: false,
            max_time: Duration::from_secs(1),
        };
        assert!(matches!(
            op_curl.call(&list_clients(None)),
            Err(ApiError::Failed(_))
        ));
    }

    fn secrets(dir: &Path, text: &str, mode: u32) -> SecretsFile {
        let path = dir.join("etc/mios/secrets.env");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        SecretsFile { path }
    }

    #[test]
    fn the_login_is_written_0600_beside_every_other_secret() {
        let dir = tempfile::tempdir().unwrap();
        let file = secrets(
            dir.path(),
            "# keep\nMIOS_USER_PASSWORD_HASH='fixture-hash'\nMIOS_SUNSHINE_WEB_USER=old\n",
            0o600,
        );
        let store = KeyStore {
            file: file.clone(),
            user_key: "MIOS_SUNSHINE_WEB_USER".into(),
            password_key: "MIOS_SUNSHINE_WEB_PASSWORD".into(),
        };
        assert!(store.load().unwrap_err().contains("only one of"));
        store.save(&fake()).unwrap();
        assert_eq!(store.load().unwrap(), Some(fake()));
        let text = std::fs::read_to_string(&file.path).unwrap();
        assert_eq!(
            text,
            format!("# keep\nMIOS_USER_PASSWORD_HASH='fixture-hash'\nMIOS_SUNSHINE_WEB_USER={FAKE_USER}\nMIOS_SUNSHINE_WEB_PASSWORD={FAKE_PASSWORD}\n")
        );
        let mode = std::fs::metadata(&file.path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        assert!(file
            .upsert(&[("MIOS_SUNSHINE_WEB_PASSWORD", "has space")])
            .is_err());
        assert!(file.upsert(&[("lowercase", "x")]).is_err());
        // A file others may read is refused, as every consumer refuses it.
        let open = secrets(dir.path(), "MIOS_SUNSHINE_WEB_USER=u\n", 0o644);
        assert!(open.read().unwrap_err().contains("0600"));
        assert!(open.upsert(&[("MIOS_SUNSHINE_WEB_USER", "u")]).is_err());
        // No file yet: nothing stored, and the first save creates it 0600.
        let path = dir.path().join("fresh/secrets.env");
        let fresh_file = SecretsFile { path: path.clone() };
        assert!(fresh_file.read().unwrap().is_empty());
        fresh_file
            .upsert(&[("MIOS_SUNSHINE_WEB_USER", FAKE_USER)])
            .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o600
        );
    }

    #[test]
    fn generated_passwords_are_alphanumeric_and_differ() {
        let a = generate_password(32).unwrap();
        let b = generate_password(32).unwrap();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }

    #[test]
    fn both_sides_resolve_from_the_vendor_ssot() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        ))
        .unwrap();
        let doc: Value = text.parse().unwrap();
        let root = Path::new("/");
        let here = Side::from_doc(&doc, root, Place::Here).unwrap();
        assert_eq!(
            here.base,
            format!(
                "https://localhost:{}",
                mios_service_core::remote_avail::port_of(&doc, "sunshine_web").unwrap()
            )
        );
        assert_eq!(here.secrets, Path::new("/etc/mios/secrets.env"));
        assert!(here.curl().max_time > here.pair_timeout);
        let windows = Side::from_doc(&doc, root, Place::Windows).unwrap();
        assert!(windows.curl().windows);
        assert_ne!(windows.user_key, here.user_key);
        let keys: Vec<String> = at(&doc, "security.secret_keys.keys")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(|k| k.as_str().map(str::to_owned))
            .collect();
        assert!(keys.contains(&here.password_key) && keys.contains(&windows.password_key));
    }
}
