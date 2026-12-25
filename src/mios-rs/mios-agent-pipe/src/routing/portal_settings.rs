// AI-hint: What the Portal's Settings page reads: the settings in use without secrets, their mark, and the shipped defaults.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py, src/mios-rs/mios-agent-pipe/src/routing/portal_config.rs
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    http::{
        header::{ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, VARY},
        HeaderMap, HeaderValue, StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use flate2::{read::MultiGzDecoder, write::GzEncoder, Compression};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::{
    app::{App, Part},
    kernel::config::{self, TierDirs},
    py,
};

pub const CHANGED_MEANWHILE: &str =
    "The settings changed while this was being saved; nothing was written.";

/// Inode, change time in seconds and nanoseconds, and size of a settings file.
type State = (u64, i64, i64, u64);
/// Each settings file, with None while there is none.
pub(super) type Seen = Vec<(PathBuf, Option<State>)>;

/// The settings files as the settings in use were read from them.
#[derive(Default)]
struct Files(Mutex<Seen>);

impl Part for Files {
    fn build(_: &App) -> Self {
        Files::default()
    }
}

/// The settings files as they are now.
pub(super) fn files_now(app: &App) -> Seen {
    TierDirs::of(app)
        .layer_paths()
        .into_iter()
        .map(|path| {
            let state = std::fs::metadata(&path)
                .ok()
                .map(|at| (at.ino(), at.mtime(), at.mtime_nsec(), at.size()));
            (path, state)
        })
        .collect()
}

/// Read the settings again when one of their files changed: what another program wrote is not overwritten.
fn fresh(app: &Arc<App>) {
    let now = files_now(app);
    let files = app.part::<Files>();
    let mut seen = files.0.lock().unwrap_or_else(PoisonError::into_inner);
    if *seen != now {
        config::reload_files(app);
        *seen = now;
    }
}

/// The settings in use as TOML without their secrets, and their mark (the quoted ETag).
/// Reads files: not for the async threads.
pub fn in_use(app: &Arc<App>) -> Result<(String, String), String> {
    fresh(app);
    let shown = config::overlay_operator_toggles(&config::merged(app));
    let text = config::to_toml(&config::redact_secrets(&shown));
    let mark = format!("\"{}\"", crate::auth::hash(&text));
    Ok((text, mark))
}

/// `{path, below}` of each value in the person's own layer that changes something; `below` is the value without that
/// layer as TOML, null where there is none. `merged` and `below` hide their secrets, `own` and `base` hold the real ones.
fn own_values(
    own: &Map<String, Value>,
    merged: &Value,
    base: Option<&Value>,
    below: Option<&Value>,
    path: &[&str],
) -> Vec<Value> {
    let mut out = Vec::new();
    for (key, value) in own {
        let Some(merged) = merged.as_object().and_then(|table| table.get(key)) else {
            continue;
        };
        let at = [path, &[key.as_str()]].concat();
        let base = base.and_then(|table| table.as_object()?.get(key));
        let below = below.and_then(|table| table.as_object()?.get(key));
        match (config::as_table(value), value) {
            (Some(table), _) if !table.is_empty() || base.is_none() => {
                out.extend(own_values(table, merged, base, below, &at));
            }
            (_, value) if base != Some(value) => {
                let below = base.and(below).map(config::toml_inline);
                out.push(json!({"path": at, "below": below}));
            }
            _ => {}
        }
    }
    out
}

/// The shipped file without the values of its secrets: only its comments and defaults are read from it.
fn masked(text: &str, merged: &Value) -> Result<String, String> {
    let secret = config::section(merged, "security.secret_keys");
    let rows = |key: &str| secret[key].as_array().into_iter().flatten().map(py::str);
    let mut names = BTreeSet::from(["api_key", "password", "secret"].map(String::from));
    names.extend(rows("keys").map(|key| {
        let key = key.to_lowercase();
        key.strip_prefix("mios_").unwrap_or(&key).to_owned()
    }));
    names.extend(rows("paths").filter_map(|path| Some(path.rsplit('.').next()?.to_owned())));
    let names: Vec<String> = names.iter().map(|name| regex::escape(name)).collect();
    let pattern = format!(
        r#"(?m)^(\s*(?:{})\s*=\s*)(?:"[^"\n]+"|'[^'\n]+')"#,
        names.join("|")
    );
    let secrets = Regex::new(&pattern).map_err(|e| e.to_string())?;
    let hidden = format!("${{1}}\"{}\"", config::REDACTED);
    Ok(secrets.replace_all(text, hidden).into_owned())
}

fn about(app: &Arc<App>) -> Result<Value, String> {
    let merged = config::overlay_operator_toggles(&config::merged(app));
    let tiers = TierDirs::of(app);
    let base = config::lower_tiers(&tiers).map_err(|e| e.to_string())?;
    let mut own = config::merge_layers(tiers.own());
    // The root helper keeps these switches for the person.
    for (dotted, value) in config::operator_toggles_view(&merged) {
        let nested = dotted
            .rsplit('.')
            .fold(value, |inner, key| json!({ key: inner }));
        config::deep_merge(&mut own, nested);
    }
    let shipped = std::fs::read_to_string(&tiers.vendor).map_err(|e| e.to_string())?;
    let changed = own_values(
        own.as_object().unwrap_or(&Map::new()),
        &config::redact_secrets(&merged),
        Some(&base),
        Some(&config::redact_secrets(&base)),
        &[],
    );
    Ok(json!({"shipped": masked(&shipped, &merged)?, "own": changed}))
}

/// The answer to `GET /portal/config?about=1`. Reads files: not for the async threads.
pub fn about_response(app: &Arc<App>, headers: &HeaderMap) -> Response {
    let Ok(about) = about(app) else {
        // The page works without it: only the defaults and explanations are missing.
        crate::error!("The settings' defaults could not be read");
        let body = Json(json!({"error": "unavailable"}));
        return (StatusCode::INTERNAL_SERVER_ERROR, body).into_response();
    };
    let body = py::json(&about).compact(false, true).into_bytes();
    let accepts_gzip = headers
        .get(ACCEPT_ENCODING)
        .is_some_and(|value| String::from_utf8_lossy(value.as_bytes()).contains("gzip"));
    let packed = accepts_gzip.then(|| gzip(&body, 5).ok()).flatten();
    let encoded = packed.is_some();
    let headers = [
        (CONTENT_TYPE, "application/json"),
        (CACHE_CONTROL, "no-store"),
        (VARY, "Accept-Encoding"),
    ];
    let mut response = (headers, packed.unwrap_or(body)).into_response();
    if encoded {
        response
            .headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}

pub(super) fn gzip(bytes: &[u8], level: u32) -> std::io::Result<Vec<u8>> {
    let mut packed = GzEncoder::new(Vec::new(), Compression::new(level));
    packed.write_all(bytes)?;
    packed.finish()
}

pub(super) fn gunzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut plain = Vec::new();
    MultiGzDecoder::new(bytes).read_to_end(&mut plain)?;
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree with shipped, machine and personal settings, and the App that uses them.
    fn tree(vendor: &str, user: &str) -> (tempfile::TempDir, Arc<App>) {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        std::fs::write(at("vendor.toml"), vendor).unwrap();
        std::fs::write(at("user.toml"), user).unwrap();
        let none = at("none");
        let paths = [at("vendor.toml"), at("user.toml")].map(PathBuf::from);
        let merged = config::to_toml(&config::merge_layers(paths.to_vec()));
        let app = App::for_test(
            &merged,
            &[
                ("MIOS_VENDOR_TOML", &at("vendor.toml")),
                ("MIOS_USER_TOML", &at("user.toml")),
                ("MIOS_VENDOR_TOML_D", &none),
                ("MIOS_HOST_TOML", &none),
                ("MIOS_HOST_TOML_D", &none),
                ("MIOS_USER_TOML_D", &none),
            ],
        );
        (dir, app)
    }

    const VENDOR: &str = "# what this machine is called\n[identity]\nhostname = \"mios\"\nfullname = \"MiOS\"\n\
                          default_password = \"shipped-secret\"\n[remote]\n  'x' = 1\n  hook_token = 'planted'\n\
                          password = \"\"\n[security.secret_keys]\nkeys = [\"MIOS_HOOK_TOKEN\"]\n\
                          paths = [\"identity.default_password\"]\n";

    #[test]
    fn the_page_learns_what_the_person_changed_and_no_secret() {
        let (dir, app) = tree(
            VENDOR,
            "[identity]\nhostname = \"neu\"\nfullname = \"MiOS\"\ndefault_password = \"fixture-secret\"\n\
             [brand_new]\nx = 1\n",
        );
        let got = about(&app).unwrap();
        assert_eq!(
            got["own"],
            json!([
                {"path": ["identity", "hostname"], "below": "\"mios\""},
                {"path": ["identity", "default_password"], "below": "\"<redacted>\""},
                {"path": ["brand_new", "x"], "below": null},
            ])
        );
        let shipped = got["shipped"].as_str().unwrap();
        assert!(shipped.starts_with("# what this machine is called\n"));
        for line in [
            "default_password = \"<redacted>\"\n",
            "  hook_token = \"<redacted>\"\n",
            "\npassword = \"\"\n",
        ] {
            assert!(shipped.contains(line), "{line}");
        }
        for secret in ["fixture-secret", "shipped-secret", "planted"] {
            assert!(!got.to_string().contains(secret), "{secret}");
        }

        // A save of the whole configuration writes the change, and not what is in use from elsewhere.
        let mut live = config::merged(&app).as_ref().clone();
        live["locale"] = json!({"timezone": "From/Elsewhere"});
        let mut posted = live.clone();
        posted["identity"]["hostname"] = "later".into();
        let secret = posted["identity"].as_object_mut().unwrap();
        secret.remove("default_password");
        config::write_user_config(&app, &posted, Some(&live), "").unwrap();
        let saved = std::fs::read_to_string(dir.path().join("user.toml")).unwrap();
        assert_eq!(
            saved.parse::<toml::Table>().unwrap(),
            toml::toml! {
                [identity]
                hostname = "later"
                [brand_new]
                x = 1
            },
            "saved"
        );

        // The mark names exactly the settings in use.
        let app = App::for_test("[portal]\npassword = 'x'\nuser = 'op'\n", &[]);
        let (text, mark) = in_use(&app).unwrap();
        assert_eq!(text, "\n[portal]\npassword = \"<redacted>\"\nuser = \"op\"");
        assert_eq!(mark, format!("\"{}\"", crate::auth::hash(&text)));
    }

    #[tokio::test]
    async fn the_defaults_are_packed_only_for_a_browser_that_unpacks_them() {
        // gzip.compress(b"page", 9, mtime=0)
        let page = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\x2b\x48\x4c\x4f\x05\x00\x20\xb6\x0a\x14\x04\x00\x00\x00";
        for (row, packed, plain) in [
            ("one member", page.to_vec(), Some("page")),
            ("two members", page.repeat(2), Some("pagepage")),
            ("cut short", page[..page.len() - 1].to_vec(), None),
            ("more after it", [&page[..], b"junk"].concat(), None),
            ("not packed", b"plain".to_vec(), None),
        ] {
            assert_eq!(
                gunzip(&packed).ok().as_deref(),
                plain.map(str::as_bytes),
                "{row}"
            );
        }

        let (dir, app) = tree(VENDOR, "");
        let ask = |encodings: &[&str]| {
            let named = encodings
                .iter()
                .map(|value| (ACCEPT_ENCODING, value.parse().unwrap()));
            let (parts, body) = about_response(&app, &named.collect()).into_parts();
            async { (parts, axum::body::to_bytes(body, usize::MAX).await.unwrap()) }
        };
        let (parts, plain) = ask(&[]).await;
        assert!(parts.headers.get(CONTENT_ENCODING).is_none());
        let (parts, packed) = ask(&["br, gzip"]).await;
        assert_eq!(parts.headers[CONTENT_ENCODING], "gzip");
        assert_eq!(parts.headers[CACHE_CONTROL], "no-store");
        assert_eq!(gunzip(&packed).unwrap(), plain);
        // A tier that does not parse gives no answer rather than a wrong one.
        std::fs::write(dir.path().join("vendor.toml"), "= =").unwrap();
        let (parts, body) = ask(&["br, gzip"]).await;
        assert_eq!(parts.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, "{\"error\":\"unavailable\"}");
    }
}
