// AI-hint: The Portal's static assets: icons in the configured palette, web app manifest, installed-app head tags, service worker, offline and sign-in pages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py, src/mios-rs/mios-agent-pipe/src/routing/portal_glass.rs, usr/share/mios/portal
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont};
use image::{
    codecs::png::{CompressionType, FilterType, PngEncoder},
    imageops, ImageEncoder, Rgba, RgbaImage,
};
use serde_json::{json, Map, Value};

use super::portal_glass::{self, colors, default_color, is_hex};
use crate::{
    app::{App, Part},
    kernel::config::section,
    py,
};

/// The icon's tile, wave and word mark: a palette value that is not #RRGGBB is replaced by the shipped one.
fn icon_colors(app: &App, merged: Option<&Value>) -> [String; 3] {
    let palette = colors(app, merged);
    ["bg", "cursor", "fg"].map(|role| {
        hex_color(&palette, role)
            .unwrap_or_else(|| default_color(role))
            .to_owned()
    })
}

fn hex_color<'a>(palette: &'a Map<String, Value>, role: &str) -> Option<&'a str> {
    let color = palette.get(role)?.as_str()?;
    is_hex(color, 6..=6).then_some(color)
}

/// `html.escape(text, quote=True)`
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// `purpose` is "any" (the rounded tile), "maskable" (full bleed, the mark inside the central 80% a launcher's mask
/// never cuts) or "monochrome" (the bare mark, which the system tints).
/// Without `merged` the palette comes from the layered configuration.
pub fn icon_svg(app: &Arc<App>, merged: Option<&Value>, purpose: &str) -> String {
    let [bg, accent, fg] = icon_colors(app, merged);
    let tokens = portal_glass::style_tokens(app, merged.unwrap_or(&Value::Null));
    let font = tokens["font_sans"].as_str().filter(|font| !font.is_empty());
    let font = escape(font.unwrap_or("system-ui,sans-serif"));
    let mark = |wave: &str| {
        format!(
            r#"<path d="M48 372 q68 -86 136 0 t136 0 t144 0" stroke="{wave}" stroke-width="26" fill="none" stroke-linecap="round"/><text x="256" y="250" font-family="{font}" font-size="208" font-weight="700" fill="{fg}" text-anchor="middle">Mi</text>"#
        )
    };
    let body = match purpose {
        "maskable" => format!(
            r#"<rect width="512" height="512" fill="{bg}"/><g transform="translate(51.2 51.2) scale(.8)">{}</g>"#,
            mark(&accent)
        ),
        "monochrome" => mark(&fg),
        _ => format!(
            r#"<rect width="512" height="512" rx="104" fill="{bg}"/>{}"#,
            mark(&accent)
        ),
    };
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">{body}</svg>"#)
}

/// The wave of `icon_svg`: start, control and end of its three curves.
const WAVE: [[(f32, f32); 3]; 3] = [
    [(48.0, 372.0), (116.0, 286.0), (184.0, 372.0)],
    [(184.0, 372.0), (252.0, 458.0), (320.0, 372.0)],
    [(320.0, 372.0), (388.0, 286.0), (464.0, 372.0)],
];
const SANS_BOLD: [&str; 8] = [
    "Inter-Bold.otf",
    "Inter-Bold.ttf",
    "Geist-Bold.otf",
    "Geist-Bold.ttf",
    "DejaVuSans-Bold.ttf",
    "LiberationSans-Bold.ttf",
    "NotoSans-Bold.ttf",
    "Cantarell-Bold.otf",
];

/// The last PNG icons drawn, the most recently used last.
struct Drawn(Mutex<Vec<(Drawing, Vec<u8>)>>);
type Drawing = ([String; 3], u32);
const DRAWN_MAX: usize = 16;

impl Part for Drawn {
    fn build(_app: &App) -> Self {
        Drawn(Mutex::default())
    }
}

/// The "any" icon as a `size` x `size` PNG. It draws at four times the size, so call it off the async threads.
pub fn icon_png(app: &Arc<App>, merged: Option<&Value>, size: u32) -> Result<Vec<u8>, String> {
    let drawing = (icon_colors(app, merged), size);
    let drawn = app.part::<Drawn>();
    let held = || drawn.0.lock().unwrap_or_else(PoisonError::into_inner);
    {
        let mut held = held();
        if let Some(at) = held.iter().position(|(key, _)| *key == drawing) {
            let hit = held.remove(at);
            let png = hit.1.clone();
            held.push(hit);
            return Ok(png);
        }
    }
    let png = draw_icon(&bold_font(app)?, &drawing.0, size)?;
    let mut held = held();
    held.retain(|(key, _)| *key != drawing);
    held.push((drawing, png.clone()));
    let extra = held.len().saturating_sub(DRAWN_MAX);
    held.drain(..extra);
    Ok(png)
}

/// The system's bold sans font: fontconfig's choice, else one of the usual files.
fn bold_font(app: &App) -> Result<FontVec, String> {
    let load = |path: &Path| FontVec::try_from_vec(std::fs::read(path).ok()?).ok();
    let argv = ["fc-match", "-f", "%{file}", "sans-serif:bold"];
    if let Ok(found) = mios_runtime::support::run(&argv, None, Some(Duration::from_secs(5))) {
        let path = String::from_utf8_lossy(&found.stdout);
        if let Some(font) = Some(path.trim())
            .filter(|path| !found.timed_out && !path.is_empty())
            .and_then(|path| load(Path::new(path)))
        {
            return Ok(font);
        }
    }
    let files = font_files(app);
    SANS_BOLD
        .iter()
        .find_map(|name| load(files.get(*name)?))
        .ok_or_else(|| "no bold sans font to draw the icon with".into())
}

/// Every file of the font folders by its name; the person's folder comes first.
fn font_files(app: &App) -> HashMap<String, PathBuf> {
    let env = |key: &str| app.env().get(key).filter(|value| !value.is_empty());
    let own = env("XDG_DATA_HOME").map(PathBuf::from);
    let own = own.or_else(|| Some(Path::new(env("HOME")?).join(".local/share")));
    let shared = env("XDG_DATA_DIRS").map_or("/usr/local/share:/usr/share", String::as_str);
    let mut files = HashMap::new();
    for root in own.into_iter().chain(shared.split(':').map(PathBuf::from)) {
        let mut folders = vec![root.join("fonts")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.push(entry.path());
                } else if let Ok(name) = entry.file_name().into_string() {
                    files.entry(name).or_insert_with(|| entry.path());
                }
            }
        }
    }
    files
}

