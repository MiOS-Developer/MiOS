// AI-hint: The Portal's settings routes: read, check and save the configuration, and report its state.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_config.py, src/mios-rs/mios-agent-pipe/src/routing/portal_settings.rs
use std::{
    io::Write,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    extract::{Request, State},
    http::{
        header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_MATCH},
        request::Parts,
        HeaderMap, StatusCode,
    },
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};

use super::{
    portal::{form_values, portal_authed, Portal},
    portal_settings,
};
use crate::{
    app::{App, Part},
    ctx,
    kernel::config::{self, env_str, SaveError, TierDirs},
    py,
};

/// One save at a time, from comparing the settings with those the person loaded to writing them.
struct Saving(Mutex<()>);

impl Part for Saving {
    fn build(_: &App) -> Self {
        Saving(Mutex::default())
    }
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refusal(status: StatusCode, why: &str) -> Response {
    answer(status, json!({"error": why}))
}

/// Run work that reads files off the async threads; None when it failed.
async fn off_thread<T: Send + 'static>(
    app: &Arc<App>,
    work: impl FnOnce(&Arc<App>) -> T + Send + 'static,
) -> Option<T> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || work(&app)).await.ok()
}

/// Write the merged settings to the database: the seeder reads them from a private file.
async fn reseed(app: &Arc<App>) -> Result<(), String> {
    let file = off_thread(app, |app| {
        let mut file = tempfile::Builder::new().suffix(".toml").tempfile()?;
        file.write_all(config::to_toml(&config::merged(app)).as_bytes())?;
        Ok::<_, std::io::Error>(file)
    });
    let file = file
        .await
        .ok_or("the settings could not be written")?
        .map_err(|e| e.to_string())?;
    let seeder = env_str(
        app,
        "MIOS_SEED_DB_CONFIG",
        "/usr/libexec/mios/seed-db-config.py",
    );
    let status = tokio::process::Command::new(seeder)
        .env("MIOS_TOML", file.path())
        .env("MIOS_VENDOR_TOML", file.path())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|e| e.to_string())?;
    match status.success() {
        true => Ok(()),
        false => Err(status.to_string()),
    }
}

/// GET /portal/config: the settings in use without their secrets, or with `about` what the Settings page explains.
async fn read_config(State(app): State<Arc<App>>, request: Parts) -> Response {
    if !portal_authed(&app, &request) {
        return refusal(StatusCode::UNAUTHORIZED, "auth required");
    }
    let about = form_values(request.uri.query().unwrap_or_default(), "about").pop();
    if about.is_some_and(|about| !about.is_empty()) {
        let about = off_thread(&app, move |app| {
            portal_settings::about_response(app, &request.headers)
        });
        return about
            .await
            .unwrap_or_else(|| refusal(StatusCode::INTERNAL_SERVER_ERROR, "unavailable"));
    }
    let read = off_thread(&app, portal_settings::in_use).await;
    shown(read.and_then(Result::ok))
}

/// The settings with their mark; None when they could not be read.
fn shown(read: Option<(String, String)>) -> Response {
    const TEXT: &str = "text/plain; charset=utf-8";
    match read {
        Some((text, mark)) => {
            let headers = [
                (CONTENT_TYPE, TEXT),
                (ETAG, mark.as_str()),
                (CACHE_CONTROL, "no-store"),
            ];
            (headers, text).into_response()
        }
        None => {
            crate::error!("Failed to load/serialize layered config");
            let text = "Unable to load configuration";
            (StatusCode::INTERNAL_SERVER_ERROR, text).into_response()
        }
    }
}

