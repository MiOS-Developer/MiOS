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
    /// The least logical px the short side of a phone's desktop keeps.
    logical_short: i64,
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
        let layered = |at: &str, low: i64| {
            [merged, vendor]
                .into_iter()
                .filter_map(|tier| tier.pointer(at)?.as_i64())
                .find(|n| (low..=4096).contains(n))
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
            phone_max: layered("/portal/home/phone_max_px", 240).unwrap_or(760),
            short_at: style["short_at_px"]
                .as_f64()
                .filter(|n| *n > 0.0)
                .map_or(520, |n| n as i64),
            logical_short: layered("/desktop/scaling/min_logical_short_px", 1).unwrap_or(360),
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
    r#"<button type="button" id="touchsize" aria-pressed="false" hidden>Larger controls</button>"#,
    r#"<button type="button" id="pip" aria-pressed="false" hidden>Picture in picture</button>"#,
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
            // For the Android app, which checks the stream's size itself on pages that do not say they do.
            "nativeGrid": 1,
            "validatedGrid": 2,
            "logicalShort": cfg.logical_short,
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
                [EMBED_JS, ""],
            )
        } else {
            (
                "<body>",
                r#""clipboard-read; clipboard-write; fullscreen; keyboard-map; microphone; autoplay" allowfullscreen"#,
                format!(
                    r#"<nav id="bar" data-place="{}{CONTROLS}{MIC_ACTIVE_GLYPH}{FIELDS}"#,
                    cfg.toolbar
                ),
                [CONTROLS_JS, PIP_JS],
            )
        };
        let [script, pip] = script;
        format!(
            "{}:root{{{}}}{PAGE_CSS}</style></head>{body}<div id=\"view\">\
             <iframe id=\"stream\" title=\"{}\" allow={frame}></iframe></div>\
             <div id=\"state\" role=\"status\" aria-live=\"polite\" hidden><p id=\"statetext\"></p>\
             <button type=\"button\" id=\"retry\" hidden>Retry</button></div>{controls}\
             <script type=\"application/json\" id=\"cfg\">{data}</script>\
             <script>(function(){{\"use strict\";\n{FIT_JS}\n{KEYS_JS}\n{STAGE_JS}\n{GUAC_JS}{PAGE_JS}{script}{pip}}})();</script></body></html>",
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
    auth::signed_in(app, request).await.as_ref().map(is_owner)
}

fn is_owner(session: &Value) -> bool {
    session["uid"].as_u64() == Some(auth::OWNER_UID.into())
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
/// scaled uniformly back up to cover the canvas and centred: never stretched, whatever the rotation. A capped size is
/// even in both directions: a desktop can only draw at scale 2 when both divide by 2, so 735 px wide would leave its
/// apps at 1.5. Then where the canvas lies on a phone, how the desktop's own picture fills it, and whether the page
/// starts without its controls.
const FIT_JS: &str = r##"function phoneGrid(w,h,dpr,maxW,maxH,minShort,previous){
  // The client truncates the child viewport times DPR before sending the
  // resize. Test both resulting axes against the compositor's 1/120 grid.
  if(![w,h,dpr,minShort].every(function(n){return Number.isFinite(n)&&n>0;})||
      minShort>4096||dpr>8||Math.max(w,h)>16384)return null;
  var portrait=h>=w,short=Math.min(w,h),long=Math.max(w,h);
  var capW=Math.min(w,(maxW>0?maxW:4096)/dpr),capH=Math.min(h,(maxH>0?maxH:4096)/dpr);
  var end=Math.floor(Math.min(portrait?capW:capH,(portrait?capH:capW)*short/long));
  var target=Math.max(minShort,Math.min(short*7/8,minShort*1.25)),best=null,score=Infinity;
  function divides(n,k){return n*120%k===0;}
  function candidate(a,b){
    var iw=portrait?a:b,ih=portrait?b:a;
    if(iw<1||ih<1||iw>capW||ih>capH)return;
    var rw=Math.floor(iw*dpr),rh=Math.floor(ih*dpr),small=Math.min(rw,rh);
    if(small<2||rw%2||rh%2||Math.max(rw,rh)>4096)return;
    var k=Math.max(120,Math.min(300,Math.floor(small*120/minShort)));
    while(k>120&&(!divides(rw,k)||!divides(rh,k)))k--;
    if(k%60!==0||!divides(rw,k)||!divides(rh,k))return;
    // The head may still be at the previous client's scale when this mode
    // arrives. Prefer sizes also clean at 1.5x and 2x. Never send a mode
    // incompatible with the previous scale in this session.
    if(previous&&(!divides(rw,previous)||!divides(rh,previous)))return;
    var logical=small*120/k,scale=Math.min(w/iw,h/ih);
    var gap=Math.max(w-iw*scale,h-ih*scale),error=Math.abs(rw*h-rh*w)/small;
    var penalty=(!divides(rw,180)||!divides(rh,180)?2:0)+
      (logical<minShort?2*short:0)+(logical>short*1.1?short:0);
    var cost=penalty+Math.abs(logical-target)+gap*16+error*4+(k===120?short/6:Math.abs(k-180)/12);
    if(cost>=score)return;
    score=cost;
    best={width:iw,height:ih,scale:scale,left:(w-iw*scale)/2,top:(h-ih*scale)/2,
      pixels:[rw,rh],scale120:k};
  }
  for(var a=end;a>0;a--){
    var b=Math.round(a*long/short);
    candidate(a,b);
    if(!best||score>short/2){
      candidate(a,b-1);candidate(a,b+1);candidate(a,b-2);candidate(a,b+2);
    }
  }
  // If no common raster exists for a transient window, callers retain
  // their last checked frame until the resize settles.
  return best;
}
// Rotation can cross the phone breakpoint for one layout (both sides
// report the old long side). Leave the mobile grid only on a stable resize.
function phoneWindow(state,notify,limit){
  if(Math.min(window.innerWidth,window.innerHeight)<=limit){
    clearTimeout(state.leave);state.leave=null;state.wide=false;return true;
  }
  if(!state.frame||state.wide)return false;
  if(!state.leave)state.leave=setTimeout(function(){state.wide=true;notify();},250);
  return true;
}
// Changing status bars, IME animation and rotation can send dozens of sizes.
// While the viewport is in motion, fit only the last verified raster locally.
function settledGrid(state,notify,w,h,dpr,maxW,maxH,minShort){
  var id=[Math.round(w*64),Math.round(h*64),dpr,maxW,maxH,minShort].join(":");
  var old=state.frame;
  if(!old||id===state.ready){
    var next=phoneGrid(w,h,dpr,maxW,maxH,minShort,old&&old.scale120);
    if(next)state.frame=next;
    state.applied=id;state.ready=null;state.pending=null;
  }else if(id===state.applied){
    clearTimeout(state.timer);state.pending=null;state.ready=null;
  }else if(state.pending!==id){
    clearTimeout(state.timer);state.pending=id;state.ready=null;
    state.timer=setTimeout(function(){state.ready=id;notify();},250);
  }
  var frame=state.frame;
  if(!frame)return null;
  var scale=Math.min(w/frame.width,h/frame.height);
  return Object.assign({},frame,{scale:scale,left:(w-frame.width*scale)/2,top:(h-frame.height*scale)/2});
}
function fit(w,h,dpr,maxW,maxH){
  var s=1;
  if(maxW>0&&w*dpr>maxW)s=Math.min(s,maxW/(w*dpr));
  if(maxH>0&&h*dpr>maxH)s=Math.min(s,maxH/(h*dpr));
  var step=s<1?2:1,width=Math.max(1,step*Math.floor(w*s/step)),height=Math.max(1,step*Math.floor(h*s/step)),scale=Math.max(w/width,h/height);
  return {width:width,height:height,scale:scale,left:(w-width*scale)/2,top:(h-height*scale)/2,pixels:[Math.round(width*dpr),Math.round(height*dpr)]};
}
// Fit a standalone frame without cutting off the edges. CSS may use
// fractional sizes, but the child window rounds its viewport to whole pixels.
// Prefer a nearby even raster for compositors running at scale two.
function wholeFrame(w,h,dpr,r){
  if(r.scale<=1)return r;
  var longest=Math.max(w,h),limit=Math.floor(longest/r.scale),scale=r.scale;
  for(var n=limit;n>limit/2;n--){
    var s=longest/n,px=Math.floor(Math.round(w/s)*dpr),py=Math.floor(Math.round(h/s)*dpr);
    if(px>0&&py>0&&px%2===0&&py%2===0){scale=s;break;}
  }
  var width=w/scale,height=h/scale;
  return {width:width,height:height,left:0,top:0,scale:scale,
    pixels:[Math.floor(Math.round(width)*dpr),Math.floor(Math.round(height)*dpr)]};
}
function canvasSize(cw,ch,iw,ih,vv,lastW,lastH,safeHeight){
  var w=cw||iw,h=ch||ih;
  // While the phone turns, page and visual viewport change one after the other. Their widths differ then, and the
  // smaller of each side would make a square desktop: go by the page until both agree.
  if(vv&&vv.scale===1&&Math.abs(vv.width-w)>2)return {w:w,h:h};
  if(vv&&vv.scale===1){
    // A standalone WebKit viewport can omit the notch and home indicator even
    // with viewport-fit=cover. The frame paints through those insets. Only a
    // larger reduction (e.g. a keyboard) should resize the remote desktop.
    if(vv.width>0)w=Math.min(w,Math.ceil(vv.width));
    if(vv.height>0&&h-vv.height>(safeHeight||0)+1)h=Math.min(h,Math.ceil(vv.height));
  }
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
    "#view{position:fixed;left:0;top:0;width:100vw;height:100vh;height:100dvh;overflow:hidden;background:var(--bg);",
    "--screen-top:env(safe-area-inset-top,0px);--screen-bottom:env(safe-area-inset-bottom,0px)}",
    "body.osk-docked #view{height:calc(100vh - var(--mios-osk-h));height:calc(100dvh - var(--mios-osk-h))}",
    "@media (display-mode: standalone),(display-mode: fullscreen){#view{height:100vh;height:100lvh}",
    "body.osk-docked #view{height:calc(100lvh - var(--mios-osk-h))}}",
    // The Android app says how much its own controls cover: the stream itself shrinks above its dock. An installed page
    // has no such dock and keeps its whole window.
    ":root[data-mios-native-dock=true] body:not([data-embed]) #view{",
    "top:var(--mios-safe-top,env(safe-area-inset-top));right:var(--mios-safe-right,env(safe-area-inset-right));",
    "left:var(--mios-safe-left,env(safe-area-inset-left));bottom:var(--mios-safe-bottom,env(safe-area-inset-bottom));width:auto;height:auto}",
    ":root[data-mios-native-dock=true] body.osk-docked:not([data-embed]) #view{",
    "bottom:max(var(--mios-safe-bottom,env(safe-area-inset-bottom)),var(--mios-osk-h,0px))}",
    // In the app's desktop mode the system bars lie over the picture; handle, menus and keys still keep clear of them.
    ":root[data-mios-native-desktop] body:not([data-embed]) #view{inset:0;width:auto;height:auto}",
    ":root[data-mios-native-desktop] body.osk-docked:not([data-embed]) #view{top:0;right:0;left:0;bottom:var(--mios-osk-h)}",
    // An installed page ends at its real window, in a split screen too; the safe area is the controls' alone.
    ":root[data-window-fit] body:not(.osk-docked) #view{inset:0;width:auto;height:auto}",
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
    // On a phone the folded handle leaves the desktop's own top bar free: it waits at the right edge, halfway down.
    "body:not([data-wide]) #bar.hide{top:calc(var(--mios-view-y,0px) + var(--mios-visible-height,100vh) / 2 - var(--mh-touch) / 2);left:auto;",
    "right:calc(var(--mios-safe-right,env(safe-area-inset-right)) + var(--mh-sp-1))}",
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
function editing(doc){
  try{
    var n=doc.activeElement;
    if(n&&n.tagName==="IFRAME")n=n.contentDocument.activeElement;
    return !!(n&&(n.isContentEditable||n.matches("input,textarea,select")));
  }catch(e){return true;}
}
// The Android WebView may commit after Guacamole's first size request.
// Preflight WebView requests on the first frame as well as later
// resizes. This is only a layout hint, never an authorization decision.
var earlyGrid=!cfg.embed&&window.top===window&&/Android/i.test(navigator.userAgent)&&
    /[; ]wv[); ]/i.test(navigator.userAgent);
