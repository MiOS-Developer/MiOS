// AI-hint: The Portal's sign-in, session tokens, service list, host and container status, terminal bridge and page routes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, src/mios-rs/mios-agent-pipe/src/routing/portal_config.rs
use std::{
    collections::HashSet,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    extract::{
        ws::{close_code, CloseFrame, Message, WebSocketUpgrade},
        FromRequestParts, Path as UrlPath, Request, State,
    },
    http::{
        header::{
            ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, LOCATION, SEC_WEBSOCKET_PROTOCOL,
            SET_COOKIE,
        },
        request::Parts,
        StatusCode,
    },
    response::{IntoResponse, Response},
    routing::{any, get, on, post, MethodFilter},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::future::{join_all, BoxFuture};
use hmac::{Hmac, Mac};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use tokio::{io::AsyncReadExt, net::UnixStream, time::timeout};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig,
};

use super::{
    agentreg::{agent_lane, AgentRegistry},
    portal_assets, portal_config, portal_edge, portal_glass, portal_home, portal_person,
    portal_proxy, portal_term,
};
use crate::{
    access::authn::probe_auth_headers,
    app::{App, Part},
    auth, ctx,
    federation::http_caps::query_int,
    http,
    kernel::config::{self, env_set, env_str, Config, TierDirs},
    observability::session_events::sanitize_tool_text,
    portal_status, py,
    server::run::is_websocket,
};

/// The session cookie; over https its name also carries the `__Host-` prefix.
pub const PORTAL_COOKIE: &str = "mios_portal";

const SESSION_TTL: i64 = 604_800;
const KDF_ITERATIONS: i64 = 600_000;
/// `mios_credentials.SESSION_KEY`: this machine's own session key while its password is one everybody can read.
const SESSION_KEY: &str = "/var/lib/mios/agent-pipe/portal-key";
/// `mios_credentials._RETIRED_PASSWORDS`
const RETIRED_PASSWORDS: [&str; 1] = ["mios"];
/// The largest websocket message the Python server took from a browser.
const WS_MAX_BYTES: usize = 16 << 20;
const NO_STORE: &str = "no-store, must-revalidate";

/// What the Portal reads once, when the server starts.
pub struct Portal {
    /// The merged configuration as it was then (`_PORTAL_TOML`).
    pub toml: Arc<Value>,
    pub public_host: String,
    /// Empty when no credential is applied: every password sign-in is then refused.
    pub password: String,
    pub user: String,
    pub require_login: bool,
    /// Seconds.
    pub session_ttl: i64,
    /// The key that signs session tokens (`_PORTAL_SECRET`).
    pub secret: Vec<u8>,
    /// Why a setting is unusable; `check` then keeps the server from starting.
    pub problem: Option<String>,
}

impl Portal {
    /// The error that stops the Python at import: an unusable session_ttl or session_kdf_iterations.
    pub fn check(&self) -> Result<(), String> {
        self.problem.clone().map_or(Ok(()), Err)
    }

    fn setting(&self, section: &str, key: &str) -> Value {
        setting(&self.toml, section, key)
    }

    /// Whose password a password alone is: the applied login's, else, with none applied, the machine's owner.
    fn owner(&self) -> String {
        match self.user.as_str() {
            "" => py::str_or_empty(&self.setting("identity", "username")),
            user => user.to_owned(),
        }
    }
}

impl Part for Portal {
    fn build(app: &App) -> Self {
        let toml = config::merged(app);
        let (password, user) = portal_login(app, &toml);
        let mut problem = None;
        let ttl = env_set(app, "MIOS_PORTAL_SESSION_TTL")
            .map(Value::String)
            .or_else(|| Some(setting(&toml, "portal", "session_ttl")).filter(py::truthy))
            .unwrap_or_else(|| SESSION_TTL.into());
        let session_ttl = py::int(&ttl).unwrap_or_else(|| {
            problem = Some("portal.session_ttl must be an integer".into());
            SESSION_TTL
        });
        let secret = session_secret(app, &toml, &password).unwrap_or_else(|why| {
            problem = Some(why);
            random_key()
        });
        Portal {
            public_host: Some(env_str(app, "MIOS_PUBLIC_HOST", "").trim().to_owned())
                .filter(|host| !host.is_empty())
                .unwrap_or_else(|| "localhost".into()),
            // [portal].require_login never reached this in Python: an unset variable reads as "", which asks for a login.
            require_login: !matches!(
                env_str(app, "MIOS_PORTAL_REQUIRE_LOGIN", "")
                    .trim()
                    .to_lowercase()
                    .as_str(),
                "0" | "false" | "no" | "off"
            ),
            toml,
            password,
            user,
            session_ttl,
            secret,
            problem,
        }
    }
}

fn setting(toml: &Value, section: &str, key: &str) -> Value {
    toml.get(section)
        .and_then(|table| table.get(key))
        .cloned()
        .unwrap_or_default()
}

/// `mios_credentials.portal_login`: (password, user) from the credentials systemd imported, else from the environment
/// unless install.env, which every account can read, carries them. Never a shipped default.
fn portal_login(app: &App, toml: &Value) -> (String, String) {
    let env = |key: &str| app.env().get(key).cloned().unwrap_or_default();
    let folder = env("CREDENTIALS_DIRECTORY");
    let imported = |name: &str| match folder.as_str() {
        "" => String::new(),
        folder => std::fs::read_to_string(Path::new(folder).join(name)).unwrap_or_default(),
    };
    let mut password = imported("mios.portal.password");
    let mut user = imported("mios.portal.user");
    if password.is_empty() || user.is_empty() {
        let leaked = env_file_keys(py::str_or_empty(&setting(toml, "paths", "install_env")).trim());
        let unless_leaked = |key: &str| match leaked.contains(key) {
            true => String::new(),
            false => env(key),
        };
        if password.is_empty() {
            password = unless_leaked("MIOS_PORTAL_PASSWORD");
        }
        if user.is_empty() {
            user = unless_leaked("MIOS_PORTAL_USER");
        }
    }
    if password.is_empty() || user.is_empty() {
        crate::error!(
            "portal: no applied credential (mios.portal.* credstore) -- every portal login is refused; run \
             mios-credential apply portal"
        );
        return Default::default();
    }
    (password, user)
}

/// The names an environment file sets; none when it cannot be read or is a link.
fn env_file_keys(path: &str) -> HashSet<String> {
    let mut bytes = Vec::new();
    let read = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes));
    if read.is_err() {
        return HashSet::new();
    }
    String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| Some(line.split_once('=')?.0.trim().to_owned()))
        .collect()
}

