// AI-hint: The codes of a person's authenticator app (TOTP, RFC 6238): the check that takes each code once, the store PAM's files are made from, the copy all machines share, and the page that sets an app up.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/approvals.py, src/mios-rs/mios-runtime/src/shared/mios_sign_in.rs, src/mios-rs/mios-agent-pipe/src/approvals.rs
use super::*;
use crate::{devices, shared_login};
use axum::http::Method;
use hmac::{Hmac, Mac};
use mios_runtime::shared::mios_sign_in::{CODE_DIGITS, STORE_DIR};
use qrcode::{Color, EcLevel, QrCode};
use regex::Regex;
use sha1::Sha1;
use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    sync::LazyLock,
};

/// How long a new secret waits for its first right code, in seconds.
const NEW_SECRET_S: f64 = 600.0;
const ENDED: &str = "This set-up ended. Start it again.";

pub(super) struct Codes {
    folder: PathBuf,
    /// Two sign-ins with the same code at once: only one gets in.
    lock: Mutex<()>,
    /// Held while the shared database and the store change together: what a copy read before a set-up may not land after it.
    shared: tokio::sync::Mutex<()>,
    /// Code apps being set up, by a random value only the page that began it carries. A secret is shown on that page
    /// alone, not to the person's other sessions, and stored only after a right code.
    new: Mutex<HashMap<String, NewApp>>,
}

struct NewApp {
    user: String,
    secret: String,
    /// When its set-up ends, in seconds.
    until: f64,
}

impl Default for Codes {
    fn default() -> Self {
        Codes::at(STORE_DIR.into())
    }
}

// ---- the store ---------------------------------------------------------------------------------

fn matches(pattern: &'static LazyLock<Regex>, text: &str) -> bool {
    pattern.is_match(text)
}

static NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-z_][a-z0-9_-]{0,30}$").unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
});
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Z2-7]{16,128}$").unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
});

impl Codes {
    pub(super) fn at(folder: PathBuf) -> Codes {
        Codes {
            folder,
            lock: Mutex::default(),
            shared: tokio::sync::Mutex::default(),
            new: Mutex::default(),
        }
    }

    fn path(&self, user: &str) -> io::Result<PathBuf> {
        if !matches(&NAME, user) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an account name",
            ));
        }
        Ok(self.folder.join(format!("{user}.json")))
    }

    pub(super) fn read(&self, user: &str) -> Option<Value> {
        let mut options = OpenOptions::new();
        let options = options.read(true).custom_flags(libc::O_NOFOLLOW);
        let file = options.open(self.path(user).ok()?).ok()?;
        serde_json::from_reader(io::BufReader::new(file)).ok()
    }

    pub(super) fn write(&self, user: &str, value: &Value) -> io::Result<()> {
        let path = self.path(user)?;
        let mut folder = DirBuilder::new();
        folder.recursive(true).mode(0o700).create(&self.folder)?;
        let new = self
            .folder
            .join(format!("{user}.json.{:08x}.tmp", rand::random::<u32>()));
        let written = (|| {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true).mode(0o600);
            let mut file: File = options.custom_flags(libc::O_NOFOLLOW).open(&new)?;
            file.write_all(py::dumps(value).as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&new, path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        written
    }

    /// Whether this is a right code of the person's app that was not used yet; it is used up then. `now` is in seconds.
    pub(super) fn take(&self, user: &str, code: &str, settings: &Settings, now: f64) -> bool {
        let _one = held(&self.lock);
        let Some(mut stored) = self.read(user) else {
            return false;
        };
        let last = match stored.get("last") {
            None => Some(-1),
            Some(last) => last.as_i64(),
        };
        let step = step_of_code(text(&stored, "secret"), code, settings, now);
        let (Some(step), Some(last)) = (step, last) else {
            return false;
        };
        if step <= last {
            return false;
        }
        stored["last"] = step.into();
        match self.write(user, &stored) {
            Ok(()) => true,
            Err(why) => {
                crate::error!("sign-in: a code was refused, its use cannot be saved: {why}");
                false
            }
        }
    }

    /// Stores the secrets the machines share; how many people's changed. One that is the same keeps the codes it saw used.
    fn copy(&self, rows: &[Value]) -> usize {
        let _one = held(&self.lock);
        let new = |row: &&Value| {
            let (user, secret) = (text(row, "name"), text(row, "secret"));
            if !matches(&SECRET, secret) || self.read(user).is_some_and(|s| s["secret"] == secret) {
                return false;
            }
            let since = row["since"].as_f64().unwrap_or(0.0);
            let stored = json!({"secret": secret, "since": since, "last": -1});
            self.write(user, &stored).is_ok()
        };
        rows.iter().filter(new).count()
    }
}

/// Runs `work` on the store, off the server's threads; None when it could not run.
async fn stored<T: Send + 'static>(
    app: &Arc<App>,
    work: impl FnOnce(&Codes) -> T + Send + 'static,
) -> Option<T> {
    let codes = app.part::<Approvals>().codes.clone();
    tokio::task::spawn_blocking(move || work(&codes)).await.ok()
}

