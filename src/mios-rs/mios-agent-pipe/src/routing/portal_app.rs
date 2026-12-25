// AI-hint: The Portal's full-screen browser desktop: its page, desktop picker and refusals, the glass on-screen keyboard script, and the owner-only sign-in to this machine's Guacamole.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, src/mios-rs/mios-agent-pipe/src/routing/portal_guacamole.rs
use super::{
    portal, portal_assets, portal_glass,
    portal_glyphs_generated::MIC_ACTIVE_GLYPH,
    portal_guacamole::{guacamole_bindings, guacamole_own_binding, quote, whole},
    portal_home,
};
use crate::{
    app::{App, Part},
    auth, http,
    kernel::config::{merge_layers, TierDirs},
    py,
};
use axum::{
    extract::{Query, State},
    http::{header, request::Parts, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, LazyLock},
};

static PATH: LazyLock<Regex> = LazyLock::new(|| whole("(/[A-Za-z0-9._~-]+)+"));
const PLACES: [&str; 2] = ["top-left", "top-center"];

const NOT_FOR_YOU: &str =
    "This browser desktop opens for the owner only: the Portal signs in to it with the owner's Guacamole \
     login, which no other account inherits. Your own desktop opens with an RDP app from Remote desktops.";
const NO_ANSWER: &str = "The Portal could not check your sign-in just now. Try again in a moment.";
const NO_STREAM: &str =
    "This remote desktop has no browser stream here. Remote desktops lists the ways it opens.";

// ---- configuration ---------------------------------------------------------------------------

/// The shipped configuration alone, read once: what an overlay value that does not pass falls back to.
struct Vendor(Value);

impl Part for Vendor {
    /// Reads and parses files: not for the async threads.
    fn build(app: &App) -> Self {
        let tiers = TierDirs::of(app);
        let shipped = tiers.layer_paths().into_iter();
        Vendor(merge_layers(
            shipped.take_while(|path| *path != tiers.host).collect(),
        ))
    }
}

/// [portal.app], checked. A missing or unknown value falls back to what never hides anything (no stream limit,
/// touchpad), to short fixed waits, and for the keyboard and the toolbar to the shipped value.
struct AppConfig {
    short_name: String,
    /// Device px of the stream; 0 is no limit.
    max_width: i64,
    max_height: i64,
    toolbar_hide_ms: i64,
    touch_mode: &'static str,
    reconnect_s: i64,
    sign_in_timeout_s: i64,
    first_frame_s: i64,
    toolbar: &'static str,
    /// Default, least and most height (% of the screen) and width (px); then the delay and rate of a held key (ms).
    osk_dvh: Vec<i64>,
    osk_px: Vec<i64>,
    repeat_ms: Vec<i64>,
    /// A screen wider and taller than these shows every button, and one above `phone_max` floats the keyboard.
    phone_max: i64,
    short_at: i64,
}

/// The text without markup and control characters, cut to `limit`.
fn plain(value: &Value, limit: usize) -> String {
    let text = value.as_str().unwrap_or_default();
    text.chars()
        .filter(|c| !matches!(c, '<' | '>' | '&' | '"' | '\0'..='\x1f'))
        .take(limit)
        .collect()
}

fn known(value: &Value, choices: [&'static str; 2]) -> Option<&'static str> {
    choices.into_iter().find(|choice| value == choice)
}

/// `len` whole numbers from `low` to `high`; three are [default, min, max].
fn numbers(value: &Value, len: usize, low: i64, high: i64) -> Option<Vec<i64>> {
    let given = value.as_array().filter(|given| given.len() == len)?;
    let given: Vec<i64> = given
        .iter()
        .map(|n| n.as_i64().filter(|n| (low..=high).contains(n)))
        .collect::<Option<_>>()?;
    match given[..] {
        [default, min, max] if !(min..=max).contains(&default) => None,
        _ => Some(given),
    }
}

impl AppConfig {
    /// `style` is `portal_glass::style_tokens`.
    fn new(merged: &Value, vendor: &Value, style: &Value) -> AppConfig {
        let own = &merged["portal"]["app"];
        let shipped = &vendor["portal"]["app"];
        let limit = |key: &str| own[key].as_i64().filter(|n| *n > 0);
        let osk = |key: &str, low: i64, high: i64, safe: &[i64]| {
            numbers(&own[key], safe.len(), low, high)
                .or_else(|| numbers(&shipped[key], safe.len(), low, high))
                .unwrap_or_else(|| safe.to_vec())
        };
        let mut short_name = plain(&own["short_name"], 24);
        if short_name.is_empty() {
            short_name = plain(&merged["portal"]["home"]["title"], 24);
        }
        if short_name.is_empty() {
            short_name = "MiOS".into();
        }
        AppConfig {
            short_name,
            max_width: limit("stream_max_width_px").unwrap_or(0),
            max_height: limit("stream_max_height_px").unwrap_or(0),
            toolbar_hide_ms: limit("toolbar_hide_ms").unwrap_or(3000),
            touch_mode: known(&own["touch_mode"], ["touchpad", "direct"]).unwrap_or("touchpad"),
            reconnect_s: limit("reconnect_s").unwrap_or(0),
            sign_in_timeout_s: limit("guacamole_sign_in_timeout_s").unwrap_or(5),
            first_frame_s: limit("first_frame_s").unwrap_or(20),
            toolbar: known(&own["toolbar"], PLACES)
                .or_else(|| known(&shipped["toolbar"], PLACES))
                .unwrap_or(PLACES[0]),
            osk_dvh: osk("osk_dvh", 10, 100, &[38, 22, 72]),
            osk_px: osk("osk_px", 240, 4096, &[980, 420, 1680]),
            repeat_ms: osk("repeat_ms", 10, 2000, &[450, 45]),
            phone_max: [merged, vendor]
                .into_iter()
                .filter_map(|tier| tier["portal"]["home"]["phone_max_px"].as_i64())
                .find(|n| (240..=4096).contains(n))
                .unwrap_or(760),
            short_at: style["short_at_px"]
                .as_f64()
                .filter(|n| *n > 0.0)
                .map_or(520, |n| n as i64),
        }
    }

    fn read(app: &Arc<App>, merged: &Value) -> AppConfig {
        let style = portal_glass::style_tokens(app, merged);
        AppConfig::new(merged, &app.part::<Vendor>().0, &style)
    }
}

fn guacamole_port(merged: &Value) -> Option<i64> {
    merged["ports"]["guacamole_web"]
        .as_i64()
        .filter(|port| (1..65536).contains(port))
}

/// Where the page's frame opens connection `cid`: this machine's Guacamole through the Portal's proxy, so behind its
/// sign-in. None for a malformed id or no [ports].guacamole_web.
fn stream_src(merged: &Value, cid: &str) -> Option<String> {
    static CID: LazyLock<Regex> = LazyLock::new(|| whole("[A-Za-z0-9+/]{1,510}={0,2}"));
    let port = guacamole_port(merged).filter(|_| CID.is_match(cid))?;
    let address = |key: &str| merged["guacamole"][key].as_str();
    let proxy = address("portal_proxy")
        .filter(|path| PATH.is_match(path))
        .unwrap_or("/portal/proxy");
    let path = address("url_path")
        .map(|path| path.trim_end_matches('/'))
        .filter(|path| PATH.is_match(path))
        .unwrap_or("");
    Some(format!("{proxy}/{port}{path}/#/client/{}", quote(cid)))
}

/// Sign in to this machine's Guacamole as its own login page does, with the login the Portal has. Only the token goes
/// to the browser; "" when Guacamole refuses or does not answer.
async fn guacamole_token(merged: &Value, user: &str, password: &str, timeout_s: i64) -> String {
    static LOOPBACK: LazyLock<Regex> = LazyLock::new(|| whole(r"127\.[0-9.]+|::1|localhost"));
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| whole("[A-Za-z0-9_-]{16,256}"));
    let ask = async {
        let port = guacamole_port(merged)?;
        let path = merged["guacamole"]["url_path"].as_str()?;
        let path = path.trim_end_matches('/');
        let host = merged["network"]["loopback"].as_str()?;
        if user.is_empty()
            || password.is_empty()
            || !PATH.is_match(path)
            || !LOOPBACK.is_match(host)
        {
            return None;
        }
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let reply = http::Request::new("POST", format!("http://{host}:{port}{path}/api/tokens"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(format!(
                "username={}&password={}",
                quote(user),
                quote(password)
            ))
            .timeout(timeout_s as f64)
            .send()
            .await
            .ok()
            .filter(|reply| reply.status == 200)?;
        let token = reply.json().await.ok()?["authToken"].as_str()?.to_owned();
        TOKEN.is_match(&token).then_some(token)
    };
    ask.await.unwrap_or_default()
}

// ---- the pages -------------------------------------------------------------------------------

/// The on-screen keyboard module with this machine's sizes and key repeat.
fn osk_js(cfg: &AppConfig) -> String {
    let defaults = json!({"dvh": cfg.osk_dvh, "px": cfg.osk_px, "repeat": cfg.repeat_ms, "floatAt": cfg.phone_max});
    OSK_JS
        .replace("__MIOS_OSK_DEFAULTS__", &py::dumps(&defaults))
        .replace("__MIOS_OSK_CSS__", &py::dumps(&json!(OSK_CSS)))
}

/// `html.escape(text)`
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// [colors].bg and .fg as CSS variables, for a page whose shared glass is missing.
fn palette_vars(merged: &Value) -> String {
    static COLOR: LazyLock<Regex> =
        LazyLock::new(|| whole("#[0-9A-Fa-f]{6}(?:[0-9A-Fa-f]{2})?|#[0-9A-Fa-f]{3}"));
    [("bg", "#282262"), ("fg", "#E7DFD3")]
        .into_iter()
        .map(|(key, default)| {
            (
                key,
                merged["colors"]
                    .get(key)
                    .map_or(Some(default), Value::as_str),
            )
        })
        .filter_map(|(key, colour)| Some((key, colour.filter(|c| COLOR.is_match(c))?)))
        .map(|(key, colour)| format!("--{key}:{colour};"))
        .collect()
}

/// The glass' frost is in device pixels, as on the Portal home.
const DEVICE_PX: &str = r#"<script>document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");</script>"#;

const CONTROLS: &str = concat!(
    r#"" aria-label="Desktop toolbar">"#,
    r#"<button type="button" id="handle" aria-label="Show the toolbar" aria-expanded="true">&#8943;</button>"#,
    r##"<a id="back" href="/#/desktops" aria-label="Back to Remote desktops">&#8249; Back</a>"##,
    r#"<div class="grp"><button type="button" id="keys" aria-label="Keyboard" aria-haspopup="menu" aria-expanded="false" aria-pressed="false">Keyboard</button>"#,
    r#"<div id="kmenu" class="menu" role="menu" hidden>"#,
    r#"<button type="button" role="menuitem" id="oskbtn">Glass keyboard</button>"#,
    r#"<button type="button" role="menuitem" id="devbtn">Device keyboard</button></div></div>"#,
    r#"<button type="button" id="mode" aria-label="Touch mode"></button>"#,
    r#"<button type="button" id="morebtn" aria-expanded="false" aria-controls="more">More</button>"#,
    r#"<div id="more" class="menu" role="group" aria-label="More">"#,
    r#"<button type="button" id="filesbtn" aria-label="Upload files">Files</button>"#,
    r#"<button type="button" id="menu" aria-label="Guacamole menu: clipboard, files to download, input">Menu</button>"#,
    r#"<button type="button" id="again" aria-label="Reconnect">Reconnect</button>"#,
    r#"<button type="button" id="layout" aria-pressed="false">Fill screen (crop)</button>"#,
    r#"<button type="button" id="full" hidden>Full screen</button></div>"#,
    r#"<span id="mic" hidden role="status">"#,
);
const FIELDS: &str = concat!(
    r#" Microphone</span></nav>"#,
    r#"<textarea id="kbd" autocapitalize="off" autocomplete="off" autocorrect="off" spellcheck="false" aria-label="Type into the desktop"></textarea>"#,
    r#"<input type="file" id="files" multiple>"#,
    r#"<script src="/portal/osk.js"></script>"#,
);

/// What every page here is drawn with.
struct Page {
    merged: Value,
    cfg: AppConfig,
    /// `portal_assets::pwa_head`, `portal_glass::glass_head` and `portal_glass::theme_attr`.
    pwa: String,
    glass: String,
    theme: String,
}

impl Page {
    /// Reads configuration files: not for the async threads.
    fn read(app: &Arc<App>) -> Page {
        let merged = portal_home::merged(app);
        Page {
            cfg: AppConfig::read(app, &merged),
            pwa: portal_assets::pwa_head(app, None),
            glass: portal_glass::glass_head(app, Some(&merged)),
            theme: portal_glass::theme_attr(app, &merged),
            merged,
        }
    }

    /// The page up to its own style; `viewport` is added to the viewport's settings.
    fn head(&self, title: &str, viewport: &str) -> String {
        let theme = if self.theme == "light" {
            "light"
        } else {
            "dark"
        };
        format!(
            "<!DOCTYPE html>\n<html lang=\"en\" data-theme=\"{theme}\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover{viewport}\">\
             <title>{}</title>{}{}<style>",
            escape(title),
            self.pwa,
            self.glass
        )
    }

    /// The desktop edge to edge: the stream fitted to the screen, a status line until the first picture, the toolbar
    /// and the glass keyboard. With `open`, the view-only tile instead: no controls, no input, and a click asks the
    /// framing page to open that address. `parents`, for ?own=1: the Portals that may show the page on top of theirs.
    fn desktop(
        &self,
        src: &str,
        signed_in: bool,
        open: Option<&str>,
        parents: Option<&[String]>,
    ) -> String {
        let cfg = &self.cfg;
        let title = format!("{} desktop", cfg.short_name);
        let data = py::dumps(&json!({
            "src": src,
            "maxW": cfg.max_width,
            "maxH": cfg.max_height,
            "hideMs": cfg.toolbar_hide_ms,
            "mode": cfg.touch_mode,
            "reconnectS": cfg.reconnect_s,
            "firstFrameS": cfg.first_frame_s,
            "phoneMax": cfg.phone_max,
            "shortAt": cfg.short_at,
            "signedIn": signed_in,
            "embed": open.is_some(),
            "own": parents.is_some(),
            "parents": parents.unwrap_or_default(),
            // Nothing proves yet that a machine really takes the asked size, so the page never claims it.
            "adaptiveDisplay": false,
            "open": open.unwrap_or_default(),
        }))
        .replace('<', "\\u003c");
        let (body, frame, controls, script) = if open.is_some() {
            (
                "<body data-embed>",
                r#""autoplay""#,
                String::new(),
                EMBED_JS,
            )
        } else {
            (
                "<body>",
                r#""clipboard-read; clipboard-write; fullscreen; keyboard-map; microphone; autoplay" allowfullscreen"#,
                format!(
                    r#"<nav id="bar" data-place="{}{CONTROLS}{MIC_ACTIVE_GLYPH}{FIELDS}"#,
                    cfg.toolbar
                ),
                CONTROLS_JS,
            )
        };
        format!(
            "{}:root{{{}}}{PAGE_CSS}</style></head>{body}<div id=\"view\">\
             <iframe id=\"stream\" title=\"{}\" allow={frame}></iframe></div>\
             <div id=\"state\" role=\"status\" aria-live=\"polite\" hidden><p id=\"statetext\"></p>\
             <button type=\"button\" id=\"retry\" hidden>Retry</button></div>{controls}\
             <script type=\"application/json\" id=\"cfg\">{data}</script>\
             <script>(function(){{\"use strict\";\n{FIT_JS}\n{KEYS_JS}\n{STAGE_JS}\n{GUAC_JS}{PAGE_JS}{script}}})();</script></body></html>",
            self.head(&title, ", interactive-widget=resizes-visual"),
            palette_vars(&self.merged),
            escape(&title),
        )
    }

    /// One big button for each of this machine's connections, as (label, address), and Guacamole's own page for the
    /// browsers that cannot use them.
    fn picker(&self, rows: &[(String, String)], fallback: &str) -> String {
        let title = escape(&format!("{} desktops", self.cfg.short_name));
        let mut body: String = rows
            .iter()
            .map(|(label, href)| {
                let (label, href) = (escape(label), escape(href));
                format!(r#"<li><a class="go mios-glass" href="{href}">{label}</a></li>"#)
            })
            .collect();
        body = if body.is_empty() {
            r#"<p class="none mios-glass">No desktop on this machine opens in the browser right now.</p>"#.into()
        } else {
            format!("<ul>{body}</ul>")
        };
        let other = if fallback.is_empty() {
            String::new()
        } else {
            format!(
                r#"<a href="{}">Guacamole in the browser</a>"#,
                escape(fallback)
            )
        };
        format!(
            "{}:root{{{}}}{PICKER_CSS}</style></head><body><main><h1>{title}</h1>\
             <p class=\"sub\">Each opens full screen in this browser, with the toolbar and the glass keyboard.</p>{body}\
             <nav class=\"alt\" aria-label=\"Other ways\">{other}<a href=\"/#/desktops\">Remote desktops</a></nav></main>\
             {DEVICE_PX}</body></html>",
            self.head(&format!("{} desktops", self.cfg.short_name), ""),
            palette_vars(&self.merged),
        )
    }

    /// A page with nothing to show: a state pill (`tone` "bad" or "off"), the reason, and the way back.
    fn message(
        &self,
        status: StatusCode,
        title: &str,
        text: &str,
        state: &str,
        tone: &str,
    ) -> Response {
        let page = format!(
            "{}{}</style></head><body class=\"mh-msg\"><main class=\"mios-glass\"><div class=\"brand\">Mi<b>OS</b></div>\
             <span class=\"mh-pill {tone}\">{}</span><h1>{}</h1><p>{}</p>\
             <div class=\"row\"><a class=\"btn primary\" href=\"/#/desktops\">Remote desktops</a></div></main>{DEVICE_PX}</body></html>",
            self.head(title, ""),
            portal_assets::PAGE_CSS,
            escape(state),
            escape(title),
            escape(text),
        );
        (status, [(header::CACHE_CONTROL, "no-store")], Html(page)).into_response()
    }

    /// None for the owner. A login database that gave no answer is asked again later; everyone else is refused.
    fn refusal(&self, owner: Option<bool>) -> Option<Response> {
        match owner {
            Some(true) => None,
            Some(false) => Some(self.message(
                StatusCode::FORBIDDEN,
                "Owner only",
                NOT_FOR_YOU,
                "Not for this account",
                "bad",
            )),
            None => Some(self.message(
                StatusCode::SERVICE_UNAVAILABLE,
                "Try again in a moment",
                NO_ANSWER,
                "No answer",
                "off",
            )),
        }
    }
}

/// The connections of this machine's Guacamole that open full screen, as (label, /portal/desktop?c= address).
fn picker_rows(
    merged: &Value,
    bindings: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let mut bindings: Vec<_> = bindings.into_iter().collect();
    bindings.sort();
    bindings
        .into_iter()
        .filter_map(|(id, source)| {
            let cid = STANDARD.encode(format!("{id}\0c\0{source}"));
            stream_src(merged, &cid)?;
            Some((id, format!("/portal/desktop?c={}", quote(&cid))))
        })
        .collect()
}

// ---- routes ----------------------------------------------------------------------------------

/// Whether this is the owner's own session. Another person, an administrator who is not the owner, a tailnet identity or
/// a caller key: false. None when the login database gives no answer.
async fn owner_signed_in(app: &Arc<App>, request: &Parts) -> Option<bool> {
    let session = auth::signed_in(app, request).await?;
    Some(session["uid"].as_u64() == Some(auth::OWNER_UID.into()))
}

fn sent(headers: &HeaderMap, name: &str, value: &str) -> bool {
    headers.get(name).is_some_and(|given| given == value)
}

/// ?embed=1 counts only in a frame of this same origin; anything else gets the full page.
fn embedded(headers: &HeaderMap, embed: &str) -> bool {
    embed == "1"
        && sent(headers, "sec-fetch-dest", "iframe")
        && sent(headers, "sec-fetch-site", "same-origin")
}

/// Whether the page may open for this request. Another site may link here but not open a connection by itself: one may
/// disconnect the person at the machine, which the Remote desktops page asks about first. Typed, bookmarked or from the
/// Home Screen is "none". `mine`, this machine's own private desktop, disconnects nobody, so another machine of the
/// tailnet may open that one.
fn may_open(headers: &HeaderMap, mine: bool) -> bool {
    let from = |site| sent(headers, "sec-fetch-site", site);
    !headers.contains_key("sec-fetch-site")
        || from("none")
        || from("same-origin")
        || mine && from("same-site")
}

fn see_other(to: &'static str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response()
}

async fn off_thread<T: Send + 'static>(
    app: &Arc<App>,
    work: impl FnOnce(&Arc<App>) -> T + Send + 'static,
) -> Result<T, StatusCode> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || work(&app))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn portal_osk_js(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let body = off_thread(&app, |app| {
        osk_js(&AppConfig::read(app, &portal_home::merged(app)))
    })
    .await?;
    Ok(script(&headers, body))
}

/// The script, or 304 when the browser's copy is this one.
fn script(headers: &HeaderMap, body: String) -> Response {
    let digest: String = Sha256::digest(&body)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();
    let tag = format!("\"{digest}\"");
    if sent(headers, "if-none-match", &tag) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag)]).into_response();
    }
    let kind = "text/javascript; charset=utf-8".to_owned();
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::ETAG, tag),
        (header::CACHE_CONTROL, "no-cache".to_owned()),
    ];
    (headers, body).into_response()
}

