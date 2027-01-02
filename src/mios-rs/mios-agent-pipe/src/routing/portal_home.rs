// AI-hint: The Portal home's server side: the page at /, its facts, desktop targets, quick stats, wallpaper and script, and the glass tokens other Portal pages share.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, usr/lib/mios/ts/portal/facts.ts, usr/share/mios/portal/home.js
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
};

use axum::{
    extract::{Query, State},
    http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
    Json,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::{
    app::{App, Part},
    auth,
    kernel::config::{self, TierDirs},
    py,
    routing::{portal, portal_assets, portal_glass, portal_person, portal_proxy},
};

mod desktops;
mod glass;
pub(crate) mod probes;

pub use glass::glass_tokens;

// Fixed safety bounds on what the server reads back, not display choices.
const MAX_OUT: usize = 1 << 20;
const MAX_LIST: usize = 64;
const MAX_TEXT: usize = 200;

const FACTS_OBJECT: &str = "mios.portal.home.facts";
const STATS_OBJECT: &str = "mios.portal.home.stats";
const NO_STORE_PAGE: [(header::HeaderName, &str); 1] =
    [(header::CACHE_CONTROL, "no-store, must-revalidate")];

/// The root of the installed tree.
fn tree(app: &App) -> PathBuf {
    config::env_set(app, "MIOS_TOML_ROOT").map_or_else(|| "/".into(), PathBuf::from)
}

/// `BUNDLE`: the page's built script, usr/share/mios/portal/home.js in the installed tree.
pub fn bundle(app: &App) -> PathBuf {
    tree(app).join("usr/share/mios/portal/home.js")
}

/// The settings with the operator switches as root acts on them.
pub fn merged(app: &App) -> Value {
    config::overlay_operator_toggles(&config::merged(app))
}

// ---- reading loosely typed values ----------------------------------------------------------------

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

pub(crate) fn str_of(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn text(value: &Value, limit: usize) -> String {
    py::head(str_of(value), limit).to_owned()
}

/// `text`, or null when it is empty.
fn text_or_null(value: &Value, limit: usize) -> Value {
    match text(value, limit) {
        empty if empty.is_empty() => Value::Null,
        text => text.into(),
    }
}

fn on(value: &Value) -> bool {
    value.as_bool() == Some(true)
}

pub(crate) fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub(crate) fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

/// The texts of a list, bounded.
fn strs(value: &Value, limit: usize) -> Vec<String> {
    let kept = rows(value).iter().take(limit).filter(|v| v.is_string());
    kept.map(|v| text(v, MAX_TEXT)).collect()
}

fn str_map(value: &Value) -> Map<String, Value> {
    entries(value)
        .filter(|(_, v)| v.is_string())
        .map(|(k, v)| (k.clone(), text(v, MAX_TEXT).into()))
        .collect()
}

/// A machine or tailnet name without its last dot, "" when it is not one.
fn name(value: &Value) -> String {
    let text = text(value, 253);
    let text = text.trim_end_matches('.');
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"._:@%-".contains(&b);
    if text.starts_with(|c: char| c.is_ascii_alphanumeric()) && text.bytes().all(plain) {
        return text.to_owned();
    }
    String::new()
}

fn is_id(text: &str) -> bool {
    static ID: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9_-]{0,63}$"));
    ID.is_match(text)
}

/// File work off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(why) => match why.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // Cancelled only while the runtime shuts down, which ends this task too.
            Err(_) => std::future::pending().await,
        },
    }
}

// ---- [portal.home] -------------------------------------------------------------------------------