/// `_portal_session_key`: the configured secret, else a key stretched from the password, which every worker and every
/// start computes alike. Changing the password or the work factor ends the sessions.
fn session_secret(app: &App, toml: &Value, password: &str) -> Result<Vec<u8>, String> {
    let configured = env_set(app, "MIOS_PORTAL_SECRET")
        .unwrap_or_else(|| py::str_or_empty(&setting(toml, "portal", "secret")));
    if !configured.is_empty() {
        return Ok(configured.into_bytes());
    }
    if password.is_empty() {
        return Ok(random_key()); // a key made from "" would be public
    }
    // Everybody can compute a key from a published password, so that machine has its own.
    if is_published(app, password) {
        return Ok(machine_key(Path::new(SESSION_KEY)).unwrap_or_else(|_| random_key()));
    }
    match kdf_iterations(app, toml) {
        Some(n) => Ok(pbkdf2(
            password.as_bytes(),
            b"mios-portal-session|v2",
            n as u64,
        )),
        None => Err("portal.session_kdf_iterations must be an integer >= 600000".into()),
    }
}

/// How often the password is stretched; None for a setting that is no whole number or too low.
fn kdf_iterations(app: &App, toml: &Value) -> Option<i64> {
    let wanted = env_set(app, "MIOS_PORTAL_SESSION_KDF_ITERATIONS")
        .map(Value::String)
        .or_else(|| {
            Some(setting(toml, "portal", "session_kdf_iterations")).filter(|v| !v.is_null())
        })
        .unwrap_or_else(|| KDF_ITERATIONS.into());
    let iterations = match &wanted {
        Value::String(_) => py::int(&wanted),
        whole => whole.as_i64(), // neither a switch nor a fraction
    };
    iterations.filter(|n| *n >= KDF_ITERATIONS)
}

/// Whether the shipped configuration names this password, or once did.
fn is_published(app: &App, password: &str) -> bool {
    let shipped = config::lower_tiers(&TierDirs {
        host: PathBuf::new(),
        host_d: PathBuf::new(),
        ..TierDirs::of(app)
    })
    .unwrap_or_default();
    RETIRED_PASSWORDS.contains(&password)
        || [("identity", "default_password"), ("portal", "password")]
            .iter()
            .any(|(section, key)| py::str_or_empty(&setting(&shipped, section, key)) == password)
}

/// The 32 random bytes kept in `path`, made when they are not there yet.
fn machine_key(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    file.lock()?;
    let mut key = Vec::new();
    file.read_to_end(&mut key)?;
    if key.len() != 32 {
        // New, or the power went out while it was written.
        key = random_key();
        file.seek(SeekFrom::Start(0))?;
        file.set_len(0)?;
        file.write_all(&key)?;
        file.sync_all()?;
    }
    Ok(key)
}

fn random_key() -> Vec<u8> {
    rand::random::<[u8; 32]>().to_vec()
}

fn keyed(key: &[u8]) -> Hmac<Sha256> {
    match <Hmac<Sha256> as Mac>::new_from_slice(key) {
        Ok(mac) => mac,
        Err(_) => unreachable!("HMAC takes a key of any length"),
    }
}

/// `hashlib.pbkdf2_hmac("sha256", ...)`, one block.
fn pbkdf2(password: &[u8], salt: &[u8], iterations: u64) -> Vec<u8> {
    let mac = keyed(password);
    let first = mac.clone().chain_update(salt).chain_update([0, 0, 0, 1]);
    let mut last = first.finalize().into_bytes();
    let mut key = last;
    for _ in 1..iterations {
        last = mac.clone().chain_update(last).finalize().into_bytes();
        key.iter_mut().zip(last).for_each(|(k, l)| *k ^= l);
    }
    key.to_vec()
}

/// `_PORTAL_SERVICES`: `{name, port, path, container_name, kind, local}` of each service with a page, found once.
/// Building it scans files and asks systemctl, so the server does it before it accepts requests.
pub struct PortalServices(pub Vec<Value>);

impl Part for PortalServices {
    fn build(app: &App) -> Self {
        let folders = ["/etc/containers/systemd", "/usr/share/containers/systemd"];
        let ports = config::section(&config::merged(app), "ports");
        PortalServices(portal_person::visible(
            app,
            discover(&folders.map(Path::new), &ports),
        ))
    }
}

/// The containers whose labels name a page, and the host's own web services; one service for each port.
fn discover(folders: &[&Path], ports: &Value) -> Vec<Value> {
    static PAGE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(https?)://[^:/]+:([0-9]+)(/\S*)?").ok());
    let mut services = Vec::new();
    let mut seen = HashSet::new();
    for folder in folders {
        let mut files: Vec<PathBuf> = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                name.ends_with(".container") && !name.starts_with('.')
            })
            .collect();
        files.sort();
        for file in files {
            let Ok(bytes) = std::fs::read(&file) else {
                continue;
            };
            let (mut title, mut url, mut container) = (String::new(), String::new(), String::new());
            for line in String::from_utf8_lossy(&bytes).lines().map(str::trim) {
                if let Some((_, value)) = line.split_once("openInBrowser=") {
                    url = value.trim().into();
                } else if let Some((_, value)) = line.split_once("image.title=") {
                    title = value.trim().into();
                } else if let Some(value) = line.strip_prefix("ContainerName=") {
                    container = value.trim().into();
                }
            }
            let Some(found) = PAGE.as_ref().and_then(|page| page.captures(&url)) else {
                continue;
            };
            let path = found.get(3).map_or("/", |path| path.as_str());
            let digits = &found[2];
            let Ok(port) = digits.parse::<i64>() else {
                continue;
            };
            // An API behind MiOS AI has no page of its own.
            if path.starts_with("/v1") || seen.contains(digits) || unit_hidden(&file) {
                continue;
            }
            seen.insert(digits.to_owned());
            let stem = file.file_stem().unwrap_or_default().to_string_lossy();
            if title.is_empty() {
                title = stem.to_string();
            }
            if container.is_empty() {
                container = stem.to_string();
            }
            let name = title.replace("mios-", "").replace('-', " ");
            services.push(
                json!({"name": title_case(name.trim()), "port": port, "path": path,
                       "container_name": container, "kind": "",
                       "local": format!("{}://127.0.0.1:{digits}{path}", &found[1])}),
            );
        }
    }
    for (key, label, kind) in [
        ("cockpit", "Cockpit", ""),
        ("hermes_dashboard", "Hermes Dashboard", ""),
        ("code_server", "Code Server", ""),
        ("ttyd_bash", "Terminal · Bash", "terminal"),
        ("ttyd_powershell", "Terminal · PowerShell", "terminal"),
    ] {
        let port = ports.get(key).and_then(py::int).filter(|port| *port != 0);
        if let Some(port) = port.filter(|port| seen.insert(port.to_string())) {
            services.push(
                json!({"name": label, "port": port, "path": "/", "container_name": "",
                                 "kind": kind, "local": format!("http://127.0.0.1:{port}/")}),
            );
        }
    }
    services.sort_by_key(|svc| {
        (
            svc["kind"] != "terminal",
            py::str(&svc["name"]).to_lowercase(),
        )
    });
    services
}