async fn portal_desktop(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    request: Parts,
) -> Result<Response, StatusCode> {
    if !portal::portal_authed(&app, &request) {
        return Ok(see_other("/login"));
    }
    let asked = |key: &str| query.get(key).map_or("", String::as_str);
    let (headers, cid) = (&request.headers, asked("c"));
    let mine = asked("own") == "1" && cid.is_empty();
    if !may_open(headers, mine) {
        return Ok(see_other("/#/desktops"));
    }
    let page = off_thread(&app, Page::read).await?;
    let embed = embedded(headers, asked("embed"));
    let wanted = if mine {
        Wanted::Own(portal_home::desktop_place(&app, &page.merged).await)
    } else {
        Wanted::Named(cid)
    };
    let owner = owner_signed_in(&app, &request);
    Ok(answer(&app, &page, wanted, embed, owner, "/run").await)
}

enum Wanted<'a> {
    /// A connection by its id, or the list of them for "".
    Named(&'a str),
    /// This machine's own MiOS desktop, which the mesh's other Portals open on top of their page.
    Own(portal_home::Place),
}

/// The stream of the wanted connection, or the list of connections. The Portal signs in to Guacamole with the owner's
/// login, so everyone but the owner is refused before a token is asked for.
async fn answer(
    app: &Arc<App>,
    page: &Page,
    wanted: Wanted<'_>,
    embed: bool,
    owner: impl Future<Output = Option<bool>>,
    runtime_root: &str,
) -> Response {
    let merged = &page.merged;
    let private = [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    let nowhere = || {
        let (title, state) = ("No browser stream", "Not here");
        page.message(StatusCode::NOT_FOUND, title, NO_STREAM, state, "off")
    };
    let (cid, parents) = match wanted {
        Wanted::Named(cid) => (cid.to_owned(), None),
        Wanted::Own(place) => {
            let bindings = guacamole_bindings(app, merged, runtime_root);
            let Some((id, source)) = guacamole_own_binding(&bindings, &place.names) else {
                return nowhere();
            };
            let cid = STANDARD.encode(format!("{id}\0c\0{source}"));
            (cid, Some(place.parents))
        }
    };
    if cid.is_empty() {
        if let Some(refusal) = page.refusal(owner.await) {
            return refusal;
        }
        // Any well-formed id gives the address of Guacamole's own page.
        let home = stream_src(merged, "eABjAHg=").unwrap_or_default();
        let fallback = home.split('#').next().unwrap_or_default();
        let rows = picker_rows(merged, guacamole_bindings(app, merged, runtime_root));
        return (private, Html(page.picker(&rows, fallback))).into_response();
    }
    let Some(mut src) = stream_src(merged, &cid) else {
        return nowhere();
    };
    if let Some(refusal) = page.refusal(owner.await) {
        return refusal;
    }
    let login = app.part::<portal::Portal>();
    let timeout = page.cfg.sign_in_timeout_s;
    let token = guacamole_token(merged, &login.user, &login.password, timeout).await;
    if !token.is_empty() {
        src.push_str("?token=");
        src.push_str(&token);
    }
    let open = embed.then(|| format!("/portal/desktop?c={}", quote(&cid)));
    let signed_in = !token.is_empty();
    let html = page.desktop(&src, signed_in, open.as_deref(), parents.as_deref());
    // Only the mesh's own Portals, by name, and only around the machine's own desktop.
    let framing = parents
        .unwrap_or_default()
        .iter()
        .fold("frame-ancestors 'self'".to_owned(), |policy, parent| {
            policy + " " + parent
        });
    let framing = [(header::CONTENT_SECURITY_POLICY, framing)];
    (private, framing, Html(html)).into_response()
}

/// GET /portal/desktop and GET /portal/osk.js.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/portal/osk.js", get(portal_osk_js))
        .route("/portal/desktop", get(portal_desktop))
}

// ---- styles and scripts ----------------------------------------------------------------------