/// [portal.home] validated, or None (/ is then a plain list of the services) when a required key is missing or mistyped.
pub(crate) fn home_config(app: &Arc<App>, merged: &Value) -> Option<Value> {
    static COCKPIT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:/[a-z][a-z-]*)+$"));
    let h = &merged["portal"]["home"];
    if !on(&h["enabled"]) {
        return None;
    }
    h["title"].as_str()?;
    h["hosts_show_offline"].as_bool()?;
    for key in ["refresh_s", "cache_s", "phone_max_px", "desktops_cache_s"] {
        h[key].as_i64().filter(|n| *n >= 0)?;
    }
    h["refresh_s"].as_i64().filter(|n| *n >= 1)?;
    let timeout = h["probe_timeout_s"]
        .as_f64()
        .filter(|t| *t > 0.0 && *t <= 30.0)?;
    let nav: Vec<Value> = rows(&h["nav"])
        .iter()
        .filter(|n| is_id(str_of(&n["id"])) && n["label"].is_string())
        .map(|n| {
            let cockpit = text(&n["cockpit"], MAX_TEXT);
            let cockpit = if COCKPIT.is_match(&cockpit) { cockpit } else { String::new() };
            json!({"id": n["id"], "label": text(&n["label"], MAX_TEXT), "group": text(&n["group"], MAX_TEXT),
                   "services": strs(&n["services"], MAX_LIST), "cockpit": cockpit})
        })
        .collect();
    if nav.is_empty() || !h["lanes"].is_array() || !h["hide_apps"].is_array() {
        return None;
    }
    let mut app_paths = str_map(&h["app_paths"]);
    app_paths.retain(|_, path| str_of(path).starts_with('/'));
    Some(json!({
        "title": text(&h["title"], MAX_TEXT), "refresh_s": h["refresh_s"], "cache_s": h["cache_s"],
        "desktops_cache_s": h["desktops_cache_s"], "probe_timeout_s": timeout, "phone_max_px": h["phone_max_px"],
        "nav": portal_person::nav(app, nav), "lanes": strs(&h["lanes"], MAX_LIST),
        "hide_apps": strs(&h["hide_apps"], MAX_LIST), "labels": str_map(&h["labels"]),
        "category_labels": str_map(&h["category_labels"]), "app_paths": app_paths,
        "hosts_show_offline": h["hosts_show_offline"],
        "pins": portal_person::pins(app, strs(&h["pins"], MAX_LIST)),
        "mesh_stats": on(&h["mesh_stats"]), "live_desktops": on(&h["live_desktops"]),
        "history_samples": mesh_limits(app, merged).1,
    }))
}

/// The shipped [portal.home], for a limit the settings in use get wrong.
struct VendorHome(Value);

impl Part for VendorHome {
    fn build(app: &App) -> Self {
        let tiers = TierDirs::of(app);
        // `own` lists one tier with its drop-ins; here that is the shipped one.
        let shipped = TierDirs {
            user: tiers.vendor.clone(),
            user_d: tiers.vendor_d.clone(),
            ..tiers
        };
        VendorHome(config::merge_layers(shipped.own())["portal"]["home"].take())
    }
}

/// [portal.home].mesh_limits: how many seconds a preflight stays valid (0..86400) and how many history samples a chart
/// keeps (2..10000). The settings in use when both are in range, else the shipped ones, else no caching and the shortest line.
fn mesh_limits(app: &App, merged: &Value) -> (i64, i64) {
    let read = |home: &Value| match rows(&home["mesh_limits"]) {
        [age, samples] => {
            let age = age.as_i64().filter(|n| (0..=86400).contains(n))?;
            Some((age, samples.as_i64().filter(|n| (2..=10000).contains(n))?))
        }
        _ => None,
    };
    read(&merged["portal"]["home"])
        .or_else(|| read(&app.part::<VendorHome>().0))
        .unwrap_or((0, 2))
}

fn port(value: &Value) -> Option<i64> {
    value.as_i64().filter(|n| *n > 0 && *n < 65536)
}