/// `str.title()`
fn title_case(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in text.chars() {
        if inside {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        inside = c.is_alphabetic();
    }
    out
}

/// Whether systemd masks this container's unit or its conditions kept it from starting. A failed query hides nothing.
fn unit_hidden(file: &Path) -> bool {
    let unit = file.with_extension("service");
    let unit = unit.file_name().unwrap_or_default().to_string_lossy();
    let argv = ["systemctl", "show", "-p", "LoadState", "-p"];
    let argv = [&argv[..], &["ConditionResult", "--value", &unit]].concat();
    match mios_runtime::support::run(&argv, None, Some(Duration::from_secs(4))) {
        Ok(done) if !done.timed_out => {
            let text = String::from_utf8_lossy(&done.stdout);
            let mut values = text.lines().map(str::trim);
            values.next() == Some("masked") || values.next() == Some("no")
        }
        _ => false,
    }
}

/// `[section].key` of the configuration read at the start; None when it is not set.
pub fn pcfg(app: &Arc<App>, section: &str, key: &str) -> Option<Value> {
    app.part::<Portal>().toml.get(section)?.get(key).cloned()
}

/// One `[ports]` value: the variable, else the setting; blank and unreadable ones are passed over. 0 without any.
fn portal_port(app: &Arc<App>, env: &str, key: &str) -> i64 {
    [
        Value::String(env_str(app, env, "")),
        app.part::<Portal>().setting("ports", key),
    ]
    .iter()
    .find_map(|value| py::int(&Value::String(py::str(value))))
    .unwrap_or(0)
}

/// The private socket of the web terminal behind this port, which only its owner and this process may open.
fn terminal_socket(app: &Arc<App>, port: i64) -> String {
    for variant in ["bash", "powershell"] {
        let env = format!("MIOS_PORTS_TTYD_{}", variant.to_uppercase());
        if port == portal_port(app, &env, &format!("ttyd_{variant}")) {
            let own = portal_person::terminal_socket(app, variant);
            if !own.is_empty() {
                return own;
            }
            return py::str_or_empty(&app.part::<Portal>().setting("ttyd", "socket"))
                .replace("{variant}", variant);
        }
    }
    String::new()
}

// ---- sessions ----------------------------------------------------------------------------------

fn token_signature(secret: &[u8], body: &str) -> String {
    let tag = keyed(secret).chain_update(body).finalize().into_bytes();
    tag[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// A signed session token; `ttl` in seconds, None or 0 for the Portal's own.
pub fn portal_make_token(app: &Arc<App>, user: &str, ttl: Option<i64>) -> String {
    let portal = app.part::<Portal>();
    let ttl = ttl.filter(|ttl| *ttl != 0).unwrap_or(portal.session_ttl);
    token(&portal.secret, user, (py::now() as i64).saturating_add(ttl))
}

fn token(secret: &[u8], user: &str, expires: i64) -> String {
    let body = URL_SAFE_NO_PAD.encode(format!("{user}|{expires}"));
    format!("{body}.{}", token_signature(secret, &body))
}

pub fn portal_token_ok(app: &Arc<App>, token: Option<&str>) -> bool {
    let Some((body, signature)) = token.and_then(|token| token.split_once('.')) else {
        return false;
    };
    if !cteq(
        signature,
        &token_signature(&app.part::<Portal>().secret, body),
    ) {
        return false;
    }
    // The same key signs other texts (`auth::signature`); each of those has a "|", which is not base64.
    URL_SAFE_NO_PAD
        .decode(body)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| py::int(&Value::String(text.split_once('|')?.1.to_owned())))
        .is_some_and(|expires| expires > py::now() as i64)
}

/// Signed in by the gate in front of the server, or by the Portal's own cookie.
fn cookie_ok(app: &Arc<App>, request: &Parts) -> bool {
    auth::scope(request).signed_in
        || portal_token_ok(app, auth::cookie(request, PORTAL_COOKIE).as_deref())
}

/// Whether this request or websocket is signed in; reads its headers and its `auth::Scope`.
/// The websocket routes are stricter: they count no bearer.
pub fn portal_authed(app: &Arc<App>, request: &Parts) -> bool {
    let required = app.part::<Portal>().require_login || auth::scope(request).tailnet;
    if !required || cookie_ok(app, request) {
        return true;
    }
    request
        .headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            value
                .get(..7)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("bearer "))
        })
        .is_some_and(|value| portal_token_ok(app, Some(value[7..].trim())))
}

fn websocket_authed(app: &Arc<App>, request: &Parts) -> bool {
    !app.part::<Portal>().require_login || cookie_ok(app, request)
}

/// Compare credentials in constant time.
pub fn cteq(left: &str, right: &str) -> bool {
    // Tags under a fresh key are equal only for equal texts, and comparing them says nothing about the texts.
    let mac = keyed(&random_key());
    mac.clone().chain_update(left).finalize() == mac.chain_update(right).finalize()
}

// ---- answers -----------------------------------------------------------------------------------

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn login_needed() -> Response {
    answer(StatusCode::UNAUTHORIZED, json!({"error": "auth required"}))
}

fn redirect(status: StatusCode, to: &str) -> Response {
    (status, [(LOCATION, to)]).into_response()
}

fn see(to: &str) -> Response {
    redirect(StatusCode::SEE_OTHER, to)
}

fn html(text: String, cache: &'static str) -> Response {
    let headers = [
        (CONTENT_TYPE, "text/html; charset=utf-8"),
        (CACHE_CONTROL, cache),
    ];
    (headers, text).into_response()
}

/// FastAPI's answer to a parameter that is no whole number.
fn whole_number(text: &str, place: &str, name: &str) -> Result<i64, Box<Response>> {
    query_int(text).ok_or_else(|| {
        let why = "Input should be a valid integer, unable to parse string as an integer";
        Box::new(answer(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"detail": [{"type": "int_parsing", "loc": [place, name], "msg": why, "input": text}]}),
        ))
    })
}