/// The mark of `icon_svg`, drawn four times larger and scaled down.
fn draw_icon(font: &FontVec, colors: &[String; 3], size: u32) -> Result<Vec<u8>, String> {
    if !(1..=4096).contains(&size) {
        return Err(format!("an icon cannot be {size} pixels wide"));
    }
    let [bg, accent, fg] = [&colors[0], &colors[1], &colors[2]].map(|color| rgb(color));
    let side = 4 * size;
    let k = side as f32 / 512.0;

    // The tile. Outside its corners the colour stays and only the alpha is 0, so scaling down leaves no dark rim.
    let radius = (104.0 * k).round_ties_even();
    let edge = side as f32;
    let mut im = RgbaImage::from_fn(side, side, |x, y| {
        let past = |at: u32| {
            let at = at as f32 + 0.5;
            (radius - at).max(at - (edge - radius)).max(0.0)
        };
        let inside = past(x).hypot(past(y)) <= radius;
        Rgba([bg[0], bg[1], bg[2], if inside { 255 } else { 0 }])
    });

    // The wave: every pixel within half the stroke of the curve, which also rounds its joints and ends.
    let half = (26.0 * k).round_ties_even() / 2.0;
    for [start, control, end] in WAVE {
        let at = |n: u8| {
            let t = f32::from(n) / 32.0;
            let on = |a: f32, b: f32, c: f32| {
                ((1.0 - t).powi(2) * a + 2.0 * (1.0 - t) * t * b + t * t * c) * k
            };
            (on(start.0, control.0, end.0), on(start.1, control.1, end.1))
        };
        for n in 0..32 {
            stroke(&mut im, at(n), at(n + 1), half, accent);
        }
    }

    // The word mark, centred on its advance width, on the baseline.
    let em = font.units_per_em().ok_or("the font has no em size")?;
    let pixels = (208.0 * k).round_ties_even();
    let font = font.as_scaled(PxScale::from(pixels * font.height_unscaled() / em));
    let (big, small) = (font.glyph_id('M'), font.glyph_id('i'));
    let step = font.h_advance(big) + font.kern(big, small);
    let left = 256.0 * k - (step + font.h_advance(small)) / 2.0;
    for (glyph, x) in [(big, left), (small, left + step)] {
        let glyph = glyph.with_scale_and_position(font.scale(), point(x, 250.0 * k));
        let outline = font
            .outline_glyph(glyph)
            .ok_or("the font draws no letters")?;
        let corner = outline.px_bounds().min;
        outline.draw(|x, y, cover| {
            let (x, y) = (corner.x + x as f32, corner.y + y as f32);
            if x < 0.0 || y < 0.0 {
                return;
            }
            if let Some(pixel) = im.get_pixel_mut_checked(x as u32, y as u32) {
                for (under, over) in pixel.0.iter_mut().zip(fg) {
                    let mixed = f32::from(*under) + (f32::from(over) - f32::from(*under)) * cover;
                    *under = mixed.round() as u8;
                }
            }
        });
    }

    let small = imageops::resize(&im, size, size, imageops::FilterType::Lanczos3);
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Best, FilterType::Adaptive)
        .write_image(&small, size, size, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(png)
}

/// Paints every pixel within `half` of the line from `a` to `b`.
fn stroke(im: &mut RgbaImage, a: (f32, f32), b: (f32, f32), half: f32, color: [u8; 3]) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let span = |a: f32, b: f32, end: u32| {
        (a.min(b) - half).max(0.0) as u32..((a.max(b) + half).ceil() as u32 + 1).min(end)
    };
    for y in span(a.1, b.1, im.height()) {
        for x in span(a.0, b.0, im.width()) {
            let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
            let along = ((px * dx + py * dy) / length).clamp(0.0, 1.0);
            if (px - along * dx).hypot(py - along * dy) <= half {
                im.put_pixel(x, y, Rgba([color[0], color[1], color[2], 255]));
            }
        }
    }
}

/// The three bytes of a #RRGGBB colour.
fn rgb(color: &str) -> [u8; 3] {
    let value = u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap_or(0);
    let [_, red, green, blue] = value.to_be_bytes();
    [red, green, blue]
}

const ICON_SIZES: [u32; 2] = [192, 512];
const ICONS_USAGE: &str = "usage: mios-portal-icons [-h] [--root ROOT] [--check]";

/// `mios-portal-icons [--root DIR] [--check]`: draw the shipped icons in the vendor palette, or check their colours.
/// `root` is the tree to work on when `args` names none.
pub fn icons_main(app: &Arc<App>, root: &str, args: &[String]) -> i32 {
    let mut root = root;
    let mut check = false;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let why = match (arg, arg.strip_prefix("--root=")) {
            ("-h" | "--help", _) => {
                println!("{ICONS_USAGE}");
                return 0;
            }
            ("--check", _) => {
                check = true;
                continue;
            }
            (_, Some(dir)) => {
                root = dir;
                continue;
            }
            ("--root", _) => match args.next().filter(|dir| !dir.starts_with('-')) {
                Some(dir) => {
                    root = dir;
                    continue;
                }
                None => "argument --root: expected one argument".to_owned(),
            },
            _ => format!("unrecognized arguments: {arg}"),
        };
        eprintln!("{ICONS_USAGE}\nmios-portal-icons: error: {why}");
        return 2;
    }
    let vendor = portal_glass::vendor(app);
    let palette = colors(app, Some(&vendor));
    let folder = Path::new(root).join("usr/share/mios/portal");
    let mut status = 0;
    for size in ICON_SIZES {
        let path = folder.join(format!("icon-{size}.png"));
        let shown = path.display();
        if check {
            let wrong = match std::fs::read(&path) {
                Ok(png) => palette_mismatches(&png, &palette, size),
                Err(why) => vec![why.to_string()],
            };
            if !wrong.is_empty() {
                let wrong = wrong.join("; ");
                eprintln!("[mios-portal-icons] {shown} is not the vendor palette's mark: {wrong}");
                status = 1;
            }
            continue;
        }
        let drawn = icon_png(app, Some(&vendor), size).and_then(|png| {
            std::fs::create_dir_all(&folder)
                .and_then(|()| std::fs::write(&path, png))
                .map_err(|why| format!("{shown}: {why}"))
        });
        if let Err(why) = drawn {
            eprintln!("[mios-portal-icons] {why}");
            return 1;
        }
        println!("[mios-portal-icons] wrote {shown}");
    }
    status
}

/// Where an icon's tile, wave and word mark are not in the palette's colours.
fn palette_mismatches(png: &[u8], palette: &Map<String, Value>, size: u32) -> Vec<String> {
    let im = match image::load_from_memory(png) {
        Ok(im) => im.to_rgba8(),
        Err(why) => return vec![why.to_string()],
    };
    if im.dimensions() != (size, size) {
        return vec![format!("size {:?} != {size}", im.dimensions())];
    }
    let at = |n: u32| (f64::from(n * size) / 512.0).round_ties_even() as u32;
    // The tile, the crest of the wave, the stem of the i.
    let samples = [("bg", 256, 40), ("cursor", 116, 329), ("fg", 354, 200)];
    let mut wrong = Vec::new();
    for (role, x, y) in samples {
        let [r, g, b, _] = im.get_pixel(at(x), at(y)).0;
        let want = palette[role].as_str().unwrap_or("");
        let mut near = [r, g, b].into_iter().zip(rgb(want));
        if near.any(|(got, want)| got.abs_diff(want) > 8) {
            wrong.push(format!("{role}: #{r:02X}{g:02X}{b:02X} != {want}"));
        }
    }
    wrong
}