/// fit: the frame's CSS size for a w x h CSS px canvas at dpr, capped to maxW x maxH device px (0 = no limit), then
/// scaled uniformly back up to cover the canvas and centred: never stretched, whatever the rotation. Then where the
/// canvas lies on a phone, how the desktop's own picture fills it, and whether the page starts without its controls.
const FIT_JS: &str = r##"function fit(w,h,dpr,maxW,maxH){
  var s=1;
  if(maxW>0&&w*dpr>maxW)s=Math.min(s,maxW/(w*dpr));
  if(maxH>0&&h*dpr>maxH)s=Math.min(s,maxH/(h*dpr));
  var width=Math.max(1,Math.floor(w*s)),height=Math.max(1,Math.floor(h*s)),scale=Math.max(w/width,h/height);
  return {width:width,height:height,scale:scale,left:(w-width*scale)/2,top:(h-height*scale)/2,pixels:[Math.round(width*dpr),Math.round(height*dpr)]};
}
function canvasSize(cw,ch,iw,ih,vv,lastW,lastH){
  var w=cw||iw,h=ch||ih;
  if(vv&&vv.scale===1){if(vv.width>0)w=Math.min(w,Math.floor(vv.width));if(vv.height>0)h=Math.min(h,Math.floor(vv.height));}
  else if(vv&&vv.scale>0&&lastW>0&&lastH>0){w=lastW;h=lastH;}
  return {w:w,h:h};
}
// iOS can pan the layout viewport when the native keyboard opens. Keep the
// fitted frame inside the actual visible rectangle without chasing pinch zoom.
function canvasOrigin(cw,ch,c,vv,lastX,lastY){
  if(!vv)return {x:0,y:0};
  if(vv.scale!==1)return {x:lastX||0,y:lastY||0};
  var x=Number.isFinite(vv.offsetLeft)?vv.offsetLeft:0,y=Number.isFinite(vv.offsetTop)?vv.offsetTop:0;
  return {x:Math.max(0,Math.min(x,Math.max(0,cw-c.w))),y:Math.max(0,Math.min(y,Math.max(0,ch-c.h)))};
}
// Display geometry is based on the framebuffer Guacamole actually reports, not the requested viewport.
function displayLayout(vw,vh,rw,rh){
  if(![vw,vh,rw,rh].every(function(n){return Number.isFinite(n)&&n>0;}))return null;
  var fitScale=Math.min(vw/rw,vh/rh),fillScale=Math.max(vw/rw,vh/rh);
  return {fit:fitScale,fill:fillScale,matched:Math.abs(vw-rw*fitScale)<=2&&Math.abs(vh-rh*fitScale)<=2};
}
// Guacamole 1.6's ManagedClient properties own scale and scrolling, including pointer coordinates.
// Only an explicit Fill choice disables its default auto-fit. Never stretch either dimension.
function setGuacLayout(props,geometry,fill){
  if(!props||!geometry)return false;
  if(!fill){props.autoFit=true;return true;}
  if(!Number.isFinite(props.minScale)||!Number.isFinite(props.maxScale)||props.minScale<=0||props.maxScale<props.minScale){props.autoFit=true;return false;}
  props.autoFit=false;props.scale=Math.max(props.minScale,Math.min(geometry.fill,props.maxScale));
  return true;
}
function standaloneMode(w){
  return !!(w.navigator.standalone||w.matchMedia("(display-mode: fullscreen), (display-mode: standalone)").matches);
}
function immersiveDefault(installed,mobile){return !!(installed&&mobile);}
"##;

/// The keysym Guacamole sends for a typed character: Latin-1 as itself, any other code point as 0x01000000 + it.
const KEYS_JS: &str = r##"function keysymOf(ch){
  var c=ch.codePointAt(0);
  if(ch==="\n"||ch==="\r")return 0xFF0D;
  if(ch==="\t")return 0xFF09;
  if(c>=0x20&&c<=0x7E||c>=0xA0&&c<=0xFF)return c;
  return 0x01000000|c;
}
function nextMode(mode){return mode==="direct"?"touchpad":"direct";}"##;

/// stageOf: how far the stream has come and what to tell the person when it fails, from what the page can see: loaded
/// (the frame's page arrived), login (Guacamole shows its own login form), asks (the machine asks for its own user name
/// or password), found (its client is there), state (its
/// connection state), drawn (its display has a picture), ms (since the frame was asked for), limit (ms).
const STAGE_JS: &str = r##"function stageOf(s){
  var bad={CLIENT_ERROR:"The desktop refused the connection.",TUNNEL_ERROR:"The connection to the desktop was lost.",DISCONNECTED:"The desktop disconnected."};
  if(s.found&&bad[s.state])return {stage:"tunnel",fail:true,text:bad[s.state]};
  if(s.found&&s.drawn)return {stage:"ok",fail:false,text:""};
  if(s.asks)return {stage:"prompt",fail:false,text:""};
  if(s.login)return {stage:"sign-in",fail:true,text:"The Portal could not sign you in to the desktop stream."};
  if(s.ms<s.limit)return {stage:!s.loaded?"page":!s.found?"client":"first-frame",fail:false,text:""};
  if(!s.loaded)return {stage:"page",fail:true,text:"The desktop stream did not load."};
  if(!s.found)return {stage:"client",fail:true,text:"The desktop stream did not start."};
  return {stage:"first-frame",fail:true,text:"The desktop has not sent a picture yet."};
}"##;

/// Guacamole's client inside the frame (same origin), found through AngularJS scopes, so a button here can type, switch
/// the mouse mode, open its menu or upload a file.
const GUAC_JS: &str = r##"function findGuac(w){
  try{var ng=w.angular;if(!ng)return null;
    var els=w.document.querySelectorAll("guac-client,.client-view,.client-main,.main,body");
    for(var i=0;i<els.length;i++){var s=ng.element(els[i]).scope();
      for(var d=0;s&&d<12;d++,s=s.$parent){var c=s.client;
        if(c&&c.client&&typeof c.client.sendKeyEvent==="function")return {managed:c,scope:s,ng:ng,doc:w.document};}}
  }catch(e){}
  return null;
}"##;

/// Every size, radius, font, mix and motion is a variable of `portal_glass::glass_head`; no literal size, blur or colour
/// is written here, nor in the keyboard's or the picker's style.
const PAGE_CSS: &str = concat!(
    ":root{color-scheme:dark}",
    // Raised glass adds the web page tint over busy frames and keeps the stream itself unmodified.
    "html,body{margin:0;height:100%;overflow:hidden;overscroll-behavior:none;background:var(--bg);color:var(--fg);",
    "font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);-webkit-text-size-adjust:100%;touch-action:none}",
    "#view{position:fixed;left:0;top:0;width:100vw;height:100vh;height:100dvh;overflow:hidden;background:var(--bg)}",
    "body.osk-docked #view{height:calc(100vh - var(--mios-osk-h));height:calc(100dvh - var(--mios-osk-h))}",
    "@media (display-mode: standalone),(display-mode: fullscreen){#view{height:100vh;height:100lvh}",
    "body.osk-docked #view{height:calc(100lvh - var(--mios-osk-h))}}",
    "#stream{position:absolute;left:0;top:0;width:100%;height:100%;border:0;display:block;transform-origin:0 0;background:var(--bg)}",
    "#state{position:fixed;z-index:3;left:50%;top:50%;transform:translate(-50%,-50%);max-width:calc(100vw - 2 * var(--mh-sp-10));box-sizing:border-box;",
    "padding:var(--mh-sp-8) var(--mh-sp-9);border-radius:var(--mh-rad);text-align:center;background:var(--mh-raised);box-shadow:var(--mh-g-edge);",
    "color:var(--c-text);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}",
    "#state[hidden]{display:none}#state p{margin:0 0 var(--mh-sp-5)}#state[data-fail=false] p{margin:0}",
    "#retry{all:unset;cursor:pointer;padding:var(--mh-sp-4) var(--mh-sp-9);border-radius:var(--mh-pill);background:var(--c-text);color:var(--c-page);font-weight:600}",
    "#retry[hidden]{display:none}",
    // The toolbar: glass capsules that wrap inside the safe area; on a phone or a short screen the rarer buttons fold
    // into the More menu (body[data-wide] is set from [portal.home].phone_max_px and [theme.portal_style].short_at_px).
    "#bar{position:fixed;z-index:5;display:flex;flex-wrap:wrap;align-items:flex-start;gap:var(--mh-sp-3);",
    "max-width:calc(var(--mios-visible-width,100vw) - var(--mios-safe-left,env(safe-area-inset-left)) - var(--mios-safe-right,env(safe-area-inset-right)) - 2 * var(--mh-sp-3));",
    "top:calc(var(--mios-view-y,0px) + var(--mios-safe-top,env(safe-area-inset-top)) + var(--mh-sp-3));",
    "left:calc(var(--mios-view-x,0px) + var(--mios-safe-left,env(safe-area-inset-left)) + var(--mh-sp-3))}",
    "body[data-wide] #bar[data-place=top-center]{left:calc(var(--mios-view-x,0px) + var(--mios-visible-width,100vw) / 2);transform:translateX(-50%)}",
    "#bar.hide>:not(#handle){display:none}#bar.hide #handle{opacity:var(--mh-fold-opacity)}",
    "@media (prefers-reduced-motion: no-preference){#bar #handle{transition:opacity var(--mh-motion)}}",
    "#bar a,#bar button{all:unset;cursor:pointer;min-width:var(--mh-row);height:var(--mh-row);padding:0 var(--mh-sp-5);border-radius:var(--mh-pill);box-sizing:border-box;",
    "display:flex;align-items:center;justify-content:center;white-space:nowrap;background:var(--mh-raised);box-shadow:var(--mh-g-edge);",
    "color:var(--c-text);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}",
    "@media (pointer: coarse){#bar a,#bar button{min-width:var(--mh-touch);height:var(--mh-touch)}}",
    "#bar [hidden]{display:none}#bar [aria-pressed=true],#bar [aria-expanded=true]:not(#handle){outline:var(--mh-focus) solid var(--c-link)}",
    "#bar a:focus-visible,#bar button:focus-visible{outline:var(--mh-focus) solid var(--c-link)}",
    ".grp{position:relative;display:flex}",
    ".menu{position:absolute;z-index:6;top:calc(100% + var(--mh-sp-3));left:0;display:flex;flex-direction:column;gap:var(--mh-sp-2);",
    "min-width:var(--mh-menu-width);max-height:min(var(--mh-popover-max),var(--mios-menu-space,var(--mh-popover-max)));overflow:auto;box-sizing:border-box;padding:var(--mh-sp-3);border-radius:var(--mh-rad);",
    "background:var(--mh-raised);box-shadow:var(--mh-g-edge),var(--mh-elevation);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}",
    "body:not([data-wide]) #bar .menu[data-menu-overlay]{position:fixed;top:calc(var(--mios-view-y,0px) + var(--mios-safe-top,env(safe-area-inset-top)) + var(--mh-sp-3));",
    "left:calc(var(--mios-view-x,0px) + var(--mios-safe-left,env(safe-area-inset-left)) + var(--mh-sp-3));",
    "max-width:calc(var(--mios-visible-width,100vw) - var(--mios-safe-left,env(safe-area-inset-left)) - var(--mios-safe-right,env(safe-area-inset-right)) - 2 * var(--mh-sp-3))}",
    ".menu[hidden]{display:none}#bar .menu button{justify-content:flex-start;background:var(--mh-hover);box-shadow:none;-webkit-backdrop-filter:none;backdrop-filter:none}",
    "#more{display:none}#more.open{display:flex}body[data-wide] #more{display:contents}body[data-wide] #morebtn{display:none}",
    // Unfolded into the bar on a wide screen, the More buttons are bar buttons again (the same glass capsule).
    "body[data-wide] #bar #more button{background:var(--mh-raised);box-shadow:var(--mh-g-edge);",
    "-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}",
    "#mic{color:var(--c-bad);align-self:center;padding:0 var(--mh-sp-4)}",
    "#mic svg{width:var(--mh-fs-icon);height:var(--mh-fs-icon);vertical-align:middle}",
    "#kbd{position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;border:0;padding:0;font-size:var(--mh-fs-lg)}",
    "#files{display:none}",
    // View-only embed (a live tile on another Portal page of this origin): the stream only, no input reaches it, and a
    // small glass pill until the first picture.
    "body[data-embed]{cursor:pointer}body[data-embed] #stream{pointer-events:none}body[data-embed] #retry{display:none}",
    "body[data-embed] #state{left:var(--mh-sp-4);top:auto;bottom:var(--mh-sp-4);transform:none;max-width:calc(100% - 2 * var(--mh-sp-4));",
    "padding:var(--mh-sp-2) var(--mh-sp-5);border-radius:var(--mh-pill);font-size:var(--mh-fs-xs);text-align:start}",
    "body[data-embed] #state p{margin:0}",
);

/// What both modes run: fit the stream, say what is happening until the first picture, reconnect.
const PAGE_JS: &str = r##"
var cfg=JSON.parse(document.getElementById("cfg").textContent),$=function(id){return document.getElementById(id);},
    f=$("stream"),view=$("view"),state=$("state"),kbd=$("kbd"),raf=0,last="",lastW=0,lastH=0,lastX=0,lastY=0,lastRemote="",asked=Date.now(),loaded=false,done=false,
    onReady=function(){},onFit=function(){},onRemote=function(){},onFrame=function(){};