/// The browser's view of the settings: no credential name, probe list, identity file, account or config path.
pub(crate) fn ssot_facts(app: &App, merged: &Value, home: &Value) -> Value {
    let ports: Map<_, _> = entries(&merged["ports"])
        .filter(|(_, v)| v.is_i64() || v.is_u64())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let categories: Map<_, _> = entries(&merged["ports"]["categories"])
        .filter(|(_, c)| c.is_object())
        .map(|(k, c)| {
            (
                k.clone(),
                json!({"members": strs(&c["members"], MAX_LIST), "doc": text(&c["doc"], 600)}),
            )
        })
        .collect();
    let serve = &merged["tailscale"]["serve"];
    let routes: Map<_, _> = entries(&serve["routes"])
        .filter(|(_, r)| r.is_object())
        .map(|(id, r)| {
            let or_default = |key: &str| r.get(key).unwrap_or(&serve["defaults"][key]);
            (
                id.clone(),
                json!({
                    "enabled": on(&r["enabled"]), "proto": text(or_default("proto"), 16),
                    "path": text(or_default("path"), 200), "front_door": on(&r["front_door"]),
                    "upstream": text(&r["upstream"], 64), "require_auth": on(&r["require_auth"]),
                }),
            )
        })
        .collect();
    let services = &merged["tailscale"]["services"];
    let items: Map<_, _> = entries(services)
        .filter(|(label, s)| s.is_object() && is_id(label))
        .map(|(label, s)| {
            (
                label.clone(),
                json!({"enabled": on(&s["enabled"]), "routes": strs(&s["routes"], MAX_LIST)}),
            )
        })
        .collect();
    let sessions = &merged["terminal"]["sessions"];
    let peers: Vec<_> = rows(&sessions["peers"])
        .iter()
        .take(MAX_LIST)
        .filter(|p| !name(&p["node"]).is_empty())
        .map(|p| {
            json!({"node": name(&p["node"]), "label": text(&p["label"], MAX_TEXT),
                        "backend": text(&p["backend"], 32), "address": name(&p["address"])})
        })
        .collect();
    let public = config::env_str(app, "MIOS_PUBLIC_HOST", "")
        .trim()
        .to_owned();
    let public = if public.is_empty() {
        text(&merged["portal"]["public_host"], 253)
    } else {
        public
    };
    // A [quadlets.scope] user unit runs under a person's systemd, which the Portal cannot ask, and the system's one
    // answers for a copy of it that never starts: such a service is judged by its own page's answer alone.
    let personal: Vec<_> = strs(&merged["quadlets"]["scope"]["user"], MAX_LIST)
        .iter()
        .map(|unit| format!("{unit}.service"))
        .collect();
    let mut units = str_map(&merged["units"]);
    units.retain(|_, unit| !personal.iter().any(|own| own == str_of(unit)));
    let kvm = &merged["nanokvm"];
    let ai_mode = &kvm["ai_mode"];
    let hdmi = &kvm["hdmi"];
    let vrr = Some(&hdmi["passthrough_vrr"]).filter(|n| n.is_i64() || n.is_u64());
    let mut devices = strs(&kvm["devices"], MAX_LIST);
    devices = devices.into_iter().map(|d| name(&d.into())).collect();
    devices.retain(|d| !d.is_empty() && on(&kvm["enabled"]));
    let k3s = &merged["k3s"];
    let workloads: Map<_, _> = entries(&k3s["workloads"])
        .filter(|(id, w)| w.is_object() && is_id(id))
        .map(|(id, w)| {
            (
                id.clone(),
                json!({"tailscale_service": text(&w["tailscale_service"], 64), "port_key": text(&w["port_key"], 64),
                       "class": text(&w["class"], 8)}),
            )
        })
        .collect();
    let per_blade: Map<_, _> = entries(&k3s["per_blade"])
        .filter(|(id, _)| is_id(id))
        .map(|(id, reason)| (id.clone(), text(reason, 240).into()))
        .collect();
    let shown: Map<_, _> = [
        "title",
        "refresh_s",
        "phone_max_px",
        "nav",
        "lanes",
        "hide_apps",
        "labels",
        "category_labels",
        "app_paths",
        "hosts_show_offline",
        "pins",
        "probe_timeout_s",
        "mesh_stats",
        "live_desktops",
        "history_samples",
    ]
    .into_iter()
    .map(|key| (key.to_owned(), home[key].clone()))
    .collect();
    json!({
        "home": shown, "public_host": public, "ports": ports, "port_categories": categories,
        "serve": {"enabled": on(&serve["enabled"]), "routes": routes},
        "services": {"enabled": on(&services["enabled"]), "items": items},
        "cluster": {"workloads": workloads, "per_blade": per_blade},
        "urls": str_map(&merged["urls"]), "units": units, "peers": peers,
        "host_tags": strs(&services["host_tags"], MAX_LIST), "node_os": strs(&sessions["node_os"], MAX_LIST),
        "remote_sessions": on(&merged["remote"]["sessions"]["enabled"]),
        "nanokvm": {"title": text(&ai_mode["title"], MAX_TEXT), "port": port(&ai_mode["port"]),
                    "embedded": on(&ai_mode["embedded"]), "viewer_port": port(&kvm["viewer"]["port"]), "devices": devices,
                    "hdmi": {"capture_modes": strs(&hdmi["capture_modes"], MAX_LIST), "preferred": text(&hdmi["preferred"], 32),
                             "video_modes": strs(&hdmi["video_modes"], MAX_LIST),
                             "passthrough_vrr": vrr.cloned().unwrap_or(json!(0))}},
    })
}

// ---- the page --------------------------------------------------------------------------------------