var phoneState={},canLoad=false,largeControls=false;
function size(){raf=0;
  var installedWindow=!cfg.embed&&standaloneMode(window)&&window.top===window&&
      !document.documentElement.hasAttribute("data-mios-native-dock");
  document.documentElement.toggleAttribute("data-window-fit",installedWindow);
  var cw=view.clientWidth||window.innerWidth,ch=view.clientHeight||window.innerHeight;
  var css=getComputedStyle(view),edge=standaloneMode(window)||document.documentElement.hasAttribute("data-mios-native-dock"),
      safe=edge?(parseFloat(css.getPropertyValue("--screen-top"))||0)+(parseFloat(css.getPropertyValue("--screen-bottom"))||0):0;
  var visible=window.visualViewport;
  // Some standalone clients report zero safe-area values and a shorter visual
  // viewport. Only use additional space demonstrably inside this window. A
  // physically smaller host or a covered/zoomed window must not be enlarged.
  if(installedWindow&&visible&&visible.scale===1&&visible.height>0&&ch>visible.height&&
      Math.abs(visible.width-cw)<=2&&!visible.offsetTop&&!visible.offsetLeft&&!editing(document)&&
      !document.body.classList.contains("osk-docked")&&
      !(navigator.virtualKeyboard&&navigator.virtualKeyboard.boundingRect&&navigator.virtualKeyboard.boundingRect.height)){
    var hit=document.elementFromPoint(cw/2,ch-1);
    if(hit&&view.contains(hit))safe=Math.max(safe,ch-visible.height);
  }
  var c=canvasSize(cw,ch,window.innerWidth,window.innerHeight,visible,lastW,lastH,safe),w=c.w,h=c.h;
  var origin=canvasOrigin(cw,ch,c,window.visualViewport,lastX,lastY);
  if(document.body.classList.contains("osk-docked")&&(!window.visualViewport||window.visualViewport.scale===1)){
    var panel=document.querySelector(".mios-osk:not([hidden])");
    if(panel)h=Math.min(h,Math.max(1,Math.floor(panel.getBoundingClientRect().top-origin.y)));
  }
  if(w<1||h<1)return;
  lastW=w;lastH=h;lastX=origin.x;lastY=origin.y;
  var dpr=window.devicePixelRatio||1,rect=view.getBoundingClientRect(),vv=window.visualViewport,
      nativePhone=!cfg.embed&&(earlyGrid||document.documentElement.hasAttribute("data-mios-native-desktop"))&&
        phoneWindow(phoneState,later,cfg.phoneMax);
  if(vv&&vv.scale!==1&&phoneState.frame&&nativePhone)return;
  var gw=Math.abs(rect.width-w)<1?rect.width:w,gh=Math.abs(rect.height-h)<1?rect.height:h,
      maxW=cfg.maxW,maxH=cfg.maxH;
  // A Guacamole size acknowledgement does not include the compositor scale.
  // A user can request a touch-sized raster even if the host stays at 1x.
  // Keep enough room for the entire picture, without zooming pointer input.
  if(nativePhone&&largeControls){
    var limit=Math.floor(cfg.logicalShort*1.25)-1;
    if(gw<=gh)maxW=Math.min(maxW||limit,limit);
    else maxH=Math.min(maxH||limit,limit);
  }
  var grid=nativePhone&&settledGrid(phoneState,later,gw,gh,dpr,maxW,maxH,cfg.logicalShort);
  if($("touchsize"))$("touchsize").hidden=!nativePhone;
  if(!nativePhone){clearTimeout(phoneState.timer);clearTimeout(phoneState.leave);phoneState={};}
  else if(!grid)return; // wait for a measurable viewport before attaching the stream
  var r=grid||fit(w,h,dpr,cfg.maxW,cfg.maxH),
      key=w+"x"+h+"@"+dpr+"@"+origin.x+","+origin.y+"@"+(grid?r.pixels.join("x"):"auto");
  if(installedWindow&&!grid)r=wholeFrame(w,h,dpr,r);
  if(key===last)return;last=key;
  document.documentElement.style.setProperty("--mh-device-px",1/dpr+"px");
  document.documentElement.style.setProperty("--mios-view-x",origin.x+"px");
  document.documentElement.style.setProperty("--mios-view-y",origin.y+"px");
  document.documentElement.style.setProperty("--mios-visible-width",w+"px");
  document.documentElement.style.setProperty("--mios-visible-height",h+"px");
  f.style.width=r.width+"px";f.style.height=r.height+"px";f.style.left=(origin.x+r.left)+"px";f.style.top=(origin.y+r.top)+"px";
  f.style.transform=r.scale===1?"":"scale("+r.scale+")";
  if(grid)f.dataset.plannedScale120=String(grid.scale120);
  else delete f.dataset.plannedScale120;
  f.setAttribute("data-pixels",r.pixels.join("x"));onFit();nudgeFrame();
  if(canLoad&&!f.hasAttribute("src"))f.src=cfg.src;}