/// Every value of `name` in a query string or a posted form, in order.
pub(super) fn form_values(text: &str, name: &str) -> Vec<String> {
    let decode = |text: &str| {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while let Some(byte) = bytes.get(at) {
            let hex = |i: usize| (*bytes.get(i)? as char).to_digit(16);
            match (byte, hex(at + 1), hex(at + 2)) {
                (b'%', Some(high), Some(low)) => {
                    out.push((high * 16 + low) as u8);
                    at += 2;
                }
                (b'+', ..) => out.push(b' '),
                _ => out.push(*byte),
            }
            at += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    text.split('&')
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .filter(|(key, _)| decode(key) == name)
        .map(|(_, value)| decode(value))
        .collect()
}

/// Run work that reads files or draws off the async threads.
async fn off_thread<T: Send + 'static>(
    app: &Arc<App>,
    work: impl FnOnce(&Arc<App>) -> T + Send + 'static,
) -> Result<T, Box<Response>> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || work(&app))
        .await
        .map_err(|_| {
            crate::error!("portal: a page could not be built");
            Box::new((StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response())
        })
}

/// A file made off the async threads, as this type.
async fn asset<B: Into<Body> + Send + 'static>(
    app: Arc<App>,
    kind: &'static str,
    cache: Option<&'static str>,
    make: impl FnOnce(&Arc<App>) -> B + Send + 'static,
) -> Response {
    match off_thread(&app, make).await {
        Ok(body) => {
            let mut response = ([(CONTENT_TYPE, kind)], body.into()).into_response();
            if let Some(cache) = cache {
                let cache = axum::http::HeaderValue::from_static(cache);
                response.headers_mut().insert(CACHE_CONTROL, cache);
            }
            response
        }
        Err(failed) => *failed,
    }
}

// ---- status ------------------------------------------------------------------------------------

/// `{cpu, host, load, mem_used_pct, mem_total_gb, uptime_s}`, each only when it can be read.
pub fn host_stats() -> Value {
    let read = |path: &str| std::fs::read_to_string(path).ok();
    let mut out = Map::new();
    // SAFETY: sysconf only reads its argument.
    let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    out.insert("cpu".into(), (cpus > 0).then_some(cpus).into());
    if let Some(host) = read("/proc/sys/kernel/hostname") {
        out.insert("host".into(), host.trim().into());
    }
    if let Some(load) = read("/proc/loadavg") {
        out.insert("load".into(), load.split_whitespace().take(3).collect());
    }
    if let Some(memory) = read("/proc/meminfo") {
        let kb = |name: &str| -> f64 {
            memory
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value.split_whitespace().next()?.parse().ok())
                .unwrap_or(0.0)
        };
        let (total, available) = (kb("MemTotal"), kb("MemAvailable"));
        if total > 0.0 {
            let used = ((total - available) * 100.0 / total).round_ties_even();
            out.insert("mem_used_pct".into(), (used as i64).into());
            let gb: Option<f64> = format!("{:.1}", total / 1_048_576.0).parse().ok();
            out.insert("mem_total_gb".into(), gb.into());
        }
    }
    let uptime =
        read("/proc/uptime").and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok());
    if let Some(seconds) = uptime {
        out.insert("uptime_s".into(), (seconds as i64).into());
    }
    out.into()
}

/// What a command prints, or None when it does not start or end in time; it is then killed.
/// With `errors` its error output is part of it.
async fn output(argv: &[&str], errors: bool, limit: Duration) -> Option<Vec<u8>> {
    let (write, mut read) = tokio::net::unix::pipe::pipe().ok()?;
    let write = write.into_blocking_fd().ok()?;
    let other = match errors {
        true => write.try_clone().ok()?.into(),
        false => Stdio::null(),
    };
    let (program, rest) = argv.split_first()?;
    // The command holds the writing ends until it is dropped, so it must not outlive this statement.
    let mut child = tokio::process::Command::new(program)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(write)
        .stderr(other)
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let done = timeout(limit, async {
        read.read_to_end(&mut bytes).await?;
        child.wait().await
    })
    .await;
    if !matches!(done, Ok(Ok(_))) {
        let _ = child.kill().await;
        return None;
    }
    Some(bytes)
}

/// What podman or the kept list says: nothing at all is no containers, `null` or no JSON is no answer.
fn container_list(said: &[u8]) -> Option<Value> {
    if said.is_empty() {
        return Some(json!([]));
    }
    portal_status::parse(said).filter(|list| !list.is_null())
}

/// `{"port": {"<host port>": info}, "name": {name: info}}`, info being `{container, state, image}`.
pub fn podman_ps(app: &Arc<App>) -> BoxFuture<'_, Value> {
    Box::pin(async move {
        // The list root writes for services that may not ask podman themselves.
        let snapshot = env_str(
            app,
            "MIOS_PODMAN_PS_SNAPSHOT",
            "/var/lib/mios/podman-ps.json",
        );
        let kept = tokio::fs::read(snapshot).await.ok();
        let kept = kept.as_deref().and_then(container_list);
        let containers = match kept {
            Some(kept) => Some(kept),
            None => {
                let argv = ["podman", "ps", "-a", "--format", "json"];
                let said = output(&argv, false, Duration::from_secs(4)).await;
                said.as_deref().and_then(container_list)
            }
        };
        by_port_and_name(&containers.unwrap_or_default())
    })
}

fn by_port_and_name(containers: &Value) -> Value {
    let (mut by_port, mut by_name) = (Map::new(), Map::new());
    for container in containers.as_array().into_iter().flatten() {
        let rows = |key: &str| container[key].as_array().into_iter().flatten();
        let first = rows("Names").next().map_or_else(
            || py::head(&py::str_or_empty(&container["Id"]), 12).to_owned(),
            py::str,
        );
        let info = json!({"container": first, "state": container.get("State").map_or_else(String::new, py::str).to_lowercase(),
                          "image": container.get("Image").cloned().unwrap_or_else(|| "".into())});
        for name in rows("Names") {
            by_name.insert(py::str(name), info.clone());
        }
        for port in rows("Ports").filter_map(|port| py::int(port.get("host_port")?)) {
            if port != 0 {
                by_port.insert(port.to_string(), info.clone());
            }
        }
    }
    json!({"port": by_port, "name": by_name})
}