function store(k,v){try{if(v===undefined)return localStorage.getItem(k);localStorage.setItem(k,v);}catch(e){return null;}}
// The glass' frost is in device pixels, as the desktop and the Portal home draw it (--mh-device-px, set on each fit).
// The canvas is the whole screen (100dvh in a tab, 100lvh as a Home Screen app) less a docked glass keyboard; the frame
// is out of flow, so its size never feeds back into what is measured. A device keyboard reduces the visual viewport. A pinch keeps the last canvas.
function nudgeFrame(){if(cfg.embed)return;try{var w=f.contentWindow;if(loaded&&w&&w.Event)w.dispatchEvent(new w.Event("resize"));}catch(e){}}
function size(){raf=0;
  var cw=view.clientWidth||window.innerWidth,ch=view.clientHeight||window.innerHeight;
  var c=canvasSize(cw,ch,window.innerWidth,window.innerHeight,window.visualViewport,lastW,lastH),w=c.w,h=c.h;
  var origin=canvasOrigin(cw,ch,c,window.visualViewport,lastX,lastY);
  if(document.body.classList.contains("osk-docked")&&(!window.visualViewport||window.visualViewport.scale===1)){
    var panel=document.querySelector(".mios-osk:not([hidden])");
    if(panel)h=Math.min(h,Math.max(1,Math.floor(panel.getBoundingClientRect().top-origin.y)));
  }
  if(w<1||h<1)return;
  lastW=w;lastH=h;lastX=origin.x;lastY=origin.y;
  var dpr=window.devicePixelRatio||1,r=fit(w,h,dpr,cfg.maxW,cfg.maxH),key=w+"x"+h+"@"+dpr+"@"+origin.x+","+origin.y;
  if(key===last)return;last=key;
  document.documentElement.style.setProperty("--mh-device-px",1/dpr+"px");
  document.documentElement.style.setProperty("--mios-view-x",origin.x+"px");
  document.documentElement.style.setProperty("--mios-view-y",origin.y+"px");
  document.documentElement.style.setProperty("--mios-visible-width",w+"px");
  f.style.width=r.width+"px";f.style.height=r.height+"px";f.style.left=(origin.x+r.left)+"px";f.style.top=(origin.y+r.top)+"px";
  f.style.transform=r.scale===1?"":"scale("+r.scale+")";
  f.setAttribute("data-pixels",r.pixels.join("x"));onFit();nudgeFrame();}
function later(){if(!raf)raf=requestAnimationFrame(size);}
window.addEventListener("resize",later);
if(window.visualViewport){window.visualViewport.addEventListener("resize",later);window.visualViewport.addEventListener("scroll",later);}
if(typeof ResizeObserver==="function")new ResizeObserver(later).observe(view);
window.addEventListener("pageshow",later);
window.addEventListener("orientationchange",function(){later();setTimeout(later,250);setTimeout(later,700);});
if(screen.orientation&&screen.orientation.addEventListener)screen.orientation.addEventListener("change",later);
size();
// The status: what is happening until the first picture, and what failed with a Retry, never a blank page.
function show(text,fail){state.hidden=!text;$("statetext").textContent=text;$("retry").hidden=!fail;state.setAttribute("data-fail",String(!!fail));}
show(cfg.signedIn?"Connecting to the desktop\u2026":"",false);
function guac(){return findGuac(f.contentWindow);}
function look(){var g=guac(),d=null,login=false,remote="";
  try{login=!!f.contentWindow.document.querySelector(".login-ui input[type=password], .login-ui .login-fields");}catch(e){}
  try{d=g&&g.managed.client.getDisplay();if(d)remote=d.getWidth()+"x"+d.getHeight();}catch(e){d=null;}
  // The machine asks for its own user name or password in Guacamole's form: the wait for the first picture starts after it.
  var asks=!!(g&&g.managed.requiredParameters);if(asks)asked=Date.now();
  return {loaded:loaded,login:login&&!g,asks:asks,found:!!g,state:g&&g.managed.clientState?g.managed.clientState.connectionState:"",
          drawn:painted(d),remote:remote,ms:Date.now()-asked,limit:cfg.firstFrameS*1000};}
// A size alone is not a picture: Guacamole's layers start transparent, so only a painted pixel counts (a black desktop
// is opaque black, still a picture). The layer is sampled small, through a canvas of this page (same origin).
var probe=document.createElement("canvas");probe.width=probe.height=24;
function painted(d){try{if(!d||!(d.getWidth()>0&&d.getHeight()>0))return false;
  var c=d.getDefaultLayer().getCanvas();if(!c||!c.width||!c.height)return false;
  var x=probe.getContext("2d");x.clearRect(0,0,24,24);x.drawImage(c,0,0,24,24);
  var p=x.getImageData(0,0,24,24).data;for(var i=3;i<p.length;i+=4)if(p[i])return true;}catch(e){}
  return false;}
setInterval(function(){var sample=look(),st=stageOf(sample);document.body.setAttribute("data-stage",st.stage);
  if(st.stage==="ok"){
    if(sample.remote!==lastRemote){lastRemote=sample.remote;later();nudgeFrame();onRemote();}
    if(!state.hidden)show("",false);
    if(!done){done=true;onReady();}onFrame();return;}
  if(st.fail)show(st.text,true);else if(st.stage==="prompt"&&!state.hidden)show("",false);},250);
f.addEventListener("load",function(){loaded=true;lastRemote="";later();nudgeFrame();});
// A pinch is the desktop's own (touchpad mode zooms the picture): the phone must not zoom the page around it, which would
// push the toolbar off the screen. Safari's gesture events do that; other browsers have none.
function holdPage(d){try{["gesturestart","gesturechange"].forEach(function(n){d.addEventListener(n,function(e){e.preventDefault();},{passive:false});});}catch(e){}}
// Safari also zooms the page to a focused field smaller than this size, and stays zoomed.
// Guacamole's tab with other open connections would cover the bottom corner.
function bigFields(d){try{var s=d.createElement("style");s.textContent="input,textarea,select{font-size:"+
  getComputedStyle(document.documentElement).getPropertyValue("--mh-fs-lg")+"!important}.client-panel{display:none!important}";d.head.appendChild(s);}catch(e){}}
if(!cfg.embed){holdPage(document);f.addEventListener("load",function(){holdPage(f.contentDocument);bigFields(f.contentDocument);});}
f.src=cfg.src;
// Reconnect: a fresh page asks for a fresh sign-in; it happens by itself when the network returns or the app comes back
// and the connection has ended.
function again(){location.reload();}
$("retry").addEventListener("click",again);
function ended(){var s=look();return s.found&&/^(DISCONNECTED|CLIENT_ERROR|TUNNEL_ERROR)$/.test(s.state);}
window.addEventListener("online",function(){if(ended())again();});
document.addEventListener("visibilitychange",function(){if(document.visibilityState==="visible"){later();if(ended())again();}});
if(cfg.reconnectS>0)setInterval(function(){if(document.visibilityState==="visible"&&navigator.onLine!==false&&ended())again();},cfg.reconnectS*1000);
"##;

/// The view-only tile: nothing reaches the desktop, and a click asks the framing page (same origin only) to open it.
const EMBED_JS: &str = r##"
view.inert=true;f.tabIndex=-1;
document.addEventListener("click",function(){try{if(window.parent!==window)window.parent.postMessage({type:"mios-desktop-open",href:cfg.open},location.origin);}catch(e){}});
"##;

/// The full page's toolbar, two keyboards, touch mode, files, Guacamole's menu, full screen and microphone light.
const CONTROLS_JS: &str = r##"
var bar=$("bar"),full=$("full");
var phone=window.MiosOsk&&window.MiosOsk.mobile?window.MiosOsk.mobile(window):
  window.matchMedia("(pointer:coarse)").matches&&Math.min(window.innerWidth,window.innerHeight)<=cfg.phoneMax,
    // Shown on top of another machine's Portal (?own=1): that page is the whole screen, so a phone starts as an installed app does.
    covering=cfg.own&&window.parent!==window,installed=standaloneMode(window)||covering&&phone,
    immersive=immersiveDefault(installed,phone);
// Wide: a screen wider than a phone and taller than a short one shows every button; otherwise the rarer ones fold into More.
function wide(){var on=window.innerWidth>cfg.phoneMax&&window.innerHeight>cfg.shortAt;
  if(on)document.body.setAttribute("data-wide","");else document.body.removeAttribute("data-wide");}
window.addEventListener("resize",wide);wide();
// Keep expanded controls scrollable inside the measured visible canvas.
// If there is not one handle-height below the button in a cramped phone
// orientation, use an overlay from the safe top rather than an offscreen menu.
function fitMenus(){
  var bottom=lastY+lastH,minimum=$("handle").getBoundingClientRect().height;
  ["kmenu","more"].forEach(function(id){
    var m=$(id),open=id==="kmenu"?!m.hidden:m.classList.contains("open");
    if(!open)return;
    m.removeAttribute("data-menu-overlay");
    var available=bottom-m.getBoundingClientRect().top;
    if(available<minimum&&!document.body.hasAttribute("data-wide")){
      m.setAttribute("data-menu-overlay","");
      available=bottom-m.getBoundingClientRect().top;
    }
    m.style.setProperty("--mios-menu-space",Math.max(0,Math.floor(available))+"px");
  });
}
onFit=fitMenus;
function menus(except){[["kmenu","keys"],["more","morebtn"]].forEach(function(m){if(m[0]===except)return;
  var el=$(m[0]);if(m[0]==="more")el.classList.remove("open");else el.hidden=true;$(m[1]).setAttribute("aria-expanded","false");});}
// The toolbar folds to its handle after hideMs without a touch; the handle opens it again. An open menu keeps it up.
var timer=0;function wake(){bar.classList.remove("hide");$("handle").setAttribute("aria-expanded","true");clearTimeout(timer);
  timer=setTimeout(function(){if(!$("kmenu").hidden||$("more").classList.contains("open")){wake();return;}
    bar.classList.add("hide");$("handle").setAttribute("aria-expanded","false");},cfg.hideMs);}
bar.addEventListener("pointerdown",wake);$("handle").addEventListener("click",wake);wake();
document.addEventListener("pointerdown",function(e){if(!bar.contains(e.target))menus("");});
function apply(g){try{g.scope.$applyAsync();}catch(e){}}
// Guacamole sends the iframe's current viewport size itself. Observe the actual remote
// display aspect; the fixed software-capture profile may decline any resize. Do not claim
// adaptive resolution unless the reported frame really matches the viewport.
// On a phone the desktop has no bars even while the machine keeps another shape: it fills, and the pointer scrolls it.
var fillByDefault=installed&&phone,fillDisplay=fillByDefault,layoutChoice=fillByDefault;
function updateDisplayLayout(){
  var g=guac(),client=g&&g.managed&&g.managed.client;if(!client)return;
  try{
    var d=client.getDisplay(),props=g.managed.clientProperties,geometry=displayLayout(f.clientWidth,f.clientHeight,d.getWidth(),d.getHeight());
    if(!geometry||!props)return;
    document.body.setAttribute("data-display-aspect",geometry.matched?"matched":"letterboxed");
    var expected=(f.getAttribute("data-pixels")||"").split("x").map(Number),
      resolution=expected.length===2&&Math.abs(d.getWidth()-expected[0])<=2&&Math.abs(d.getHeight()-expected[1])<=2;
    document.body.setAttribute("data-display-resolution",resolution?"matched":"different");
    document.body.setAttribute("data-display-adaptive",cfg.adaptiveDisplay&&resolution?"confirmed":cfg.adaptiveDisplay?"pending":"unverified");
    if(layoutChoice){
      if(setGuacLayout(props,geometry,fillDisplay)){apply(g);if(!fillDisplay)layoutChoice=false;}
      else {props.autoFit=true;apply(g);if(!fillByDefault){fillDisplay=false;layoutChoice=false;}}
    }
    $("layout").textContent=fillDisplay?"Fit entire desktop":"Fill screen (crop)";
    $("layout").setAttribute("aria-pressed",String(fillDisplay));
    $("layout").title="Remote "+d.getWidth()+" x "+d.getHeight()+
      (cfg.adaptiveDisplay&&resolution?"; adaptive resolution confirmed":geometry.matched?"; viewport aspect matches":"; fixed or not yet resized");
  }catch(e){}
}
onRemote=updateDisplayLayout;
// Guacamole goes back to fitting by itself when it lays the desktop out again; a chosen fill stays.
onFrame=function(){if(!fillDisplay)return;var g=guac();if(g&&g.managed.clientProperties&&g.managed.clientProperties.autoFit)updateDisplayLayout();};
var priorFit=onFit;onFit=function(){priorFit();updateDisplayLayout();if(fillDisplay)setTimeout(updateDisplayLayout,300);};
$("layout").addEventListener("click",function(){fillDisplay=!fillDisplay;layoutChoice=true;menus("");updateDisplayLayout();});
// Touchpad: the finger moves the pointer, tap clicks, two fingers scroll, pinch zooms. Direct: the finger is the pointer,
// press and hold is the right click. Both are Guacamole's own touch handling; the choice is kept on this device.
var mode=store("mios.desktop.mode")||cfg.mode;
function showMode(){$("mode").textContent=mode==="direct"?"Direct touch":"Touchpad";
  var g=guac();if(g&&g.managed.clientProperties){g.managed.clientProperties.emulateAbsoluteMouse=(mode==="direct");apply(g);}}