/// A file of /usr/share/mios/portal; empty when it cannot be read.
pub fn read_portal_asset(_app: &App, name: &str) -> Vec<u8> {
    std::fs::read(Path::new("/usr/share/mios/portal").join(name)).unwrap_or_default()
}

/// A text value on one line, cut to `limit` characters; "" when it is not text.
fn words(value: &Value, limit: usize) -> String {
    let line = py::squeeze(value.as_str().unwrap_or(""));
    py::head(&line, limit).to_owned()
}

fn or<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() {
        fallback
    } else {
        text
    }
}

/// The web app manifest: [desktop.portal.gecko].name, [portal.home].title and nav, [portal.app] and [colors].bg.
/// Its display_override puts the Portal's own top bar in the title bar of a desktop install.
fn manifest(app: &App, merged: Option<&Value>) -> Value {
    let vendor;
    let merged = match merged {
        Some(merged) => merged,
        None => {
            vendor = portal_glass::vendor(app);
            &vendor
        }
    };
    let home = section(merged, "portal.home");
    let own = section(merged, "portal.app");
    let title = words(&home["title"], 40);
    let title = or(&title, "MiOS");
    let name = words(&section(merged, "desktop.portal.gecko")["name"], 40);
    let short_name = words(&own["short_name"], 24);
    let nav: HashMap<&str, String> = home["nav"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item["id"].as_str()?, words(&item["label"], 40))))
        .collect();
    let png = |size: u32, purpose: Option<&str>| {
        let mut icon = json!({"src": format!("/portal/icon-{size}.png"), "sizes": format!("{size}x{size}"), "type": "image/png"});
        if let Some(purpose) = purpose {
            icon["purpose"] = purpose.into();
        }
        icon
    };
    let svg = |file: &str, purpose: &str| json!({"src": format!("/portal/{file}.svg"), "sizes": "any", "type": "image/svg+xml", "purpose": purpose});
    let pinned = own["shortcuts"].as_array().into_iter().flatten();
    let shortcuts: Vec<Value> = pinned
        .filter_map(Value::as_str)
        .filter_map(|id| Some((id, nav.get(id).filter(|label| !label.is_empty())?)))
        .map(|(id, label)| json!({"name": label, "url": format!("/#/{id}"), "icons": [png(192, None)]}))
        .collect();
    let mut out = json!({
        "id": "/",
        "name": or(&name, title),
        "short_name": or(&short_name, py::head(title, 24)),
        "description": words(&own["description"], 200),
        "lang": "en",
        "dir": "ltr",
        "start_url": "/",
        "scope": "/",
        "display": "standalone",
        "display_override": ["window-controls-overlay", "standalone"],
        "orientation": "any",
        "categories": ["productivity", "utilities"],
        "launch_handler": {"client_mode": ["navigate-existing", "auto"]},
        "prefer_related_applications": false,
        "icons": [
            png(192, Some("any")),
            png(512, Some("any")),
            svg("icon", "any"),
            svg("icon-maskable", "maskable"),
            svg("icon-monochrome", "monochrome"),
        ],
        "shortcuts": shortcuts,
    });
    if let Some(bg) = hex_color(&colors(app, Some(merged)), "bg") {
        out["background_color"] = bg.into();
        out["theme_color"] = bg.into();
    }
    if let Some(out) = out.as_object_mut().filter(|out| out["description"] == "") {
        out.shift_remove("description");
    }
    out
}

/// The web app manifest as JSON text; without `merged`, the vendor configuration's.
pub fn manifest_json(app: &Arc<App>, merged: Option<&Value>) -> String {
    py::dumps(&manifest(app, merged))
}

/// The geometry of an installed window, in the first HTML: on a cold launch from the Home Screen the browser can size
/// the page short by the status bar before the deferred script runs. Keyboard and safe area stay with the content.
pub const INSTALLED_WINDOW_HEAD: &str = concat!(
    r#"<style id="mios-installed-window">"#,
    "@media(display-mode:standalone),(display-mode:fullscreen){",
    "html:root:not([data-embed]),html:root:not([data-embed])>body{",
    "margin:0;box-sizing:border-box;height:100vh;min-height:100vh}",
    "html:root:not([data-embed]):not([data-mios-native-backdrop]){",
    "background:var(--mh-backdrop,var(--c-page,var(--bg,Canvas)))}",
    "html:root:not([data-embed]) #mh-root{min-height:100%}",
    "html:root:not([data-embed]) #mh-living-wallpaper{height:100vh}",
    "html:root[data-window-fit]:not([data-embed]):not([data-visual-fit]){--mh-viewport:100vh}",
    "html:root[data-window-fit]:not([data-embed]) body:not(.osk-docked) #view,",
    "html:root[data-window-fit]:not([data-embed]) .mh-over:not([style]){height:100vh;bottom:auto}",
    "}</style>",
);