/// The container behind a service, `{}` when none is known.
fn container_of(containers: &Value, svc: &Value) -> Value {
    let named = |table: &str, key: String| containers[table].get(key).cloned();
    named("port", py::str(&svc["port"]))
        .or_else(|| named("name", py::str_or_empty(&svc["container_name"])))
        .unwrap_or_else(|| json!({}))
}

fn text_or_blank(row: &Value, key: &str) -> Value {
    row.get(key).cloned().unwrap_or_else(|| "".into())
}

/// GET this URL without following redirects: the status and the whole body.
async fn probe(
    app: &Arc<App>,
    url: String,
    headers: Vec<(String, String)>,
    seconds: f64,
) -> Option<(u16, Vec<u8>)> {
    let verify = app.part::<Config>().probe_verify_tls;
    let request = http::get(url).headers(headers).timeout(seconds);
    let response = request.verify(verify).send().await.ok()?;
    Some((response.status, response.bytes().await.ok()?))
}

/// Whether the service answers with anything but a server error.
async fn answers(app: &Arc<App>, svc: &Value) -> bool {
    probe(app, py::str_or_empty(&svc["local"]), Vec::new(), 4.0)
        .await
        .is_some_and(|(status, _)| status < 500)
}

/// Where a browser opens this service: `url`, `embeddable` and `embed_url`.
fn links(app: &Arc<App>, request: &Parts, svc: &Value) -> (String, bool, String) {
    let portal = app.part::<Portal>();
    let configured = py::str_or_empty(&portal.setting("portal", "public_host"));
    let url = portal_proxy::resolve_public_url(app, request, svc, &portal.public_host, &configured);
    let (embeddable, embed_url) = portal_proxy::embed_metadata(request, svc, &url);
    (url, embeddable, embed_url)
}

/// GET /portal/stats: what the dashboard polls.
async fn stats(State(app): State<Arc<App>>, request: Parts) -> Response {
    if !portal_authed(&app, &request) {
        return login_needed();
    }
    let containers = podman_ps(&app).await;
    let services = app.part::<PortalServices>();
    let (app, request, containers) = (&app, &request, &containers);
    let rows = join_all(services.0.iter().map(|svc| async move {
        let start = Instant::now();
        let ok = if svc["kind"] == "terminal" {
            // It has a private socket, not a port.
            let socket = terminal_socket(app, svc["port"].as_i64().unwrap_or(0));
            let open = timeout(Duration::from_secs(3), UnixStream::connect(socket));
            matches!(open.await, Ok(Ok(_)))
        } else {
            answers(app, svc).await
        };
        let ms = start.elapsed().as_millis() as u64;
        let container = container_of(containers, svc);
        let (url, embeddable, embed_url) = links(app, request, svc);
        json!({"name": svc["name"], "port": svc["port"], "ok": ok, "ms": ms,
               "internal": svc["local"], "kind": text_or_blank(svc, "kind"),
               "container": text_or_blank(&container, "container"),
               "state": text_or_blank(&container, "state"),
               "image": text_or_blank(&container, "image"),
               "url": url, "embeddable": embeddable, "embed_url": embed_url})
    }))
    .await;
    let body = json!({"host": host_stats(), "services": rows, "ts": py::now() as i64});
    answer(StatusCode::OK, body)
}

/// GET /portal/service/{port}: one service with the last lines its container logged.
async fn service_detail(
    State(app): State<Arc<App>>,
    UrlPath(port): UrlPath<String>,
    request: Parts,
) -> Response {
    let port = match whole_number(&port, "path", "port") {
        Ok(port) => port,
        Err(refused) => return *refused,
    };
    if !portal_authed(&app, &request) {
        return login_needed();
    }
    let services = app.part::<PortalServices>();
    let Some(svc) = services.0.iter().find(|svc| svc["port"] == port) else {
        return answer(StatusCode::NOT_FOUND, json!({"error": "unknown service"}));
    };
    let container = container_of(&podman_ps(&app).await, svc);
    let name = py::str_or_empty(&container["container"]);
    let mut logs = String::new();
    if !name.is_empty() {
        let argv = ["podman", "logs", "--tail", "40", &name];
        if let Some(bytes) = output(&argv, true, Duration::from_secs(5)).await {
            let text = sanitize_tool_text(&String::from_utf8_lossy(&bytes));
            logs = py::tail(&text, 4000).to_owned();
        }
    }
    let ok = answers(&app, svc).await;
    let (url, embeddable, embed_url) = links(&app, &request, svc);
    let body = json!({"name": svc["name"], "port": port, "ok": ok, "internal": svc["local"],
                      "url": url, "embeddable": embeddable, "embed_url": embed_url,
                      "container": name, "state": text_or_blank(&container, "state"),
                      "image": text_or_blank(&container, "image"), "logs": logs});
    answer(StatusCode::OK, body)
}