// Only the interactive phone session starts with keys. A later rotation, redraw or
// reconnect must not undo an explicit choice made while the first frame loaded.
var choseKeys=false;
onReady=function(){
  showMode();updateDisplayLayout();
  if(!immersive&&!choseKeys&&osk&&window.MiosOsk.mobile&&window.MiosOsk.mobile(window))glassKeys(true);
};
$("mode").addEventListener("click",function(){mode=nextMode(mode);store("mios.desktop.mode",mode);showMode();});
// Keys reach the desktop as X11 keysyms through Guacamole's client: press(k) and release(k); send(k) is both.
function key(k,down){var g=guac();if(!g)return;g.managed.client.sendKeyEvent(down?1:0,k);}
function send(k){key(k,true);key(k,false);}
// The glass keyboard (/portal/osk.js): docked under the stream on a phone (the stream is fitted above it), floating on
// a tablet or computer; modifiers are held around the key it sends.
var osk=window.MiosOsk?window.MiosOsk.mount(document.body,{send:key,onAction:function(a){if(a==="device")deviceKeys(true);else glassKeys(false);},
  onLayout:function(o){document.documentElement.style.setProperty("--mios-osk-h",o.height+"px");
    if(o.visible&&o.docked)document.body.classList.add("osk-docked");else document.body.classList.remove("osk-docked");later();pressed();}}):null;
function pressed(){$("keys").setAttribute("aria-pressed",String(!!(osk&&osk.visible())||document.activeElement===kbd));}
function glassKeys(on){if(!osk)return;if(on){kbd.blur();osk.show();}else osk.hide();pressed();}
// The phone's own keyboard: a hidden field takes the typing and every character goes to the desktop as its keysym.
function deviceKeys(on){if(on){if(osk)osk.hide();kbd.value="";kbd.focus();}else kbd.blur();pressed();}
$("keys").addEventListener("click",function(){
  choseKeys=true;
  if((osk&&osk.visible())||document.activeElement===kbd){glassKeys(false);deviceKeys(false);menus("");return;}
  var m=$("kmenu"),open=m.hidden;menus("kmenu");m.hidden=!open;$("keys").setAttribute("aria-expanded",String(open));fitMenus();});
$("keys").addEventListener("pointerdown",function(e){if(document.activeElement===kbd)e.preventDefault();});
$("oskbtn").hidden=!osk;
$("oskbtn").addEventListener("click",function(){menus("");glassKeys(true);});
$("devbtn").addEventListener("click",function(){menus("");deviceKeys(true);});
kbd.addEventListener("beforeinput",function(e){
  if(e.inputType==="deleteContentBackward"){send(0xFF08);e.preventDefault();return;}
  if(e.inputType==="insertLineBreak"||e.inputType==="insertParagraph"){send(0xFF0D);e.preventDefault();return;}
  if(typeof e.data==="string"&&e.data){Array.from(e.data).forEach(function(c){send(keysymOf(c));});e.preventDefault();}});
kbd.addEventListener("blur",function(){pressed();later();});
kbd.addEventListener("focus",pressed);
$("morebtn").addEventListener("click",function(){var m=$("more"),open=!m.classList.contains("open");menus("more");
  m.classList.toggle("open",open);$("morebtn").setAttribute("aria-expanded",String(open));fitMenus();});
// Files go to the folder the connection shares; Menu opens Guacamole's menu (downloads, clipboard, input method).
$("filesbtn").addEventListener("click",function(){menus("");$("files").click();});
$("files").addEventListener("change",function(){var g=guac(),list=Array.from($("files").files||[]);
  if(!g||!list.length)return;
  try{var MC=g.ng.element(g.doc.body).injector().get("ManagedClient");list.forEach(function(file){MC.uploadFile(g.managed,file);});apply(g);}catch(e){}
  $("files").value="";});
$("menu").addEventListener("click",function(){menus("");var g=guac();if(!g)return;
  for(var s=g.scope,d=0;s&&d<12;d++,s=s.$parent){if(s.menu&&typeof s.menu==="object"){s.menu.shown=!s.menu.shown;apply(g);return;}}});
$("again").addEventListener("click",again);
// The microphone light: on while the remote app records (Guacamole opens the microphone only then), off when it stops.
var live=0;function light(){$("mic").hidden=live<=0;}
function watchMic(w){try{var md=w.navigator.mediaDevices;if(!md||md.__mios)return;var gum=md.getUserMedia.bind(md);md.__mios=1;
  md.getUserMedia=function(c){return gum(c).then(function(st){st.getAudioTracks().forEach(function(tr){live++;light();
    tr.addEventListener("ended",function(){live--;light();});var stop=tr.stop.bind(tr);tr.stop=function(){if(tr.readyState!=="ended"){live--;light();}stop();};});return st;});};}catch(e){}}
f.addEventListener("load",function(){watchMic(f.contentWindow);if(!immersive&&document.activeElement!==kbd)try{f.contentWindow.focus();}catch(e){}});
// A Home Screen app has no browser chrome; Full screen controls the actual
// immersive desktop (not the unsupported iOS element fullscreen API).
function setImmersive(on){
  immersive=!!on;full.textContent=immersive?"Exit full screen":"Full screen";
  full.setAttribute("aria-pressed",String(immersive));
  document.body.toggleAttribute("data-immersive",immersive);
  menus("");
  if(immersive){glassKeys(false);deviceKeys(false);clearTimeout(timer);
    bar.classList.add("hide");$("handle").setAttribute("aria-expanded","false");}
  else wake();
  later();
}
var canFull=!!(document.fullscreenEnabled&&document.documentElement.requestFullscreen);
if(installed||canFull){
  full.hidden=false;
  function nativeFullChanged(){
    var on=!!document.fullscreenElement;
    if(on!==immersive){choseKeys=true;setImmersive(on);}
  }
  full.addEventListener("click",function(){
    if(installed){choseKeys=true;setImmersive(!immersive);return;}
    // Request rejection must not hide keys, change the label, or claim
    // fullscreen. The actual browser state is authoritative (also on Escape).
    try{
      var action=document.fullscreenElement?document.exitFullscreen():document.documentElement.requestFullscreen({navigationUI:"hide"});
      Promise.resolve(action).then(nativeFullChanged,function(){});
    }catch(e){}
  });
  if(!installed&&canFull)document.addEventListener("fullscreenchange",nativeFullChanged);

}
setImmersive(immersive);
showMode();
// The Portal underneath closes its layer on Back, and tells the phone's safe area, which a frame cannot read itself.
function tellPortal(what){window.parent.postMessage({mios:what},"*");}
if(covering){
  $("back").addEventListener("click",function(e){e.preventDefault();tellPortal("desktop-close");});
  window.addEventListener("message",function(e){var d=e.data;
    if(e.source!==window.parent||cfg.parents.indexOf(e.origin)<0||!d||d.mios!=="insets")return;
    var css=document.documentElement.style,most=Math.max(window.innerWidth,window.innerHeight);
    function px(n){n=Number(n);return (n>=0&&n<=most?n:0)+"px";}
    css.setProperty("--mios-safe-top",px(d.top));css.setProperty("--mios-safe-right",px(d.right));
    css.setProperty("--mios-safe-bottom",px(d.bottom));css.setProperty("--mios-safe-left",px(d.left));
    fitMenus();});
  tellPortal("desktop-ready");
}
"##;

/// The on-screen keyboard's style, put on the page once by MiosOsk.mount; it needs the glass variables there.
const OSK_CSS: &str = concat!(
    ".mios-osk{position:fixed;z-index:4;left:0;right:0;bottom:0;box-sizing:border-box;display:flex;flex-direction:column;gap:var(--mh-sp-2);",
    "min-height:min-content;max-height:100vh;max-height:100dvh;",
    "padding:var(--mh-sp-1) calc(var(--mios-safe-right,env(safe-area-inset-right)) + var(--mh-sp-3)) calc(var(--mios-safe-bottom,env(safe-area-inset-bottom)) + var(--mh-sp-3)) calc(var(--mios-safe-left,env(safe-area-inset-left)) + var(--mh-sp-3));",
    "border-radius:var(--mh-rad) var(--mh-rad) 0 0;background:var(--mh-raised);color:var(--c-text);box-shadow:var(--mh-g-edge),var(--mh-elevation);",
    "-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter);font:var(--mh-fs-lg)/var(--mh-line-height-tight) var(--mh-font-sans);",
    "touch-action:none;user-select:none;-webkit-user-select:none;-webkit-touch-callout:none;-webkit-tap-highlight-color:transparent}",
    ".mios-osk[hidden]{display:none}",
    // A short embedded console can be smaller than the keyboard's normal row minimums.
    ".mios-osk[data-compact],.mios-osk[data-compact] :is(.mios-osk-rows,.mios-osk-row){min-height:0}",
    ".mios-osk[data-float=true]{left:50%;right:auto;transform:translateX(-50%);max-width:calc(100vw - 2 * var(--mh-sp-8));",
    "bottom:calc(var(--mios-safe-bottom,env(safe-area-inset-bottom)) + var(--mh-sp-8));border-radius:var(--mh-rad);padding:var(--mh-sp-1) var(--mh-sp-4) var(--mh-sp-4)}",
    ".mios-osk-head{display:flex;align-items:center;gap:var(--mh-sp-3);min-height:var(--mh-compact)}",
    ".mios-osk-grip{flex:1;align-self:stretch;display:flex;align-items:center;justify-content:center;cursor:ns-resize;touch-action:none}",
    ".mios-osk-grip::before{content:\"\";width:var(--mh-sp-12);height:var(--mh-sp-2);border-radius:var(--mh-pill);background:var(--mh-line)}",
    ".mios-osk-grip:focus-visible{outline:var(--mh-focus) solid var(--c-link);border-radius:var(--mh-pill)}",
    ".mios-osk-rows{flex:1;display:flex;flex-direction:column;gap:var(--mh-sp-2);min-height:min-content}",
    ".mios-osk-row{flex:1;display:flex;gap:var(--mh-sp-2);min-height:var(--mh-compact);container-type:inline-size}",
    ".mios-osk button{all:unset;box-sizing:border-box;flex:1 1 0;min-width:0;display:flex;align-items:center;justify-content:center;overflow:hidden;",
    "white-space:nowrap;text-overflow:ellipsis;cursor:pointer;border-radius:var(--mh-rad-in);background:var(--mh-hover);box-shadow:var(--mh-g-edge);",
    "color:inherit;font:inherit;touch-action:none}",
    // A named key's label (Super, Ctrl, ?123) grows with its row up to fs_sm, so a phone's narrow keys still show it whole.
    ".mios-osk-rows button[data-named]{font-size:min(var(--mh-fs-sm),calc(var(--mh-osk-label-fluid) * 1cqi));padding:0 var(--mh-sp-1)}",
    ".mios-osk-head button{flex:0 0 auto;min-height:var(--mh-compact);padding:0 var(--mh-sp-5);border-radius:var(--mh-pill);font-size:var(--mh-fs-sm)}",
    ".mios-osk button.down{background:var(--c-glow);box-shadow:var(--mh-g-edge),inset 0 0 0 var(--mh-focus) var(--mh-line)}",
    ".mios-osk button[data-on=\"1\"]{outline:var(--mh-focus) solid var(--c-link);outline-offset:calc(-1 * var(--mh-focus))}",
    ".mios-osk button[data-on=\"2\"]{background:color-mix(in srgb,var(--accent) var(--mh-active-mix),transparent);",
    "outline:var(--mh-focus) solid var(--c-link);outline-offset:calc(-1 * var(--mh-focus))}",
    ".mios-osk-side{display:none;position:absolute;top:0;bottom:0;right:0;width:var(--mh-sp-6);cursor:ew-resize;touch-action:none}",
    ".mios-osk[data-float=true] .mios-osk-side{display:block}",
    "@media (pointer: coarse){.mios-osk-side{width:var(--mh-sp-10)}}",
    "@media (prefers-reduced-motion: no-preference){.mios-osk button{transition:background var(--mh-motion)}}",
);

/// window.MiosOsk, the on-screen keyboard without a framework: `mount(container, {send(keysym, pressed), onAction?,
/// onLayout?, dvh?, px?, repeat?, floatAt?, storage?})` draws it, `engine(send, options)` is the same keyboard without a page.
/// Ctrl, Alt, Super and Shift are sticky: a tap holds them for the next key, a second tap locks them, a third lets go.
/// They are pressed around the key and released in reverse; Caps is local, so letters go as their capital keysym.
const OSK_JS: &str = r##"(function(root){"use strict";
var DEFAULTS=__MIOS_OSK_DEFAULTS__,CSS=__MIOS_OSK_CSS__;
var K={Esc:0xFF1B,Tab:0xFF09,Enter:0xFF0D,Bksp:0xFF08,Del:0xFFFF,Ins:0xFF63,Home:0xFF50,End:0xFF57,PgUp:0xFF55,PgDn:0xFF56,
  Left:0xFF51,Up:0xFF52,Right:0xFF53,Down:0xFF54,PrtSc:0xFF61,Menu:0xFF67,Space:0x20,
  Shift:0xFFE1,Ctrl:0xFFE3,Alt:0xFFE9,Super:0xFFEB};