/// What the shell renders before the first facts; `style_stale` when the installed vendor file lacks style keys.
fn boot_payload(app: &Arc<App>, home: &Value, user: &str, host: &str, merged: &Value) -> Value {
    let mut boot = json!({
        "title": home["title"], "user": user, "host": host, "nav": home["nav"], "pins": home["pins"],
        "phone_max_px": home["phone_max_px"], "refresh_s": home["refresh_s"],
        "mode": text(&merged["theme"]["mode"], 8), "glass": glass_tokens(merged),
        "style": portal_glass::style_tokens(app, merged), "wallpaper": glass::wallpaper_params(merged),
    });
    if let Some(stale) = portal_glass::style_health(app) {
        boot["style_stale"] = stale;
    }
    boot
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// The services of this machine, (name, address), as links: all a browser without JavaScript can show.
fn plain_list(services: &[(String, String)]) -> String {
    if services.is_empty() {
        return "<h1>No service runs on this machine</h1>".into();
    }
    let items: String = services
        .iter()
        .map(|(name, url)| format!("<li><a href=\"{}\">{}</a></li>", escape(url), escape(name)))
        .collect();
    format!("<h1>Services on this machine</h1><ul>{items}</ul>")
}

/// The page: PWA heads, the palette, #mh-boot (its text cannot close the script element), the deferred bundle, and
/// `plain` without JavaScript.
fn shell_html(theme_css: &str, theme_color: &str, boot: &Value, plain: &str) -> String {
    static COLOR: LazyLock<Regex> = LazyLock::new(|| pattern("^#[0-9A-Fa-f]{3,8}$"));
    let data = py::json(boot)
        .compact(false, true)
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    let color = if COLOR.is_match(theme_color) {
        format!("<meta name=\"theme-color\" content=\"{theme_color}\">")
    } else {
        String::new()
    };
    let title = py::str_or_empty(&boot["title"]).replace(['<', '>', '&', '"'], "");
    [
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">",
        r#"<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">"#,
        &format!("<title>{title}</title>"),
        r#"<link rel="manifest" href="/portal/manifest.webmanifest">"#,
        &color,
        r#"<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-capable" content="yes">"#,
        r#"<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">"#,
        &format!("<meta name=\"apple-mobile-web-app-title\" content=\"{title}\">"),
        r#"<meta name="color-scheme" content="dark light">"#,
        r#"<link rel="icon" href="/portal/icon.svg" type="image/svg+xml"><link rel="icon" type="image/png" sizes="192x192" href="/portal/icon-192.png">"#,
        r#"<link rel="apple-touch-icon" sizes="192x192" href="/portal/icon-192.png">"#,
        theme_css,
        portal_assets::INSTALLED_WINDOW_HEAD,
        "</head><body><div id=\"mh-root\"><noscript>",
        plain,
        "</noscript></div>",
        &format!("<script type=\"application/json\" id=\"mh-boot\">{data}</script>"),
        r#"<script src="/portal/home.js" defer></script></body></html>"#,
    ]
    .concat()
}

/// The signed-in account, for display and client launch links, not for authorization.
fn request_user(app: &App, request: &Parts) -> String {
    let scope = auth::scope(request);
    if scope.signed_in {
        return scope.username.clone().unwrap_or_default();
    }
    app.part::<portal::Portal>().user.clone()
}

/// GET / and /configure (the person's name comes from `auth::Scope`): a redirect to /login without a session, else the Portal, or a plain list of
/// the services while `[portal.home]` or the bundle is missing.
pub fn home_page<'a>(app: &'a Arc<App>, request: &'a Parts) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        if !portal::portal_authed(app, request) {
            return Redirect::to("/login").into_response();
        }
        let (app, request) = (app.clone(), request.clone());
        let page = blocking(move || page(&app, &request)).await;
        (NO_STORE_PAGE, Html(page)).into_response()
    })
}

fn page(app: &Arc<App>, request: &Parts) -> String {
    let merged = merged(app);
    let public = py::str_or_empty(&merged["portal"]["public_host"]);
    let default_host = app.part::<portal::Portal>().public_host.clone();
    let services: Vec<_> = app
        .part::<portal::PortalServices>()
        .0
        .iter()
        .map(|s| {
            let url = portal_proxy::resolve_public_url(app, request, s, &default_host, &public);
            (py::str(&s["name"]), url)
        })
        .collect();
    let plain = plain_list(&services);
    let Some(home) = home_config(app, &merged).filter(|_| bundle(app).is_file()) else {
        return format!(
            "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" \
             content=\"width=device-width, initial-scale=1\"><title>MiOS</title></head><body>{plain}</body></html>"
        );
    };
    // The palette's own default, for a configuration without [colors].bg.
    let color = merged["colors"]
        .get("bg")
        .map_or_else(|| "#282262".into(), py::str);
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let host = name(&host.trim().into());
    let boot = boot_payload(app, &home, &request_user(app, request), &host, &merged);
    shell_html(&portal::portal_theme_css(app), &color, &boot, &plain)
}