function later(){if(!raf)raf=requestAnimationFrame(size);}
window.addEventListener("resize",later);
if(window.visualViewport){window.visualViewport.addEventListener("resize",later);window.visualViewport.addEventListener("scroll",later);}
if(typeof ResizeObserver==="function")new ResizeObserver(later).observe(view);
window.addEventListener("pageshow",later);
window.addEventListener("focus",later);
document.addEventListener("focusin",later);
document.addEventListener("focusout",later);
if(typeof MutationObserver==="function")new MutationObserver(later).observe(document.documentElement,{attributes:true,attributeFilter:["data-mios-native-dock","data-mios-native-desktop"]});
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
  if(st.stage!=="ok"&&f.dataset.framebuffer){
    delete f.dataset.framebuffer;
    document.body.dataset.displayAdaptive="unverified";
    document.body.dataset.displayResolution="pending";
    lastRemote="";
  }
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
canLoad=true;if(last)f.src=cfg.src;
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
var fillByDefault=phone,fillDisplay=fillByDefault,layoutChoice=fillByDefault;
function updateDisplayLayout(){
  var g=guac(),client=g&&g.managed&&g.managed.client;if(!client)return;
  try{
    var d=client.getDisplay(),props=g.managed.clientProperties,geometry=displayLayout(f.clientWidth,f.clientHeight,d.getWidth(),d.getHeight());
    if(!geometry||!props)return;
    document.body.setAttribute("data-display-aspect",geometry.matched?"matched":"letterboxed");
    var expected=(f.getAttribute("data-pixels")||"").split("x").map(Number),
      resolution=expected.length===2&&d.getWidth()===expected[0]&&d.getHeight()===expected[1];
    if(document.body.dataset.stage==="ok")f.dataset.framebuffer=d.getWidth()+"x"+d.getHeight();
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
$("touchsize").addEventListener("click",function(){
  if(this.hidden)return;
  // The previous plan is not an acknowledgement. An explicit change
  // starts a new negotiation without inheriting its scale constraints.
  clearTimeout(phoneState.timer);clearTimeout(phoneState.leave);phoneState={};
  largeControls=!largeControls;
  this.setAttribute("aria-pressed",String(largeControls));
  this.textContent=largeControls?"Restore automatic sizing":"Larger controls";
  menus("");later();
});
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
  if(!immersive&&!earlyGrid&&!document.documentElement.hasAttribute("data-mios-native-dock")&&!choseKeys&&osk&&window.MiosOsk.mobile&&window.MiosOsk.mobile(window))glassKeys(true);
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

/// Picture in picture of the signed-in client's own canvas: no second connection, and nothing once the sign-in ends.
const PIP_JS: &str = r##"
// Only the interactive, same-origin client is a PiP source. Never create a
// second tunnel or sample a login screen, an iframe surface or the browser UI.
(function desktopPictureInPicture(){
  var button=$("pip"),active=null,root=document.documentElement;
  if(!button||cfg.embed||!cfg.signedIn)return;
  function nativeView(){return root.hasAttribute("data-mios-native-dock");}
  function live(){
    if(nativeView()||document.body.dataset.stage!=="ok"||!state.hidden||!navigator.onLine)return null;
    try{
      if(f.contentWindow.location.origin!==location.origin||Array.from(f.contentDocument.querySelectorAll("input[type=password]")).some(function(n){return n.getClientRects().length;}))return null;
      var g=guac(),m=g&&g.managed;
      if(!m||m.requiredParameters||!m.clientState||m.clientState.connectionState!=="CONNECTED")return null;
      var d=m.client.getDisplay();
      return d&&typeof d.flatten==="function"&&d.getWidth()>0&&d.getHeight()>0?d:null;
    }catch(e){return null;}
  }
  function method(v){
    if(!HTMLCanvasElement.prototype.captureStream)return "";
    if(document.pictureInPictureEnabled&&typeof v.requestPictureInPicture==="function")return "standard";
    try{
      if(typeof v.webkitSupportsPresentationMode==="function"&&typeof v.webkitSetPresentationMode==="function"&&
          v.webkitSupportsPresentationMode("picture-in-picture"))return "webkit";
    }catch(e){}
    return "";
  }
  function present(v){
    return document.pictureInPictureElement===v||v.webkitPresentationMode==="picture-in-picture";
  }
  function refresh(){
    button.hidden=nativeView()||document.body.dataset.stage!=="ok";
    if(active&&(!live()||live()!==active.display))stop(active,false);
  }
  function unavailable(){
    button.textContent="PiP unavailable here";button.setAttribute("aria-pressed","false");
    button.title="This browser or Home Screen app could not show live video in picture-in-picture.";
    button.setAttribute("aria-label",button.title);
    wake();
  }
  function stop(s,fail){
    if(!s||s!==active)return;
    active=null;
    clearInterval(s.tick);clearTimeout(s.deadline);
    if(s.auth)s.auth.abort();
    if(s.lock)s.lock.abort();
    var v=s.video;
    // Clear first, so a browser retaining its last frame cannot expose it.
    if(s.ctx){s.ctx.fillStyle="black";s.ctx.fillRect(0,0,s.canvas.width,s.canvas.height);}
    try{
      if(document.pictureInPictureElement===v)document.exitPictureInPicture().catch(function(){});
      else if(v.webkitPresentationMode==="picture-in-picture")v.webkitSetPresentationMode("inline");
    }catch(e){}
    v.pause();
    if(s.stream)s.stream.getTracks().forEach(function(track){track.stop();});
    v.srcObject=null;v.remove();s.canvas.width=s.canvas.height=0;
    button.textContent="Picture in picture";button.removeAttribute("title");
    button.removeAttribute("aria-label");button.setAttribute("aria-pressed","false");
    if(fail)unavailable();
  }
  function proof(s){
    if(s.auth||s!==active)return;
    // This resource is protected by the Portal session even on older servers.
    // Conditional GET checks authorization before the ETag, never a second login.
    var req=s.auth=new AbortController(),headers=s.tag?{"If-None-Match":s.tag}:{};
    var timeout=setTimeout(function(){req.abort();},4000);
    fetch("/portal/home.js",{credentials:"same-origin",mode:"same-origin",redirect:"error",
        cache:"no-store",signal:req.signal,headers:headers}).then(function(r){
      if(s!==active||s.auth!==req)return;
      if(r.body)r.body.cancel().catch(function(){});
      if(!(r.status===304&&s.tag)&&!(r.status===200&&/javascript/.test(r.headers.get("Content-Type")||""))){
        stop(s,true);return;
      }
      s.tag=r.headers.get("ETag")||s.tag;s.valid=s.expires=Date.now()+10000;
    }).catch(function(){if(s.auth===req)stop(s,true);}).finally(function(){
      clearTimeout(timeout);if(s.auth===req)s.auth=null;
    });
  }
  // flatten() allocates a full-resolution copy. For a large display, read
  // bounded scanlines straight from the client's already-flushed visible
  // layers into the same small output canvas. Never resize the remote display.
  var frameLimit=4194304,secondLimit=8000000;
  function dimensions(w,h){
    return Number.isInteger(w)&&Number.isInteger(h)&&w>0&&h>0&&Math.max(w,h)<=4096;
  }
  function scanPlan(d,w,h,c){
    var base=d.getDefaultLayer(),seen=new Set(),layers=[],work=0,lines=0;
    var scale=Math.min(c.width/w,c.height/h),ox=(c.width-w*scale)/2,oy=(c.height-h*scale)/2;
    if(!base||base.width!==w||base.height!==h)throw Error();
    function visit(layer,x,y,opacity,depth){
      if(!layer||depth>16||seen.has(layer)||seen.size>=64)throw Error();
      seen.add(layer);
      if(!Number.isSafeInteger(x)||!Number.isSafeInteger(y)||!Number.isFinite(layer.alpha)||
          layer.alpha<0||layer.alpha>255)throw Error();
      var alpha=opacity*layer.alpha/255;
      if(!alpha||layer.width===0||layer.height===0)return;
      // Do not silently omit a transformed or inaccessible window.
      var matrix=layer.matrix;
      if(!dimensions(layer.width,layer.height)||!layer.children||
          matrix&&(matrix.length!==6||[1,0,0,1,0,0].some(function(n,i){return matrix[i]!==n;})))throw Error();
      var l=Math.max(0,x),t=Math.max(0,y),r=Math.min(w,x+layer.width),b=Math.min(h,y+layer.height);
      if(r>l&&b>t){
        var source=layer.getCanvas();
        if(!source||source.ownerDocument!==f.contentDocument||source.localName!=="canvas"||
           source.width<layer.width||source.height<layer.height)throw Error();
        var top=Math.round(oy+t*scale),rows=Math.round(oy+b*scale)-top;
        var left=Math.round(ox+l*scale),cols=Math.round(ox+r*scale)-left;
        if(rows>0&&cols>0){
          work+=(r-l)*rows;
          lines+=rows;
          if(work>frameLimit||lines>2048)throw Error();
          layers.push({source:source,sx:l-x,sy:t-y,sw:r-l,sh:b-t,left:left,top:top,
            cols:cols,rows:rows,alpha:alpha});
        }
      }
      var children=[];
      for(var id in layer.children){
        if(!Object.prototype.hasOwnProperty.call(layer.children,id))continue;
        var child=layer.children[id];
        if(!child||!Number.isFinite(child.z)||children.length>=64)throw Error();
        children.push(child);
      }
      children.sort(function(a,b){
        if(a.z!==b.z)return a.z-b.z;
        var order=a.getElement().compareDocumentPosition(b.getElement());
        if(order&Node.DOCUMENT_POSITION_DISCONNECTED)throw Error();
        return order&Node.DOCUMENT_POSITION_FOLLOWING?-1:1;
      });
      children.forEach(function(child){visit(child,x+child.x,y+child.y,alpha,depth+1);});
    }
    visit(base,0,0,1,0);
    if(!work)throw Error();
    return {work:work,layers:layers};
  }
  function paintRows(ctx,plan){
    ctx.save();
    try{
      ctx.imageSmoothingEnabled=false;
      plan.layers.forEach(function(l){
        ctx.globalAlpha=l.alpha;
        for(var i=0;i<l.rows;i++){
          var sy=l.sy+Math.floor((i+0.5)*l.sh/l.rows);
          ctx.drawImage(l.source,l.sx,sy,l.sw,1,l.left,l.top+i,l.cols,1);
        }
      });
    }finally{ctx.restore();}
  }
  function budget(s,now,cost){
    if(cost<1||cost>frameLimit)return false;
    s.recent=s.recent.filter(function(r){return now-r.time<1000;});
    var used=s.recent.reduce(function(total,r){return total+r.work;},0);
    if(s.recent.length>=6||used+cost>secondLimit)return false;
    s.recent.push({time:now,work:cost});
    s.next=now+Math.max(1000/6,1000*cost/secondLimit);
    return true;
  }
  function draw(s){
    if(s!==active)return;
    if(live()!==s.display||s.stream&&!s.stream.active){stop(s,true);return;}
    if(!s.valid)return; // awaiting the initial proof or an online network handoff
    if(Date.now()>s.valid){stop(s,true);return;}
    if(s.valid-Date.now()<5000)proof(s);
    var d=s.display,w=d.getWidth(),h=d.getHeight();
    if(!dimensions(w,h)){stop(s,true);return;}
    var now=performance.now();
    if(now<s.next)return;
    try{
      var c=s.canvas,x=s.ctx,plan=w*h>frameLimit?scanPlan(d,w,h,c):null;
      if(!budget(s,now,plan?plan.work:w*h))return;
      x.fillStyle="black";x.fillRect(0,0,c.width,c.height);
      if(plan)paintRows(x,plan);
      else{
        var picture=d.flatten(),scale=Math.min(c.width/w,c.height/h),dw=w*scale,dh=h*scale;
        x.drawImage(picture,(c.width-dw)/2,(c.height-dh)/2,dw,dh);
      }
      // A foreign-origin layer taints the output. Stop instead of serving a stale frame.
      x.getImageData(0,0,1,1);
      if(!s.stream){
        s.stream=c.captureStream(6);
        var track=s.stream.getVideoTracks()[0];
        if(!track)throw Error();
        track.addEventListener("ended",function(){stop(s,true);});
        s.video.srcObject=s.stream;
        s.video.play().catch(function(){stop(s,true);});
      }
    }catch(e){stop(s,true);}
  }
  function entered(s){
    if(s!==active||!present(s.video))return;
    clearTimeout(s.deadline);s.entered=true;
    button.textContent="Exit picture in picture";button.setAttribute("aria-pressed","true");
    menus("");
  }
  function open(s){
    if(s!==active||live()!==s.display||!s.valid||Date.now()>s.valid||document.hidden){stop(s,true);return;}
    var v=s.video;
    if(v.readyState<1)return;
    var api=method(v);
    if(!api){stop(s,true);return;}
    clearTimeout(s.deadline);
    s.deadline=setTimeout(function(){if(!present(v))stop(s,true);else entered(s);},3500);
    try{
      if(api==="standard")v.requestPictureInPicture().then(function(){entered(s);},function(){stop(s,true);});
      else v.webkitSetPresentationMode("picture-in-picture");
    }catch(e){stop(s,true);}
  }
  button.addEventListener("click",function(e){
    if(!e.isTrusted||document.hidden||nativeView())return;
    if(active){
      if(active.entered||present(active.video))stop(active,false);
      else if(active.ready)open(active);
      return;
    }
    var d=live(),v=document.createElement("video");
    if(!d||!HTMLCanvasElement.prototype.captureStream||
       (!document.pictureInPictureEnabled&&!v.webkitSetPresentationMode)){unavailable();return;}
    var c=document.createElement("canvas"),w=d.getWidth(),h=d.getHeight();
    if(!dimensions(w,h)){unavailable();return;}
    var ratio=Math.min(1,960/Math.max(w,h),Math.sqrt(518400/(w*h)));
    c.width=Math.max(1,Math.floor(w*ratio));c.height=Math.max(1,Math.floor(h*ratio));
    var s=active={display:d,canvas:c,ctx:c.getContext("2d",{alpha:false}),video:v,
        next:0,recent:[],valid:0,expires:Date.now()+10000,stream:null,tag:"",entered:false,ready:false};
    if(!s.ctx){stop(s,true);return;}
    v.muted=true;v.defaultMuted=true;v.playsInline=true;v.autoplay=false;v.controls=false;
    v.setAttribute("aria-hidden","true");v.tabIndex=-1;
    v.style.cssText="position:fixed;inset:0;width:1px;height:1px;opacity:0;pointer-events:none";
    document.body.appendChild(v);
    button.textContent="Preparing PiP…";button.removeAttribute("aria-label");
    v.addEventListener("loadedmetadata",function(){
      if(active!==s)return;
      s.ready=true;button.textContent="Open picture in picture";wake();
      // Some WebKit versions consume activation while the first frame is prepared.
      // In that case require another deliberate tap, never an automatic retry.
      if(navigator.userActivation&&navigator.userActivation.isActive)open(s);
    },{once:true});
    v.addEventListener("enterpictureinpicture",function(){entered(s);});
    v.addEventListener("leavepictureinpicture",function(){stop(s,false);});
    v.addEventListener("webkitpresentationmodechanged",function(){
      if(present(v))entered(s);else if(s.entered)stop(s,false);
    });
    v.addEventListener("error",function(){stop(s,true);});
    s.deadline=setTimeout(function(){stop(s,true);},15000);
    proof(s);s.tick=setInterval(function(){
      if(Date.now()>s.expires)stop(s,true);
      else draw(s);
    },100);
    // Use only pre-existing idle-detection permission, never request a new grant.
    if(window.IdleDetector&&navigator.permissions)navigator.permissions.query({name:"idle-detection"}).then(function(p){
      if(s!==active||p.state!=="granted")return;
      var lock=new IdleDetector();s.lock=new AbortController();
      lock.addEventListener("change",function(){if(lock.screenState==="locked")stop(s,false);});
      lock.start({threshold:60000,signal:s.lock.signal}).catch(function(){stop(s,false);});
    }).catch(function(){});
  });
  new MutationObserver(refresh).observe(document.body,{attributes:true,attributeFilter:["data-stage"]});
  new MutationObserver(refresh).observe(root,{attributes:true,attributeFilter:["data-mios-native-dock"]});
  function end(){stop(active,false);}
  // A route change need not tear down a healthy Guacamole tunnel. Recheck
  // access before sampling more pixels. Actual offline or lost clients end PiP.
  function handoff(){
    var s=active;
    if(!s)return;
    if(live()!==s.display){stop(s,false);return;}
    // Do not reuse an in-flight pre-handoff authorization response.
    if(s.auth){s.auth.abort();s.auth=null;}
    s.valid=0;
    proof(s);
  }
  if(navigator.connection&&navigator.connection.addEventListener)
    navigator.connection.addEventListener("change",handoff);
  window.addEventListener("online",handoff);
  window.addEventListener("pagehide",end);window.addEventListener("offline",end);
  document.addEventListener("freeze",end);
  f.addEventListener("load",end);
  document.addEventListener("visibilitychange",function(){
    if(document.hidden&&active&&!present(active.video))end();
    else if(active)draw(active);
  });
  refresh();
})();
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
  // The rest of a tap must not reach what lies under a keyboard that has just closed: the stream would take the focus.
  el.addEventListener("touchend",function(ev){if(ev.cancelable)ev.preventDefault();},{passive:false});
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
    use crate::routing::portal_proxy::render_terminal_html;
    use axum::{body::to_bytes, body::Body, http::Request, routing::post, Form, Router};
    use std::{collections::BTreeSet, sync::Mutex};
    use tower::ServiceExt;

    const CID: &str = "bWlvc0BtaW9zLWI1NTAAYwBtaW9z"; // mios@mios-b550, data source mios
    const TREE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

    fn merged(port: u16) -> Value {
        json!({"ports": {"guacamole_web": port}, "guacamole": {"url_path": "/guacamole/", "runtime_dir": "guac", "data_source": "mios"},
               "network": {"loopback": "127.0.0.1"}, "colors": {"bg": "#101010", "fg": "red"}})
    }

    fn page(merged: Value, glass: &str, theme: &str) -> Page {
        Page {
            cfg: AppConfig::new(&merged, &json!({}), &json!({})),
            merged,
            pwa: String::new(),
            glass: glass.into(),
            theme: theme.into(),
        }
    }

    fn app(settings: &str) -> Arc<App> {
        let app = App::for_test(settings, &[]);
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

    /// (status, headers, body)
    async fn read(response: Response) -> (u16, HeaderMap, String) {
        let (head, body) = response.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap().to_vec();
        let body = String::from_utf8(body).unwrap();
        (head.status.as_u16(), head.headers, body)
    }

    /// What the page's script reads.
    fn settings_of(page: &str) -> Value {
        let (_, cfg) = page.split_once("id=\"cfg\">").unwrap();
        serde_json::from_str(cfg.split_once("</script>").unwrap().0).unwrap()
    }

    /// Runtime files of a machine whose Guacamole has these connections.
    fn runtime(ids: &[&str]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let rows: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
        let rows = json!({"data_source": "mios", "data": rows}).to_string();
        std::fs::create_dir(root.path().join("guac")).unwrap();
        std::fs::write(root.path().join("guac/connections.json"), rows).unwrap();
        root
    }

    #[tokio::test]
    async fn only_the_owner_gets_a_desktop_and_a_refusal_carries_no_token() {
        let good = merged(8220);
        let bare =
            json!({"ports": {"guacamole_web": 8220}, "guacamole": {"url_path": "/guacamole"}});
        let odd = json!({"ports": {"guacamole_web": 1}, "guacamole": {"url_path": "/a b", "portal_proxy": "//evil"}});
        let named = format!("/portal/proxy/8220/guacamole/#/client/{CID}");
        #[rustfmt::skip]
        let rows = [
            (&good, "YQBjAGI=", "/portal/proxy/8220/guacamole/#/client/YQBjAGI%3D"),
            (&bare, CID, &named),
            (&odd, "YQ", "/portal/proxy/1/#/client/YQ"),
        ];
        for (settings, cid, src) in rows {
            assert_eq!(
                stream_src(settings, cid).as_deref(),
                Some(src),
                "stream {cid}"
            );
        }
        for cid in ["", "a b", &"x".repeat(600), "<script>", "YQ==\n"] {
            assert_eq!(stream_src(&good, cid), None, "stream {cid:?}");
        }
        #[rustfmt::skip]
        let rows = [
            json!({"guacamole_web": 70000}), json!({"guacamole_web": 0}), json!({"guacamole_web": "8220"}),
            json!({"guacamole_web": true}), json!({"guacamole_web": null}), Value::Null,
        ];
        for ports in rows {
            let settings = json!({"ports": ports, "guacamole": {"url_path": "/guacamole"}});
            assert_eq!(stream_src(&settings, CID), None, "stream at {ports}");
        }

        // What a sign-in to Guacamole gives.
        let token = "T".repeat(32);
        let (port, logins) = guacamole(200, json!({"authToken": token})).await;
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut elsewhere = merged(port);
        elsewhere["network"]["loopback"] = json!("192.0.2.1");
        #[rustfmt::skip]
        let rows = [
            ("refused", merged(guacamole(403, json!({"authToken": token})).await.0), "p"),
            ("no token", merged(guacamole(200, json!({"authToken": "a\"b"})).await.0), "p"),
            ("no object", merged(guacamole(200, json!([])).await.0), "p"),
            ("another machine", elsewhere, "p"),
            ("no password", merged(port), ""),
            ("nothing there", merged(1), "p"),
            ("no answer", merged(silent.local_addr().unwrap().port()), "p"),
        ];
        for (label, settings, password) in rows {
            assert_eq!(
                guacamole_token(&settings, "u", password, 1).await,
                "",
                "sign-in: {label}"
            );
        }
        assert!(
            logins.lock().unwrap().is_empty(),
            "a sign-in that must not be tried"
        );

        #[rustfmt::skip]
        let rows = [
            (json!({"uid": 1000, "is_admin": true, "username": "owner"}), true),
            (json!({"uid": 2000, "is_admin": false, "username": "guest"}), false),
            (json!({"uid": 1001, "is_admin": true, "username": "another-admin"}), false),
            (json!({"uid": "1000", "is_admin": true}), false),
            (json!({}), false),
        ];
        for (session, owner) in rows {
            assert_eq!(is_owner(&session), owner, "{session}");
        }

        // Who gets which page. An owner of None is never asked for: nothing would be shown anyway.
        let (app, page) = (app(""), page(merged(port), "", ""));
        let ids = [
            "mios@mios-b550",
            "mios@mios-ps5",
            "gnome@mios-b550",
            "mios@twice",
            "MIOS@Twice",
        ];
        let root = runtime(&ids);
        let mesh = &[
            "https://mios-ps5.tail1.ts.net",
            "https://portal.tail1.ts.net",
        ][..];
        let over_mesh = format!("frame-ancestors 'self' {} {}", mesh[0], mesh[1]);
        let (over_mesh, alone) = (over_mesh.as_str(), "frame-ancestors 'self'");
        let (mine, other, unknown) = (Some(Some(true)), Some(Some(false)), Some(None));
        let b550 = &["mios-b550"][..];
        let both = &["mios-b550", "mios-ps5"][..];
        let named = |cid| (Wanted::Named(cid), &[][..]);
        let own = |names: &[&str], parents: &'static [&'static str]| {
            let names: BTreeSet<_> = names.iter().map(|n| n.to_string()).collect();
            let place = portal_home::Place {
                names,
                parents: parents.iter().map(|p| p.to_string()).collect(),
            };
            (Wanted::Own(place), parents)
        };
        let refused = "owner only";
        let no_answer = "could not check your sign-in";
        #[rustfmt::skip]
        let rows = [
            ("the owner", named(CID), false, mine, 200, alone),
            ("the owner's tile", named(CID), true, mine, 200, alone),
            ("another person", named(CID), false, other, 403, refused),
            ("no login database", named(CID), false, unknown, 503, no_answer),
            ("list", named(""), false, mine, 200, ""),
            ("list, another person", named(""), false, other, 403, refused),
            ("list, no login database", named(""), false, unknown, 503, no_answer),
            ("a malformed id", named("a b"), false, None, 404, "no browser stream"),
            ("own, over the mesh", own(b550, mesh), false, mine, 200, over_mesh),
            ("own, no known mesh", own(b550, &[]), false, mine, 200, alone),
            ("own, a tile", own(b550, mesh), true, mine, 200, over_mesh),
            ("own, another person", own(b550, mesh), false, other, 403, refused),
            ("own, no login database", own(b550, mesh), false, unknown, 503, no_answer),
            ("own, two of its names", own(both, mesh), false, None, 404, "no browser stream"),
            ("own, one name, two connections", own(&["twice"], mesh), false, None, 404, "no browser stream"),
            ("own, no connection", own(&["x570"], mesh), false, None, 404, "no browser stream"),
            ("own, no name", own(&[], mesh), false, None, 404, "no browser stream"),
        ];
        for (label, (wanted, parents), embed, owner, status, says) in rows {
            let (is_own, is_list) = (
                matches!(wanted, Wanted::Own(_)),
                matches!(wanted, Wanted::Named("")),
            );
            let owner = async { owner.unwrap_or_else(|| panic!("{label}: asked who it is")) };
            let at = root.path().to_str().unwrap();
            let shown = answer(&app, &page, wanted, embed, owner, at).await;
            let (got, headers, body) = read(shown).await;
            assert_eq!(got, status, "{label}");
            assert_eq!(headers["cache-control"], "no-store", "{label}");
            assert_eq!(
                headers["content-type"], "text/html; charset=utf-8",
                "{label}"
            );
            let signed_in = std::mem::take(&mut *logins.lock().unwrap());
            if status != 200 || is_list {
                assert!(signed_in.is_empty() && !body.contains("token"), "{label}");
                assert!(!headers.contains_key("content-security-policy"), "{label}");
            }
            if status != 200 {
                assert!(
                    body.contains(says) && !body.contains("?c="),
                    "{label}: {body}"
                );
                continue;
            }
            assert_eq!(headers["referrer-policy"], "no-referrer", "{label}");
            if is_list {
                assert_eq!(body.matches("?c=").count(), ids.len(), "{label}");
                continue;
            }
            assert_eq!(
                signed_in,
                [("machine".to_owned(), "p&w +~é".to_owned())],
                "{label}"
            );
            assert_eq!(headers["content-security-policy"], says, "{label}");
            assert_eq!(body.contains("<body data-embed>"), embed, "{label}");
            let cfg = settings_of(&body);
            let open = if embed {
                format!("/portal/desktop?c={CID}")
            } else {
                String::new()
            };
            for (key, want) in [
                (
                    "src",
                    json!(format!(
                        "/portal/proxy/{port}/guacamole/#/client/{CID}?token={token}"
                    )),
                ),
                ("signedIn", json!(true)),
                ("own", json!(is_own)),
                ("parents", json!(parents)),
                ("embed", json!(embed)),
                ("open", json!(open)),
                ("adaptiveDisplay", json!(false)),
            ] {
                assert_eq!(cfg[key], want, "{label}: {key}");
            }
        }

        // The list of this machine's desktops.
        let some = runtime(&["windows@x570", "a<b>"]);
        #[rustfmt::skip]
        let rows = [
            ("/nowhere", "No desktop on this machine"),
            ("/nowhere", r#"href="/portal/proxy/8220/guacamole/">Guacamole in the browser"#),
            (some.path().to_str().unwrap(), concat!(
                r#"<ul><li><a class="go mios-glass" href="/portal/desktop?c=YTxiPgBjAG1pb3M%3D">a&lt;b&gt;</a></li>"#,
                r#"<li><a class="go mios-glass" href="/portal/desktop?c=d2luZG93c0B4NTcwAGMAbWlvcw%3D%3D">windows@x570</a></li></ul>"#
            )),
        ];
        for (at, part) in rows {
            let page = self::page(merged(8220), "", "");
            let list = answer(
                &app,
                &page,
                Wanted::Named(""),
                false,
                async { Some(true) },
                at,
            );
            let (_, _, body) = read(list.await).await;
            assert!(body.contains(part), "list at {at}: {body}");
        }

        // From where the page opens: any connection, and this machine's own desktop.
        let headers = |dest: Option<&str>, site: Option<&str>| {
            let given = [("sec-fetch-dest", dest), ("sec-fetch-site", site)];
            let given = given
                .into_iter()
                .filter_map(|(name, value)| Some((name, value?)));
            given
                .map(|(name, value)| {
                    (
                        header::HeaderName::from_static(name),
                        value.parse().unwrap(),
                    )
                })
                .collect::<HeaderMap>()
        };
        #[rustfmt::skip]
        let rows = [
            (None, true, true),
            (Some("none"), true, true),
            (Some("same-origin"), true, true),
            (Some("same-site"), false, true),
            (Some("cross-site"), false, false),
            (Some("SAME-SITE"), false, false),
            (Some("same-site, none"), false, false),
            (Some(""), false, false),
        ];
        for (site, named, mine) in rows {
            let headers = headers(None, site);
            let opens = (may_open(&headers, false), may_open(&headers, true));
            assert_eq!(opens, (named, mine), "from {site:?}");
        }
        let frame = Some("iframe");
        #[rustfmt::skip]
        let rows = [
            (frame, Some("same-origin"), "1", true),
            (frame, Some("same-origin"), "0", false),
            (frame, Some("same-origin"), "", false),
            (Some("document"), Some("same-origin"), "1", false),
            (Some("document"), Some("none"), "1", false),
            (frame, Some("same-site"), "1", false),
            (frame, Some("cross-site"), "1", false),
            (None, None, "1", false),
        ];
        for (dest, site, flag, tile) in rows {
            assert_eq!(
                embedded(&headers(dest, site), flag),
                tile,
                "tile in {dest:?} from {site:?} with {flag:?}"
            );
        }

        // The same through the routes.
        let app = self::app("[ports]\nguacamole_web = 1\n[guacamole]\nurl_path = '/guacamole'\n");
        let ask = |uri: String, signed_in: bool, name: &'static str, value: &str| {
            let request = Request::get(uri).header(name, value);
            let request = request.extension(auth::Scope {
                signed_in,
                ..auth::Scope::default()
            });
            let request = request.body(Body::empty()).unwrap();
            let reply = router().with_state(app.clone()).oneshot(request);
            async { read(reply.await.unwrap()).await }
        };
        let (cid, cid_own) = (format!("?c={CID}"), format!("?c={CID}&own=1"));
        #[rustfmt::skip]
        let rows = [
            ("?own=1", "cross-site", true, 303, "/#/desktops"),
            (&*cid, "same-site", true, 303, "/#/desktops"),
            (&*cid_own, "same-site", true, 303, "/#/desktops"),
            ("?own=1&own=0", "same-site", true, 303, "/#/desktops"),
            ("?own=true", "same-site", true, 303, "/#/desktops"),
            ("", "same-site", true, 303, "/#/desktops"),
            ("?own=1", "same-site", false, 303, "/login"),
            // This machine's own desktop may open from another one; there is none here.
            ("?own=1", "same-site", true, 404, ""),
            // Let in by the gate, but no person's own session.
            (&*cid, "same-origin", true, 403, ""),
            ("", "none", true, 403, ""),
        ];
        for (query, site, signed_in, status, to) in rows {
            let (got, headers, _) = ask(
                format!("/portal/desktop{query}"),
                signed_in,
                "sec-fetch-site",
                site,
            )
            .await;
            let sent = headers
                .get("location")
                .map_or("", |to| to.to_str().unwrap());
            assert_eq!((got, sent), (status, to), "{query} {site}");
        }

        // The keyboard script is asked for again by its tag.
        let (status, headers, body) =
            ask("/portal/osk.js".into(), true, "if-none-match", "\"old\"").await;
        assert_eq!(
            (status, &headers["content-type"], &headers["cache-control"]),
            (
                200,
                &"text/javascript; charset=utf-8".parse().unwrap(),
                &"no-cache".parse().unwrap()
            ),
            "keyboard"
        );
        assert!(body.contains("root.MiosOsk="), "keyboard");
        assert!(
            !body.contains("password") && !body.contains("token"),
            "keyboard"
        );
        let tag = headers["etag"].to_str().unwrap();
        let (status, _, body) = ask("/portal/osk.js".into(), true, "if-none-match", tag).await;
        assert_eq!((status, body.as_str()), (304, ""), "keyboard, held already");
        let tag = script(&HeaderMap::new(), "x".into()).headers()["etag"].clone();
        assert_eq!(
            tag, "\"2d711642b726b04401627ca9fbac32f5\"",
            "tag of a script"
        );
        let held = HeaderMap::from_iter([(header::IF_NONE_MATCH, tag)]);
        assert_eq!(script(&held, "y".into()).status(), 200, "another script");
    }

    /// The literal sizes, times, blurs and colours in a style; what no setting could mean is allowed.
    fn literals(css: &str) -> Vec<String> {
        const ALLOWED: [&str; 9] = [
            "0px", "1px", "50%", "100%", "-50%", "100vw", "100vh", "100dvh", "100lvh",
        ];
        let sizes = r"-?(?<![\w.#-])\d*\.?\d+(?:px|%|rem|em|vh|vw|dvh|lvh|svh|ch|pt|s|ms)(?![\w-])";
        let looks = r"blur\(\d|#[0-9a-fA-F]{3,8}\b|\brgba?\(";
        let all = fancy_regex::Regex::new(&format!("{sizes}|{looks}")).unwrap();
        let found = all
            .find_iter(css)
            .map(|found| found.unwrap().as_str().to_owned());
        found
            .filter(|found| !ALLOWED.contains(&found.as_str()))
            .collect()
    }

    /// The --* variables a page reads that neither the shared glass nor the page itself (its style or its scripts) sets.
    fn undefined(page: &str, glass: &str) -> Vec<String> {
        let all = |pattern: &str, text: &str| -> BTreeSet<String> {
            let pattern = Regex::new(pattern).unwrap();
            pattern
                .captures_iter(text)
                .map(|found| found[1].to_owned())
                .collect()
        };
        let mut set = all(
            r#"setProperty\("(--[\w-]+)""#,
            &[page, CONTROLS_JS].concat(),
        );
        set.extend(all(r"(--mios-[\w-]+)\s*:", page));
        set.extend(all(r"(--[\w-]+)\s*:", glass));
        let read = all(r"var\((--[\w-]+)", &[page, OSK_CSS].concat());
        read.difference(&set).cloned().collect()
    }

    /// The declarations of the first rule with this selector.
    fn rule<'a>(css: &'a str, selector: &str) -> &'a str {
        let (_, body) = css.split_once(&format!("{selector}{{")).unwrap();
        body.split_once('}').unwrap().0
    }

    #[tokio::test]
    async fn the_page_follows_the_settings_and_works_in_a_browser() {
        // Settings that do not pass fall back to the shipped ones.
        let vendor = json!({"portal": {"app": {"osk_dvh": [40, 20, 70], "toolbar": "top-center"}, "home": {"phone_max_px": 700}}, "desktop": {"scaling": {"min_logical_short_px": 400}}});
        let mine = json!({"portal": {
            "app": {"osk_dvh": [50, 30, 80], "osk_px": [800, 400, 1200], "repeat_ms": [300, 30], "toolbar": "top-left",
                    "touch_mode": "direct", "first_frame_s": 7, "short_name": "<My>\n \"box\""},
            "home": {"phone_max_px": 600}}, "desktop": {"scaling": {"min_logical_short_px": 1}}});
        let bad = json!({"portal": {
            "app": {"osk_dvh": [10, 30, 80], "osk_px": "wide", "repeat_ms": [0, 30, 1], "toolbar": "bottom",
                    "touch_mode": "mouse", "first_frame_s": true, "stream_max_width_px": -3},
            "home": {"phone_max_px": 100, "title": "A title that is longer than an icon's name"}}, "desktop": {"scaling": {"min_logical_short_px": 4097}}});
        let none = json!({});
        let shown = |cfg: &AppConfig| {
            json!([
                cfg.toolbar,
                cfg.touch_mode,
                cfg.first_frame_s,
                cfg.max_width,
                cfg.max_height,
                cfg.phone_max,
                cfg.short_at,
                cfg.logical_short,
                cfg.short_name,
                cfg.osk_dvh,
                cfg.osk_px,
                cfg.repeat_ms
            ])
        };
        #[rustfmt::skip]
        let rows = [
            ("own", &mine, &vendor, json!(480.5),
             json!(["top-left", "direct", 7, 0, 0, 600, 480, 1, "My box", [50, 30, 80], [800, 400, 1200], [300, 30]])),
            ("bad", &bad, &vendor, json!("tall"),
             json!(["top-center", "touchpad", 20, 0, 0, 700, 520, 400, "A title that is longer t", [40, 20, 70], [980, 420, 1680], [450, 45]])),
            ("none", &none, &none, Value::Null,
             json!(["top-left", "touchpad", 20, 0, 0, 760, 520, 360, "MiOS", [38, 22, 72], [980, 420, 1680], [450, 45]])),
        ];
        for (label, own, vendor, short_at, want) in rows {
            let cfg = AppConfig::new(own, vendor, &json!({"short_at_px": short_at}));
            assert_eq!(shown(&cfg), want, "{label} settings");
        }

        // The shipped settings are read without the machine's own, and one broken file does not take the others with it.
        let root = tempfile::tempdir().unwrap();
        #[rustfmt::skip]
        let rows = [
            ("usr/share/mios/mios.toml", "[portal.home]\nphone_max_px = 700\n"),
            ("usr/lib/mios/mios.d/05-broken.toml", "[portal.app\n"),
            ("usr/lib/mios/mios.d/10-app.toml", "[portal.app]\ntoolbar = \"top-center\"\n"),
            ("etc/mios/mios.toml", "[portal.app]\ntoolbar = \"top-left\"\n"),
        ];
        for (path, text) in rows {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let at = root.path().to_str().unwrap();
        let app = App::for_test("", &[("MIOS_TOML_ROOT", at), ("HOME", at)]);
        assert_eq!(
            app.part::<Vendor>().0,
            json!({"portal": {"home": {"phone_max_px": 700}, "app": {"toolbar": "top-center"}}}),
            "shipped settings"
        );

        // Neither an address, a name, a colour nor the theme carries markup into a page.
        let mut plain = page(merged(1), "", "x\"><script>");
        plain.cfg.short_name = "A<b>".into();
        let tile = Some("/portal/desktop?c=abc");
        let full = plain.desktop("/x</script><b>", true, None, None);
        let embed = plain.desktop("/x", true, tile, None);
        #[rustfmt::skip]
        let rows = [
            ("id=\"state\" role=\"status\"", true),
            ("id=\"retry\"", true),
            ("</script><b>", false),
            ("A<b>", false),
            ("--bg:#101010;", true),
            ("--fg:red", false),
            ("<nav id=\"bar\" data-place=\"top-left\"", true),
            ("--mh-g-filter:", false),
        ];
        for (part, there) in rows {
            assert_eq!(full.contains(part), there, "page: {part}");
        }
        // The tile has no controls, and its click goes to a page of this origin only.
        let mic =
            format!("<span id=\"mic\" hidden role=\"status\">{MIC_ACTIVE_GLYPH} Microphone</span>");
        #[rustfmt::skip]
        let rows = [
            "id=\"bar\"", "id=\"kbd\"", "src=\"/portal/osk.js\"", "id=\"keys\"", "id=\"oskbtn\"", "id=\"devbtn\"", "microphone", &mic,
            MIC_ACTIVE_GLYPH,
        ];
        for part in rows {
            assert!(
                full.contains(part) && !embed.contains(part),
                "only the full page: {part}"
            );
        }
        for part in [
            "<body data-embed>",
            "view.inert=true",
            "},location.origin);",
            "\"open\": \"/portal/desktop?c=abc\"",
        ] {
            assert!(
                embed.contains(part) && !full.contains(part),
                "only the tile: {part}"
            );
        }
        assert!(
            !embed.contains("\"*\""),
            "the tile's message has an address"
        );
        // Whole pages, from the Python.
        let mut whole = page(merged(1), "", "dark");
        whole.pwa = portal_assets::pwa_head(&portal_glass::tests::app(), None);
        let mesh = ["https://a.tail1.ts.net".to_owned()];
        #[rustfmt::skip]
        let rows = [
            ("page", None, None, "d17c3c903236bfcc7b0450a8a5fe41936a04e1b73aa90df111d0b0e10f08585e"),
            ("tile", tile, None, "242eb6c543633e9fe74721054462ea11500ef842706fc5242412b263c88f69a7"),
            ("own", None, Some(&mesh[..]), "e0800b6ba85eddaf0a5ab2c13c71c4c48d74bcad74379e92c5dee1cba0390001"),
        ];
        for (label, open, parents, want) in rows {
            let got = whole.desktop("/x", true, open, parents);
            assert_eq!(portal_glass::tests::sha(&got), want, "the whole {label}");
        }
        // The Android app carries the same grid for older servers.
        let tools = "tools/mios-portal-app/app/src/main/assets/desktop-grid.js";
        let root = std::env::var("MIOS_TOML_ROOT").unwrap_or_else(|_| TREE.into());
        if let Ok(carried) = std::fs::read_to_string(format!("{root}/{tools}")) {
            let (grid, _) = FIT_JS.split_once("\nfunction fit(").unwrap();
            assert!(carried.contains(grid), "{tools} has another grid");
        }
        plain.cfg.toolbar = PLACES[1];
        assert!(
            plain
                .desktop("/x", true, None, None)
                .contains("data-place=\"top-center\""),
            "the toolbar's place"
        );
        for (theme, want) in [
            ("light", "light"),
            ("dark", "dark"),
            ("", "dark"),
            ("x\"><script>", "dark"),
        ] {
            plain.theme = theme.into();
            let pages = [
                plain.desktop("/x", true, None, None),
                plain.desktop("/x", true, tile, None),
                plain.picker(&[], ""),
            ];
            for page in pages {
                assert!(
                    page.contains(&format!("<html lang=\"en\" data-theme=\"{want}\">")),
                    "theme {theme:?}"
                );
            }
        }

        // No size, time, blur or colour is written in a style.
        let own_style = |page: &str| {
            let (_, css) = page.rsplit_once("<style>").unwrap();
            css.split_once("</style>")
                .unwrap()
                .0
                .replacen(":root{--bg:#101010;}", "", 1)
        };
        let picker = own_style(&plain.picker(&[], ""));
        for (label, css) in [
            ("page", own_style(&full)),
            ("tile", own_style(&embed)),
            ("picker", picker.clone()),
            ("keyboard", OSK_CSS.into()),
        ] {
            assert_eq!(literals(&css), [""; 0], "{label}");
        }
        #[rustfmt::skip]
        let rows = [
            ("transition:opacity .4s", ".4s"), ("opacity:.35;blur(12px)", "blur(1"), ("border-radius:14px", "14px"),
            ("background:#f55", "#f55"), ("gap:8px", "8px"),
        ];
        for (bad, found) in rows {
            assert_eq!(literals(&[PAGE_CSS, bad].concat())[0], found, "{bad}");
        }
        assert_eq!(
            literals(&picker.replace("var(--c-text)", "var(--c-text,#fff)"))[0],
            "#fff",
            "picker with a colour"
        );

        // The pages are drawn with the shipped glass and follow it.
        let text = std::fs::read_to_string(format!("{TREE}/usr/share/mios/mios.toml")).unwrap();
        let env = [("MIOS_TOML_ROOT", TREE)];
        let app = App::for_test(&text, &env);
        let merged = portal_home::merged(&app);
        let glass_of = |change: &dyn Fn(&mut Value)| {
            let mut merged = merged.clone();
            change(&mut merged);
            portal_glass::glass_head(&app, Some(&merged))
        };
        let glass = glass_of(&|_| ());
        let mut vendor = Page {
            cfg: AppConfig::read(&app, &merged),
            ..page(merged.clone(), &glass, "dark")
        };
        let full = vendor.desktop("/x", true, None, None);
        assert!(full.contains(&glass), "the page draws the shipped glass");
        vendor.theme = "light".into();
        let refused = vendor.message(
            StatusCode::FORBIDDEN,
            "Owner only",
            NOT_FOR_YOU,
            "Refused",
            "bad",
        );
        let (status, _, refused) = read(refused).await;
        assert_eq!(status, 403, "message page");
        for part in [
            "<html lang=\"en\" data-theme=\"light\">",
            "<span class=\"mh-pill bad\">Refused</span>",
            "href=\"/#/desktops\"",
            "class=\"mios-glass\"",
            &glass,
        ] {
            assert!(refused.contains(part), "message page: {part}");
        }
        vendor.theme = "dark".into();
        #[rustfmt::skip]
        let rows = [
            ("glass", &*glass, ":root", "--mh-g-filter:blur("),
            ("glass", &glass, ":root", "--mh-raised:linear-gradient(var(--mh-page-tint),var(--mh-page-tint)),var(--mh-glass)"),
            ("toolbar", &full, "#bar a,#bar button", "background:var(--mh-raised)"),
            ("toolbar", &full, "#bar a,#bar button", "backdrop-filter:var(--mh-g-filter)"),
            ("menu", &full, ".menu", "background:var(--mh-raised)"),
            ("menu", &full, ".menu", "backdrop-filter:var(--mh-g-filter)"),
            ("status", &full, "#state", "background:var(--mh-raised)"),
            ("status", &full, "#state", "backdrop-filter:var(--mh-g-filter)"),
            ("keyboard", OSK_CSS, ".mios-osk", "background:var(--mh-raised);"),
            ("keyboard", OSK_CSS, ".mios-osk", "var(--mh-g-edge)"),
            ("key", OSK_CSS, ".mios-osk button", "var(--mh-g-edge)"),
            // On a narrow phone a named key's label shrinks with its row and is never cut.
            ("key row", OSK_CSS, ".mios-osk-row", "container-type:inline-size"),
            ("named key", OSK_CSS, ".mios-osk-rows button[data-named]",
             "font-size:min(var(--mh-fs-sm),calc(var(--mh-osk-label-fluid) * 1cqi))"),
        ];
        for (label, css, selector, part) in rows {
            let css = if label == "glass" {
                css
            } else {
                rule(css, selector)
            };
            assert!(css.contains(part), "{label}: {part}");
        }
        assert!(
            !OSK_CSS.contains(".mios-osk button[data-named]{"),
            "the head's buttons keep their own size"
        );
        let style = &merged["theme"]["portal_style"];
        let fluid = style["osk_label_fluid"].as_f64().unwrap();
        let label = |size: f64| format!("--mh-osk-label-fluid:{size};");
        let set = |key: &'static str, value: Value| {
            move |m: &mut Value| m["theme"]["portal_style"][key] = value.clone()
        };
        #[rustfmt::skip]
        let rows = [
            ("shipped label", glass.clone(), label(fluid)),
            ("a larger label", glass_of(&set("osk_label_fluid", json!(fluid + 1.0))), label(fluid + 1.0)),
            ("a mistyped label is the shipped one", glass_of(&set("osk_label_fluid", json!("big"))), label(fluid)),
            ("a missing label is the shipped one", glass_of(&|m| {
                m["theme"]["portal_style"].as_object_mut().unwrap().remove("osk_label_fluid").unwrap();
            }), label(fluid)),
            ("folded toolbar", glass_of(&set("fold_opacity_pct", json!(50))), "--mh-fold-opacity:50%;".into()),
        ];
        for (row, got, want) in rows {
            assert!(got.contains(&want), "{row}: {want}");
        }
        let frosted = glass_of(&|m| {
            let blur =
                &mut m["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]["blur_strength"];
            *blur = json!(blur.as_f64().unwrap() * 3.0);
        });
        assert_ne!(frosted, glass, "the glass follows the desktop's");
        vendor.glass = frosted;
        assert!(
            vendor
                .desktop("/x", true, None, None)
                .contains(&vendor.glass),
            "the page takes its glass"
        );
        vendor.glass = glass.clone();

        // Every variable that a page reads is defined.
        let device_px =
            r#"document.documentElement.style.setProperty("--mh-device-px",1/dpr+"px");"#;
        let list = vendor.picker(&[("a".into(), "/portal/desktop?c=a".into())], "/g/");
        let bare = glass.replace("--mh-osk-label-fluid:", "--mh-x:");
        assert!(
            full.contains(device_px),
            "the frost is scaled to device pixels"
        );
        #[rustfmt::skip]
        let rows = [
            ("page", full.clone(), &glass, None),
            ("tile", vendor.desktop("/x", true, tile, None), &glass, None),
            ("list", list, &glass, None),
            ("unscaled", full.replace(device_px, ""), &glass, Some("--mh-device-px")),
            ("misspelt", full.replacen("var(--mh-g-edge)", "var(--mh-g-edg)", 1), &glass, Some("--mh-g-edg")),
            ("without the label's size", full.replace(&glass, &bare), &bare, Some("--mh-osk-label-fluid")),
        ];
        for (label, page, glass, missing) in rows {
            assert_eq!(undefined(&page, glass), Vec::from_iter(missing), "{label}");
        }

        // The page's own functions and the keyboard module, by themselves.
        let rows = scripts();
        let asked: Vec<_> = rows.iter().map(|(_, script, _)| *script).collect();
        let default = AppConfig::new(&none, &none, &none);
        let changed = AppConfig::new(&mine, &none, &none);
        let page = [FIT_JS, KEYS_JS, STAGE_JS].join("\n");
        let input = json!({"page": page, "osk": osk_js(&default), "mine": osk_js(&changed), "asked": asked});
        let Some(got) = portal_glass::tests::node(SCRIPTS, &input) else {
            return;
        };
        for (i, (label, script, want)) in rows.iter().enumerate() {
            assert_eq!(&got["told"][i], want, "{label}: {script}");
        }
        let (local, named) = (
            ["Caps", "abc", "sym", "fn", "Combo", "Device", "Hide"],
            x11(),
        );
        let keys = got["keys"].as_object().unwrap();
        for (key, sym) in keys {
            let mut text = key.chars();
            let want = match (named.get(key.as_str()), text.next().unwrap(), text.next()) {
                (Some(sym), ..) => json!(sym),
                (None, ' '..='~' | '\u{a0}'..='\u{ff}', None) => {
                    json!(key.chars().next().unwrap() as u32)
                }
                (None, other, None) => json!(0x0100_0000 | other as u32),
                _ => {
                    assert!(local.contains(&key.as_str()), "key {key}");
                    Value::Null
                }
            };
            assert_eq!(*sym, want, "key {key}");
        }
        let has = "a z 0 9 ! ~ \\ \" Caps Combo abc sym fn"
            .split(' ')
            .chain(named.into_keys());
        for key in has {
            assert!(keys.contains_key(key), "the keyboard has {key}");
        }

        // The pages in an emulated phone and on a wide screen, over a stand-in for Guacamole.
        vendor.cfg.first_frame_s = 2;
        let mut pages = json!({"/portal/osk.js": osk_js(&vendor.cfg), "/guac.html": GUACAMOLE});
        for how in ["draw", "login", "tunnel", "never", "sized"] {
            let src = format!("/guac.html#/client/x?how={how}");
            pages[format!("/{how}.html")] = vendor.desktop(&src, true, None, None).into();
        }
        let src = "/guac.html#/client/x?how=draw";
        pages["/draw-embed.html"] = vendor.desktop(src, true, tile, None).into();
        vendor.cfg.toolbar = PLACES[1];
        pages["/wide.html"] = vendor.desktop(src, true, None, None).into();
        let colours = Value::Object(portal_glass::colors(&app, Some(&merged)));
        pages["/term.html"] =
            render_terminal_html(8310, "Console", &colours, &glass, 0.0, None).into();
        let person = auth::Scope {
            signed_in: true,
            ..auth::Scope::default()
        };
        let request = Request::builder()
            .extension(person)
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let (status, _, home) = read(portal_home::home_page(&app, &request).await).await;
        assert!(
            status == 200 && home.contains("/portal/home.js"),
            "home {status}: {home:.600}"
        );
        pages["/home.html"] = home.into();
        let input = json!({"pages": pages, "assets": format!("{TREE}/usr/share/mios"), "dvh": vendor.cfg.osk_dvh, "px": vendor.cfg.osk_px});
        let got = portal_glass::tests::node(BROWSER, &input).unwrap();
        if let Some(why) = got["skipped"].as_str() {
            eprintln!("skipped: {why}");
            return;
        }
        let ran = got.as_object().unwrap();
        assert_eq!(ran.len(), 24, "{got}");
        for (label, failure) in ran {
            assert!(
                failure.is_null(),
                "in the browser, {label}: {}",
                failure.as_str().unwrap_or_default()
            );
        }
    }

    /// The X11 keysyms of the keys with a name (keysymdef.h), apart from the module's own table.
    #[rustfmt::skip]
    fn x11() -> HashMap<&'static str, u32> {
        const F: [&str; 12] = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
        let functions = F.into_iter().zip(0xFFBE..);
        HashMap::from([
            ("Esc", 0xFF1B), ("Tab", 0xFF09), ("Enter", 0xFF0D), ("Bksp", 0xFF08), ("Del", 0xFFFF), ("Ins", 0xFF63),
            ("Home", 0xFF50), ("End", 0xFF57), ("PgUp", 0xFF55), ("PgDn", 0xFF56), ("Left", 0xFF51), ("Up", 0xFF52),
            ("Right", 0xFF53), ("Down", 0xFF54), ("PrtSc", 0xFF61), ("Menu", 0xFF67), ("Space", 0x20), ("Shift", 0xFFE1),
            ("Ctrl", 0xFFE3), ("Alt", 0xFFE9), ("Super", 0xFFEB),
        ]).into_iter().chain(functions).collect()
    }

    /// What each expression over the page's scripts gives.
    #[rustfmt::skip]
    fn scripts() -> Vec<(&'static str, &'static str, Value)> {
        let (shift, ctrl, alt, del, back, t) = (0xFFE1, 0xFFE3, 0xFFE9, 0xFFFF, 0xFF08, 0x74);
        vec![
            ("fit without a limit", "fit(393,852,3,0,0)",
             json!({"width": 393, "height": 852, "scale": 1, "left": 0, "top": 0, "pixels": [1179, 2556]})),
            ("fit within a limit", "fit(852,393,3,1920,1080).pixels", json!([1920, 882])),
            ("a capped size is even, so the desktop can draw at scale 2", "[[402,874],[440,956],[393,852],[874,402]].map(c=>{
              const r=fit(...c,3,1600,1600),p=r.pixels;return [p,p.every(n=>n%2===0),Math.max(...p)<=1600,r.width*r.scale>=c[0]-1e-6,r.height*r.scale>=c[1]-1e-6];})",
             json!([[[732, 1596], true, true, true, true], [[732, 1596], true, true, true, true],
                    [[738, 1596], true, true, true, true], [[1596, 732], true, true, true, true]])),
            // It covers the whole canvas: rounding may cut a sliver off one side, never leave a bar.
            ("fit covers the canvas", "[[393,852],[852,393]].map(c=>{const r=fit(...c,3,1920,1080),w=r.width*r.scale-c[0],h=r.height*r.scale-c[1];
              return w>=-1e-6&&h>=-1e-6&&w<5&&h<5&&Math.abs(r.left+w/2)<1e-6&&Math.abs(r.top+h/2)<1e-6&&r.pixels[1]<=1080;})", json!([true, true])),
            ("canvas", "canvasSize(393,852,393,852,{scale:1,width:393,height:852},0,0)", json!({"w": 393, "h": 852})),
            ("canvas above a device keyboard", "canvasSize(393,852,393,852,{scale:1,width:393,height:500},393,852)", json!({"w": 393, "h": 500})),
            ("canvas in a pinch", "canvasSize(393,852,393,852,{scale:2.5,width:150,height:300},393,852)", json!({"w": 393, "h": 852})),
            ("canvas over the safe area alone, and above a keyboard", "[759,490].map(height=>canvasSize(393,852,393,852,{scale:1,width:393,height},393,852,93))",
             json!([{"w": 393, "h": 852}, {"w": 393, "h": 490}])),
            ("a whole window keeps its shape and an even size", "[[440,956],[393,852],[956,440],[820,1180],[360,740]].every(([w,h])=>{const r=wholeFrame(w,h,3,fit(w,h,3,1600,1600));
              return r.left===0&&r.top===0&&Math.abs(r.width*r.scale-w)<1e-6&&Math.abs(r.height*r.scale-h)<1e-6&&r.pixels.every(n=>n%2===0&&n>0&&n<=1600);})", json!(true)),
            ("a phone's grid at a fractional ratio", "[[484.0336,1048.7395],[1048.7395,484.0336]].map(([w,h])=>{const r=phoneGrid(w,h,2.975000143,1600,1600,360);
              return [r.pixels,[r.width,r.height].map(n=>Math.trunc(n*2.975000143)),r.pixels.every(n=>n*120%180===0),[r.left,r.top].every(n=>n>=0&&n<.01)];})",
             json!([[[642, 1392], [642, 1392], true, true], [[1392, 642], [1392, 642], true, true]])),
            // Each size also divides by the scale before it: [ratio, the last size, its scale, how many of ten were right].
            ("a phone's grid through keyboards and turns", "[1.25,1.5,2,2.625,2.75,2.975000143,3,4].map(d=>{let k=240,right=0,r;
              for(const [w,h] of [[484,1048],[484,976],[484,603],[484,708],[484,599],[484,300],[484,474],[484,763],[1048,484],[484,1048]]){
                r=phoneGrid(w,h,d,1600,1600,360,k);if(!r)break;const p=r.pixels;
                right+=p.every((n,i)=>n===Math.trunc([r.width,r.height][i]*d)&&n>0&&n<=1600&&n%2===0&&n*120%k===0&&n*120%r.scale120===0)
                  &&r.scale120>=120&&r.scale120<=300&&r.scale120%30===0&&r.width*r.scale<=w+1e-6&&r.height*r.scale<=h+1e-6?1:0;k=r.scale120;}
              return d===2.975000143?[right,r.pixels,k]:[right];})",
             json!([[10], [10], [10], [10], [10], [10, [642, 1392], 180], [10], [10]])),
            ("a phone's grid within other limits", "(r=>[r.pixels,r.scale120])(phoneGrid(411,891,3.5,1920,3840,360,240))", json!([[728, 1578], 240])),
            ("no grid for a size that is none", "[[0,1,2],[1,-1,2],[100,100,NaN],[300,400,0]].map(([w,h,d])=>phoneGrid(w,h,d,1600,1600,360))",
             json!([null, null, null, null])),
            ("canvas of a turning phone is never square", "[[956,440,440,956],[440,956,956,440],[956,440,956,200]].map(([w,h,width,height])=>
              canvasSize(w,h,w,h,{scale:1,width,height},440,956))", json!([{"w": 956, "h": 440}, {"w": 440, "h": 956}, {"w": 956, "h": 200}])),
            ("canvas not laid out yet", "canvasSize(0,0,393,852,null,0,0)", json!({"w": 393, "h": 852})),
            ("origin follows the keyboard's pan", "canvasOrigin(393,852,{w:393,h:500},{scale:1,offsetLeft:0,offsetTop:90},0,0)", json!({"x": 0, "y": 90})),
            ("origin in a pinch", "canvasOrigin(393,852,{w:393,h:500},{scale:2,offsetLeft:50,offsetTop:300},0,90)", json!({"x": 0, "y": 90})),
            ("origin of a full canvas", "canvasOrigin(393,852,{w:393,h:852},{scale:1,offsetLeft:0,offsetTop:90},0,90)", json!({"x": 0, "y": 0})),
            ("origin stays inside", "canvasOrigin(852,393,{w:800,h:350},{scale:1,offsetLeft:500,offsetTop:-2},0,0)", json!({"x": 52, "y": 0})),
            ("an installed app", "[[true,false],[undefined,true],[undefined,false]].map(([standalone,matches])=>
              standaloneMode({navigator:{standalone},matchMedia:()=>({matches})}))", json!([true, true, false])),
            ("an installed phone alone starts immersive", "[immersiveDefault(true,true),immersiveDefault(true,false),immersiveDefault(false,true)]",
             json!([true, false, false])),
            ("the real picture's shape", "[displayLayout(393,852,1280,720),displayLayout(393,852,1179,2556),displayLayout(852,393,2556,1179)].map(l=>l.matched)
              .concat(displayLayout(393,852,1280,720).fill>displayLayout(393,852,1280,720).fit,displayLayout(0,393,1280,720))", json!([false, true, true, true, null])),
            ("a fill only by choice", "(()=>{const l=displayLayout(393,852,1280,720),p={autoFit:true,minScale:l.fit,maxScale:3,scale:l.fit};
              return [setGuacLayout(p,l,true),p.autoFit,Math.abs(p.scale-852/720)<1e-9,setGuacLayout(p,l,false),p.autoFit];})()",
             json!([true, false, true, true, true])),
            ("no fill without limits", "(()=>{const p={autoFit:false,minScale:NaN,maxScale:3},l=displayLayout(393,852,1280,720);
              return [setGuacLayout(p,l,true),p.autoFit,setGuacLayout({},l,true)];})()", json!([false, true, false])),
            ("typed characters", r#"["a","\n","\u00e9","\u20ac"].map(keysymOf)"#, json!([97, 0xFF0D, 0xE9, 0x0100_20AC])),
            ("stage: a picture", "stage({drawn:true})", json!(["ok", false, ""])),
            ("stage: connecting", "stage({ms:0})", json!(["first-frame", false, ""])),
            ("stage: sign-in", "stage({found:false,login:true,ms:0})", json!(["sign-in", true, "The Portal could not sign you in to the desktop stream."])),
            ("stage: tunnel", "stage({state:'TUNNEL_ERROR',ms:0})", json!(["tunnel", true, "The connection to the desktop was lost."])),
            ("stage: no page", "stage({loaded:false,found:false})", json!(["page", true, "The desktop stream did not load."])),
            ("stage: no client", "stage({found:false})", json!(["client", true, "The desktop stream did not start."])),
            ("stage: no picture", "stage({})", json!(["first-frame", true, "The desktop has not sent a picture yet."])),
            ("stage: waits for a password", "stage({asks:true})", json!(["prompt", false, ""])),
            ("stage: a picture ends the wait", "stage({asks:true,drawn:true})", json!(["ok", false, ""])),
            ("stage: a lost tunnel is said first", "stage({asks:true,state:'TUNNEL_ERROR'}).slice(0,2)", json!(["tunnel", true])),
            ("modifiers are held around a key", "typed(e=>['Ctrl','Alt','t'].forEach(e.tap))",
             json!([[1, ctrl], [1, alt], [1, t], [0, t], [0, alt], [0, ctrl]])),
            ("a modifier lasts one key", "typed(e=>['Ctrl','Alt','t','t'].forEach(e.tap)).slice(6)", json!([[1, t], [0, t]])),
            ("a second tap locks", "typed(e=>['Shift','Shift','a','b'].forEach(e.tap))",
             json!([[1, shift], [1, 0x41], [0, 0x41], [0, shift], [1, shift], [1, 0x42], [0, 0x42], [0, shift]])),
            ("a third tap lets go", "typed(e=>['Shift','Shift','Shift','a'].forEach(e.tap))", json!([[1, 0x61], [0, 0x61]])),
            ("Ctrl+Alt+Del", "typed(e=>e.tap('Combo'))", json!([[1, ctrl], [1, alt], [1, del], [0, del], [0, alt], [0, ctrl]])),
            ("Caps is local", "typed(e=>['Caps','q','Ctrl','q'].forEach(e.tap))",
             json!([[1, 0x51], [0, 0x51], [1, ctrl], [1, 0x71], [0, 0x71], [0, ctrl]])),
            ("a held key repeats", "typed(e=>{e.down('Bksp');fire();fire();e.up();})",
             json!([[1, back], [0, back], [1, back], [0, back], [1, back], [0, back]])),
            ("its delays, and none after it", "(()=>{let d;typed(e=>{e.down('Bksp');d=[fire(),fire()];e.up();});return d.concat(timers.filter(Boolean).length);})()",
             json!([450, 45, 0])),
            ("the settings reach the keyboard", "keyboard(d.mine).DEFAULTS",
             json!({"dvh": [50, 30, 80], "px": [800, 400, 1200], "repeat": [300, 30], "floatAt": 600})),
            // Three broken keyboards show that the rows above can fail.
            ("broken: releases out of order", "typed(e=>['Ctrl','Alt','t'].forEach(e.tap),['h.mods.slice().reverse().forEach','h.mods.slice().forEach']).slice(4)",
             json!([[0, ctrl], [0, alt]])),
            ("broken: a wrong keysym", "typed(e=>e.tap('Del'),['Del:0xFFFF','Del:0xFF9F'])", json!([[1, 0xFF9F], [0, 0xFF9F]])),
            ("broken: a modifier stays", "typed(e=>['Ctrl','t','t'].forEach(e.tap),['if(e.mods[m]===1)e.mods[m]=0;','']).slice(4)",
             json!([[1, ctrl], [1, t], [0, t], [0, ctrl]])),
        ]
    }

    /// Evaluates each expression of `asked` beside the page's functions, and gives the keysym of every key.
    const SCRIPTS: &str = r#"