/// POST /portal/config: check the posted settings, save what they change and write them to the database afterwards.
async fn write_config(State(app): State<Arc<App>>, request: Request) -> Response {
    let (request, body) = request.into_parts();
    if !portal_authed(&app, &request) {
        return refusal(StatusCode::UNAUTHORIZED, "auth required");
    }
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // A task of its own: once a save begins, the database is seeded even if the browser goes away.
    let saving = ctx::spawn(async move {
        let saved = off_thread(&app, move |app| save(app, &request.headers, &body)).await;
        if let Some(Ok(())) = saved {
            ctx::spawn(async move {
                if reseed(&app).await.is_err() {
                    crate::error!("Failed to run background db-config re-seed");
                }
            });
        }
        saved
    });
    match saving.await.ok().flatten() {
        Some(Ok(())) => answer(StatusCode::OK, json!({"status": "ok"})),
        Some(Err(refused)) => *refused,
        None => {
            crate::error!("Failed to save configuration");
            refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Unable to save configuration",
            )
        }
    }
}

fn save(app: &Arc<App>, headers: &HeaderMap, body: &[u8]) -> Result<(), Box<Response>> {
    let refuse = |status, why: &str| Err(Box::new(refusal(status, why)));
    let header = |name| {
        headers
            .get(name)
            .map(|v| String::from_utf8_lossy(v.as_bytes()))
    };
    let kind = header(CONTENT_TYPE).unwrap_or_default();
    let Some(text) = config::portal_post_toml(&kind, body) else {
        let why = r#"Invalid JSON envelope: expected {"toml": "<text>"}"#;
        return refuse(StatusCode::BAD_REQUEST, why);
    };
    let Some(posted) = config::parse_posted(&text) else {
        crate::warning!("Invalid TOML posted to /portal/config");
        return refuse(StatusCode::BAD_REQUEST, "Invalid TOML syntax");
    };

    let saving = app.part::<Saving>();
    let _one_at_a_time = saving.0.lock().unwrap_or_else(PoisonError::into_inner);
    let live = match portal_settings::in_use(app) {
        Ok((_, mark)) if header(IF_MATCH).is_some_and(|loaded| loaded != mark) => {
            let why = portal_settings::CHANGED_MEANWHILE;
            return refuse(StatusCode::PRECONDITION_FAILED, why);
        }
        Ok(_) => Some(config::merged(app)),
        Err(_) => {
            crate::warning!("validate_config: could not load live config for drop-check");
            None
        }
    };
    let live = live.as_deref();
    let mut errors = config::validate_config(app, &text, live);
    let fields = config::config_field_errors(&text, live);
    if !errors.is_empty() || !fields.is_empty() {
        crate::warning!(
            "Rejected unsafe config POST (422): {} checks failed",
            errors.len() + fields.len()
        );
        if errors.is_empty() {
            let line = |f: &Value| format!("[{}] {}", py::str(&f["field"]), py::str(&f["message"]));
            errors = fields.iter().map(line).collect();
        }
        return Err(Box::new(answer(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "validation failed", "errors": errors, "fields": fields}),
        )));
    }
    let portal = app.part::<Portal>();
    let proof = match portal.require_login {
        true => portal.password.as_str(),
        false => "",
    };
    match config::write_user_config(app, &posted, live, proof) {
        Ok(()) => Ok(()),
        Err(why @ SaveError::AmbiguousRedactedArray) => {
            crate::warning!("Refused ambiguous redacted array edit");
            refuse(StatusCode::CONFLICT, &why.to_string())
        }
        Err(why) => {
            crate::error!("Failed to save configuration");
            let shown = match why {
                SaveError::TiersUnresolved => why.to_string(),
                _ => "Unable to save configuration".into(),
            };
            refuse(StatusCode::INTERNAL_SERVER_ERROR, &shown)
        }
    }
}

/// Whether the rendered themes still match the settings: (PASS, FAIL or unknown, exit status, the line that says so).
fn theme_check(app: &Arc<App>) -> (&'static str, Option<i32>, String) {
    let program = env_str(
        app,
        "MIOS_THEME_RENDER",
        "/usr/libexec/mios/mios-dotfiles-render",
    );
    let limit = Some(Duration::from_secs(12));
    match mios_runtime::support::run(&[&program, "check"], None, limit) {
        Ok(done) if !done.timed_out => {
            let said = [done.stdout, b"\n".to_vec(), done.stderr].concat();
            let summary = String::from_utf8_lossy(&said)
                .lines()
                .find(|line| line.contains("PASS:") || line.contains("FAIL:"))
                .map(|line| line.trim().to_owned());
            let state = if done.code == 0 { "PASS" } else { "FAIL" };
            (state, Some(done.code), summary.unwrap_or_default())
        }
        _ => ("unknown", None, String::new()),
    }
}