// ---- the facts -------------------------------------------------------------------------------------

/// The settings' projection and the probes of one moment.
#[derive(Clone)]
struct Probed {
    at: f64,
    ssot: Arc<Value>,
    probes: Arc<Value>,
}

/// `_CACHE`: the last probes, and each host's desktop targets with their time. Only hosts of the mesh get in.
#[derive(Default)]
struct Cache {
    facts: Mutex<Option<Probed>>,
    desktops: Mutex<HashMap<String, (f64, Value)>>,
}

impl Part for Cache {
    fn build(_: &App) -> Self {
        Cache::default()
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether what was read at `at` still counts under this [portal.home] limit.
fn fresh(at: f64, home: &Value, limit: &str) -> bool {
    py::now() - at < home[limit].as_f64().unwrap_or(0.0)
}

/// The settings in use and their [portal.home].
pub(crate) async fn read_home(app: &Arc<App>) -> (Value, Option<Value>) {
    let app = app.clone();
    blocking(move || {
        let merged = merged(&app);
        let home = home_config(&app, &merged);
        (merged, home)
    })
    .await
}

/// The settings' projection and the probes, shared for [portal.home].cache_s.
async fn probed(app: &Arc<App>, merged: &Value, home: &Value) -> Probed {
    let at = py::now();
    let cache = app.part::<Cache>();
    let hit = held(&cache.facts).clone();
    if let Some(hit) = hit.filter(|hit| fresh(hit.at, home, "cache_s")) {
        return hit;
    }
    let ssot = ssot_facts(app, merged, home);
    let timeout = home["probe_timeout_s"].as_f64().unwrap_or_default();
    let probes = probes::collect(app, merged, &ssot, timeout).await;
    let probed = Probed {
        at,
        ssot: ssot.into(),
        probes: probes.into(),
    };
    *held(&cache.facts) = Some(probed.clone());
    probed
}

/// The /portal/home.json payload.
async fn collect_facts(
    app: &Arc<App>,
    request: &Parts,
    user: &str,
    mut proxy_ports: Vec<i64>,
    merged: &Value,
    home: &Value,
) -> Value {
    let (host, scheme) = request_origin(request);
    let now = py::now();
    let probed = probed(app, merged, home).await;
    proxy_ports.sort_unstable();
    json!({"object": FACTS_OBJECT, "ts": now as i64, "user": user, "request": {"host": host, "scheme": scheme},
           "proxy_ports": proxy_ports, "ssot": *probed.ssot, "probes": *probed.probes})
}

/// This machine at a glance, for the Overview of any Portal of the mesh. Counts only: no service, account, address or
/// container name.
fn quick_stats(facts: &Value) -> Value {
    let p = &facts["probes"];
    let mut out = Map::from_iter([
        ("object".into(), STATS_OBJECT.into()),
        ("ts".into(), facts["ts"].clone()),
    ]);
    for key in [
        "host",
        "os",
        "kernel",
        "uptime_s",
        "cpu",
        "cpu_ticks",
        "load",
        "mem_used_pct",
        "mem_total_gb",
        "swap_used_pct",
        "net_bytes",
        "disk_bytes",
    ] {
        if let Some(value) = p["host"].get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    let root = rows(&p["volumes"]).iter().find(|v| v["mount"] == "/");
    out.insert(
        "disk_pct".into(),
        root.map_or(Value::Null, |v| v["used_pct"].clone()),
    );
    out.insert(
        "failed".into(),
        p["failed_units"].as_array().map(Vec::len).into(),
    );
    let boxes = p["containers"].as_array().map(|boxes| {
        let running = boxes.iter().filter(|c| c["state"] == "running").count();
        json!([running, boxes.len()])
    });
    out.insert("containers".into(), boxes.into());
    let ready = rows(&p["sessions"]["systems"])
        .iter()
        .filter(|x| on(&x["ready"]))
        .count();
    out.insert("desktops".into(), ready.into());
    out.into()
}

// ---- who may read the quick stats -------------------------------------------------------------------

fn is_dns_name(text: &str) -> bool {
    static LABELS: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*$",
        )
    });
    LABELS.is_match(text)
}