const d = JSON.parse(require('fs').readFileSync(0, 'utf8'));
(0, eval)(d.page);
let timers = [];
const fire = () => { const at = timers.findLastIndex(Boolean), [run, ms] = timers[at]; timers[at] = null; run(); return ms; };
const keyboard = (js) => { (0, eval)(js); return globalThis.MiosOsk; };
// What the keyboard sends for `steps`; `change` replaces a part of its script first.
const typed = (steps, change = ['', '']) => {
  if (!d.osk.includes(change[0])) throw Error(change[0]);
  const log = [];
  timers = [];
  steps(keyboard(d.osk.replace(...change)).engine((k, p) => log.push([p ? 1 : 0, k]),
    { setTimeout: (run, ms) => timers.push([run, ms]), clearTimeout: (t) => { timers[t - 1] = null; } }));
  return log;
};
const stage = (change) => Object.values(stageOf({ loaded: true, login: false, found: true, state: 'CONNECTED', drawn: false, ms: 25000, limit: 20000, ...change }));
const told = d.asked.map((script) => eval(script));
const { LAYERS, cell, keysym } = keyboard(d.osk), ids = Object.values(LAYERS).flat(2).map((key) => cell(key).id);
process.stdout.write(JSON.stringify({ told, keys: Object.fromEntries(ids.map((id) => [id, keysym(id)])) }));
"#;

    /// The page the stream's frame shows: an angular-shaped scope whose client draws (or fails) as the address says.
    const GUACAMOLE: &str = r##"<!DOCTYPE html><html><body style="margin:0"><div class="main" id="m" style="width:100%;height:100vh"></div>