/// The installed-app tags for the head of a page without the home shell.
pub fn pwa_head(app: &Arc<App>, merged: Option<&Value>) -> String {
    let palette = colors(app, merged);
    let theme: String = [("dark", "bg"), ("light", "fg")]
        .into_iter()
        .filter_map(|(scheme, role)| Some((scheme, hex_color(&palette, role)?)))
        .map(|(scheme, color)| format!(r#"<meta name="theme-color" media="(prefers-color-scheme: {scheme})" content="{color}">"#))
        .collect();
    let title = escape(manifest(app, merged)["short_name"].as_str().unwrap_or(""));
    format!(
        concat!(
            r#"<link rel="manifest" href="/portal/manifest.webmanifest">"#,
            r#"<link rel="icon" href="/portal/icon.svg" type="image/svg+xml">"#,
            r#"<link rel="icon" type="image/png" sizes="192x192" href="/portal/icon-192.png">"#,
            r#"<link rel="apple-touch-icon" sizes="192x192" href="/portal/icon-192.png">"#,
            r#"<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-capable" content="yes">"#,
            r#"<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">"#,
            r#"<meta name="apple-mobile-web-app-title" content="{title}">"#,
            r#"<meta name="color-scheme" content="dark light">{theme}{window}"#,
        ),
        title = title,
        theme = theme,
        window = INSTALLED_WINDOW_HEAD,
    )
}

/// The page the service worker shows while the network is gone: static, with no host, person or data in it.
pub fn offline_html(app: &Arc<App>, merged: Option<&Value>) -> String {
    let theme = portal_glass::theme_attr(app, merged.unwrap_or(&Value::Null));
    let head = pwa_head(app, merged) + &portal_glass::glass_head(app, merged);
    format!(
        concat!(
            "<!DOCTYPE html>\n",
            r#"<html lang="en" data-theme="{theme}"><head><meta charset="utf-8">"#,
            r#"<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">"#,
            r#"<title>MiOS &middot; Offline</title>{head}<style>{css}</style></head><body class="mh-msg">"#,
            r#"<main class="mios-glass" role="status" aria-live="polite">"#,
            r#"<div class="brand">Mi<b>OS</b></div><span class="mh-pill off">Offline</span>"#,
            "<h1>No connection to MiOS</h1>",
            "<p>This device cannot reach the Portal right now. Pages with live data need the connection, so none of ",
            "them are kept here.</p>",
            r#"<div class="row"><button type="button" class="primary" id="again">Try again</button></div></main>"#,
            r#"<script>document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");"#,
            r#"document.getElementById("again").onclick=function(){{location.reload();}};"#,
            r#"addEventListener("online",function(){{location.reload();}});</script></body></html>"#,
        ),
        theme = theme,
        head = head,
        css = PAGE_CSS,
    )
}

/// The service worker. SHELL is all it keeps: the app shell, nothing a sign-in shows. NEVER lists the prefixes
/// it neither answers nor stores: signed-in data, configuration, terminals, streams, proxied apps and the API.
pub const PORTAL_SW: &str = r#"var C='mios-portal-v26';
var SHELL=["/portal/offline", "/portal/glass.css", "/portal/home.js", "/portal/osk.js", "/portal/icon.svg", "/portal/icon-192.png", "/portal/icon-512.png", "/portal/icon-maskable.svg", "/portal/icon-monochrome.svg", "/portal/manifest.webmanifest"];
var NEVER=["/portal/home.json", "/portal/home/", "/portal/status", "/portal/stats", "/portal/swarm", "/portal/service", "/portal/config", "/portal/desktop", "/portal/proxy", "/portal/term", "/portal/search", "/v1/", "/api/"];
function never(p){return NEVER.some(function(n){return p.indexOf(n)===0;});}
function keep(c,u,r){if(r&&r.status===200&&!r.redirected&&r.type!=='opaqueredirect')return c.put(u,r);}
self.addEventListener('install',function(e){self.skipWaiting();e.waitUntil(caches.open(C).then(function(c){return Promise.all(SHELL.map(function(u){return fetch(u,{credentials:'same-origin',cache:'no-store'}).then(function(r){return keep(c,u,r);}).catch(function(){});}));}).catch(function(){}));});
self.addEventListener('activate',function(e){e.waitUntil(caches.keys().then(function(ks){return Promise.all(ks.map(function(k){return k!==C&&/^mios-portal-v[0-9]+$/.test(k)?caches.delete(k):null;}));}).then(function(){return self.clients.claim();}));});
// Navigations are ALWAYS network (never cached) so the portal HTML can never go stale in an installed PWA and a
// lost phone keeps no copy of a page; without a network the offline page answers. Of the rest only the shell is
// answered here (network first, its last copy offline); everything else, NEVER above first, goes straight out.
self.addEventListener('fetch',function(e){var req=e.request;if(req.method!=='GET')return;var u=new URL(req.url);if(u.origin!==location.origin)return;if(u.pathname==='/portal/home/wallpaper')return;if(req.mode==='navigate'){e.respondWith(fetch(req).catch(function(){return caches.match('/portal/offline',{cacheName:C});}));return;}if(never(u.pathname)||SHELL.indexOf(u.pathname)<0)return;e.respondWith(fetch(req).then(function(r){if(r&&r.status===200&&!r.redirected){var cp=r.clone();caches.open(C).then(function(c){c.put(req,cp);});}return r;}).catch(function(){return caches.match(req,{cacheName:C});}));});
"#;

/// The style of a page that says one thing or offers a few big choices, on the shared glass tokens.
pub const PAGE_CSS: &str = "*{box-sizing:border-box}html{background:var(--c-page)}\
     body.mh-msg{margin:0;min-height:100vh;min-height:100dvh;display:flex;align-items:center;justify-content:center;\
     color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);\
     padding:calc(var(--mh-sp-9) + env(safe-area-inset-top)) calc(var(--mh-sp-9) + env(safe-area-inset-right)) \
     calc(var(--mh-sp-9) + env(safe-area-inset-bottom)) calc(var(--mh-sp-9) + env(safe-area-inset-left));\
     background:var(--mh-backdrop)}\
     .mh-msg main{width:min(var(--mh-home-width),100%);padding:var(--mh-sp-11);display:flex;flex-direction:column;\
     align-items:flex-start;gap:var(--mh-sp-5)}\
     .mh-msg .brand{font-size:var(--mh-fs-brand);font-weight:700}.mh-msg .brand b{color:var(--accent)}\
     .mh-msg h1{margin:0;font-size:clamp(var(--mh-fs-2xl),calc(var(--mh-fs-xl) + var(--mh-fluid)),var(--mh-fs-h1));\
     font-weight:600;line-height:var(--mh-line-height-tight)}\
     .mh-msg p{margin:0;color:var(--mh-dim);max-width:var(--mh-prose)}\
     .mh-msg .row{display:flex;flex-wrap:wrap;gap:var(--mh-sp-5);margin-top:var(--mh-sp-5)}\
     .mh-msg :is(button,.btn){display:inline-flex;align-items:center;justify-content:center;min-height:var(--mh-touch);\
     padding:0 var(--mh-sp-10);border-radius:var(--mh-pill);border:1px solid var(--mh-line);background:var(--mh-hover);\
     color:var(--c-text);font:inherit;font-size:var(--mh-fs-md);font-weight:600;text-decoration:none;cursor:pointer}\
     .mh-msg :is(button,.btn):hover{border-color:var(--c-link)}\
     .mh-msg .primary{background:color-mix(in srgb,var(--accent) var(--mh-primary-mix),var(--fg));border-color:transparent;\
     color:var(--bg)}\
     .mh-msg .primary:hover{background:color-mix(in srgb,var(--accent) var(--mh-primary-hover-mix),var(--fg))}\
     .mh-pill{display:inline-flex;align-items:center;gap:var(--mh-sp-3);font-size:var(--mh-fs-xs);padding:var(--mh-sp-1) \
     var(--mh-sp-5);border-radius:var(--mh-pill);border:1px solid var(--mh-line);color:var(--mh-dim)}\
     .mh-pill::before{content:\"\";width:var(--mh-dot);height:var(--mh-dot);border-radius:50%;background:currentColor}\
     .mh-pill.off{color:var(--c-warn);border-color:color-mix(in srgb,var(--c-warn) var(--mh-down-mix),var(--mh-line))}\
     .mh-pill.bad{color:var(--c-bad);border-color:color-mix(in srgb,var(--c-bad) var(--mh-down-mix),var(--mh-line))}\
     :focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}\
     @media (prefers-reduced-motion:no-preference){.mh-msg :is(button,.btn){transition:background-color var(--mh-motion),\
     border-color var(--mh-motion)}}";

/// The sign-in page; the caller fills in {ERR} and {OTHER}.
pub const PORTAL_LOGIN_HTML: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>MiOS &middot; Sign in</title>
<style>
/* Every colour is a [colors] role and every size a [theme.portal_style] token: the shared Portal glass
   (portal_glass.glass_css) follows this sheet in the head. The card is .mios-glass, the desktop's glass. */
*{box-sizing:border-box}
html{background:var(--c-page)}
body{margin:0;min-height:100vh;min-height:100dvh;display:flex;align-items:center;justify-content:center;color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);
padding:calc(var(--mh-sp-9) + env(safe-area-inset-top)) calc(var(--mh-sp-9) + env(safe-area-inset-right)) calc(var(--mh-sp-9) + env(safe-area-inset-bottom)) calc(var(--mh-sp-9) + env(safe-area-inset-left));
background:var(--mh-backdrop)}
@media(display-mode:standalone),(display-mode:fullscreen){body{min-height:100lvh}}
form{padding:min(var(--mh-sp-11),var(--mh-sp-7) + var(--mh-fluid));width:min(var(--mh-login-width),100%)}
.brand{font-size:var(--mh-fs-hero);font-weight:700;text-align:center}
.brand b{color:var(--accent)}
.sub{text-align:center;color:var(--mh-dim);font-size:var(--mh-fs-sm);letter-spacing:var(--mh-sp-1);
text-transform:uppercase;margin:var(--mh-sp-1) 0 var(--mh-sp-10)}
input{width:100%;min-height:var(--mh-touch);background:var(--mh-hover);color:var(--c-text);border:1px solid var(--mh-line);
border-radius:var(--mh-rad-in);padding:0 var(--mh-sp-7);font:inherit;font-size:var(--mh-fs-lg);margin-bottom:var(--mh-sp-6)}
input::placeholder{color:var(--mh-dim);opacity:1}
input:focus{border-color:var(--c-link);background:var(--mh-fill-tint)}
input:focus:not(:focus-visible){outline:none}
:focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}
button{width:100%;min-height:var(--mh-touch);background:color-mix(in srgb,var(--accent) var(--mh-primary-mix),var(--fg));border:0;color:var(--bg);font:inherit;font-weight:700;
border-radius:var(--mh-pill);padding:0 var(--mh-sp-8);cursor:pointer}
button:hover{background:color-mix(in srgb,var(--accent) var(--mh-primary-hover-mix),var(--fg))}
.other{background:none;border:1px solid var(--mh-line);color:var(--c-text);margin-top:var(--mh-sp-9);font-weight:400}
.other:hover{background:var(--mh-hover)}
.err{background:color-mix(in srgb,var(--c-bad) var(--mh-active-mix),transparent);
border:1px solid var(--c-bad);color:var(--c-text);
border-radius:var(--mh-rad-in);padding:var(--mh-sp-4) var(--mh-sp-6);font-size:var(--mh-fs-note);margin-bottom:var(--mh-sp-7)}
.hint{text-align:center;color:var(--mh-dim);font-size:var(--mh-fs-xs);margin-top:var(--mh-sp-7)}
.sr{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}
@media (prefers-reduced-motion:no-preference){input,button{transition:background-color var(--mh-motion),border-color var(--mh-motion)}}
</style></head><body>
<form class="mios-glass" method="POST" action="/portal/login">
  <div class="brand">Mi<b>OS</b></div>
  <div class="sub">Portal</div>
  {ERR}
  <label class="sr" for="pw">Password</label>
  <input type="password" id="pw" name="password" placeholder="Password" autofocus
    autocomplete="current-password" required>
  <button type="submit">Sign in</button>
  <div class="hint">Sign in with your MiOS password.</div>
  {OTHER}