/// GET /portal/config/status
async fn config_status(State(app): State<Arc<App>>, request: Parts) -> Response {
    if !portal_authed(&app, &request) {
        return refusal(StatusCode::UNAUTHORIZED, "auth required");
    }
    let status = off_thread(&app, |app| {
        let merged = config::merged(app);
        let identity = config::section(&merged, "identity");
        let user = [&identity["mios_user"], &identity["username"]]
            .into_iter()
            .find(|name| py::truthy(name))
            .map_or_else(String::new, py::str);
        let version = py::str_or_empty(&config::section(&merged, "meta")["mios_version"]);
        let tables = merged.as_object().into_iter().flatten();
        let sections = tables
            .filter(|(_, value)| config::as_table(value).is_some())
            .count();
        let own = TierDirs::of(app).user;
        let (state, exit, summary) = theme_check(app);
        json!({"user": user, "version": version, "sections": sections,
               "override": own.is_file(), "override_path": own.to_string_lossy(),
               "theme": state, "theme_exit": exit, "theme_summary": summary})
    });
    match status.await {
        Some(status) => answer(StatusCode::OK, status),
        None => {
            crate::warning!("portal config status unavailable");
            refusal(StatusCode::OK, "unavailable")
        }
    }
}

/// `/portal/config` and `/portal/config/status`; `portal::router` includes it.
pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/portal/config", get(read_config).post(write_config))
        .route("/portal/config/status", get(config_status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scope;
    use axum::body::Body;
    use std::{os::unix::fs::PermissionsExt, path::Path};
    use tower::ServiceExt;

    const VENDOR: &str =
        "[meta]\nmios_version = \"1\"\n[identity]\nmios_user = \"ann\"\nhostname = \"mios\"\n\
                          [portal]\nconfig_max_body_bytes = 4096\nsecret = \"s3cret\"\n[ai]\nenabled = true\nn = 3\n";

    /// An App that reads and writes the settings below `dir`.
    fn app(dir: &Path, more: &[(&str, &str)]) -> Arc<App> {
        app_of(dir, VENDOR, more)
    }

    fn app_of(dir: &Path, shipped: &str, more: &[(&str, &str)]) -> Arc<App> {
        let at = |name: &str| dir.join(name).to_str().unwrap().to_owned();
        std::fs::write(at("vendor.toml"), shipped).unwrap();
        let (vendor, user, none) = (at("vendor.toml"), at("user.toml"), at("none"));
        let env = [
            ("MIOS_VENDOR_TOML", vendor.as_str()),
            ("MIOS_USER_TOML", &user),
            ("MIOS_VENDOR_TOML_D", &none),
            ("MIOS_HOST_TOML", &none),
            ("MIOS_HOST_TOML_D", &none),
            ("MIOS_USER_TOML_D", &none),
            ("MIOS_SEED_DB_CONFIG", "/nonexistent"),
            ("MIOS_PORTAL_REQUIRE_LOGIN", "no"),
        ];
        App::for_test(shipped, &[&env[..], more].concat())
    }

    async fn ask(
        app: &Arc<App>,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: impl Into<Body>,
    ) -> (u16, HeaderMap, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .extension(Scope::default());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let service = router().with_state(app.clone());
        let response = service.oneshot(request.body(body.into()).unwrap()).await;
        let (parts, body) = response.unwrap().into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&body).into_owned();
        (parts.status.as_u16(), parts.headers, text)
    }

    fn stub(path: &Path, script: &str) -> String {
        std::fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    /// Waits for the file that a program started by a save writes.
    async fn written(file: &Path) -> String {
        for _ in 0..500 {
            if let Ok(text) = std::fs::read_to_string(file) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the database was not seeded");
    }

    #[tokio::test]
    async fn a_save_writes_only_the_change_and_seeds_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let out = at("seeded");
        let shown = out.display();
        let seed = format!("stat -c %a \"$MIOS_TOML\" > {shown}.tmp; cat \"$MIOS_VENDOR_TOML\" >> {shown}.tmp; mv {shown}.tmp {shown}");
        let seeder = stub(&at("seed"), &seed);
        let render = stub(&at("render"), "echo x; echo ' FAIL: drift ' >&2; exit 3");
        let app = app(
            dir.path(),
            &[
                ("MIOS_SEED_DB_CONFIG", &seeder),
                ("MIOS_THEME_RENDER", &render),
            ],
        );
        let config = "/portal/config";
        let (status, headers, text) = ask(&app, "GET", config, &[], "").await;
        assert_eq!(status, 200);
        assert_eq!(headers[CONTENT_TYPE], "text/plain; charset=utf-8");
        assert_eq!(headers[CACHE_CONTROL], "no-store");
        assert!(text.contains("secret = \"<redacted>\"") && !text.contains("s3cret"));

        let mark = headers[ETAG].to_str().unwrap();
        let posted = text.replace("hostname = \"mios\"", "hostname = \"neu\"");
        let envelope = json!({"toml": posted}).to_string();
        let sent = [
            ("if-match", mark),
            ("content-type", "application/json; x=1"),
        ];
        let (status, _, answer) = ask(&app, "POST", config, &sent, envelope).await;
        assert_eq!((status, answer.as_str()), (200, r#"{"status":"ok"}"#));
        let saved = std::fs::read_to_string(at("user.toml")).unwrap();
        assert_eq!(saved.trim(), "[identity]\nhostname = \"neu\"");
        let seeded = written(&out).await;
        assert!(
            seeded.starts_with("600\n"),
            "a file only this account reads: {seeded}"
        );
        assert!(
            seeded.contains("secret = \"s3cret\""),
            "with the secrets: {seeded}"
        );

        // A browser that leaves during a save does not stop the seeding.
        std::fs::remove_file(&out).unwrap();
        let gone = ask(
            &app,
            "POST",
            config,
            &[],
            VENDOR.replace("\"mios\"", "\"old\""),
        );
        assert!(futures_util::FutureExt::now_or_never(gone).is_none());
        written(&out).await;
        let saved = std::fs::read_to_string(at("user.toml")).unwrap();
        assert_eq!(
            saved.trim(),
            "[identity]\nhostname = \"old\"",
            "nobody waits"
        );

        // The state of the settings, with and without the program that checks the theme.
        let user = at("user.toml");
        std::fs::remove_file(&user).unwrap();
        let mut want = json!({"user": "ann", "version": "1", "sections": 4, "override": false, "override_path": user.to_str(),
                              "theme": "FAIL", "theme_exit": 3, "theme_summary": "FAIL: drift"});
        for theme in ["FAIL", "unknown"] {
            let (status, _, text) = ask(&app, "GET", "/portal/config/status", &[], "").await;
            let mut got: Value = serde_json::from_str(&text).unwrap();
            if theme == "unknown" {
                want["theme"] = json!(theme);
                want["theme_exit"] = Value::Null;
                got["theme_summary"] = want["theme_summary"].clone();
            }
            assert_eq!((status, &got), (200, &want), "theme {theme}");
            let _ = std::fs::remove_file(&render);
        }
    }

    #[tokio::test]
    async fn a_refused_save_says_why_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let seeded = dir.path().join("seeded");
        let seeder = stub(
            &dir.path().join("seed"),
            &format!("echo > {}", seeded.display()),
        );
        let seeder = [("MIOS_SEED_DB_CONFIG", seeder.as_str())];
        let app = app(dir.path(), &seeder);
        let json = [("content-type", "application/json")];
        let stale = [("if-match", "\"old\"")];
        let field = |name: &str, line: u8, why: &str| {
            format!("\"fields\":[{{\"field\":\"{name}\",\"line\":{line},\"message\":\"{why}\"}}]")
        };
        let (port, range) = (
            "must be an integer 1-65535",
            "is out of the valid 1-65535 range",
        );
        let (name, kind) = (
            "must be a non-empty string",
            "must be a boolean, not a string",
        );
        let user = "[identity]\nmios_user = \"mios\"\n[ports]\n";
        let envelope = r#"{"error":"Invalid JSON envelope: expected {\"toml\": \"<text>\"}"}"#;
        #[rustfmt::skip]
        let rows = [
            ("envelope", &json[..], "{\"toml\": 1}".to_owned(), 400, envelope.to_owned()),
            ("no JSON", &json, "not json".into(), 400, envelope.into()),
            ("another envelope", &json, r#"{"config": {"ai": {"n": 4}}}"#.into(), 400, envelope.into()),
            ("a list", &json, json!(["toml", VENDOR]).to_string(), 400, envelope.into()),
            ("syntax in an envelope", &json, json!({"toml": "[broken_section\nx = 1\n"}).to_string(), 400, r#"{"error":"Invalid TOML syntax"}"#.into()),
            ("syntax", &[], "invalid = [toml".into(), 400, r#"{"error":"Invalid TOML syntax"}"#.into()),
            ("stale page", &stale, VENDOR.into(), 412, r#"{"error":"The settings changed while this was being saved; nothing was written."}"#.into()),
            ("large port", &[], format!("{VENDOR}[ports]\nweb = 70000\n"), 422, "errors\":[\"[ports].web is out of the valid 1-65535 range.\"]".into()),
            ("large port, its line", &[], format!("{user}a = 70000\n"), 422, field("ports.a", 4, range)),
            ("a port that is text", &[], format!("{user}hermes = \"x\"\n"), 422, field("ports.hermes", 4, port)),
            ("a user that is a number", &[], "[identity]\nmios_user = 5\n".into(), 422, field("identity.mios_user", 2, name)),
            ("a name that is a number", &[], VENDOR.replace("\"mios\"", "7"), 422, "\"field\":\"identity.hostname\"".into()),
            ("a switch that is text", &[], format!("{user}a = 1\n[ai]\nenabled = \"yes\"\nn = 4\n"), 422, field("ai.enabled", 6, kind)),
        ];
        for (row, headers, body, status, says) in rows {
            let got = ask(&app, "POST", "/portal/config", headers, body).await;
            assert_eq!(got.0, status, "{row}: {}", got.2);
            assert!(got.2.contains(&says), "{row}: {}", got.2);
        }
        let user = dir.path().join("user.toml");
        assert!(!user.exists());

        // Nor do a file that cannot be written, a hidden value somewhere else, and a person who is not signed in.
        let nowhere = [seeder[0], ("MIOS_USER_TOML", "/proc/none/user.toml")];
        let hidden = format!(
            "{VENDOR}[security.secret_keys]\nkeys = [\"MIOS_GITHUB_TOKEN\"]\n\
             [[remotes]]\nname = \"a\"\ngithub_token = \"array-token\"\n"
        );
        let (one, two, three) = (
            dir.path().join("1"),
            dir.path().join("2"),
            dir.path().join("3"),
        );
        for folder in [&one, &two, &three] {
            std::fs::create_dir(folder).unwrap();
        }
        let changed = |text: &str| text.replace("name = \"a\"", "name = \"b\"");
        let edited = app_of(&two, &hidden, &seeder);
        let (_, _, echo) = ask(&edited, "GET", "/portal/config", &[], "").await;
        assert!(
            echo.contains("<redacted>") && !echo.contains("array-token"),
            "{echo}"
        );
        std::fs::write(two.join("user.toml"), "[ai]\nn = 3\n").unwrap();
        let login = [seeder[0], ("MIOS_PORTAL_REQUIRE_LOGIN", "yes")];
        #[rustfmt::skip]
        let rows = [
            ("a file that cannot be written", app_of(&one, VENDOR, &nowhere), VENDOR.replace("n = 3", "n = 4"), 500, r#"{"error":"Unable to save configuration"}"#),
            ("an edited array with a hidden value", edited, changed(&echo), 409, "nothing was written"),
            ("nobody signed in", app_of(&three, VENDOR, &login), "key = 'val'".into(), 401, r#"{"error":"auth required"}"#),
        ];
        for (row, app, body, status, says) in rows {
            let got = ask(&app, "POST", "/portal/config", &[], body).await;
            assert_eq!(got.0, status, "{row}: {}", got.2);
            assert!(
                got.2.contains(says) && !got.2.contains("array-token"),
                "{row}: {}",
                got.2
            );
        }
        let own = std::fs::read_to_string(two.join("user.toml")).unwrap();
        assert_eq!(own, "[ai]\nn = 3\n", "an edited array with a hidden value");
        for (folder, files) in [(&one, 1), (&two, 2), (&three, 1)] {
            let left = std::fs::read_dir(folder).unwrap().count();
            assert_eq!(left, files, "files left in {}", folder.display());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!seeded.exists(), "a refused save seeds nothing");

        let fits = "[identity]\nmios_user = \"mios\"\n[ports]\na = 8\n[ai]\nenabled = false\n";
        let got = ask(&app, "POST", "/portal/config", &[], fits).await;
        assert_eq!(
            (got.0, got.2.as_str()),
            (200, r#"{"status":"ok"}"#),
            "a save that fits"
        );
        written(&seeded).await;
        std::fs::remove_file(&seeded).unwrap();
        std::fs::remove_file(&user).unwrap();
        let other = tempfile::tempdir().unwrap();
        let (unseeded, own) = (self::app(other.path(), &[]), other.path().join("user.toml"));
        for kind in ["application/toml", "text/plain"] {
            let raw = VENDOR.replace("\"mios\"", "\"raw\"");
            let got = ask(
                &unseeded,
                "POST",
                "/portal/config",
                &[("content-type", kind)],
                raw,
            )
            .await;
            assert_eq!(got.0, 200, "{kind}: {}", got.2);
            let saved = std::fs::read_to_string(&own).unwrap();
            assert_eq!(saved.trim(), "[identity]\nhostname = \"raw\"", "{kind}");
            std::fs::remove_file(&own).unwrap();
        }

        // The settings below did not resolve: the save is refused rather than copied over them.
        std::fs::write(dir.path().join("vendor.toml"), "= =").unwrap();
        let (status, _, text) = ask(&app, "POST", "/portal/config", &[], VENDOR).await;
        assert!(
            status == 500 && text.contains("did not resolve"),
            "{status} {text}"
        );
        assert!(!user.exists());
        let (status, _, _) = ask(&app, "GET", "/portal/config?about=1", &[], "").await;
        assert_eq!(status, 500, "about these settings");
        let unread = shown(None);
        assert_eq!(unread.status(), 500, "settings that could not be read");
        let text = axum::body::to_bytes(unread.into_body(), 99).await.unwrap();
        assert_eq!(text, "Unable to load configuration");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!seeded.exists(), "an unresolved save seeds nothing");
    }

    /// A credential goes to the root helper with the password of the Portal as its proof, and not at all without a login.
    #[tokio::test]
    async fn a_credential_is_queued_with_the_password_of_the_portal() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path().join("inbox");
        std::fs::create_dir(&inbox).unwrap();
        let text = format!(
            "{VENDOR}[security.operator_tier]\nvalues = [\"identity.default_password\"]\n\
             [paths]\nrun_credential_inbox_dir = {inbox:?}\n"
        );
        let text = text.replace("[identity]", "[identity]\ndefault_password = \"shipped\"");
        let typed = text.replace("\"shipped\"", "\"typed\"");
        for (login, status, want) in [
            // The request the Python queues for the password "login".
            ("yes", 200, "identity.default_password = \"typed\"\nrequest.proof = \"ef67a482bf80d7da8ab90a6c61b0eed0391356589475258334b4c7a921d64fca\"\n"),
            ("no", 500, ""),
        ] {
            let env = [
                ("MIOS_PORTAL_REQUIRE_LOGIN", login),
                ("MIOS_PORTAL_USER", "op"),
                ("MIOS_PORTAL_PASSWORD", "login"),
            ];
            let app = app_of(dir.path(), &text, &env);
            let token = crate::routing::portal::portal_make_token(&app, "op", None);
            let signed_in = format!("Bearer {token}");
            let headers = [("authorization", signed_in.as_str())];
            let got = ask(&app, "POST", "/portal/config", &headers, typed.clone()).await;
            assert_eq!(got.0, status, "login {login}: {}", got.2);
            let mut queued = String::new();
            for entry in std::fs::read_dir(&inbox).unwrap() {
                let file = entry.unwrap().path();
                queued += &std::fs::read_to_string(&file).unwrap();
                std::fs::remove_file(file).unwrap();
            }
            assert_eq!(queued, want, "login {login}");
        }
    }

    /// In a process of its own: the files are found by the environment of the process.
    #[tokio::test]
    async fn a_save_does_not_undo_what_was_written_meanwhile() {
        let Some(dir) = std::env::var_os("MIOS_TEST_SETTINGS") else {
            let dir = tempfile::tempdir().unwrap();
            let at = |name: &str| dir.path().join(name);
            std::fs::write(at("vendor.toml"), VENDOR).unwrap();
            let name =
                "routing::portal_config::tests::a_save_does_not_undo_what_was_written_meanwhile";
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", dir.path())
                .env("MIOS_TEST_SETTINGS", dir.path())
                .env("MIOS_VENDOR_TOML", at("vendor.toml"))
                .env("MIOS_USER_TOML", at("user.toml"))
                .env("MIOS_HOST_TOML", at("none"))
                .env("MIOS_VENDOR_TOML_D", at("none"))
                .env("MIOS_HOST_TOML_D", at("none"))
                .env("MIOS_USER_TOML_D", at("none"))
                .env("MIOS_DB_AUTHORITATIVE", "0")
                .env("MIOS_SEED_DB_CONFIG", "/nonexistent")
                .env("MIOS_PORTAL_REQUIRE_LOGIN", "no")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stdout);
            assert!(done.status.success() && said.contains("1 passed"), "{said}");
            return;
        };
        let user = Path::new(&dir).join("user.toml");
        let own = || std::fs::read_to_string(&user).unwrap();
        let app = App::from_process();
        let address = "/portal/config";
        let load = || async {
            let (status, headers, text) = ask(&app, "GET", address, &[], "").await;
            assert_eq!(status, 200, "{text}");
            (headers[ETAG].to_str().unwrap().to_owned(), text)
        };
        let save = |mark: String, text: String| {
            let app = &app;
            async move {
                ask(app, "POST", address, &[("if-match", &mark)], text)
                    .await
                    .0
            }
        };
        let late = |text: &str| text.replace("n = 3", "n = 4");
        let (mark, text) = load().await;
        let first = text.replace("hostname = \"mios\"", "hostname = \"first\"");
        assert_eq!(save(mark.clone(), first).await, 200, "the first");
        assert_eq!(save(mark, late(&text)).await, 412, "the late one");
        assert_eq!(own().trim(), "[identity]\nhostname = \"first\"");
        let (mark, text) = load().await;
        assert_eq!(save(mark, late(&text)).await, 200, "loaded again");
        let both = json!({"identity": {"hostname": "first"}, "ai": {"n": 4}});
        assert_eq!(config::parse_toml(&own()), Some(both));

        let (mark, text) = load().await;
        std::fs::write(&user, "[identity]\nhostname = \"by-hand\"\n").unwrap();
        assert_eq!(save(mark, late(&text)).await, 412, "another program wrote");
        assert_eq!(own(), "[identity]\nhostname = \"by-hand\"\n");
        assert!(
            load().await.1.contains("hostname = \"by-hand\""),
            "and it is seen"
        );
    }
}