<script>
var q=new URLSearchParams((location.hash.split("?")[1])||""),how=q.get("how")||"draw",w=0,h=0;
window.resizes=[];window.addEventListener("resize",function(){window.resizes.push([innerWidth,innerHeight]);});
window.taps=[];window.keys=[];
document.addEventListener("pointerdown",function(e){taps.push([e.clientX,e.clientY,innerWidth,innerHeight]);});
if(how==="login"){document.body.innerHTML='<div class="login-ui"><div class="login-fields"><input type="password"></div></div>';}
else{
  var layer=document.createElement("canvas");layer.width=layer.height=0;
  var display=window.display={getWidth:function(){return w;},getHeight:function(){return h;},getDefaultLayer:function(){return {getCanvas:function(){return layer;}};}};
  window.remoteFrame=function(width,height){w=width;h=height;layer.width=w;layer.height=h;
    var x=layer.getContext("2d");x.fillStyle="#000";x.fillRect(0,0,w,h);};
  window.composites=0;
  display.flatten=function(){var copy=document.createElement("canvas");
    copy.width=w;copy.height=h;copy.getContext("2d").drawImage(layer,0,0);composites++;return copy;};
  var client=window.client={client:{sendKeyEvent:function(p,k){keys.push([p,k]);},getDisplay:function(){return display;}},
              clientState:{connectionState:"CONNECTING"},clientProperties:{autoFit:true,minScale:0.1,maxScale:3,scale:0.1}};
  window.guacProps=client.clientProperties;
  var scope={client:client,$parent:null,$applyAsync:function(){}};
  window.angular={element:function(){return {scope:function(){return scope;}};}};
  setTimeout(function(){
    if(how==="draw")remoteFrame(1280,720);
    // "sized": the size is known but nothing is painted yet (a transparent layer), which is not a picture.
    if(how==="sized"){w=1280;h=720;layer.width=1280;layer.height=720;}
    if(how==="draw"||how==="sized")client.clientState.connectionState="CONNECTED";
    if(how==="tunnel")client.clientState.connectionState="TUNNEL_ERROR";
  },300);
}
</script></body></html>"##;

    /// Runs the pages in Chromium, which stands in for a phone's own browser: {case: null, or what failed}.
    const BROWSER: &str = r##"