</form>
<script>
// The glass' frost is in device pixels, as on the Portal home and the desktop page (DPR 3 on an iPhone).
document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");
// Register the SW on the login page too so the app is installable BEFORE auth
// (the login screen is the first thing an unauthenticated visitor sees).
if("serviceWorker" in navigator){navigator.serviceWorker.register("/sw.js",{updateViaCache:"none"}).then(function(r){r.update();}).catch(function(){});}
</script>
</body></html>"#;

/// A page that shows which embedding styles stay in their frame in an installed iOS app.
pub fn iostest_html(app: &App) -> String {
    let palette = colors(app, None);
    let roles = ["fg", "cursor", "accent"];
    roles.iter().fold(IOSTEST_HTML.to_owned(), |page, role| {
        page.replace(&format!("@{role}@"), &py::str(&palette[*role]))
    })
}

const IOSTEST_HTML: &str = r#"<!DOCTYPE html><html lang="en"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="apple-mobile-web-app-capable" content="yes">
<title>MiOS iOS embed test</title>
<style>
*{box-sizing:border-box}
body{margin:0;background:#06090d;color:@fg@;font:15px/1.5 -apple-system,system-ui,sans-serif}
header{position:sticky;top:0;background:#0d141d;border-bottom:2px solid @cursor@;padding:12px 16px;z-index:50}
header b{color:@cursor@}
.note{font-size:13px;color:#9fb0c0;padding:10px 16px}
.gap{height:280px;display:flex;align-items:center;justify-content:center;color:#3a4756;font-size:13px;letter-spacing:2px}
.card{margin:0 16px;border:2px solid @accent@;border-radius:12px;padding:12px;background:#0d141d}
.lbl{font-weight:700;font-size:14px;margin-bottom:8px;color:@fg@}
.lbl span{color:#9fb0c0;font-weight:400;font-size:12px}
/* the "chip frame" the embed must stay inside -- dashed so detachment is obvious */
.frame{border:2px dashed @cursor@;border-radius:8px;height:160px;background:#02040a;position:relative}
.frame iframe,.frame object{width:100%;height:100%;border:0;display:block}
.f-hidden{overflow:hidden}
.f-touch{overflow:auto;-webkit-overflow-scrolling:touch}
.f-contain{overflow:hidden;contain:layout paint}
.tz{transform:translateZ(0)}
.wrap-tz{transform:translateZ(0);overflow:hidden;height:100%;width:100%}
.ctrl{height:100%;display:flex;align-items:center;justify-content:center;font:800 30px sans-serif}
</style></head><body>
<header><b>MiOS</b> &mdash; iOS embed test &nbsp;<span style="font-size:12px;color:#9fb0c0">build A</span></header>
<div class="note">Scroll down slowly inside the <b>installed app</b>. Each lettered card has a dashed-orange frame with a bright box inside. Tell me which letters <b>STAY glued inside their frame</b> as you scroll, and which <b>float / stay fixed on screen / cover other cards</b> (detached). Card&nbsp;A is the control &mdash; it should always stay.</div>

<div class="gap">&#8595; scroll &#8595;</div>

<div class="card"><div class="lbl">CARD A <span>&mdash; plain &lt;div&gt; (control, must STAY)</span></div>
  <div class="frame"><div class="ctrl" style="background:#00e5ff;color:#000">INSIDE A</div></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD B <span>&mdash; &lt;iframe&gt; in overflow:hidden box</span></div>
  <div class="frame f-hidden"><iframe srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#ff4081;color:#000;font:800 30px sans-serif'>INSIDE B</body>"></iframe></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD C <span>&mdash; &lt;iframe&gt; in -webkit-overflow-scrolling:touch box (build16)</span></div>
  <div class="frame f-touch"><iframe srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#76ff03;color:#000;font:800 30px sans-serif'>INSIDE C</body>"></iframe></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD D <span>&mdash; &lt;iframe&gt; with transform:translateZ(0) (own layer)</span></div>
  <div class="frame f-hidden"><iframe class="tz" srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#ffea00;color:#000;font:800 30px sans-serif'>INSIDE D</body>"></iframe></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD E <span>&mdash; &lt;iframe&gt; inside a translateZ(0) wrapper</span></div>
  <div class="frame f-hidden"><div class="wrap-tz"><iframe srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#e040fb;color:#000;font:800 30px sans-serif'>INSIDE E</body>"></iframe></div></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD F <span>&mdash; &lt;object&gt; instead of &lt;iframe&gt;</span></div>
  <div class="frame f-hidden"><object data="data:text/html,<body style='margin:0;height:100%25;display:flex;align-items:center;justify-content:center;background:%23ff6e40;color:%23000;font:800 30px sans-serif'>INSIDE F</body>"></object></div></div>
<div class="gap">&#8595; end &#8595;</div>
</body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        kernel::config,
        routing::portal_glass::tests::{app, node, sha, shipped, tree},
    };

    /// The lengths and colours of `css` that are no token; the few that a layout needs are allowed.
    fn literals(css: &str) -> Vec<&str> {
        let allowed = "0px 1px 50% 100% -50% 100vw 100vh 100dvh 100lvh";
        let units = "px % rem em vh vw dvh lvh svh ch pt s ms";
        let fixed = |word: &&str| {
            let number = word.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
            let hex = word.strip_prefix('#').is_some_and(|hex| {
                (3..=8).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
            });
            let length = number.parse::<f64>().is_ok()
                && units.split(' ').any(|unit| unit == &word[number.len()..])
                && !allowed.split(' ').any(|one| one == *word);
            hex || length || ["rgb", "rgba"].contains(word)
        };
        let words = css.split(|c: char| !c.is_ascii_alphanumeric() && !"_.#%-".contains(c));
        words.filter(fixed).collect()
    }

    /// The three colours of the mark on the 512 grid: the tile, the crest of the wave and the stem of the i.
    fn mark(png: &[u8], size: u32) -> [[u8; 3]; 3] {
        let im = image::load_from_memory(png).unwrap().to_rgba8();
        assert_eq!(im.dimensions(), (size, size));
        assert_eq!(im.get_pixel(0, 0).0[3], 0, "{size}: the corners are clear");
        [(256, 40), (116, 329), (354, 200)].map(|(x, y)| {
            let [r, g, b, _] = im.get_pixel(x * size / 512, y * size / 512).0;
            [r, g, b]
        })
    }

    #[test]
    fn icons_manifest_and_pages_follow_the_configuration() {
        // The configured #abc is no #RRGGBB, so the word mark is the shipped colour.
        let app = app();
        let any = icon_svg(&app, None, "any");
        assert!(any.starts_with(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512"><rect width="512" height="512" rx="104" fill="#123456"/><path "##));
        let text =
            r#"font-family="-apple-system,&quot;Segoe UI&quot;" font-size="208" font-weight="700""#;
        assert!(any.contains(&format!("{text} fill=\"{}\"", default_color("fg"))));
        let merged = config::merged(&app);
        #[rustfmt::skip]
        let whole = [
            ("icon", any, "b5873474603a4370c5b4379465c642f25106ed11dd6c900edaeb37c2e7b09e72"),
            ("maskable icon", icon_svg(&app, None, "maskable"), "c63f95a73d9fc187c9fed98c5130b101fe233fe33f1892f5bea21099c373ee90"),
            ("monochrome icon", icon_svg(&app, None, "monochrome"), "a3fe9e52ca51d341ec86459a9a38640705d5f0374b3df4e183afb96f15f4ee8e"),
            ("manifest", manifest_json(&app, None), "1b60091fc8e94bd9da6bc7fd7dd91d2951b1ff18b649e1291ccb22cddba6b129"),
            ("head tags", pwa_head(&app, None), "42e5825fcbb98811f97cd90fd4445c56bfe8f0272093b57e8eab995a1c909864"),
            ("offline page", offline_html(&app, Some(&merged)), "2cc7aef524452f7dbe4fe0430d347906cc87d85f3a155ed16fe755ac44e94e49"),
        ];
        for (row, text, want) in whole {
            assert_eq!(sha(&text), want, "{row}: {text}");
        }
        let text = manifest_json(&app, None);
        let names = r#""name": "MiOS Portal", "short_name": "Mi\"OS", "description": "One place","#;
        assert!(text.contains(names), "{text}");
        let bare = manifest(&app, Some(&json!({"colors": {"bg": "red;}"}})));
        assert_eq!(
            (
                &bare["name"],
                &bare["shortcuts"],
                bare.get("description"),
                bare.get("theme_color")
            ),
            (&json!("MiOS"), &json!([]), None, None),
            "nothing configured, and a colour that is none"
        );
        assert_eq!(
            read_portal_asset(&app, "does-not-exist-xyz.bin"),
            b"",
            "missing file"
        );

        // The shipped settings, and the same with other values.
        let (app, vendor) = shipped();
        let palette = colors(&app, Some(&vendor));
        let role = |role: &str| palette[role].as_str().unwrap();
        let (home, own) = (&vendor["portal"]["home"], &vendor["portal"]["app"]);
        let label = |id: &Value| {
            let mut nav = home["nav"].as_array().unwrap().iter();
            nav.find(|item| item["id"] == *id).unwrap()["label"].clone()
        };
        let pinned = own["shortcuts"].as_array().unwrap().iter();
        let pinned: Vec<_> = pinned
            .map(|id| json!([label(id), format!("/#/{}", id.as_str().unwrap())]))
            .collect();
        let shortcuts = |made: &Value| -> Vec<Value> {
            let all = made["shortcuts"].as_array().unwrap().iter();
            all.map(|s| json!([s["name"], s["url"]])).collect()
        };
        let made = manifest(&app, Some(&vendor));
        for (key, want) in [
            ("id", json!("/")),
            ("start_url", json!("/")),
            ("scope", json!("/")),
            ("display", json!("standalone")),
            (
                "display_override",
                json!(["window-controls-overlay", "standalone"]),
            ),
            ("name", vendor["desktop"]["portal"]["gecko"]["name"].clone()),
            ("short_name", home["title"].clone()),
            ("description", own["description"].clone()),
            ("theme_color", json!(role("bg"))),
            ("background_color", json!(role("bg"))),
        ] {
            assert_eq!(made[key], want, "shipped {key}");
        }
        assert!(!pinned.is_empty());
        assert_eq!(shortcuts(&made), pinned, "shipped shortcuts");
        let icons = made["icons"].as_array().unwrap();
        for (file, sizes, purpose) in [
            ("icon-192.png", "192x192", "any"),
            ("icon-512.png", "512x512", "any"),
            ("icon-maskable.svg", "any", "maskable"),
            ("icon-monochrome.svg", "any", "monochrome"),
        ] {
            let mut same = icons
                .iter()
                .filter(|icon| icon["src"] == format!("/portal/{file}"));
            let icon = same.next().unwrap();
            assert_eq!(
                (&icon["sizes"], &icon["purpose"]),
                (&json!(sizes), &json!(purpose)),
                "{file}"
            );
        }
        let mut other = vendor.clone();
        other["colors"]["bg"] = json!("#123456");
        other["portal"]["app"]["shortcuts"] = json!(["chat", "nonexistent-page", 7]);
        let made = manifest(&app, Some(&other));
        assert_eq!(made["theme_color"], "#123456", "another colour");
        assert_eq!(
            shortcuts(&made),
            [json!([label(&json!("chat")), "/#/chat"])],
            "an id no page has"
        );

        let [tile, mask, mono] =
            ["any", "maskable", "monochrome"].map(|p| icon_svg(&app, Some(&vendor), p));
        let (fill, stroke) = (
            format!("fill=\"{}\"", role("bg")),
            format!("stroke=\"{}\"", role("cursor")),
        );
        for (row, svg, part, there) in [
            ("tile colour", &tile, fill.as_str(), true),
            ("tile wave", &tile, &stroke, true),
            ("tile corners", &tile, "rx=\"104\"", true),
            ("maskable colour", &mask, &fill, true),
            ("maskable wave", &mask, &stroke, true),
            ("maskable is full bleed", &mask, "rx=", false),
            ("maskable keeps the safe zone", &mask, "scale(.8)", true),
            ("monochrome is the mark alone", &mono, "<rect", false),
            ("monochrome has one colour", &mono, role("cursor"), false),
        ] {
            assert_eq!(svg.contains(part), there, "{row}: {svg}");
        }
        let head = pwa_head(&app, Some(&vendor));
        let theme = |scheme: &str, color: &str| {
            format!(
                r#"<meta name="theme-color" media="(prefers-color-scheme: {scheme})" content="{color}">"#
            )
        };
        let (dark, light) = (theme("dark", role("bg")), theme("light", role("fg")));
        for part in [
            &dark,
            &light,
            "rel=\"manifest\"",
            "rel=\"apple-touch-icon\"",
            "apple-mobile-web-app-capable",
            "black-translucent",
        ] {
            assert!(head.contains(part), "{part}: {head}");
        }
        other["colors"]["bg"] = json!("nope");
        let head = pwa_head(&app, Some(&other));
        assert!(
            head.contains(&light) && !head.contains("prefers-color-scheme: dark"),
            "{head}"
        );

        let page = offline_html(&app, Some(&vendor));
        assert!(page.contains(&portal_glass::glass_head(&app, Some(&vendor))));
        for (part, there) in [
            ("class=\"mios-glass\" role=\"status\"", true),
            ("addEventListener(\"online\"", true),
            ("password", false),
            ("token", false),
            ("mios-1", false),
            ("kabu", false),
        ] {
            assert_eq!(page.contains(part), there, "offline page: {part}");
        }
        for css in [PAGE_CSS, INSTALLED_WINDOW_HEAD] {
            assert_eq!(literals(css), [""; 0]);
        }
        let fixed = PAGE_CSS.replacen("var(--mh-sp-11)", "24px", 1)
            + "a{color:#fff;margin:-.5em;top:rgb(0 0 0)}";
        assert_eq!(
            literals(&fixed),
            ["24px", "#fff", "-.5em", "rgb"],
            "a fixed value is found"
        );

        // The sign-in page scales the frost of the shared glass to device pixels.
        assert!(portal_glass::glass_head(&app, Some(&vendor)).contains("var(--mh-device-px,1px)"));
        let (_, script) = PORTAL_LOGIN_HTML.split_once("<script>").unwrap();
        let (script, _) = script.split_once("</script>").unwrap();
        let line = r#"document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");"#;
        let without = script.replace(line, "");
        #[rustfmt::skip]
        let rows = [
            ("a phone", script, 3, json!({"--mh-device-px": format!("{}px", 1.0 / 3.0)})),
            ("a plain screen", script, 1, json!({"--mh-device-px": "1px"})),
            ("without the line", &without, 3, json!({})),
        ];
        for (row, script, dpr, want) in rows {
            let Some(set) = node(SIGN_IN, &json!({"script": script, "dpr": dpr})) else {
                break;
            };
            assert_eq!(set, want, "the sign-in page's script on {row}");
        }

        // The shipped PNGs are drawn in the shipped colours; so is what this machine draws, if it has a font.
        let want = ["bg", "cursor", "fg"].map(|name| rgb(role(name)));
        let near = |got: [[u8; 3]; 3]| {
            got.as_flattened()
                .iter()
                .zip(want.as_flattened())
                .all(|(a, b)| a.abs_diff(*b) <= 8)
        };
        for size in [192, 512] {
            let baked =
                std::fs::read(tree(&format!("usr/share/mios/portal/icon-{size}.png"))).unwrap();
            assert!(
                near(mark(&baked, size)),
                "icon-{size}.png is stale: run MIOS_TOML_ROOT=. tools/lib/native.sh mios-agent-relay run mios-portal-icons"
            );
        }
        if bold_font(&app).is_err() {
            eprintln!("skipped: no font to draw the icon with"); // such a machine serves the shipped PNG
            return;
        }
        for size in [192, 512] {
            assert!(
                near(mark(&icon_png(&app, Some(&vendor), size).unwrap(), size)),
                "drawn {size}"
            );
        }
        // The command that writes the shipped files, in a folder of its own.
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path().to_str().unwrap();
        let other = json!({"colors": {"bg": "#010203", "cursor": "#F0F0F0", "fg": "#40E040"}});
        let other = App::for_test(&toml::to_string(&other).unwrap(), &[]);
        #[rustfmt::skip]
        let runs: [(&str, &Arc<App>, &[&str], i32); 8] = [
            ("nothing to check yet", &app, &["--check"], 1),
            ("written", &app, &[], 0),
            ("just written", &app, &["--check"], 0),
            ("another palette", &other, &["--check"], 1),
            ("another folder", &app, &["--check", "--root", "/nonexistent"], 1),
            ("the folder named", &app, &["--root=/nonexistent", "--root", root, "--check"], 0),
            ("no folder after --root", &app, &["--root", "--check"], 2),
            ("an unknown word", &app, &["check"], 2),
        ];
        for (run, app, args, status) in runs {
            let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(icons_main(app, root, &args), status, "{run}");
        }
        for size in ICON_SIZES {
            let written = std::fs::read(
                tree.path()
                    .join(format!("usr/share/mios/portal/icon-{size}.png")),
            );
            let written = written.unwrap();
            assert_eq!(mark(&written, size), want, "written {size}");
            let wrong = palette_mismatches(&written, &colors(&other, None), size);
            assert_eq!(
                wrong.len(),
                3,
                "a new palette changes every role: {wrong:?}"
            );
        }
        let merged = json!({"colors": {"bg": "#010203", "cursor": "#F0F0F0", "fg": "#40E040"}});
        let png = icon_png(&app, Some(&merged), 192).unwrap();
        assert_eq!(
            mark(&png, 192),
            [[1, 2, 3], [240, 240, 240], [64, 224, 64]],
            "another palette"
        );
        assert_eq!(icon_png(&app, Some(&merged), 192).unwrap(), png);
        assert_eq!(
            app.part::<Drawn>().0.lock().unwrap().len(),
            3,
            "one drawing is kept for each palette and size"
        );
        assert!(icon_png(&app, Some(&merged), 0).is_err());
    }

    /// Runs the sign-in page's script and says which style properties it set.
    const SIGN_IN: &str = r#"
const { script, dpr } = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const set = {}, style = { setProperty(name, value) { set[name] = value; } };
require('vm').runInNewContext(script, { navigator: {}, document: { documentElement: { style } }, window: { devicePixelRatio: dpr } });
process.stdout.write(JSON.stringify(set));
"#;

    /// Runs the worker `js` of each case, where a path ending in "?offline" (or every path of an `offline` case) has no
    /// network, and says what it answered, kept, looked up and deleted.
    const WORKER: &str = r#"
const vm = require('vm');
const cases = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const name = (req) => typeof req === 'string' ? req : req.url.slice('https://portal.invalid'.length);
async function run({ js, status = {}, offline, install, paths = [] }) {
  const on = {}, seen = { respond: [], put: [], match: [], deleted: [] };
  const ctx = { URL, location: { origin: 'https://portal.invalid' },
    self: { addEventListener: (type, fn) => { on[type] = fn; }, skipWaiting() {}, clients: { claim() {} } },
    caches: { open: async () => ({ put: (req) => { seen.put.push(name(req)); } }),
      match: async (req, opts) => { seen.match.push([name(req), opts?.cacheName]); return {}; },
      keys: async () => [21, 22, 23, 24, 25, 26].map((n) => 'mios-portal-v' + n).concat('other-app'),
      delete: async (key) => seen.deleted.push(key) },
    fetch: async (req) => {
      if (offline || name(req).endsWith('?offline')) throw new TypeError('offline');
      return { status: status[name(req)] || 200, redirected: false, type: 'basic', clone() { return this; } };
    } };
  vm.runInContext(js, vm.createContext(ctx));
  let done;
  if (install) on.install({ waitUntil: (p) => { done = p; } });
  else on.activate({ waitUntil: (p) => { done = p; } });
  await done;
  for (const [path, mode] of paths) {
    const answers = [];
    on.fetch({ request: { method: 'GET', mode, url: 'https://portal.invalid' + path },
      respondWith: (p) => { seen.respond.push(path); answers.push(p); } });
    await Promise.allSettled(answers);
    await new Promise((r) => setImmediate(r));
  }
  return seen;
}
(async () => {
  const out = [];
  for (const one of cases) out.push(await run(one));
  process.stdout.write(JSON.stringify(out));
})();
"#;

    #[test]
    fn the_service_worker_keeps_the_shell_and_nothing_signed_in() {
        let list = |name: &str| {
            let line = PORTAL_SW
                .lines()
                .find(|line| line.starts_with(&format!("var {name}=")));
            line.unwrap().to_owned()
        };
        let (never, kept) = (list("NEVER"), list("SHELL"));
        let shell: Vec<String> =
            serde_json::from_str(kept["var SHELL=".len()..].trim_end_matches(';')).unwrap();
        let signed_out: Vec<_> = shell
            .iter()
            .filter(|path| *path != "/portal/home.js")
            .cloned()
            .collect();
        let leaks = ["/portal/home.json", "/portal/desktop"];
        let guarded = PORTAL_SW.replace(
            &kept,
            &format!(
                "var SHELL={};",
                json!([&shell[..], &leaks.map(String::from)].concat())
            ),
        );
        let leaky = guarded.replace(&never, "var NEVER=[];");
        assert!(guarded != PORTAL_SW && leaky != guarded);
        let get =
            |paths: &[&str]| -> Value { paths.iter().map(|path| json!([path, "cors"])).collect() };
        let whole: Vec<_> = shell.iter().map(String::as_str).collect();
        let private = get(&[
            "/portal/home.json",
            "/portal/home/stats",
            "/portal/home/desktops?host=x",
            "/portal/desktop",
            "/portal/desktop?c=YWJj",
            "/portal/desktop?c=YWJj&embed=1",
            "/portal/proxy/8080/",
            "/portal/proxy/8080/app.js",
            "/portal/term/7681",
            "/portal/config",
            "/portal/status",
            "/portal/status.js",
            "/v1/models",
        ]);
        let (cache, away) = ("mios-portal-v26", "/portal/offline");
        let mixed = json!([
            ["/portal/icon.svg", "cors"],
            ["/portal/glass.css?offline", "cors"],
            ["/?offline", "navigate"],
            ["/portal/home/wallpaper?offline", "navigate"]
        ]);
        let gone = json!([
            ["/portal/glass.css", "cors"],
            ["/", "navigate"],
            ["/portal/desktop?c=YWJj", "navigate"]
        ]);
        #[rustfmt::skip]
        let rows = [
            ("signed-in data and streams are neither answered nor kept", json!({"js": PORTAL_SW, "paths": private}),
             vec![("respond", json!([])), ("put", json!([])), ("match", json!([]))]),
            ("the shell is answered and kept", json!({"js": PORTAL_SW, "paths": get(&whole)}),
             vec![("respond", json!(shell)), ("put", json!(shell)), ("match", json!([]))]),
            ("without a network a page is the offline page", json!({"js": PORTAL_SW, "offline": true, "paths": gone}),
             vec![("match", json!([["/portal/glass.css", cache], [away, cache], [away, cache]])), ("put", json!([]))]),
            ("some paths without a network", json!({"js": PORTAL_SW, "paths": mixed}),
             vec![("respond", json!(["/portal/icon.svg", "/portal/glass.css?offline", "/?offline"])), ("put", json!(["/portal/icon.svg"])),
                  ("match", json!([["/portal/glass.css?offline", cache], [away, cache]]))]),
            ("only this app's older caches are deleted", json!({"js": PORTAL_SW}),
             vec![("deleted", [21, 22, 23, 24, 25].iter().map(|n| format!("mios-portal-v{n}")).collect())]),
            ("installed while signed out", json!({"js": PORTAL_SW, "install": true, "status": {"/portal/home.js": 401}}),
             vec![("put", json!(signed_out))]),
            ("installed while signed in", json!({"js": PORTAL_SW, "install": true}), vec![("put", json!(shell))]),
            ("a worker that keeps private paths is noticed", json!({"js": leaky, "paths": private}),
             vec![("put", json!(["/portal/home.json", "/portal/desktop", "/portal/desktop?c=YWJj", "/portal/desktop?c=YWJj&embed=1"]))]),
            ("NEVER alone stops it", json!({"js": guarded, "paths": private}), vec![("put", json!([]))]),
        ];
        let Some(got) = node(
            WORKER,
            &rows.iter().map(|(_, case, _)| case.clone()).collect(),
        ) else {
            return;
        };
        for (got, (row, _, want)) in got.as_array().unwrap().iter().zip(rows) {
            for (what, want) in want {
                assert_eq!(got[what], want, "{row}: {what}");
            }
        }
    }
}