for(var n=1;n<=12;n++)K["F"+n]=0xFFBD+n;
var MODS=["Ctrl","Alt","Super","Shift"],ACTIONS={Device:"device",Hide:"hide"};
var REPEATS={Bksp:1,Del:1,Left:1,Up:1,Right:1,Down:1,Space:1,Enter:1,Tab:1,PgUp:1,PgDn:1};
var LABELS={Esc:"Esc",Tab:"Tab",Enter:"Enter",Bksp:"⌫",Del:"Del",Ins:"Ins",Home:"Home",End:"End",PgUp:"PgUp",PgDn:"PgDn",
  Left:"←",Up:"↑",Right:"→",Down:"↓",PrtSc:"PrtSc",Menu:"Menu",Space:"Space",Shift:"⇧ Shift",Ctrl:"Ctrl",Alt:"Alt",
  Super:"Super",Caps:"Caps",abc:"abc",sym:"?123",fn:"Fn",Combo:"Ctrl+Alt+Del",Device:"Device keyboard",Hide:"Hide"};
var LAYERS={
  abc:[["Esc","1","2","3","4","5","6","7","8","9","0","Bksp:1.5"],
       ["Tab:1.5","q","w","e","r","t","y","u","i","o","p","Del"],
       ["Caps:1.75","a","s","d","f","g","h","j","k","l","Enter:1.75"],
       ["Shift:2","z","x","c","v","b","n","m",",",".","Up","/"],
       ["sym:1.5","fn:1.25","Ctrl:1.25","Super:1.25","Alt:1.25","Space:4","Left","Down","Right"]],
  sym:[["`","!","@","#","$","%","^","&","*","(",")","Bksp:1.5"],
       ["Tab:1.5","~","-","_","=","+","[","]","{","}","\\","|"],
       ["Esc:1.75",";",":","'","\"","<",">","?","/","€","Enter:1.75"],
       ["Shift:2","£","¥","§","°","±","µ","¿","¡","Up","Del"],
       ["abc:1.5","fn:1.25","Ctrl:1.25","Super:1.25","Alt:1.25","Space:4","Left","Down","Right"]],
  fn:[["F1","F2","F3","F4","F5","F6","F7","F8","F9","F10","F11","F12"],
      ["Esc","Tab","Ins","Home","PgUp","PrtSc","Bksp:1.5"],
      ["Combo:2","Del","End","PgDn","Menu","Enter:1.5"],
      ["Shift:1.5","Caps","Left","Up","Down","Right"],
      ["abc:1.5","sym:1.25","Ctrl:1.25","Super:1.25","Alt:1.25","Space:4"]]};
function cell(s){var m=/^(.+):([0-9.]+)$/.exec(s);return m?{id:m[1],w:+m[2]}:{id:s,w:1};}
function single(id){return Array.from(id).length===1;}
function charSym(ch){var c=ch.codePointAt(0);if(c>=0x20&&c<=0x7E||c>=0xA0&&c<=0xFF)return c;return 0x01000000|c;}
function keysym(id){if(Object.prototype.hasOwnProperty.call(K,id))return K[id];return single(id)?charSym(id):null;}
function engine(send,o){o=o||{};
  var later=o.setTimeout||function(f,ms){return setTimeout(f,ms);},stop=o.clearTimeout||function(t){clearTimeout(t);},
      rep=Array.isArray(o.repeat)?o.repeat:DEFAULTS.repeat;
  var e={mods:{Ctrl:0,Alt:0,Super:0,Shift:0},caps:false,layer:"abc",held:null,timer:null};
  function changed(){if(o.onChange)o.onChange(e);}
  function release(){MODS.forEach(function(m){if(e.mods[m]===1)e.mods[m]=0;});changed();}
  e.symOf=function(id){var k=keysym(id);if(k===null)return null;
    if(/^[a-z]$/.test(id)&&(e.mods.Shift||(e.caps&&!(e.mods.Ctrl||e.mods.Alt||e.mods.Super))))k=id.toUpperCase().charCodeAt(0);
    return k;};
  function again(){if(!e.held)return;send(e.held.k,false);send(e.held.k,true);e.timer=later(again,rep[1]);}
  e.down=function(id){
    if(e.held)e.up();
    if(MODS.indexOf(id)>=0){e.mods[id]=(e.mods[id]+1)%3;changed();return;}
    if(id==="Caps"){e.caps=!e.caps;changed();return;}
    if(LAYERS[id]){e.layer=id;changed();return;}
    if(ACTIONS[id]){if(o.onAction)o.onAction(ACTIONS[id]);return;}
    if(id==="Combo"){[K.Ctrl,K.Alt,K.Del].forEach(function(k){send(k,true);});[K.Del,K.Alt,K.Ctrl].forEach(function(k){send(k,false);});release();return;}
    var k=e.symOf(id);if(k===null)return;
    var mods=MODS.filter(function(m){return e.mods[m];});
    e.held={id:id,k:k,mods:mods};
    mods.forEach(function(m){send(K[m],true);});send(k,true);
    if(REPEATS[id]||single(id))e.timer=later(again,rep[0]);};
  e.up=function(){if(!e.held)return;if(e.timer!==null)stop(e.timer);e.timer=null;var h=e.held;e.held=null;send(h.k,false);
    h.mods.slice().reverse().forEach(function(m){send(K[m],false);});release();};
  e.tap=function(id){e.down(id);e.up();};
  return e;}
function clamp(x,a,b){return Math.min(b,Math.max(a,x));}
// Use the same short-side breakpoint for a phone in either orientation. A narrow
// browser window with a mouse keeps the wide client's manual keyboard controls.
function mobile(win){
  return !!(win.matchMedia&&win.matchMedia("(pointer:coarse)").matches&&
    Math.min(win.innerWidth,win.innerHeight)<=DEFAULTS.floatAt);
}
function mount(container,o){o=o||{};
  if(typeof o.send!=="function")throw new TypeError("MiosOsk.mount needs send(keysym, pressed)");
  var doc=container.ownerDocument||document,win=doc.defaultView||window,dvh=o.dvh||DEFAULTS.dvh,px=o.px||DEFAULTS.px,
      floatAt=o.floatAt||DEFAULTS.floatAt,key=o.storage||"mios.osk";
  function store(k,v){try{if(v===undefined)return win.localStorage.getItem(key+"."+k);win.localStorage.setItem(key+"."+k,v);}catch(e){return null;}}
  if(!doc.getElementById("mios-osk-css")){var st=doc.createElement("style");st.id="mios-osk-css";st.textContent=CSS;doc.head.appendChild(st);}
  var el=doc.createElement("div");el.className="mios-osk";el.hidden=true;el.setAttribute("role","group");el.setAttribute("aria-label","On-screen keyboard");
  var head=doc.createElement("div"),grip=doc.createElement("div"),rows=doc.createElement("div"),side=doc.createElement("div");
  head.className="mios-osk-head";grip.className="mios-osk-grip";rows.className="mios-osk-rows";side.className="mios-osk-side";side.setAttribute("aria-hidden","true");
  grip.setAttribute("role","separator");grip.setAttribute("aria-orientation","horizontal");grip.setAttribute("aria-label","Drag to resize the keyboard");grip.tabIndex=0;
  function button(c){var b=doc.createElement("button");b.type="button";b.tabIndex=-1;b.setAttribute("data-k",c.id);
    if(!single(c.id))b.setAttribute("data-named","");if(c.w!==1)b.style.flexGrow=String(c.w);b.textContent=LABELS[c.id]||c.id;
    b.setAttribute("aria-label",LABELS[c.id]||c.id);return b;}
  head.appendChild(button({id:"Device",w:1}));head.appendChild(grip);head.appendChild(button({id:"Hide",w:1}));
  el.appendChild(head);el.appendChild(rows);el.appendChild(side);container.appendChild(el);
  var shown="";
  function render(){
    if(shown!==eng.layer){shown=eng.layer;rows.textContent="";
      LAYERS[eng.layer].forEach(function(r){var row=doc.createElement("div");row.className="mios-osk-row";
        r.forEach(function(s){row.appendChild(button(cell(s)));});rows.appendChild(row);});}
    var up=eng.mods.Shift||eng.caps;
    Array.prototype.forEach.call(el.querySelectorAll("button[data-k]"),function(b){var id=b.getAttribute("data-k");
      if(/^[a-z]$/.test(id))b.textContent=up?id.toUpperCase():id;
      var on=MODS.indexOf(id)>=0?eng.mods[id]:(id===eng.layer?1:(id==="Caps"&&eng.caps?2:0));
      if(on)b.setAttribute("data-on",String(on));else b.removeAttribute("data-on");
      if(MODS.indexOf(id)>=0||id==="Caps")b.setAttribute("aria-pressed",String(!!on));});}
  var eng=engine(o.send,{repeat:o.repeat,onChange:render,onAction:function(a){if(a==="hide")api.hide();if(o.onAction)o.onAction(a);}});
  var hPct=parseFloat(store("h"))||dvh[0],wPx=parseFloat(store("w"))||px[0],active=null;
  function floating(){return Math.min(win.innerWidth,win.innerHeight)>floatAt;}
  function layout(){var fl=floating();el.setAttribute("data-float",String(fl));
    hPct=clamp(hPct,dvh[1],dvh[2]);wPx=clamp(wPx,px[1],px[2]);
    el.removeAttribute("data-compact");
    el.style.height=Math.round(hPct*win.innerHeight/100)+"px";el.style.width=fl?Math.round(wPx)+"px":"";
    var maxDock=Math.floor(dvh[2]*win.innerHeight/100);
    if(!fl&&el.offsetHeight>maxDock){el.setAttribute("data-compact","");el.style.height=maxDock+"px";}
    if(o.onLayout)o.onLayout({visible:!el.hidden,docked:!fl,height:el.hidden?0:el.offsetHeight});}
  function save(){store("h",String(Math.round(hPct*10)/10));store("w",String(Math.round(wPx)));}
  function resize(ev,axis){var t=ev.currentTarget,y0=ev.clientY,x0=ev.clientX,h0=hPct,w0=el.offsetWidth;
    try{t.setPointerCapture(ev.pointerId);}catch(e){}
    function move(m){if(axis==="h")hPct=clamp(h0+(y0-m.clientY)/win.innerHeight*100,dvh[1],dvh[2]);else wPx=clamp(w0+2*(m.clientX-x0),px[1],px[2]);layout();}
    function end(){t.removeEventListener("pointermove",move);t.removeEventListener("pointerup",end);t.removeEventListener("pointercancel",end);save();}
    t.addEventListener("pointermove",move);t.addEventListener("pointerup",end);t.addEventListener("pointercancel",end);}
  grip.addEventListener("pointerdown",function(ev){ev.preventDefault();ev.stopPropagation();resize(ev,"h");});
  side.addEventListener("pointerdown",function(ev){ev.preventDefault();ev.stopPropagation();resize(ev,"w");});
  grip.addEventListener("keydown",function(ev){var d=ev.key==="ArrowUp"?1:ev.key==="ArrowDown"?-1:0;if(!d)return;ev.preventDefault();
    hPct=clamp(hPct+d*(dvh[2]-dvh[1])/10,dvh[1],dvh[2]);layout();save();});
  // A key never takes the focus (the stream or the phone's field keeps it), never selects, never zooms on a double tap.
  el.addEventListener("pointerdown",function(ev){ev.preventDefault();
    var b=ev.target&&ev.target.closest?ev.target.closest("button[data-k]"):null;if(!b)return;
    if(active)finish({pointerId:active.p});
    try{b.setPointerCapture(ev.pointerId);}catch(e){}
    active={b:b,p:ev.pointerId};b.classList.add("down");eng.down(b.getAttribute("data-k"));});
  function finish(ev){if(!active||ev.pointerId!==active.p)return;active.b.classList.remove("down");active=null;eng.up();}
  el.addEventListener("pointerup",finish);el.addEventListener("pointercancel",finish);el.addEventListener("lostpointercapture",finish,true);
  el.addEventListener("contextmenu",function(ev){ev.preventDefault();});
  el.addEventListener("dblclick",function(ev){ev.preventDefault();});
  function onResize(){if(!el.hidden)layout();}
  win.addEventListener("resize",onResize);
  var api={el:el,engine:eng,layout:layout,
    show:function(){el.hidden=false;render();layout();},
    hide:function(){if(active)finish({pointerId:active.p});eng.up();el.hidden=true;layout();},
    toggle:function(){if(el.hidden)api.show();else api.hide();},
    visible:function(){return !el.hidden;},
    destroy:function(){api.hide();win.removeEventListener("resize",onResize);el.remove();}};
  render();
  return api;}
root.MiosOsk={version:1,KEYSYMS:K,LAYERS:LAYERS,LABELS:LABELS,MODIFIERS:MODS,DEFAULTS:DEFAULTS,keysym:keysym,cell:cell,engine:engine,mount:mount,mobile:mobile};
if(typeof module==="object"&&module&&module.exports)module.exports=root.MiosOsk;
})(typeof window!=="undefined"?window:globalThis);
"##;