/// Whose pages may read the quick stats: tailnet suffixes, and the public host written `=host`.
pub fn mesh_suffixes(app: &Arc<App>, host_header: &str) -> BTreeSet<String> {
    static PORT: LazyLock<Regex> = LazyLock::new(|| pattern(r":[0-9]+$"));
    let hit = held(&app.part::<Cache>().facts).clone();
    let (mut suffix, mut public) = (String::new(), String::new());
    if let Some(hit) = &hit {
        suffix = py::str_or_empty(&hit.probes["tailnet"]["suffix"]);
        public = py::str_or_empty(&hit.ssot["public_host"]);
    }
    if public.is_empty() {
        public = app.part::<portal::Portal>().public_host.clone();
    }
    let mut out = vec![
        suffix.trim_matches('.').to_lowercase(),
        format!("={}", public.trim_matches('.').to_lowercase()),
    ];
    let own = PORT
        .replace(host_header, "")
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_lowercase();
    // Fewer labels would widen the suffix to every tailnet.
    if own.ends_with(".ts.net") && own.matches('.').count() >= 3 {
        out.extend(own.split_once('.').map(|(_, suffix)| suffix.to_owned()));
    }
    out.retain(|x| x.contains('.') && is_dns_name(x.trim_start_matches('=')));
    out.into_iter().collect()
}

/// Whether `origin` is an https page of a machine of this tailnet or of the public host.
pub fn origin_allowed(app: &Arc<App>, origin: &str, host_header: &str) -> bool {
    static ORIGIN: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^(?i:https)://([A-Za-z0-9.-]+)(?::([0-9]*))?$"));
    let Some(found) = ORIGIN.captures(origin) else {
        return false;
    };
    let port = found.get(2).map_or("", |port| port.as_str());
    let name = found[1].to_lowercase();
    if !port.is_empty() && port.parse::<u16>().is_err() || !is_dns_name(&name) {
        return false;
    }
    mesh_suffixes(app, host_header)
        .iter()
        .any(|suffix| match suffix.strip_prefix('=') {
            Some(public) => name == public,
            None => name
                .strip_suffix(suffix.as_str())
                .is_some_and(|machine| machine.ends_with('.')),
        })
}

// ---- who may show this machine's desktop --------------------------------------------------------------

/// The https origins of the mesh's own Portals, which may show this machine's desktop on top of their page: the names of
/// the Tailscale Services that carry the portal route (also one only other machines serve), and each machine with a
/// [tailscale.services].host_tags tag. Never a wildcard: a phone, a guest or an untagged device of the tailnet is not in
/// it. Empty when the tailnet is unknown.
fn portal_origins(ssot: &Value, tailnet: &Value) -> Vec<String> {
    let suffix = py::str_or_empty(&tailnet["suffix"]);
    let suffix = suffix.trim_matches('.').to_lowercase();
    if suffix.matches('.').count() < 2 || !suffix.ends_with(".ts.net") || !is_dns_name(&suffix) {
        return Vec::new();
    }
    let services = entries(&ssot["services"]["items"])
        .filter(|(_, service)| rows(&service["routes"]).iter().any(|r| r == "portal"))
        .map(|(label, _)| format!("{label}.{suffix}"));
    let tags = rows(&ssot["host_tags"]);
    let machines = std::iter::once(&tailnet["self"])
        .chain(rows(&tailnet["peers"]))
        .filter(|host| rows(&host["tags"]).iter().any(|tag| tags.contains(tag)))
        .map(|host| py::str_or_empty(&host["dns_name"]))
        .map(|dns| dns.trim_end_matches('.').to_lowercase())
        .filter(|dns| dns.ends_with(&format!(".{suffix}")));
    let names: BTreeSet<_> = services.chain(machines).collect();
    let names = names.iter().filter(|name| is_dns_name(name));
    names.map(|name| format!("https://{name}")).collect()
}

/// Where /portal/desktop?own=1 is.
pub(super) struct Place {
    /// What this machine is called.
    pub names: BTreeSet<String>,
    /// `portal_origins`
    pub parents: Vec<String>,
}