const assert = require('node:assert/strict'), { readFileSync } = require('fs');
const input = JSON.parse(readFileSync(0, 'utf8'));
const near = (got, want, by, what) => assert.ok(Math.abs(got - want) <= by, `${what}: ${got}, not ${want}`);
const box = (page, at) => page.locator(at).boundingBox();
const has = (page, name) => page.evaluate((name) => document.body.hasAttribute(name), name);
const docked = (page) => page.evaluate(() => document.body.classList.contains('osk-docked'));
const stream = (page) => page.frameLocator('#stream').locator('body');
const tall = (page) => page.waitForFunction(() => document.querySelector('#stream').getBoundingClientRect().height > 660);
const key = (page, id) => page.tap(`.mios-osk [data-k=${id}]`);
// The part of the page a device keyboard leaves visible.
const visible = (page, height, offsetTop, type = 'resize') => page.evaluate(([height, offsetTop, type]) => {
  const now = { height, ...(offsetTop === undefined ? {} : { offsetTop }) };
  for (const [name, value] of Object.entries(now)) Object.defineProperty(visualViewport, name, { configurable: true, value });
  visualViewport.dispatchEvent(new Event(type));
}, [height, offsetTop, type]);
const installed = () => Object.defineProperty(navigator, 'standalone', { value: true });
const socket = () => {
  window.framesSent = [];
  window.WebSocket = class {
    constructor() { this.readyState = 0; setTimeout(() => { this.readyState = 1; this.onopen(); }, 0); }
    send(bytes) { window.framesSent.push(new TextDecoder().decode(bytes)); }
  };
};
// Only the browser's own small window is made up; the canvas, the video and its track are real.
const pip = () => {
  Object.defineProperty(document, 'pictureInPictureEnabled', { value: true });
  Object.defineProperty(document, 'pictureInPictureElement', { get: () => window.pipVideo || null });
  HTMLVideoElement.prototype.requestPictureInPicture = function () {
    window.pipVideo = this;
    window.pipTrack = this.srcObject.getVideoTracks()[0];
    this.dispatchEvent(new Event('enterpictureinpicture'));
    return Promise.resolve({});
  };
  document.exitPictureInPicture = async () => {
    const video = window.pipVideo;
    window.pipVideo = null;
    video.dispatchEvent(new Event('leavepictureinpicture'));
  };
  // What is drawn into the small picture, and from how many pixels.
  const { captureStream } = HTMLCanvasElement.prototype, { drawImage, fillRect } = CanvasRenderingContext2D.prototype;
  const small = (c) => c.width === 960 && c.height === 540;
  window.budget = [];
  HTMLCanvasElement.prototype.captureStream = function (rate) { window.output = this; window.rate = rate; return captureStream.call(this, rate); };
  CanvasRenderingContext2D.prototype.fillRect = function (...args) {
    if (small(this.canvas)) budget.push({ at: performance.now(), pixels: 0 });
    return fillRect.apply(this, args);
  };
  CanvasRenderingContext2D.prototype.drawImage = function (source, ...args) {
    if (small(this.canvas)) {
      if (args.length !== 8 || args[3] !== 1) throw Error('a whole picture is read');
      budget.at(-1).pixels += args[2] * args[3];
    }
    return drawImage.call(this, source, ...args);
  };
};
// Every answer to the question whether the person is still signed in.
const proofs = async (page, status) => {
  const seen = [];
  await page.route('**/portal/home.js', (route) => { seen.push(1); return route.fulfill({ status: status(), contentType: 'application/javascript', body: '' }); });
  return seen;
};
const openPip = async (page, ready) => {
  const press = async () => { await page.click('#handle'); await page.click('#pip'); };
  await press();
  await page.waitForFunction((ready) => eval(ready) || document.querySelector('#pip').textContent === 'Open picture in picture', ready);
  if (!await page.evaluate(ready)) await press();
};
const started = (page) => stream(page).evaluate(() => performance.timeOrigin);
const pixels = (page) => page.getAttribute('#stream', 'data-pixels');
const wide = { viewport: { width: 1100, height: 700 } };
const rows = (page) => page.evaluate(() => JSON.parse(framesSent.at(-1).replace(/^1/, '')).rows);