/// The style of the page that lists this machine's desktops.
const PICKER_CSS: &str = concat!(
    "body{margin:0;min-height:100vh;min-height:100dvh;color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);",
    "background:radial-gradient(var(--mh-backdrop-glows-1),var(--c-glow),transparent var(--mh-backdrop-fade)),var(--c-page);",
    "padding:max(var(--mh-sp-10),env(safe-area-inset-top)) max(var(--mh-sp-9),env(safe-area-inset-right)) max(var(--mh-sp-10),env(safe-area-inset-bottom)) max(var(--mh-sp-9),env(safe-area-inset-left));box-sizing:border-box}",
    "main{max-width:var(--mh-content-max);margin:0 auto}",
    "h1{font-size:clamp(var(--mh-fs-2xl),calc(var(--mh-fs-xl) + var(--mh-fluid)),var(--mh-fs-h1));font-weight:600;line-height:var(--mh-line-height-tight);margin:0 0 var(--mh-sp-3)}",
    ".sub{margin:0 0 var(--mh-sp-9);color:var(--mh-dim);font-size:var(--mh-fs-md);max-width:var(--mh-prose)}",
    "ul{list-style:none;margin:0;padding:0;display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(min(100%,var(--mh-card-min)),1fr))}",
    ".go{display:flex;align-items:center;justify-content:space-between;gap:var(--mh-sp-6);min-height:var(--mh-hero);padding:var(--mh-sp-8) var(--mh-sp-9);",
    "text-decoration:none;color:var(--c-text);font-size:var(--mh-fs-lg);font-weight:600;overflow-wrap:anywhere}",
    ".go::after{content:\"\";flex:none;width:var(--mh-sp-4);height:var(--mh-sp-4);border-top:var(--mh-focus) solid currentColor;",
    "border-right:var(--mh-focus) solid currentColor;transform:rotate(45deg);opacity:var(--mh-off-opacity)}",
    ".go:hover{border-color:var(--c-link)}",
    ".none{margin:0;padding:var(--mh-sp-9);color:var(--mh-dim)}",
    ".alt{display:flex;flex-wrap:wrap;gap:var(--mh-sp-4);margin-top:var(--mh-sp-10)}",
    ".alt a{display:inline-flex;align-items:center;min-height:var(--mh-control);padding:0 var(--mh-sp-8);border-radius:var(--mh-pill);",
    "border:1px solid var(--mh-line);background:var(--mh-hover);color:var(--c-text);font-size:var(--mh-fs-md);text-decoration:none}",
    ".alt a:hover{border-color:var(--c-link)}",
    ":focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}",
    "@media (pointer:coarse){.alt a{min-height:var(--mh-touch)}}",
    "@media (prefers-reduced-motion:no-preference){.go,.alt a{transition:border-color var(--mh-motion)}}",
);

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, routing::post, Form, Router};
    use std::{io::Write, process::Stdio, sync::Mutex};

    const CID: &str = "bWlvc0BtaW9zLWI1NTAAYwBtaW9z"; // mios@mios-b550, data source mios

    fn merged(port: u16) -> Value {
        json!({"ports": {"guacamole_web": port}, "guacamole": {"url_path": "/guacamole/", "runtime_dir": "guac", "data_source": "mios"},
               "network": {"loopback": "127.0.0.1"}, "colors": {"bg": "#101010", "fg": "red"}})
    }

    fn page(merged: Value) -> Page {
        Page {
            cfg: AppConfig::new(&merged, &json!({}), &json!({})),
            merged,
            pwa: String::new(),
            glass: "<glass>".into(),
            theme: "x\"><script>".into(),
        }
    }

    fn app() -> Arc<App> {
        let app = App::for_test("", &[]);
        assert!(app.preset(portal::Portal {
            toml: Arc::new(json!({})),
            public_host: String::new(),
            password: "p&w +~é".into(),
            user: "machine".into(),
            require_login: true,
            session_ttl: 60,
            secret: Vec::new(),
            problem: None,
        }));
        app
    }

    type Logins = Arc<Mutex<Vec<(String, String)>>>;

    /// A Guacamole that gives `reply` to every sign-in, and what it was sent.
    async fn guacamole(status: u16, reply: Value) -> (u16, Logins) {
        let seen = Logins::default();
        let keep = seen.clone();
        let sign_in = move |Form(form): Form<HashMap<String, String>>| async move {
            let pair = (form["username"].clone(), form["password"].clone());
            keep.lock().unwrap().push(pair);
            (StatusCode::from_u16(status).unwrap(), axum::Json(reply))
        };
        let router = Router::new().route("/guacamole/api/tokens", post(sign_in));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await });
        (port, seen)
    }

    async fn text(response: Response) -> String {
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[test]
    fn a_stream_goes_through_the_proxy_and_bad_ids_and_ports_get_none() {
        let good = merged(8220);
        assert_eq!(
            stream_src(&good, "YQBjAGI=").unwrap(),
            "/portal/proxy/8220/guacamole/#/client/YQBjAGI%3D"
        );
        for cid in ["", "a b", &"x".repeat(600), "<script>", "YQ==\n"] {
            assert_eq!(stream_src(&good, cid), None, "{cid}");
        }
        for port in [
            json!(70000),
            json!(0),
            json!("8220"),
            json!(true),
            Value::Null,
        ] {
            assert_eq!(
                stream_src(&json!({"ports": {"guacamole_web": port}}), CID),
                None
            );
        }
        let odd = json!({"ports": {"guacamole_web": 1}, "guacamole": {"url_path": "/a b", "portal_proxy": "//evil"}});
        assert_eq!(
            stream_src(&odd, "YQ").unwrap(),
            "/portal/proxy/1/#/client/YQ"
        );
    }

    #[test]
    fn settings_that_do_not_pass_fall_back_to_the_shipped_ones() {
        let vendor = json!({"portal": {"app": {"osk_dvh": [40, 20, 70], "toolbar": "top-center"}, "home": {"phone_max_px": 700}}});
        let mine = json!({"portal": {
            "app": {"osk_dvh": [50, 30, 80], "osk_px": [800, 400, 1200], "repeat_ms": [300, 30], "toolbar": "top-left",
                    "touch_mode": "direct", "first_frame_s": 7, "short_name": "<My>\n \"box\""},
            "home": {"phone_max_px": 600}}});
        let cfg = AppConfig::new(&mine, &vendor, &json!({"short_at_px": 480.5}));
        assert_eq!(
            (cfg.toolbar, cfg.touch_mode, cfg.first_frame_s),
            ("top-left", "direct", 7)
        );
        assert_eq!((cfg.short_name.as_str(), cfg.short_at), ("My box", 480));
        assert!(osk_js(&cfg).contains(
            r#"DEFAULTS={"dvh": [50, 30, 80], "px": [800, 400, 1200], "repeat": [300, 30], "floatAt": 600}"#
        ));
        let bad = json!({"portal": {
            "app": {"osk_dvh": [10, 30, 80], "osk_px": "wide", "repeat_ms": [0, 30, 1], "toolbar": "bottom",
                    "touch_mode": "mouse", "first_frame_s": true, "stream_max_width_px": -3},
            "home": {"phone_max_px": 100, "title": "A title that is longer than an icon's name"}}});
        let cfg = AppConfig::new(&bad, &vendor, &json!({"short_at_px": "tall"}));
        assert_eq!(
            (&cfg.osk_dvh[..], &cfg.osk_px[..]),
            (&[40, 20, 70][..], &[980, 420, 1680][..])
        );
        assert_eq!(
            (&cfg.repeat_ms[..], cfg.toolbar, cfg.touch_mode),
            (&[450, 45][..], "top-center", "touchpad")
        );
        assert_eq!(
            (
                cfg.first_frame_s,
                cfg.max_width,
                cfg.phone_max,
                cfg.short_at
            ),
            (20, 0, 700, 520)
        );
        assert_eq!(cfg.short_name, "A title that is longer t");
    }

    #[test]
    fn the_shipped_settings_are_read_without_the_machines_own() {
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let at = root.path().to_str().unwrap();
        write(
            "usr/share/mios/mios.toml",
            "[portal.home]\nphone_max_px = 700\n",
        );
        write("usr/lib/mios/mios.d/05-broken.toml", "[portal.app\n");
        write(
            "usr/lib/mios/mios.d/10-app.toml",
            "[portal.app]\ntoolbar = \"top-center\"\n",
        );
        write(
            "etc/mios/mios.toml",
            "[portal.app]\ntoolbar = \"top-left\"\n",
        );
        let app = App::for_test("", &[("MIOS_TOML_ROOT", at), ("HOME", at)]);
        // One broken file does not take the others with it.
        assert_eq!(
            app.part::<Vendor>().0,
            json!({"portal": {"home": {"phone_max_px": 700}, "app": {"toolbar": "top-center"}}})
        );
    }

    #[tokio::test]
    async fn only_the_owner_is_signed_in_to_the_desktop() {
        let (port, logins) = guacamole(200, json!({"authToken": "T".repeat(32)})).await;
        let (app, page) = (app(), page(merged(port)));
        for (owner, status, says) in [
            (Some(false), 403, "owner only"),
            (None, 503, "could not check your sign-in"),
        ] {
            for cid in ["", CID] {
                let refused = answer(
                    &app,
                    &page,
                    Wanted::Named(cid),
                    false,
                    async { owner },
                    "/nowhere",
                )
                .await;
                assert_eq!(
                    (
                        refused.status().as_u16(),
                        &refused.headers()["cache-control"]
                    ),
                    (status, &"no-store".parse().unwrap())
                );
                let body = text(refused).await;
                assert!(
                    body.contains(says) && !body.contains("token=") && !body.contains("?c="),
                    "{body}"
                );
            }
        }
        assert!(logins.lock().unwrap().is_empty());

        let named = |cid, embed| {
            answer(
                &app,
                &page,
                Wanted::Named(cid),
                embed,
                async { Some(true) },
                "/nowhere",
            )
        };
        let shown = named(CID, false).await;
        assert_eq!(shown.status(), 200);
        assert_eq!(shown.headers()["content-type"], "text/html; charset=utf-8");
        assert_eq!(shown.headers()["cache-control"], "no-store");
        assert_eq!(shown.headers()["referrer-policy"], "no-referrer");
        assert_eq!(
            shown.headers()["content-security-policy"],
            "frame-ancestors 'self'"
        );
        let full = text(shown).await;
        let src = format!(
            "\"src\": \"/portal/proxy/{port}/guacamole/#/client/{CID}?token={}\"",
            "T".repeat(32)
        );
        assert!(
            full.contains(&src)
                && full.contains("\"signedIn\": true")
                && full.contains("<nav id=\"bar\" data-place=\"top-left\"")
                && full.contains("\"own\": false, \"parents\": [], \"adaptiveDisplay\": false")
        );
        assert_eq!(
            *logins.lock().unwrap(),
            [("machine".to_owned(), "p&w +~é".to_owned())]
        );
        // The palette and the theme cannot carry markup or a value that is no colour.
        assert!(
            full.contains("--bg:#101010;")
                && !full.contains("--fg:red")
                && full.contains("data-theme=\"dark\">")
        );

        let tile = text(named(CID, true).await).await;
        assert!(
            tile.contains("<body data-embed>")
                && tile.contains(&format!("\"open\": \"/portal/desktop?c={CID}\""))
        );
        assert!(
            !tile.contains("id=\"bar\"")
                && !tile.contains("osk.js")
                && !tile.contains("microphone;")
        );

        let unknown = answer(
            &app,
            &page,
            Wanted::Named("a b"),
            false,
            async { panic!("nobody asks who it is") },
            "/nowhere",
        )
        .await;
        assert_eq!(unknown.status(), 404);
    }

    #[tokio::test]
    async fn the_own_desktop_opens_over_the_named_mesh_portals_only() {
        let (port, logins) = guacamole(200, json!({"authToken": "T".repeat(32)})).await;
        let (app, page) = (app(), page(merged(port)));
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("guac")).unwrap();
        let rows = json!({"data_source": "mios", "data": [{"id": "mios@mios-b550"}, {"id": "mios@mios-ps5"},
                          {"id": "gnome@mios-b550"}, {"id": "mios@twice"}, {"id": "MIOS@Twice"}]});
        std::fs::write(root.path().join("guac/connections.json"), rows.to_string()).unwrap();
        let mesh = &[
            "https://mios-ps5.tail1.ts.net",
            "https://portal.tail1.ts.net",
        ][..];
        let named = format!("frame-ancestors 'self' {} {}", mesh[0], mesh[1]);
        let alone = "frame-ancestors 'self'";
        let b550 = &["mios-b550"][..];
        let both = &["mios-b550", "mios-ps5"][..];
        for (label, names, parents, embed, owner, status, policy) in [
            (
                "the owner, over the mesh",
                b550,
                mesh,
                false,
                Some(true),
                200,
                named.as_str(),
            ),
            (
                "the owner, no known mesh",
                b550,
                &[][..],
                false,
                Some(true),
                200,
                alone,
            ),
            ("a tile", b550, mesh, true, Some(true), 200, &named),
            ("another person", b550, mesh, false, Some(false), 403, ""),
            ("no login database", b550, mesh, false, None, 503, ""),
            ("two of its names", both, mesh, false, Some(true), 404, ""),
            (
                "one name, two connections",
                &["twice"],
                mesh,
                false,
                Some(true),
                404,
                "",
            ),
            ("no connection", &["x570"], mesh, false, Some(true), 404, ""),
            ("no name", &[], mesh, false, Some(true), 404, ""),
        ] {
            let own = Wanted::Own(portal_home::Place {
                names: names.iter().map(|n| n.to_string()).collect(),
                parents: parents.iter().map(|p| p.to_string()).collect(),
            });
            let at = root.path().to_str().unwrap();
            let shown = answer(&app, &page, own, embed, async { owner }, at).await;
            assert_eq!(shown.status(), status, "{label}");
            let given = shown.headers().get("content-security-policy");
            let given = given.map_or("", |policy| policy.to_str().unwrap());
            assert_eq!(given, policy, "{label}");
            assert_eq!(shown.headers()["cache-control"], "no-store", "{label}");
            let asked = std::mem::take(&mut *logins.lock().unwrap()).len();
            assert_eq!(asked, usize::from(status == 200), "{label}");
            let body = text(shown).await;
            if status != 200 {
                assert!(!body.contains("token="), "{label}");
                continue;
            }
            let cfg = body.split("id=\"cfg\">").nth(1).unwrap();
            let cfg: Value = serde_json::from_str(cfg.split("</script>").next().unwrap()).unwrap();
            let src = cfg["src"].as_str().unwrap();
            assert!(
                src.contains(&format!("/client/{CID}?token=")),
                "{label}: {src}"
            );
            assert_eq!(
                (&cfg["own"], &cfg["parents"], &cfg["embed"]),
                (&json!(true), &json!(parents), &json!(embed)),
                "{label}"
            );
        }
    }

    #[test]
    fn only_this_machines_own_desktop_opens_from_another_machine() {
        for (site, named, mine) in [
            (None, true, true),
            (Some("none"), true, true),
            (Some("same-origin"), true, true),
            (Some("same-site"), false, true),
            (Some("cross-site"), false, false),
            (Some("SAME-SITE"), false, false),
            (Some("same-site, none"), false, false),
            (Some(""), false, false),
        ] {
            let site_headers = site.map(|site| {
                (
                    header::HeaderName::from_static("sec-fetch-site"),
                    site.parse().unwrap(),
                )
            });
            let headers = HeaderMap::from_iter(site_headers);
            assert_eq!(
                (may_open(&headers, false), may_open(&headers, true)),
                (named, mine),
                "{site:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_page_that_may_not_open_leads_away() {
        use tower::ServiceExt;
        let app = app();
        for (query, site, signed_in, to) in [
            ("?own=1", "cross-site", true, "/#/desktops"),
            (&*format!("?c={CID}"), "same-site", true, "/#/desktops"),
            (
                &*format!("?c={CID}&own=1"),
                "same-site",
                true,
                "/#/desktops",
            ),
            ("?own=1&own=0", "same-site", true, "/#/desktops"),
            ("?own=true", "same-site", true, "/#/desktops"),
            ("", "same-site", true, "/#/desktops"),
            ("?own=1", "same-site", false, "/login"),
        ] {
            let request = axum::http::Request::builder()
                .uri(format!("/portal/desktop{query}"))
                .header("sec-fetch-site", site)
                .extension(auth::Scope {
                    signed_in,
                    ..auth::Scope::default()
                })
                .body(axum::body::Body::empty())
                .unwrap();
            let reply = router()
                .with_state(app.clone())
                .oneshot(request)
                .await
                .unwrap();
            let sent = (
                reply.status().as_u16(),
                reply.headers()["location"].to_str().unwrap(),
            );
            assert_eq!(sent, (303, to), "{query} {site}");
        }
    }

    #[tokio::test]
    async fn a_guacamole_that_refuses_leaves_the_page_without_a_token() {
        let token = "T".repeat(32);
        for (status, reply) in [
            (403, json!({"authToken": token})),
            (200, json!({"authToken": "a\"b"})),
            (200, json!([])),
        ] {
            let (port, _) = guacamole(status, reply).await;
            assert_eq!(guacamole_token(&merged(port), "u", "p", 5).await, "");
        }
        let (port, logins) = guacamole(200, json!({"authToken": token})).await;
        let mut elsewhere = merged(port);
        elsewhere["network"]["loopback"] = json!("192.0.2.1");
        assert_eq!(guacamole_token(&elsewhere, "u", "p", 5).await, "");
        assert_eq!(guacamole_token(&merged(port), "u", "", 5).await, "");
        assert!(logins.lock().unwrap().is_empty());
        assert_eq!(guacamole_token(&merged(1), "u", "p", 5).await, "");
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        assert_eq!(guacamole_token(&merged(port), "u", "p", 1).await, "");
    }

    #[tokio::test]
    async fn the_picker_lists_this_machines_desktops() {
        let root = tempfile::tempdir().unwrap();
        let at = root.path().to_str().unwrap();
        let (app, page) = (app(), page(merged(8220)));
        let list = || {
            answer(
                &app,
                &page,
                Wanted::Named(""),
                false,
                async { Some(true) },
                at,
            )
        };
        let empty = text(list().await).await;
        assert!(empty.contains("No desktop on this machine"));
        assert!(empty.contains(r#"href="/portal/proxy/8220/guacamole/">Guacamole in the browser"#));
        std::fs::create_dir(root.path().join("guac")).unwrap();
        let rows = json!({"data_source": "mios", "data": [{"id": "windows@x570"}, {"id": "a<b>"}]});
        std::fs::write(root.path().join("guac/connections.json"), rows.to_string()).unwrap();
        let body = text(list().await).await;
        assert!(body.contains(concat!(
            r#"<ul><li><a class="go mios-glass" href="/portal/desktop?c=YTxiPgBjAG1pb3M%3D">a&lt;b&gt;</a></li>"#,
            r#"<li><a class="go mios-glass" href="/portal/desktop?c=d2luZG93c0B4NTcwAGMAbWlvcw%3D%3D">windows@x570</a></li></ul>"#
        )), "{body}");
    }

    #[tokio::test]
    async fn the_keyboard_script_is_revalidated_by_its_tag() {
        let first = script(&HeaderMap::new(), "x".into());
        assert_eq!(
            first.headers()["content-type"],
            "text/javascript; charset=utf-8"
        );
        assert_eq!(first.headers()["cache-control"], "no-cache");
        assert_eq!(
            first.headers()["etag"],
            "\"2d711642b726b04401627ca9fbac32f5\""
        );
        let mut headers = HeaderMap::new();
        headers.insert("if-none-match", first.headers()["etag"].clone());
        let again = script(&headers, "x".into());
        assert_eq!(
            (again.status().as_u16(), text(again).await.as_str()),
            (304, "")
        );
        assert_eq!(script(&headers, "y".into()).status(), 200);
    }

    #[test]
    fn a_tile_only_in_a_frame_of_this_origin() {
        let of = |dest: &str, site: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("sec-fetch-dest", dest.parse().unwrap());
            headers.insert("sec-fetch-site", site.parse().unwrap());
            headers
        };
        assert!(embedded(&of("iframe", "same-origin"), "1"));
        assert!(!embedded(&of("iframe", "same-origin"), "0"));
        assert!(!embedded(&of("document", "same-origin"), "1"));
        assert!(!embedded(&of("iframe", "same-site"), "1"));
        assert!(!embedded(&HeaderMap::new(), "1"));
    }

    /// Runs the page's own functions and the keyboard module, where the build machine has a JavaScript engine.
    #[test]
    fn the_scripts_fit_the_stream_and_hold_modifiers_around_a_key() {
        let Ok(mut node) = std::process::Command::new("node")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        else {
            eprintln!("skipped: node is not installed");
            return;
        };
        let osk = osk_js(&AppConfig::new(&json!({}), &json!({}), &json!({})));
        let run = r#"
            var log=[],timers=[];function send(k,p){log.push([p?1:0,k]);}
            var e=globalThis.MiosOsk.engine(send,{setTimeout:function(f,ms){timers.push([f,ms]);return timers.length;},clearTimeout:function(){}});
            e.tap("Ctrl");e.tap("Alt");e.tap("t");e.tap("t");var held=log.splice(0);
            e.down("Bksp");timers[timers.length-1][0]();e.up();
            var s={loaded:true,login:false,found:true,state:"CONNECTED",drawn:false,ms:25000,limit:20000};
            console.log(JSON.stringify([fit(393,852,3,0,0),fit(852,393,3,1920,1080).pixels,
              canvasSize(393,852,393,852,{scale:1,width:393,height:500},393,852),
              canvasSize(393,852,393,852,{scale:2.5,width:150,height:300},393,852),
              [keysymOf("a"),keysymOf("\n"),keysymOf("\u20ac")],held,log,stageOf(s).text,stageOf(Object.assign(s,{state:"TUNNEL_ERROR"})).stage]));
            // It covers the whole canvas: rounding may cut a sliver off one side, never leave a bar.
            var covers=[[393,852],[852,393]].map(function(c){var r=fit(c[0],c[1],3,1920,1080),w=r.width*r.scale-c[0],h=r.height*r.scale-c[1];
              return w>=-1e-6&&h>=-1e-6&&w<2.5&&h<2.5&&Math.abs(r.left+w/2)<1e-6&&Math.abs(r.top+h/2)<1e-6&&r.pixels[1]<=1080;});
            function at(cw,ch,w,h,scale,x,y,lastY){return canvasOrigin(cw,ch,{w:w,h:h},{scale:scale,offsetLeft:x,offsetTop:y},0,lastY);}
            function alone(nav,on){return standaloneMode({navigator:nav,matchMedia:function(){return {matches:on};}});}
            var fixed=displayLayout(393,852,1280,720),props={autoFit:true,minScale:fixed.fit,maxScale:3,scale:fixed.fit},layout=[
              fixed.matched,displayLayout(393,852,1179,2556).matched,displayLayout(852,393,2556,1179).matched,
              setGuacLayout(props,fixed,true),props.autoFit,Math.abs(props.scale-852/720)<1e-9,setGuacLayout(props,fixed,false),props.autoFit];
            props.autoFit=false;props.minScale=NaN;
            layout.push(setGuacLayout(props,fixed,true),props.autoFit,displayLayout(0,393,1280,720),setGuacLayout({},fixed,true));
            function stage(change){var r=stageOf(Object.assign({loaded:true,login:false,found:true,state:"CONNECTED",drawn:false,ms:1e9,limit:20000},change));return [r.stage,r.fail,r.text];}
            console.log(JSON.stringify([covers,
              [at(393,852,393,500,1,0,90,0),at(393,852,393,500,2,50,300,90),at(393,852,393,852,1,0,90,90),at(852,393,800,350,1,500,-2,0)],
              [alone({standalone:true},false),alone({},true),alone({},false),immersiveDefault(true,true),immersiveDefault(true,false),immersiveDefault(false,true)],
              layout,stage({asks:true}),stage({asks:true,drawn:true}),stage({asks:true,state:"TUNNEL_ERROR"}).slice(0,2)]));"#;
        let mut stdin = node.stdin.take().unwrap();
        write!(
            stdin,
            "var module;{osk}\n{FIT_JS}\n{KEYS_JS}\n{STAGE_JS}\n{run}"
        )
        .unwrap();
        drop(stdin);
        let out = node.wait_with_output().unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let mut said = said
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let got = said.next().unwrap();
        let (ctrl, alt, t, back) = (0xFFE3, 0xFFE9, 0x74, 0xFF08);
        let want = json!([
            {"width": 393, "height": 852, "scale": 1, "left": 0, "top": 0, "pixels": [1179, 2556]},
            [1920, 885],
            {"w": 393, "h": 500},
            {"w": 393, "h": 852},
            [97, 0xFF0D, 0x0100_20AC],
            [[1, ctrl], [1, alt], [1, t], [0, t], [0, alt], [0, ctrl], [1, t], [0, t]],
            [[1, back], [0, back], [1, back], [0, back]],
            "The desktop has not sent a picture yet.",
            "tunnel"
        ]);
        assert_eq!(got, want);
        let got = said.next().unwrap();
        for (i, (label, want)) in [
            ("covers the canvas", json!([true, true])),
            (
                "follows the keyboard's pan and not a pinch",
                json!([{"x": 0, "y": 90}, {"x": 0, "y": 90}, {"x": 0, "y": 0}, {"x": 52, "y": 0}]),
            ),
            (
                "an installed phone alone starts immersive",
                json!([true, true, false, true, false, false]),
            ),
            (
                "the real picture's shape, and a fill only by choice",
                json!([false, true, true, true, false, true, true, true, false, true, null, false]),
            ),
            (
                "waits while the machine asks for a password",
                json!(["prompt", false, ""]),
            ),
            ("a picture ends the wait", json!(["ok", false, ""])),
            ("a lost tunnel is said first", json!(["tunnel", true])),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(got[i], want, "{label}");
        }
    }
}