/// From the cached facts, whatever their age; asked for once when there are none yet. No answer is no origin: the page is
/// then shown by this Portal alone.
pub(super) async fn desktop_place(app: &Arc<App>, merged: &Value) -> Place {
    let mut hit = held(&app.part::<Cache>().facts).clone();
    if !hit
        .as_ref()
        .is_some_and(|hit| py::truthy(&hit.probes["tailnet"]["suffix"]))
    {
        if let (merged, Some(home)) = read_home(app).await {
            hit = Some(probed(app, &merged, &home).await);
        }
    }
    let tailnet = hit.as_ref().map_or(&Value::Null, |h| &h.probes["tailnet"]);
    let me = &tailnet["self"];
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let first = |dns: &str| dns.split('.').next().unwrap_or_default().to_owned();
    let mut names = BTreeSet::from([
        py::str_or_empty(&merged["guacamole"]["self_name"]).to_lowercase(),
        py::str_or_empty(&me["name"]).to_lowercase(),
        first(&py::str_or_empty(&me["dns_name"])).to_lowercase(),
        first(host.trim_end_matches('\n')).to_lowercase(),
    ]);
    names.remove("");
    let parents = hit
        .as_ref()
        .map_or_else(Vec::new, |hit| portal_origins(&hit.ssot, tailnet));
    Place { names, parents }
}

/// Lets a page that `origin_allowed` admitted read the answer with the person's session.
pub fn cors_headers(origin: &str) -> [(&'static str, String); 3] {
    [
        ("Access-Control-Allow-Origin", origin.to_string()),
        ("Access-Control-Allow-Credentials", "true".to_string()),
        ("Vary", "Origin".to_string()),
    ]
}

fn header_text(request: &Parts, name: &str) -> String {
    auth::header_text(&request.headers, name).unwrap_or_default()
}

/// The CORS headers this request's page gets; None for a page that is not admitted.
fn mesh_cors(app: &Arc<App>, request: &Parts) -> Option<HeaderMap> {
    let origin = header_text(request, "origin");
    if !origin_allowed(app, &origin, &header_text(request, "host")) {
        return None;
    }
    let mut headers = HeaderMap::new();
    for (name, value) in cors_headers(&origin) {
        headers.insert(name, HeaderValue::from_str(&value).ok()?);
    }
    Some(headers)
}

fn request_origin(request: &Parts) -> (String, String) {
    let forwarded = header_text(request, "x-forwarded-host");
    let forwarded = forwarded.split(',').next().unwrap_or("").trim();
    let host = if forwarded.is_empty() {
        header_text(request, "host")
    } else {
        forwarded.to_owned()
    };
    let host = portal_proxy::strip_host_port(&host);
    let host = host.trim_matches(['[', ']']).to_owned();
    (host, portal_proxy::request_scheme(request))
}

// ---- routes ----------------------------------------------------------------------------------------

/// `home_router`: /portal/home.json, /portal/home/{desktops,stats,wallpaper}, /portal/home.js and /portal/classic.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/portal/home.json", get(home_facts))
        .route("/portal/home/desktops", get(home_desktops))
        .route(
            "/portal/home/stats",
            get(home_stats).options(home_stats_preflight),
        )
        .route("/portal/home/wallpaper", get(home_wallpaper))
        .route("/portal/home.js", get(home_js))
        .route("/portal/classic", get(classic))
}

fn refused(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({"error": why}))).into_response()
}