/// A right code of the person's app, used once: a code seen before does not open again.
pub async fn totp_ok(app: &Arc<App>, user: &str, code: &str) -> bool {
    let Some(settings) = sign_in_settings(app).await else {
        return false;
    };
    let (user, code) = (user.to_owned(), code.to_owned());
    let taken = stored(app, move |codes| {
        codes.take(&user, &code, &settings, py::now())
    });
    taken.await == Some(true)
}

// ---- one app for all machines ------------------------------------------------------------------
//
// The secret is kept with the password hashes in the shared login database and copied into each machine's store. A machine
// that cannot reach the database keeps its copy, so its console still takes codes.

/// Saves a new secret for all machines, if they share a database; false when that does not answer.
async fn save_shared(app: &Arc<App>, user: &str, secret: &str, now: f64) -> bool {
    if !shared_login::enabled(app) {
        return true; // this machine's store is the only one
    }
    let sql = "INSERT INTO second_factor (name, secret, since) VALUES (%(user)s, %(secret)s, %(since)s)\
               \x20ON CONFLICT (name) DO UPDATE SET secret = excluded.secret, since = excluded.since RETURNING name";
    let values = json!({"user": user, "secret": secret, "since": now});
    let rows = auth::db(app, sql, Some(&values)).await;
    rows.is_some_and(|rows| !rows.is_empty())
}

/// Copies every person's secret into this machine's store; how many changed, None without an answer.
async fn sync_codes(app: &Arc<App>) -> Option<usize> {
    let codes = app.part::<Approvals>().codes.clone();
    let _whole = codes.shared.lock().await;
    let rows = auth::db(app, "SELECT name, secret, since FROM second_factor", None).await?;
    stored(app, move |codes| codes.copy(&rows)).await
}

/// `mios-credential apply second_factor` posts sync=1. The answer never carries a secret.
pub(super) async fn sync(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Response, Response> {
    let form = roots_form(request).await?;
    if field(&form, "sync") != "1" {
        return Ok(plain("refused nothing asked", 200));
    }
    if !shared_login::enabled(&app) {
        return Ok(plain("local", 200));
    }
    Ok(match sync_codes(&app).await {
        Some(changed) => plain(&format!("synced {changed}"), 200),
        None => plain("unavailable", 200),
    })
}

// ---- RFC 6238 ----------------------------------------------------------------------------------

/// `base64.b32decode`, for a secret without padding: a multiple of 8 characters.
pub(super) fn base32(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(8) {
        return None;
    }
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(u64::from(c - b'A')),
        b'2'..=b'7' => Some(u64::from(c - b'2' + 26)),
        _ => None,
    };
    let groups = text.as_bytes().chunks(8).map(|group| {
        let bits = group
            .iter()
            .try_fold(0, |bits, c| Some(bits << 5 | value(*c)?))?;
        Some(bits.to_be_bytes()[3..].to_vec())
    });
    Some(groups.collect::<Option<Vec<_>>>()?.concat())
}

pub(super) fn code_at(key: &[u8], step: i64) -> Option<String> {
    let mut mac = Hmac::<Sha1>::new_from_slice(key).ok()?;
    mac.update(&step.to_be_bytes());
    let tag = mac.finalize().into_bytes();
    let at = usize::from(tag[tag.len() - 1] & 15);
    let number = u32::from_be_bytes(tag[at..at + 4].try_into().ok()?) & 0x7fff_ffff;
    let width = CODE_DIGITS as usize;
    Some(format!(
        "{:0width$}",
        i64::from(number) % 10_i64.pow(CODE_DIGITS as u32)
    ))
}

/// The time step a code belongs to, within the window: the clock of a phone may be a period off.
pub(super) fn step_of_code(secret: &str, code: &str, settings: &Settings, now: f64) -> Option<i64> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let key = base32(secret)?;
    let step = (now / settings.period_s as f64).floor() as i64;
    (step - settings.window..=step + settings.window)
        .find(|step| code_at(&key, *step).is_some_and(|right| auth::same(&code, &right)))
}