/// One agent with whether it answers and the models it really serves.
async fn swarm_probe(app: &Arc<App>, name: &str, cfg: &Value) -> Value {
    let endpoint = py::str_or_empty(&cfg["endpoint"]);
    let endpoint = endpoint.trim_end_matches('/');
    let start = Instant::now();
    let headers = probe_auth_headers(app, endpoint);
    let found = probe(app, format!("{endpoint}/models"), headers, 3.0).await;
    let found = found.filter(|(status, _)| *status < 500);
    let listed = found
        .as_ref()
        .and_then(|(_, body)| portal_status::parse(body))
        .unwrap_or_default();
    let live: Vec<String> = listed["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| py::truthy(&model["id"]))
        .map(|model| py::str(&model["id"]))
        .take(8)
        .collect();
    let on = |key: &str| py::truthy(&cfg[key]);
    let strengths = Some(cfg["strengths"].clone()).filter(py::truthy);
    json!({"name": name, "role": text_or_blank(cfg, "role"), "lane": agent_lane(app, cfg),
           "endpoint": endpoint, "model": text_or_blank(cfg, "model"), "live_models": live,
           "reachable": found.is_some(), "ms": start.elapsed().as_millis() as u64,
           "default": on("default"), "fanout": cfg.get("fanout").is_none_or(py::truthy),
           "health_gate": on("health_gate"), "strengths": strengths.unwrap_or_else(|| json!([]))})
}

/// GET /portal/swarm: every registered agent and node, those that answer first.
async fn swarm(State(app): State<Arc<App>>, request: Parts) -> Response {
    if !portal_authed(&app, &request) {
        return login_needed();
    }
    let registry = app.part::<AgentRegistry>().all();
    let mut agents = join_all(
        registry
            .iter()
            .map(|(name, cfg)| swarm_probe(&app, name, cfg)),
    )
    .await;
    agents.sort_by_key(|agent| (agent["reachable"] != true, py::str(&agent["name"])));
    let up = agents.iter().filter(|a| a["reachable"] == true).count();
    let total = agents.len();
    let body = json!({"agents": agents, "up": up, "total": total, "ts": py::now() as i64});
    answer(StatusCode::OK, body)
}

// ---- pages -------------------------------------------------------------------------------------

/// The palette and the terminal card rules as style elements; empty without a palette.
pub fn portal_theme_css(app: &Arc<App>) -> String {
    let roles = portal_glass::roles_css(app, None);
    let roles = match roles.as_str() {
        "" => roles,
        _ => format!("<style>{roles}</style>"),
    };
    roles + &portal_edge::style_block(app)
}

/// `mios_toml.colors`: [colors] over the shipped palette, which holds when a colour is not set.
fn colors(merged: &Value) -> Value {
    const SHIPPED: [(&str, &str); 28] = [
        ("bg", "#282262"),
        ("fg", "#E7DFD3"),
        ("accent", "#1A407F"),
        ("cursor", "#F35C15"),
        ("success", "#3E7765"),
        ("warning", "#F35C15"),
        ("error", "#DC271B"),
        ("info", "#1A407F"),
        ("muted", "#948E8E"),
        ("subtle", "#B7C9D7"),
        ("earth", "#734F39"),
        ("silver", "#E0E0E0"),
        ("ansi_0_black", "#282262"),
        ("ansi_1_red", "#DC271B"),
        ("ansi_2_green", "#3E7765"),
        ("ansi_3_yellow", "#F35C15"),
        ("ansi_4_blue", "#1A407F"),
        ("ansi_5_magenta", "#734F39"),
        ("ansi_6_cyan", "#B7C9D7"),
        ("ansi_7_white", "#E7DFD3"),
        ("ansi_8_bright_black", "#948E8E"),
        ("ansi_9_bright_red", "#FF6B5C"),
        ("ansi_10_bright_green", "#5FAA8E"),
        ("ansi_11_bright_yellow", "#FF8540"),
        ("ansi_12_bright_blue", "#3D6BA8"),
        ("ansi_13_bright_magenta", "#9D7660"),
        ("ansi_14_bright_cyan", "#E0E0E0"),
        ("ansi_15_bright_white", "#FFFFFF"),
    ];
    let own = config::section(merged, "colors");
    let color = |key: &str, shipped: &str| own.get(key).map_or(shipped.to_owned(), py::str);
    SHIPPED
        .iter()
        .map(|(key, shipped)| (key.to_string(), Value::String(color(key, shipped))))
        .collect::<Map<_, _>>()
        .into()
}

fn is_hex_color(text: &str) -> bool {
    text.strip_prefix('#').is_some_and(|digits| {
        (3..=8).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// GET /login
async fn login_page(State(app): State<Arc<App>>, request: Parts) -> Response {
    let wrong = match form_values(request.uri.query().unwrap_or_default(), "e").pop() {
        Some(e) => match whole_number(&e, "query", "e") {
            Ok(e) => e != 0,
            Err(refused) => return *refused,
        },
        None => false,
    };
    if portal_authed(&app, &request) {
        return see("/");
    }
    let scope = auth::scope(&request).clone();
    let page = off_thread(&app, move |app| {
        let mut error = String::new();
        if wrong {
            error.push_str(
                r#"<div class="err" role="alert">Incorrect password &mdash; try again.</div>"#,
            );
        }
        if scope.people {
            error.push_str(r#"<input name="username" placeholder="Name" autocomplete="username">"#);
        }
        let merged = portal_home::merged(app);
        let theme = portal_glass::theme_attr(app, &merged);
        let background = py::str(&colors(&merged)["bg"]);
        let mut head = String::new();
        if is_hex_color(&background) {
            head = format!(r#"<meta name="theme-color" content="{background}">"#);
        }
        head += &portal_assets::pwa_head(app, Some(&merged));
        head += &portal_glass::glass_head(app, Some(&merged));
        portal_assets::PORTAL_LOGIN_HTML
            .replace("{ERR}", &error)
            .replace("{OTHER}", &scope.offer)
            .replacen(
                r#"<html lang="en">"#,
                &format!(r#"<html lang="en" data-theme="{theme}">"#),
                1,
            )
            .replace("</head>", &format!("{head}</head>"))
    });
    match page.await {
        Ok(page) => html(page, NO_STORE),
        Err(failed) => *failed,
    }
}

/// POST /portal/login: check the password and give the session cookie, or the token as JSON.
async fn login(State(app): State<Arc<App>>, request: Request) -> Response {
    let (request, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let form = String::from_utf8_lossy(&body);
    let field = |name: &str| {
        let mut all = form_values(&form, name).into_iter();
        all.find(|value| !value.is_empty())
    };
    let password = field("password").unwrap_or_default();
    let wants_json = request.headers.get(ACCEPT).is_some_and(|accept| {
        String::from_utf8_lossy(accept.as_bytes()).contains("application/json")
    });
    let refuse = |status: StatusCode, why: &str| match wants_json {
        true => answer(status, json!({"error": why})),
        false => see("/login?e=1"),
    };
    let portal = app.part::<Portal>();
    let mut user = portal.user.clone();
    if portal.require_login && (portal.password.is_empty() || !cteq(&password, &portal.password)) {
        // The shared login database: an administrator's own password.
        let name = field("username").unwrap_or_else(|| portal.owner());
        let found = match password.as_str() {
            "" => Some(String::new()),
            password => auth::local_admin_login(&app, &name, password).await,
        };
        user = match found {
            None => {
                let why = "the login database is not answering, try again";
                return refuse(StatusCode::SERVICE_UNAVAILABLE, why);
            }
            Some(user) if user.is_empty() => {
                return refuse(StatusCode::UNAUTHORIZED, "incorrect password")
            }
            Some(user) => user,
        };
    }
    let token = portal_make_token(&app, &user, None);
    let ttl = portal.session_ttl;
    if wants_json {
        let body = json!({"token": token, "user": user, "expires_in": ttl});
        return answer(StatusCode::OK, body);
    }
    let cookie = format!("{PORTAL_COOKIE}={token}; HttpOnly; Max-Age={ttl}; Path=/; SameSite=lax");
    ([(SET_COOKIE, cookie)], see("/")).into_response()
}

/// GET /portal/logout
async fn logout() -> Response {
    let now = chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT");
    let cookie = format!("{PORTAL_COOKIE}=\"\"; expires={now}; Max-Age=0; Path=/; SameSite=lax");
    ([(SET_COOKIE, cookie)], see("/login")).into_response()
}

/// The app icon in the configured palette. It shows nothing private, so it is open without a sign-in.
async fn icon_svg(app: Arc<App>, purpose: &'static str) -> Response {
    asset(app, "image/svg+xml", Some("no-cache"), move |app| {
        portal_assets::icon_svg(app, Some(&portal_home::merged(app)), purpose)
    })
    .await
}

/// The PNG icon drawn in the configured palette, else the shipped file, else the SVG.
async fn icon_png(app: Arc<App>, size: u32) -> Response {
    let made = off_thread(&app, move |app| {
        match portal_assets::icon_png(app, Some(&portal_home::merged(app)), size) {
            Ok(drawn) => (drawn, "image/png", true),
            Err(_) => {
                let shipped = portal_assets::read_portal_asset(app, &format!("icon-{size}.png"));
                if shipped.is_empty() {
                    let svg = portal_assets::icon_svg(app, None, "any");
                    return (svg.into_bytes(), "image/svg+xml", false);
                }
                (shipped, "image/png", false)
            }
        }
    });
    match made.await {
        Ok((bytes, kind, true)) => {
            ([(CONTENT_TYPE, kind), (CACHE_CONTROL, "no-cache")], bytes).into_response()
        }
        Ok((bytes, kind, false)) => ([(CONTENT_TYPE, kind)], bytes).into_response(),
        Err(failed) => *failed,
    }
}

/// GET /portal/configurator and /mios.html: the old settings pages lead to the Portal's Settings.
async fn configurator(State(app): State<Arc<App>>, request: Parts) -> Response {
    see(match portal_authed(&app, &request) {
        true => "/configure",
        false => "/login",
    })
}

/// GET / and /configure, which opens on the Settings page.
async fn home(State(app): State<Arc<App>>, request: Parts) -> Response {
    portal_home::home_page(&app, &request).await
}

/// GET /v1: a plain chat page for the local endpoint.
async fn chat_page(State(app): State<Arc<App>>) -> Response {
    let page = off_thread(&app, |app| {
        let portal = app.part::<Portal>();
        let color = |key: &str, shipped: &str| {
            Some(py::str_or_empty(&portal.setting("colors", key)))
                .filter(|color| !color.is_empty())
                .unwrap_or_else(|| shipped.to_owned())
        };
        portal_proxy::render_v1_chat_html(
            &color("fg", "#E7DFD3"),
            &color("bg", "#282262"),
            &color("cursor", "#F35C15"),
            &py::str_or_empty(&portal.setting("owui", "model_id")),
            &portal_glass::glass_head(app, None),
        )
    });
    match page.await {
        Ok(page) => axum::response::Html(page).into_response(),
        Err(failed) => *failed,
    }
}

// ---- terminals and proxied services ------------------------------------------------------------

fn terminal(app: &Arc<App>, port: i64) -> Option<Value> {
    let services = app.part::<PortalServices>();
    let mut all = services.0.iter();
    all.find(|svc| svc["port"] == port && svc["kind"] == "terminal")
        .cloned()
}

fn term_settings(app: &Arc<App>) -> Option<portal_term::Settings> {
    portal_term::settings_or_none(&app.part::<Portal>().toml)
}

/// GET /portal/terminal/{port}: the terminal in a page of its own.
async fn terminal_page(
    State(app): State<Arc<App>>,
    UrlPath(port): UrlPath<String>,
    request: Parts,
) -> Response {
    let port = match whole_number(&port, "path", "port") {
        Ok(port) => port,
        Err(refused) => return *refused,
    };
    if !portal_authed(&app, &request) {
        return see("/login");
    }
    let Some(svc) = terminal(&app, port) else {
        return answer(StatusCode::NOT_FOUND, json!({"error": "unknown terminal"}));
    };
    let page = off_thread(&app, move |app| {
        let tokens = portal_glass::style_tokens(app, &portal_home::merged(app));
        portal_proxy::render_terminal_html(
            port,
            &py::str(&svc["name"]),
            &colors(&config::merged(app)),
            &portal_glass::glass_head(app, None),
            tokens["terminal_font_px"].as_f64().unwrap_or(0.0),
            portal_term::page_config(term_settings(app).as_ref()).as_ref(),
        )
    });
    match page.await {
        Ok(page) => html(page, NO_STORE),
        Err(failed) => *failed,
    }
}

/// Open the websocket of the terminal program on its private socket.
async fn open_terminal(socket: String) -> Result<portal_term::Upstream, String> {
    let work = async {
        let stream = UnixStream::connect(socket)
            .await
            .map_err(|e| e.to_string())?;
        let mut request = "ws://localhost/ws"
            .into_client_request()
            .map_err(|e| e.to_string())?;
        let protocol = HeaderValue::from_static("tty");
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", protocol);
        let unlimited = WebSocketConfig::default()
            .max_message_size(None)
            .max_frame_size(None);
        tokio_tungstenite::client_async_with_config(request, stream, Some(unlimited))
            .await
            .map(|(upstream, _)| upstream)
            .map_err(|e| e.to_string())
    };
    timeout(Duration::from_secs(10), work)
        .await
        .unwrap_or_else(|_| Err("timed out during opening handshake".into()))
}

/// The websocket /portal/term/{port}: the browser reaches the Portal but not the terminal's private socket.
async fn terminal_socket_route(
    State(app): State<Arc<App>>,
    UrlPath(port): UrlPath<String>,
    mut request: Parts,
) -> Response {
    let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut request, &app).await else {
        return answer(StatusCode::NOT_FOUND, json!({"detail": "Not Found"}));
    };
    let port = whole_number(&port, "path", "port").ok();
    let port = port.and_then(|port| u16::try_from(port).ok());
    let port = port.filter(|port| terminal(&app, i64::from(*port)).is_some());
    // Python closes the socket before it accepts it, which a browser sees as a 403.
    let Some(port) = port.filter(|_| websocket_authed(&app, &request)) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let connect = open_terminal(terminal_socket(&app, i64::from(port)));
    let resume = portal_term::resume_of(request.uri.query().unwrap_or_default());
    let resumable = resume.and_then(|resume| Some((resume, term_settings(&app)?)));
    let identity = match resumable {
        Some(_) => portal_term::identity(&app, &request),
        None => None,
    };
    let mut response = upgrade
        .max_message_size(WS_MAX_BYTES)
        .max_frame_size(WS_MAX_BYTES)
        .on_upgrade(move |mut browser| {
            ctx::scope(async move {
                if let Some((resume, settings)) = resumable {
                    let connect = Box::pin(connect);
                    portal_term::serve(&app, browser, port, identity, resume, connect, settings)
                        .await;
                    return;
                }
                match connect.await {
                    Ok(upstream) => {
                        portal_proxy::bridge_ws(browser, upstream, true, false).await;
                    }
                    Err(why) => {
                        crate::warning!(
                            "portal term proxy: terminal :{port} connect failed -- {why}"
                        );
                        let close = CloseFrame {
                            code: close_code::ERROR,
                            reason: "".into(),
                        };
                        let _ = browser.send(Message::Close(Some(close))).await;
                    }
                }
            })
        });
    // The Portal speaks nothing else here, and says so whatever the browser offered.
    let protocol = HeaderValue::from_static("tty");
    response
        .headers_mut()
        .insert(SEC_WEBSOCKET_PROTOCOL, protocol);
    response
}

/// GET /portal/search
async fn search(State(app): State<Arc<App>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if !portal_authed(&app, &parts) {
        return see("/login");
    }
    portal_proxy::proxy_search(&app, Request::from_parts(parts, body)).await
}

/// GET /portal/proxy/{port}
async fn proxy_root(
    State(app): State<Arc<App>>,
    UrlPath(port): UrlPath<String>,
    request: Parts,
) -> Response {
    match whole_number(&port, "path", "port") {
        Err(refused) => *refused,
        Ok(_) if !portal_authed(&app, &request) => see("/login"),
        Ok(port) => redirect(
            StatusCode::TEMPORARY_REDIRECT,
            &format!("/portal/proxy/{port}/"),
        ),
    }
}

/// /portal/proxy/{port}/{path}, HTTP and websocket.
async fn proxy(app: Arc<App>, port: String, path: String, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    // No part of a route is empty or has a line break.
    let found = !port.is_empty() && !path.contains('\n');
    let port = whole_number(&port, "path", "port");
    let services = app.part::<PortalServices>();
    let upgrade = match is_websocket(&parts.headers) {
        true => WebSocketUpgrade::from_request_parts(&mut parts, &app)
            .await
            .ok(),
        false => None,
    };
    if let Some(upgrade) = upgrade {
        return match port {
            Ok(port) if found && websocket_authed(&app, &parts) => {
                portal_proxy::proxy_ws(upgrade, &parts, port, &path, &services.0)
            }
            _ => StatusCode::FORBIDDEN.into_response(),
        };
    }
    match port {
        _ if !found => answer(StatusCode::NOT_FOUND, json!({"detail": "Not Found"})),
        Err(refused) => *refused,
        Ok(_) if !portal_authed(&app, &parts) => login_needed(),
        Ok(port) => {
            let request = Request::from_parts(parts, body);
            portal_proxy::proxy_http(&app, request, port, &path, &services.0).await
        }
    }
}

/// The Portal's pages, assets, sign-in, status, terminal and proxy routes, with those of `portal_config`.
pub fn router() -> Router<Arc<App>> {
    type Server = State<Arc<App>>;
    const SCRIPT: &str = "application/javascript";
    const FRESH: Option<&str> = Some("no-cache");
    let proxied = [
        MethodFilter::POST,
        MethodFilter::PUT,
        MethodFilter::DELETE,
        MethodFilter::PATCH,
        MethodFilter::HEAD,
        MethodFilter::OPTIONS,
    ]
    .into_iter()
    .fold(MethodFilter::GET, MethodFilter::or);
    let file = |name: &'static str, kind: &'static str| {
        get(move |State(app): Server| {
            asset(app, kind, None, move |app| {
                portal_assets::read_portal_asset(app, name)
            })
        })
    };
    Router::new()
        .route("/", get(home))
        .route("/configure", get(home))
        .route("/portal/configurator", get(configurator))
        .route("/mios.html", get(configurator))
        .route("/v1", get(chat_page))
        .route("/login", get(login_page))
        .route("/portal/login", post(login))
        .route("/portal/logout", get(logout))
        .route("/portal/stats", get(stats))
        .route("/portal/service/{port}", get(service_detail))
        .route("/portal/swarm", get(swarm))
        .route(
            "/portal/icon.svg",
            get(|State(app): Server| icon_svg(app, "any")),
        )
        .route(
            "/portal/icon-maskable.svg",
            get(|State(app): Server| icon_svg(app, "maskable")),
        )
        .route(
            "/portal/icon-monochrome.svg",
            get(|State(app): Server| icon_svg(app, "monochrome")),
        )
        .route(
            "/portal/icon-192.png",
            get(|State(app): Server| icon_png(app, 192)),
        )
        .route(
            "/portal/icon-512.png",
            get(|State(app): Server| icon_png(app, 512)),
        )
        .route(
            "/portal/offline",
            get(|State(app): Server| {
                asset(app, "text/html; charset=utf-8", FRESH, |app| {
                    portal_assets::offline_html(app, Some(&portal_home::merged(app)))
                })
            }),
        )
        .route(
            "/portal/manifest.webmanifest",
            get(|State(app): Server| {
                asset(app, "application/manifest+json", FRESH, |app| {
                    portal_assets::manifest_json(app, Some(&portal_home::merged(app)))
                })
            }),
        )
        .route("/portal/xterm.js", file("xterm.js", SCRIPT))
        .route(
            "/portal/xterm.css",
            file("xterm.css", "text/css; charset=utf-8"),
        )
        .route("/portal/addon-fit.js", file("addon-fit.js", SCRIPT))
        .route(
            "/sw.js",
            get(|| async { ([(CONTENT_TYPE, SCRIPT)], portal_assets::PORTAL_SW) }),
        )
        .route(
            "/iostest",
            get(|| async { html(portal_assets::IOSTEST_HTML.to_owned(), NO_STORE) }),
        )
        .route("/portal/terminal/{port}", get(terminal_page))
        .route("/portal/term/{port}", any(terminal_socket_route))
        .route("/portal/search", get(search))
        .route("/portal/proxy/{port}", get(proxy_root))
        .route(
            "/portal/proxy/{port}/",
            on(
                proxied,
                |State(app): Server, UrlPath(port): UrlPath<String>, request: Request| {
                    proxy(app, port, String::new(), request)
                },
            ),
        )
        .route(
            "/portal/proxy/{port}/{*path}",
            on(
                proxied,
                |State(app): Server,
                 UrlPath((port, path)): UrlPath<(String, String)>,
                 request: Request| proxy(app, port, path, request),
            ),
        )
        .merge(portal_config::router())
}

#[cfg(test)]
mod tests;