fn no_store(body: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

async fn home_facts(State(app): State<Arc<App>>, request: Parts) -> Response {
    if !portal::portal_authed(&app, &request) {
        return refused(StatusCode::UNAUTHORIZED, "auth required");
    }
    let (merged, Some(home)) = read_home(&app).await else {
        return refused(
            StatusCode::NOT_FOUND,
            "[portal.home] is disabled or invalid",
        );
    };
    let services = app.part::<portal::PortalServices>();
    let ports = services
        .0
        .iter()
        .filter_map(|s| py::int(&s["port"]))
        .collect();
    let user = request_user(&app, &request);
    no_store(collect_facts(&app, &request, &user, ports, &merged, &home).await)
}

/// One host's desktop launch targets, resolved on demand and cached for [portal.home].desktops_cache_s.
async fn home_desktops(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    request: Parts,
) -> Response {
    if !portal::portal_authed(&app, &request) {
        return refused(StatusCode::UNAUTHORIZED, "auth required");
    }
    let unknown = || refused(StatusCode::NOT_FOUND, "unknown host");
    let host = query.get("host").map_or("", String::as_str);
    if name(&host.into()).is_empty() {
        return unknown();
    }
    let (merged, Some(home)) = read_home(&app).await else {
        return unknown();
    };
    let (key, now, cache) = (host.to_lowercase(), py::now(), app.part::<Cache>());
    let hit = held(&cache.desktops).get(&key).cloned();
    if let Some((_, body)) = hit.filter(|(at, _)| fresh(*at, &home, "desktops_cache_s")) {
        return no_store(body);
    }
    let user = &app.part::<portal::Portal>().user;
    let facts = collect_facts(&app, &request, user, Vec::new(), &merged, &home).await;
    let timeout = home["probe_timeout_s"].as_f64().unwrap_or_default();
    let Some(out) = desktops::desktop_facts(&app, &facts, host, &merged, timeout).await else {
        return unknown();
    };
    held(&cache.desktops).insert(key, (now, out.clone()));
    no_store(out)
}

/// The browser's preflight from another Portal of the mesh.
async fn home_stats_preflight(State(app): State<Arc<App>>, request: Parts) -> Response {
    let Some(cors) = mesh_cors(&app, &request) else {
        return (StatusCode::FORBIDDEN, [(header::VARY, "Origin")]).into_response();
    };
    let age = blocking(move || mesh_limits(&app, &merged(&app)).0).await;
    let allowed = [
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET".to_owned()),
        (header::ACCESS_CONTROL_MAX_AGE, age.to_string()),
    ];
    (StatusCode::NO_CONTENT, cors, allowed).into_response()
}

/// This machine's quick stats for the Overview of every Portal of the mesh, with the person's session on this machine.
async fn home_stats(State(app): State<Arc<App>>, request: Parts) -> Response {
    let mut headers = mesh_cors(&app, &request).unwrap_or_default();
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if !portal::portal_authed(&app, &request) {
        let body = json!({"error": "sign in to the MiOS Portal first", "signin": true});
        return (StatusCode::UNAUTHORIZED, headers, Json(body)).into_response();
    }
    let (merged, Some(home)) = read_home(&app).await else {
        return (
            headers,
            refused(
                StatusCode::NOT_FOUND,
                "[portal.home] is disabled or invalid",
            ),
        )
            .into_response();
    };
    let user = request_user(&app, &request);
    let facts = collect_facts(&app, &request, &user, Vec::new(), &merged, &home).await;
    (headers, Json(quick_stats(&facts))).into_response()
}

/// Only the baked wallpaper renderer, in a sandbox.
async fn home_wallpaper(State(app): State<Arc<App>>, request: Parts) -> Response {
    if !portal::portal_authed(&app, &request) {
        return (StatusCode::UNAUTHORIZED, "auth required").into_response();
    }
    let mut body = Vec::new();
    let read = async {
        let file =
            tokio::fs::File::open(tree(&app).join("usr/share/mios/branding/living-wallpaper.html"))
                .await?;
        file.take(MAX_OUT as u64 + 1).read_to_end(&mut body).await
    };
    if read.await.is_err() || body.is_empty() || body.len() > MAX_OUT {
        return StatusCode::NOT_FOUND.into_response();
    }
    let headers = [
        (header::CACHE_CONTROL, "private, no-store"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
             frame-ancestors 'self'; sandbox allow-scripts; base-uri 'none'; form-action 'none'",
        ),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (headers, Html(body)).into_response()
}

async fn home_js(State(app): State<Arc<App>>, request: Parts) -> Response {
    if !portal::portal_authed(&app, &request) {
        return (StatusCode::UNAUTHORIZED, "auth required").into_response();
    }
    let Ok(body) = tokio::fs::read(bundle(&app)).await else {
        return (StatusCode::NOT_FOUND, "bundle missing").into_response();
    };
    let digest = format!("{:x}", Sha256::digest(&body));
    let tag = format!("\"{}\"", &digest[..32]);
    if header_text(&request, "if-none-match") == tag {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag)]).into_response();
    }
    let headers = [
        (header::CONTENT_TYPE, "application/javascript".to_owned()),
        (header::ETAG, tag),
        (header::CACHE_CONTROL, "no-cache".to_owned()),
    ];
    (headers, body).into_response()
}

/// The old dashboard's address leads to the Portal.
async fn classic(State(app): State<Arc<App>>, request: Parts) -> Redirect {
    Redirect::to(if portal::portal_authed(&app, &request) {
        "/"
    } else {
        "/login"
    })
}

#[cfg(test)]
mod tests;