// name: [device ("" is the phone), page, script before it, what is done]
const cases = {
  'the first picture, a rotation and a touch': ['', 'draw', null, async (page) => {
    assert.ok(await page.isHidden('#state'));
    await key(page, 'Hide');
    await tall(page);
    const at = await box(page, '#stream');
    near(at.width, 390, 1, 'width');
    near(at.height, 664, 1, 'height');
    await page.setViewportSize({ width: 750, height: 342 });
    await page.waitForFunction(() => { const r = document.getElementById('stream').getBoundingClientRect();
      return Math.abs(r.width - 750) < 1.5 && Math.abs(r.height - 342) < 1.5; });
    await page.touchscreen.tap(375, 171);
    const taps = await stream(page).evaluate(() => window.taps);
    assert.equal(taps.length, 1);
    near(taps[0][0] / taps[0][2], 0.5, 0.02, 'tap x');
    near(taps[0][1] / taps[0][3], 0.5, 0.02, 'tap y');
  }],
  'an installed phone fills a fixed picture and claims no resize': ['', 'wide', installed, async (page) => {
    const says = async (name, want) => assert.equal(await page.getAttribute('body', name), want);
    const props = () => stream(page).evaluate(() => window.guacProps);
    await says('data-display-aspect', 'letterboxed');
    await says('data-display-adaptive', 'unverified');
    assert.equal((await props()).autoFit, false);
    assert.ok((await props()).scale > 0.5);
    for (const at of ['#handle', '#morebtn', '#layout']) await page.tap(at);
    assert.equal((await props()).autoFit, true);
    await says('data-display-adaptive', 'unverified');
    for (const at of ['#morebtn', '#layout']) await page.tap(at);
    assert.equal((await props()).autoFit, false);
  }],
  'an installed phone starts without keys and refits': ['', 'wide', installed, async (page) => {
    assert.ok(await has(page, 'data-immersive'));
    assert.ok(await page.isHidden('.mios-osk'));
    assert.ok(await page.isVisible('#handle'));
    await tall(page);
    // Folded, the handle waits at the right edge halfway down, clear of the desktop's own top bar and dock.
    const folded = await box(page, '#handle'), view = page.viewportSize();
    assert.ok(folded.x + folded.width > view.width - 10, 'the folded handle is at the right edge');
    near(folded.y + folded.height / 2, view.height / 2, 3, 'the folded handle');
    await page.tap('#handle');
    await page.tap('#morebtn');
    assert.ok((await box(page, '#handle')).y < 60, 'the open handle is at the top');
    assert.equal(await page.innerText('#full'), 'Exit full screen');
    await page.tap('#full');
    assert.equal(await has(page, 'data-immersive'), false);
    assert.ok(await page.isHidden('#more'));
    await page.tap('#morebtn');
    await page.tap('#full');
    assert.ok(await has(page, 'data-immersive'));
    assert.ok(await page.isHidden('.mios-osk'));
    // Another picture size without another screen size.
    const resizes = await stream(page).evaluate(() => window.resizes.length);
    await stream(page).evaluate(() => window.remoteFrame(720, 1280));
    await page.waitForFunction((n) => document.querySelector('#stream').contentWindow.resizes.length > n, resizes);
    await visible(page, 475, 80, 'scroll');
    await page.waitForFunction(() => Math.abs(document.querySelector('#stream').getBoundingClientRect().top - 80) < 1.5);
    near((await box(page, '#stream')).height, 475, 2, 'height over a device keyboard');
    const handle = await box(page, '#handle');
    assert.ok(handle.y >= 79 && handle.y + handle.height <= 555, 'the handle is visible');
    await visible(page, 664, 0);
    await tall(page);
    // Almost no height left: More stays a menu that scrolls, not one under the keyboard.
    await visible(page, 140, 80);
    await page.waitForFunction(() => document.documentElement.style.getPropertyValue('--mios-view-y') === '80px');
    await page.tap('#handle');
    await page.tap('#morebtn');
    const menu = await box(page, '#more');
    assert.ok(menu.y >= 79 && menu.y + menu.height <= 222, 'the menu is visible');
    assert.equal(await page.locator('#more').evaluate((e) => getComputedStyle(e).overflowY), 'auto');
  }],
  'full screen follows what the browser really does': [{ viewport: { width: 1100, height: 700 } }, 'draw', () => {
    Object.defineProperty(document, 'fullscreenEnabled', { value: true });
    Object.defineProperty(document, 'fullscreenElement', { get: () => window.demoFull || null });
    Element.prototype.requestFullscreen = () => { window.asked = 1; return Promise.reject(new Error('Denied')); };
    document.exitFullscreen = () => { window.asked = 2; return Promise.reject(new Error('Denied')); };
  }, async (page) => {
    const now = (on) => page.evaluate((on) => { window.demoFull = on && document.documentElement; document.dispatchEvent(new Event('fullscreenchange')); }, on);
    const press = async (asked) => {
      await page.click('#handle');
      await page.click('#full');
      await page.waitForFunction((asked) => window.asked === asked, asked);
    };
    await press(1);
    assert.equal(await page.innerText('#full'), 'Full screen');
    assert.equal(await has(page, 'data-immersive'), false);
    await now(true);
    assert.ok(await has(page, 'data-immersive'));
    await press(2);
    assert.ok(await has(page, 'data-immersive'));
    await now(false);
    assert.equal(await has(page, 'data-immersive'), false);
    assert.equal(await page.innerText('#full'), 'Full screen');
  }],
  'a device keyboard shrinks the desktop and gives it back': ['', 'draw', null, async (page) => {
    await key(page, 'Device');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'kbd');
    assert.ok(await page.isHidden('.mios-osk'));
    for (const height of [475, 664]) {
      await visible(page, height);
      await page.waitForFunction((h) => Math.abs(document.querySelector('#stream').getBoundingClientRect().bottom - h) < 1.5, height);
    }
  }],
  'the glass keyboard types with modifiers held around the key': ['', 'draw', null, async (page) => {
    assert.ok(await page.isVisible('.mios-osk'), 'a phone starts with keys');
    assert.equal(await page.getAttribute('.mios-osk', 'data-float'), 'false', 'a phone docks the keyboard');
    assert.ok(await docked(page));
    const at = await box(page, '#stream');
    assert.ok(at.y + at.height <= (await box(page, '.mios-osk')).y + 1, 'the stream is fitted above the keyboard');
    for (const id of ['Ctrl', 'c', 'c']) await key(page, id);
    assert.deepEqual(await stream(page).evaluate(() => window.keys),
      [[1, 0xFFE3], [1, 0x63], [0, 0x63], [0, 0xFFE3], [1, 0x63], [0, 0x63]]);
    assert.notEqual(await page.evaluate(() => document.activeElement.tagName), 'BUTTON', 'a key never takes the focus');
    await key(page, 'Hide');
    assert.ok(await page.isHidden('.mios-osk'));
    assert.equal(await docked(page), false);
  }],
  'a wide screen shows every button and floats a kept keyboard': [{ viewport: { width: 1440, height: 900 } }, 'wide', null, async (page) => {
    assert.ok(await has(page, 'data-wide'));
    assert.ok(await page.isHidden('.mios-osk'), 'a computer starts without keys');
    assert.ok(await page.isHidden('#morebtn'));
    assert.ok(await page.isVisible('#filesbtn'), 'the rarer buttons sit in the bar');
    const look = (at) => page.locator(at).evaluate((e) => { const c = getComputedStyle(e); return [c.backgroundImage, c.boxShadow, c.backdropFilter]; });
    assert.deepEqual(await look('#filesbtn'), await look('#keys'), 'an unfolded button wears the glass of the bar');
    const bar = await box(page, '#bar');
    near(bar.x + bar.width / 2, 720, 2, 'the toolbar is centred');
    const open = async () => { await page.click('#keys'); await page.click('#oskbtn'); };
    await open();
    assert.equal(await page.getAttribute('.mios-osk', 'data-float'), 'true');
    assert.equal(await docked(page), false);
    const size = await box(page, '.mios-osk');
    near(size.width, input.px[0], 1, 'width of the keyboard');
    near(size.height, 900 * input.dvh[0] / 100, 1, 'height of the keyboard');
    const grip = await box(page, '.mios-osk-grip'), x = grip.x + grip.width / 2, y = grip.y + grip.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x, y - 90, { steps: 4 });
    await page.mouse.up();
    const grown = (await box(page, '.mios-osk')).height;
    near(grown, size.height + 90, 2, 'the grip resizes the keyboard');
    assert.notEqual(await page.evaluate(() => localStorage.getItem('mios.osk.h')), null);
    await page.reload();
    await page.waitForSelector('body[data-stage=ok]');
    await open();
    near((await box(page, '.mios-osk')).height, grown, 2, 'the height is kept on this device');
  }],
  'a phone folds the rarer buttons and docks the keyboard': [
    { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true, deviceScaleFactor: 3 }, 'wide', null, async (page) => {
      assert.equal(await has(page, 'data-wide'), false);
      assert.ok(await page.isVisible('#morebtn'));
      assert.ok(await page.isHidden('#filesbtn'), 'folded into More');
      assert.ok((await box(page, '#bar')).x < 40, 'only a wide screen centres the toolbar');
      await page.tap('#morebtn');
      assert.ok(await page.isVisible('#filesbtn'));
      await page.tap('#keys');
      assert.ok(await page.isHidden('.mios-osk'));
      await page.tap('#keys');
      await page.tap('#oskbtn');
      assert.equal(await page.getAttribute('.mios-osk', 'data-float'), 'false');
      near((await box(page, '.mios-osk')).width, 390, 1, 'width of the docked keyboard');
      const frost = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--mh-device-px').trim());
      assert.equal(frost, 1 / 3 + 'px', 'the frost is in device pixels');
    }],
  'the keys of a terminal resize it and send control sequences': ['', 'term', socket, async (page) => {
    assert.ok(await page.isVisible('.mios-osk'));
    const first = await rows(page);
    assert.ok(first > 1);
    const height = async () => (await box(page, '#term')).height;
    assert.ok(await height() <= (await box(page, '.mios-osk')).y + 1);
    for (const id of ['a', 'Shift', 'z', 'Ctrl', 'c', 'Up', 'Enter']) await key(page, id);
    assert.deepEqual(await page.evaluate(() => framesSent.filter((f) => f[0] === '0').map((f) => f.slice(1))), ['a', 'Z', '\x03', '\x1b[A', '\r']);
    await key(page, 'Hide');
    await page.waitForFunction(() => framesSent.some((f) => f[0] === '1'));
    assert.ok(await rows(page) > first);
    await page.touchscreen.tap(70, 160);
    await key(page, 'Device');
    assert.ok(await page.isHidden('.mios-osk'));
    assert.equal(await page.getAttribute('.xterm-helper-textarea', 'inputmode'), 'text');
    await visible(page, 315);
    assert.ok(await height() <= 315);
    assert.ok(await rows(page) < first);
  }],
  'a short console keeps its rows above the keyboard': ['', 'term', socket, async (page) => {
    for (const [width, height] of [[780, 360], [640, 200], [360, 780]]) {
      await page.setViewportSize({ width, height });
      await page.waitForFunction((h) => Math.abs(document.querySelector('#term').offsetHeight + document.querySelector('.mios-osk').offsetHeight - h) <= 1, height);
      const keys = await box(page, '.mios-osk');
      assert.ok(keys.height <= height * input.dvh[2] / 100 + 1, `${width}x${height}: keys ${keys.height}`);
      assert.ok(keys.y >= (await box(page, '#term')).height - 1, `${width}x${height}: keys at ${keys.y}`);
      assert.ok(await rows(page) > 1, `${width}x${height}: rows`);
    }
  }],
  'a narrow terminal with a mouse has no keys': [{ viewport: { width: 390, height: 664 } }, 'term', socket, async (page) => {
    assert.ok(await page.isHidden('.mios-osk'));
    assert.equal((await box(page, '#term')).height, 664);
  }],
  "a framed terminal follows the outer page's visible part": ['', 'home', socket, async (page) => {
    await page.waitForSelector('#mh-main');
    await page.evaluate(() => { document.getElementById('mh-main').innerHTML = '<div class="mh-frame" data-term><iframe src="/term.html"></iframe></div>'; });
    const frame = page.frameLocator('[data-term] iframe'), size = () => box(page, '[data-term] iframe');
    await frame.locator('.xterm-helper-textarea').waitFor({ state: 'attached' });
    await frame.locator('.mios-osk [data-k=Device]').tap();
    assert.ok(await frame.locator('.mios-osk').isHidden());
    const { height } = await size();
    await visible(page, 370);
    const less = await size();
    assert.ok(less.height < height && less.y + less.height <= 370, `${less.y} + ${less.height}`);
    await visible(page, 664);
    near((await size()).height, height, 1, 'height given back');
  }],
  'a large desktop in a small window is read line by line from the one client': [wide, 'wide', pip, async (page) => {
    const seen = await proofs(page, () => 200);
    await stream(page).evaluate(() => {
      remoteFrame(3840, 2160);
      const canvas = display.getDefaultLayer().getCanvas();
      window.first = client;
      window.flat = 0;
      display.flatten = () => { flat++; throw Error('no whole copy'); };
      const layer = (c, x, y, z) => ({ width: c.width, height: c.height, alpha: 255, x, y, z, matrix: [1, 0, 0, 1, 0, 0], children: {}, getCanvas: () => c, getElement: () => c });
      const tile = (colour, z) => {
        const c = Object.assign(document.createElement('canvas'), { width: 400, height: 200 }), g = c.getContext('2d');
        g.fillStyle = colour;
        g.fillRect(0, 0, 400, 200);
        return layer(c, 80, 80, z);
      };
      window.base = layer(canvas, 0, 0, 0);
      display.getDefaultLayer = () => base;
      base.children = { upper: { ...tile('red', 2), alpha: 128 }, lower: tile('blue', 1) };
    });
    const since = await started(page);
    await openPip(page, '!!window.pipVideo');
    await page.waitForFunction(() => window.pipVideo && pipVideo.videoWidth === 960 && budget.length >= 2);
    assert.deepEqual(await page.evaluate(() => [output.width, output.height, rate]), [960, 540, 6]);
    assert.deepEqual(await page.evaluate(() => Array.from(output.getContext('2d').getImageData(32, 32, 1, 1).data)), [128, 0, 127, 255]);
    // Another network: the sign-in is asked for again, the picture goes on.
    const before = seen.length;
    await page.evaluate(() => { window.track = pipTrack; (navigator.connection || window).dispatchEvent(new Event(navigator.connection ? 'change' : 'online')); });
    await stream(page).evaluate(() => { const g = base.children.upper.getCanvas().getContext('2d'); g.fillStyle = 'lime'; g.fillRect(0, 0, 400, 200); });
    await page.waitForFunction(() => output.getContext('2d').getImageData(32, 32, 1, 1).data[1] >= 127);
    assert.ok(seen.length > before);
    assert.ok(await page.evaluate(() => track === pipTrack && pipTrack.readyState === 'live'));
    assert.deepEqual(await stream(page).evaluate(() => [performance.timeOrigin, client === first, flat, w, h]), [since, true, 0, 3840, 2160]);
    assert.equal(await page.locator('iframe').count(), 1);
    assert.ok(await page.evaluate(() => budget.every((b) => {
      const last = budget.filter((a) => a.at <= b.at && a.at > b.at - 990);
      return b.pixels > 0 && b.pixels <= 4194304 && last.length <= 6 && last.reduce((n, s) => n + s.pixels, 0) <= 8000000;
    })));
    // Too much to read ends it; it is never read whole instead.
    await stream(page).evaluate(() => { base.children = { a: { ...base, z: 1, children: {} }, b: { ...base, z: 2, children: {} } }; });
    await page.waitForFunction(() => !window.pipVideo && pipTrack.readyState === 'ended');
    assert.equal(await stream(page).evaluate(() => flat), 0);
    assert.equal(await page.locator('video').count(), 0);
  }],
  'the small window ends with the sign-in': [wide, 'wide', pip, async (page) => {
    let status = 200;
    await proofs(page, () => status);
    await page.evaluate(() => { CanvasRenderingContext2D.prototype.drawImage = Object.getPrototypeOf(document.createElement('canvas').getContext('2d')).drawImage; });
    await stream(page).evaluate(() => remoteFrame(800, 600));
    const since = await started(page);
    assert.equal(await stream(page).evaluate(() => composites), 0);
    await openPip(page, '!!window.pipVideo');
    await page.waitForFunction(() => window.pipVideo && pipVideo.videoWidth > 0 && pipVideo.muted);
    await page.waitForFunction(() => document.querySelector('#stream').contentWindow.composites >= 3);
    assert.equal(await page.locator('iframe').count(), 1);
    assert.equal(await page.evaluate(() => pipTrack.readyState), 'live');
    assert.ok(await page.evaluate(() => pipVideo.videoWidth * pipVideo.videoHeight) <= 518400);
    status = 401;
    await page.waitForFunction(() => !window.pipVideo && !document.querySelector('video'));
    assert.equal(await page.evaluate(() => pipTrack.readyState), 'ended');
    assert.equal(await started(page), since);
  }],
  'a browser that refuses the small window says so': [wide, 'wide', () => {
    Object.defineProperty(document, 'pictureInPictureEnabled', { value: false });
    HTMLVideoElement.prototype.webkitSupportsPresentationMode = () => true;
    HTMLVideoElement.prototype.webkitSetPresentationMode = () => { throw Error('Unavailable'); };
  }, async (page) => {
    await proofs(page, () => 200);
    await openPip(page, `!document.querySelector('video')`);
    await page.waitForFunction(() => document.querySelector('#pip').textContent === 'PiP unavailable here');
    assert.equal(await page.getAttribute('#pip', 'aria-pressed'), 'false');
    assert.equal(await page.locator('video').count(), 0);
    assert.equal(await page.locator('iframe').count(), 1);
  }],
  'the Android app gets a whole grid at once and keeps the client': [{ viewport: { width: 484, height: 1048 }, isMobile: true, hasTouch: true,
    deviceScaleFactor: 2.975000143, userAgent: 'Mozilla/5.0 (Linux; Android; wv) AppleWebKit/537.36 Mobile' }, 'wide', null, async (page) => {
    const says = async (name, want) => assert.equal(await page.getAttribute('body', name), want);
    const settled = (want) => page.waitForFunction((want) => document.getElementById('stream').dataset.pixels === want, want);
    const since = await started(page);
    assert.equal(await pixels(page), '642x1392');
    assert.equal(await page.getAttribute('#stream', 'data-planned-scale120'), '180');
    await says('data-display-adaptive', 'unverified');
    const press = () => page.evaluate(() => document.getElementById('touchsize').click());
    await press();
    await page.waitForFunction(() => document.getElementById('stream').dataset.plannedScale120 === '120');
    const size = (await pixels(page)).split('x').map(Number);
    assert.ok(Math.min(...size) >= 360 && Math.min(...size) < 450, `${size}`);
    await stream(page).evaluate((_, [w, h]) => remoteFrame(w, h), size);
    await page.waitForFunction(() => document.body.dataset.displayResolution === 'matched');
    assert.equal(await page.getAttribute('#stream', 'data-framebuffer'), size.join('x'));
    await says('data-display-adaptive', 'unverified');
    await page.touchscreen.tap(242, 524);
    const [x, y, w, h] = await stream(page).evaluate(() => taps.at(-1));
    near(x / w, 0.5, 0.02, 'tap x');
    near(y / h, 0.5, 0.02, 'tap y');
    await press();
    await settled('642x1392');
    // While the phone turns, both sides can be the long one for a moment: the picture stays.
    await page.setViewportSize({ width: 1048, height: 1048 });
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
    assert.equal(await pixels(page), '642x1392');
    assert.deepEqual(await stream(page).evaluate(() => [innerWidth, innerHeight]), [216, 468]);
    for (const [width, height] of [[484, 1048], [484, 708], [1048, 484], [484, 1048]]) {
      await page.setViewportSize({ width, height });
      await page.waitForFunction(([w, h]) => {
        const a = document.getElementById('stream'), r = a.getBoundingClientRect();
        const size = [a.clientWidth, a.clientHeight].map((n) => Math.floor(n * devicePixelRatio));
        return size.every((n) => n > 0 && n % 2 === 0 && n <= 1600) && a.dataset.pixels === size.join('x') && Math.abs(r.width - w) < 2 && Math.abs(r.height - h) < 2;
      }, [width, height]);
      assert.equal((await box(page, '#view')).y, 0);
    }
    assert.equal(await started(page), since);
    await settled('642x1392');
  }],
  "the desktop ends at the app's own controls": [{ viewport: { width: 484, height: 1048 }, isMobile: true, hasTouch: true }, 'draw', () => {
    document.addEventListener('DOMContentLoaded', () => {
      const root = document.documentElement;
      root.setAttribute('data-mios-native-dock', 'true');
      root.style.setProperty('--mios-safe-top', '49px');
      root.style.setProperty('--mios-safe-bottom', '96px');
    });
  }, async (page) => {
    const since = await started(page);
    for (const bottom of [96, 24, 96]) {
      await page.evaluate((b) => document.documentElement.style.setProperty('--mios-safe-bottom', b + 'px'), bottom);
      await page.waitForFunction((b) => {
        const [view, picture] = ['view', 'stream'].map((id) => document.getElementById(id).getBoundingClientRect());
        return view.top === 49 && view.bottom === innerHeight - b && Math.abs(picture.height - view.height) < 4;
      }, bottom);
      assert.ok(await page.isHidden('.mios-osk'));
    }
    await page.evaluate(() => document.documentElement.setAttribute('data-mios-native-desktop', 'true'));
    await page.waitForFunction(() => document.getElementById('view').getBoundingClientRect().top === 0);
    assert.equal((await box(page, '#view')).height, 1048);
    assert.equal(await started(page), since);
  }],
  'an installed page reaches the edge of its window': [{ viewport: { width: 440, height: 956 }, isMobile: true, hasTouch: true, deviceScaleFactor: 3 }, 'wide', installed, async (page) => {
    const since = await started(page);
    for (const [width, height, gap] of [[440, 956, 62], [393, 852, 59], [956, 440, 34], [820, 1180, 48], [360, 740, 0]]) {
      await page.setViewportSize({ width, height });
      await visible(page, height - gap);
      await page.waitForFunction((h) => Math.abs(document.querySelector('#stream').getBoundingClientRect().bottom - h) < 1, height);
      const at = await box(page, '#stream');
      near(at.x, 0, 1, 'left');
      near(at.y, 0, 1, 'top');
      near(at.width, width, 1, 'width');
      assert.equal(await page.evaluate(() => document.elementFromPoint(innerWidth / 2, innerHeight - 1).id), 'stream');
    }
    await page.evaluate(() => document.querySelector('#kbd').focus());
    await visible(page, 398);
    await page.waitForFunction(() => Math.abs(document.querySelector('#stream').getBoundingClientRect().height - 398) < 1);
    assert.equal(await started(page), since);
  }],
  'the display check of the home measures without a stream': [{ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true }, 'home', installed, async (page) => {
    await page.click('.mh-user summary');
    await page.click('[data-act=display-check]');
    const check = page.locator('.mh-display-check'), says = await check.innerText();
    assert.ok(says.includes('root 2') && says.includes('Bottom hit') && !says.includes('http'), says);
    for (const [width, height] of [[390, 844], [844, 390], [360, 740]]) {
      await page.setViewportSize({ width, height });
      await page.waitForFunction((h) => {
        const bottom = (at) => document.querySelector(at).getBoundingClientRect().bottom;
        return Math.abs(bottom('.mh-edge-fixed') - h) < 1 && Math.abs(bottom('.mh-edge-shell') - bottom('.mh-shell')) < 1;
      }, height);
    }
    await check.locator('button').click();
    assert.equal(await page.locator('.mh-display-check, #stream').count(), 0);
  }],
  'a tile takes no input and asks its page to open': ['', 'tile', null, async (page) => {
    const frame = page.frameLocator('#t');
    await frame.locator('body[data-stage=ok]').waitFor();
    assert.equal(await frame.locator('#bar, #kbd, .mios-osk, script[src]').count(), 0);
    await page.touchscreen.tap(195, 110);
    await page.keyboard.type('x');
    await page.waitForFunction(() => window.msgs.length === 1);
    assert.deepEqual(await page.evaluate(() => window.msgs[0]), { type: 'mios-desktop-open', href: '/portal/desktop?c=abc' });
    assert.deepEqual(await page.frames()[1].childFrames()[0].evaluate(() => [window.taps.length, window.keys.length]), [0, 0], 'view only');
  }],
};
for (const [how, words] of Object.entries({ login: 'sign you in', tunnel: 'connection', never: 'picture', sized: 'picture' })) {
  cases[`a failure is readable: ${how}`] = ['', how, null, async (page) => {
    await page.waitForSelector('#state[data-fail=true]');
    assert.ok((await page.innerText('#statetext')).includes(words));
    assert.ok(await page.isVisible('#retry'));
  }];
}
const tile = '<!DOCTYPE html><body style="margin:0"><iframe id="t" src="/draw-embed.html" style="width:390px;height:220px;border:0"></iframe>' +
  '<script>window.msgs=[];addEventListener("message",function(e){msgs.push(e.data);});</script></body>';