// ---- the page ----------------------------------------------------------------------------------

/// A QR code of `text` as SVG with the quiet zone readers need; "" when it is too long for one.
pub(super) fn qr_svg(text: &str) -> String {
    use std::fmt::Write;
    let Ok(code) = QrCode::with_error_correction_level(text, EcLevel::M) else {
        return String::new();
    };
    let width = code.width();
    let mut path = String::new();
    for (at, color) in code.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            let _ = write!(path, "M{},{}h1v1h-1z", at % width + 4, at / width + 4);
        }
    }
    let n = width + 8;
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {n} {n}\" width=\"240\" height=\"240\" \
         shape-rendering=\"crispEdges\"><rect width=\"{n}\" height=\"{n}\" fill=\"#fff\"/><path d=\"{path}\" fill=\"#000\"/></svg>"
    )
}

/// Settings: set up the code app. A new secret counts once the person typed one right code of it.
pub(super) async fn page(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, body) = request.into_parts();
    let user = match devices::person(&app, &conn).await {
        None => return auth::page(auth::NO_ANSWER, 503),
        Some(user) if user.is_empty() => return auth::page("<p>Sign in first.</p>", 403),
        Some(user) => user,
    };
    let Some(settings) = sign_in_settings(&app).await else {
        let why =
            "<p>The sign-in settings of this machine do not load, so nothing can be set up.</p>";
        return auth::page(why, 503);
    };
    let form = match conn.method {
        Method::POST if !auth::own_page(&conn) => {
            return auth::page("<p>Another page may not change this.</p>", 403);
        }
        Method::POST => match form(&conn, body).await {
            Ok(form) => form,
            Err(refused) => return refused,
        },
        _ => HashMap::new(),
    };
    let codes = app.part::<Approvals>().codes.clone();
    let (now, mut told) = (py::now(), "");
    // From the tailnet a sign-in may be one made with the password alone. So there a new app needs a code of the one set up
    // already, and the first is set up in front of a machine: else whoever knows the password could put in their own.
    let remote = auth::scope(&conn).tailnet;
    let address = match remote {
        true => auth::counted_address(&conn).await,
        false => String::new(),
    };
    held(&codes.new).retain(|_, app| app.until >= now);
    if shared_login::enabled(&app) {
        sync_codes(&app).await; // the app set up on another machine counts here too
    }
    let read = |user: String| stored(&app, move |codes| codes.read(&user));
    let mut setup = field(&form, "setup").to_owned();
    // The secret of the page this one came from, while its set-up lasts.
    let secret_of = |setup: &str| {
        let new = held(&codes.new);
        let app = new.get(setup).filter(|app| app.user == user);
        app.map(|app| app.secret.clone())
    };
    let waiting = secret_of(&setup);
    if let (Some(_), None) = (form.get("code"), &waiting) {
        told = ENDED;
    } else if let (Some(code), Some(secret)) = (form.get("code"), waiting) {
        let step = step_of_code(&secret, code, &settings, now);
        // Of several right codes at once, the one that takes the set-up out has it.
        let taken = step.and_then(|_| held(&codes.new).remove(&setup));
        let _whole = codes.shared.lock().await;
        // What could not be saved may be tried again, unless the person started another one meanwhile.
        let put_back = |app: NewApp| {
            let mut new = held(&codes.new);
            if !new.values().any(|other| other.user == app.user) {
                new.insert(setup.clone(), app);
            }
        };
        match (step, taken) {
            (None, _) => told = "That code is not right. Type the code the app shows now.",
            (_, None) => told = ENDED,
            (_, Some(this)) if !save_shared(&app, &user, &secret, now).await => {
                put_back(this);
                told = "The login database does not answer, so the code app was not set up: every machine takes the same \
                        one, and none may have another. Try again in a minute.";
            }
            (Some(step), Some(this)) => {
                let (name, value) = (
                    user.clone(),
                    json!({"secret": secret, "since": now, "last": step}),
                );
                let written = stored(&app, move |codes| {
                    let _one = held(&codes.lock);
                    codes.write(&name, &value)
                });
                if !matches!(written.await, Some(Ok(()))) {
                    put_back(this);
                    crate::error!("sign-in: a new code app cannot be stored on this machine");
                    return auth::page("<p>This machine cannot store your code app.</p>", 500);
                }
                told = "Your code app is set up, for all your MiOS machines. Their sign-ins take its codes once they \
                        copied it (`mios-credential apply second_factor`, every few minutes) and `mios-credential sign-in \
                        render` ran there.";
                let device = if remote {
                    ""
                } else {
                    "this machine (Settings)"
                };
                connected(
                    &app,
                    &user,
                    "a new code app was set up",
                    &address,
                    "",
                    device,
                )
                .await;
            }
        }
    } else if field(&form, "do") == "new" {
        let first = read(user.clone()).await.flatten().is_none();
        if remote && first {
            told = "Set up your first code app in front of one of your MiOS machines: open this page there. Over the \
                    network a code app can only be replaced, with a code of the one you have.";
        } else {
            // Codes can be guessed here as well as at the sign-in.
            if remote && auth::too_many_attempts(&app, &address) {
                return step::too_many();
            }
            if remote && !totp_ok(&app, &user, field(&form, "current")).await {
                told = "To set up another app from here, type the code your current app shows now.";
            } else {
                if remote {
                    auth::forgive_attempts(&app, &address);
                }
                let Ok(secret) = mios_sign_in::new_secret() else {
                    return auth::page("<p>This machine cannot make a new secret.</p>", 500);
                };
                setup = random_text::<24>();
                let app = NewApp {
                    user: user.clone(),
                    secret,
                    until: now + NEW_SECRET_S,
                };
                let mut new = held(&codes.new);
                new.retain(|_, app| app.user != user); // starting again ends the earlier ones
                new.insert(setup.clone(), app);
            }
        }
    }
    let stored = read(user.clone()).await.flatten();
    let shown = match (secret_of(&setup), stored) {
        (Some(secret), _) => new_app(&user, &secret, &setup, &settings),
        (None, Some(stored)) => app_since(stored["since"].as_f64().unwrap_or(0.0), remote),
        (None, None) => no_app(remote),
    };
    let told = match told {
        "" => String::new(),
        told => format!("<p><b>{}</b></p>", auth::escape(told)),
    };
    let (user, mode) = (auth::escape(&user), auth::escape(settings.mode));
    let html = format!(
        "<h1>Second factor of {user}</h1>{told}{shown}<p>Sign-ins here: {mode}. <a href=\"/\">Back to the Portal</a></p>"
    );
    auth::page(&html, 200)
}