// Nothing leaves this program: every address is answered here.
const serve = (route) => {
  const path = new URL(route.request().url()).pathname, file = /^\/portal\/(xterm\.js|addon-fit\.js|xterm\.css|home\.js)$/.test(path);
  const body = file ? readFileSync(input.assets + path, 'utf8') : path === '/tile.html' ? tile : input.pages[path];
  const contentType = path.endsWith('.js') ? 'text/javascript' : path.endsWith('.css') ? 'text/css' : 'text/html; charset=utf-8';
  return route.fulfill(body === undefined ? { status: 404 } : { body, contentType });
};
(async () => {
  let playwright, browser;
  try { playwright = require('playwright'); } catch { return { skipped: 'playwright is not installed' }; }
  try { browser = await playwright.chromium.launch({ executablePath: process.env.MIOS_CHROMIUM || undefined }); } catch (e) {
    if (!String(e).includes("Executable doesn't exist")) throw e;
    return { skipped: 'no browser for playwright' };
  }
  const run = async ([label, [device, name, before, act]]) => {
    const context = await browser.newContext(device || playwright.devices['iPhone 13']);
    context.setDefaultTimeout(15000);
    try {
      await context.route('**/*', serve);
      const page = await context.newPage();
      if (before) await page.addInitScript(before);
      await page.goto(`http://localhost/${name}.html`);
      if (name === 'draw' || name === 'wide') await page.waitForSelector('body[data-stage=ok]');
      if (name === 'term') await page.waitForFunction(() => window.framesSent.length);
      await act(page);
      return [label, null];
    } catch (e) { return [label, e.stack]; } finally { await context.close(); }
  };
  const done = [], left = Object.entries(cases);
  await Promise.all([0, 1, 2, 3].map(async () => { while (left.length) done.push(await run(left.shift())); }));
  await browser.close();
  return Object.fromEntries(done);
})().then((out) => process.stdout.write(JSON.stringify(out)), (e) => { process.stderr.write(String(e)); process.exit(3); });
"##;
}