fn new_app(user: &str, secret: &str, setup: &str, settings: &Settings) -> String {
    let uri = format!(
        "otpauth://totp/MiOS:{user}?secret={secret}&issuer=MiOS&digits={CODE_DIGITS}&period={}&algorithm=SHA1",
        settings.period_s
    );
    let groups: Vec<_> = secret
        .as_bytes()
        .chunks(4)
        .map(String::from_utf8_lossy)
        .collect();
    format!(
        "<p>Scan this with your code app (any app for TOTP codes), or type the text below it. It is shown \
         this once: MiOS keeps it only where your password hashes are kept.</p>{}\
         <p><code style=\"font-size:1.2em;letter-spacing:.1em\">{}</code></p>\
         <form method=\"post\"><input type=\"hidden\" name=\"setup\" value=\"{setup}\">\
         <label>The code the app shows now: <input name=\"code\" inputmode=\"numeric\"\
         \x20autocomplete=\"one-time-code\" required></label> <button>Set up</button></form>",
        qr_svg(&uri),
        groups.join(" ")
    )
}

fn app_since(since: f64, remote: bool) -> String {
    let since = chrono::DateTime::from_timestamp(since as i64, 0).unwrap_or_default();
    let since = since.with_timezone(&chrono::Local).format("%d %B %Y");
    let current = match remote {
        true => {
            "<label>The code your current app shows now: <input name=\"current\" inputmode=\"numeric\" \
             autocomplete=\"one-time-code\" required></label> "
        }
        false => "",
    };
    format!(
        "<p>A code app is set up since {since}.</p>\
         <form method=\"post\">{current}<button name=\"do\" value=\"new\">Set up another app instead</button></form>\
         <p>The old app keeps working until the new one is proved with a code.</p>"
    )
}

fn no_app(remote: bool) -> String {
    let start = match remote {
        true => "<p>Set it up in front of one of your MiOS machines: open this page there.</p>",
        false => {
            r#"<form method="post"><button name="do" value="new">Set up a code app</button></form>"#
        }
    };
    format!(
        "<p>No code app is set up. With one, you sign in with your password and a six-digit code where no \
         other MiOS screen of yours can say yes, also over the NanoKVM.</p>{start}"
    )
}
