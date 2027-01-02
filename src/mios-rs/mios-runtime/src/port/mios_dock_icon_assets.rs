// AI-hint: Prints the dock's icon map: verified agent-app and publisher icons, and favicons of authorized local services, re-encoded as small PNGs.
// AI-related: usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/mios.toml [desktop.launchers] [tailscale.services]
use crate::support::{at, quiet_pipe, Json, Outcome};
use image::{
    codecs::{ico::IcoDecoder, png},
    imageops, DynamicImage, ExtendedColorType, ImageEncoder, Limits, RgbaImage,
};
use regex::{Captures, Regex};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    fs::{self, DirBuilder, OpenOptions},
    io::{Cursor, ErrorKind, Read, Seek, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-dock-icon-assets", main)];

const VENDOR: &str = "/usr/share/mios/mios.toml";
const USAGE: &str =
    "usage: mios-dock-icon-assets [-h] [--publish-service-icon SERVICE ASSET PUBLISHER_ID]";
const MAX_BYTES: usize = 262_144;
const MAX_RASTER: u32 = 256;
const MAX_SOURCE: u32 = 1024;
const MAX_DECODED: u64 = 16 << 20;
const MAX_HTML: usize = 65_536;
const MAX_CATALOG: usize = 262_144;
const MAX_HEAD: usize = 65_536;
const MAX_ROWS: usize = 32;
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const ICO_MAGIC: &[u8] = b"\0\0\x01\0";
const ICON_KINDS: [&str; 4] = [
    "image/png",
    "image/x-icon",
    "image/vnd.microsoft.icon",
    "application/octet-stream",
];

fn is_id(text: &str) -> bool {
    text.len() <= 64
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn is_sha(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_theme(text: &str) -> bool {
    (1..=100).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

fn is_publisher(text: &str) -> bool {
    is_sha(text.strip_prefix("sha256:").unwrap_or(text))
}

fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn uid() -> u32 {
    // SAFETY: getuid takes nothing and cannot fail.
    unsafe { libc::getuid() }
}

fn text<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or_default()
}

fn string(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

/// `rows[key] = value` of a Python dict.
fn put(rows: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.into(), value)),
    }
}

fn secure_read(path: &Path, limit: usize, owner: Option<u32>) -> Outcome<Vec<u8>> {
    // Without O_NONBLOCK a FIFO in the file's place would hold the open forever.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let held = file.metadata()?;
    if !held.is_file() || held.len() > limit as u64 || owner.is_some_and(|uid| uid != held.uid()) {
        return Err("unsafe asset".into());
    }
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err("asset too large".into());
    }
    Ok(data)
}

fn read_json(path: &Path) -> Outcome<Json> {
    let data = secure_read(path, MAX_CATALOG, Some(uid()))?;
    Json::parse(std::str::from_utf8(&data)?)
}

fn private_dir(path: PathBuf) -> Outcome<PathBuf> {
    match DirBuilder::new().mode(0o700).create(&path) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    let held = fs::symlink_metadata(&path)?;
    if !held.is_dir() || held.uid() != uid() || held.mode() & 0o077 != 0 {
        return Err("unsafe icon directory".into());
    }
    Ok(path)
}

fn atomic_asset(directory: &Path, name: &str, data: &[u8]) -> Outcome<()> {
    // tempfile creates it with mode 0600.
    let mut file = tempfile::Builder::new()
        .prefix(".asset-")
        .tempfile_in(directory)?;
    file.write_all(data)?;
    file.persist(directory.join(name))?;
    Ok(())
}

fn png_pixels(data: &[u8]) -> Outcome<DynamicImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE);
    limits.max_image_height = Some(MAX_SOURCE);
    limits.max_alloc = Some(MAX_DECODED);
    let decoder = png::PngDecoder::with_limits(Cursor::new(data), limits)?;
    Ok(DynamicImage::from_decoder(decoder)?)
}

/// The largest frame, of equals the one with the least colours. A bitmap's transparency is its fourth
/// channel in a 32-bit entry and its AND mask in any other.
fn ico_pixels(data: &[u8]) -> Option<RgbaImage> {
    let int = |at: usize, size: usize| -> Option<usize> {
        let bytes = data.get(at..at.checked_add(size)?)?;
        Some(bytes.iter().rev().fold(0, |n, b| n << 8 | usize::from(*b)))
    };
    let entry = |index: usize| {
        let at = 6 + 16 * index;
        let side = |at| int(at, 1).map(|n| if n == 0 { 256 } else { n });
        let (colors, bits) = (int(at + 2, 1)?, int(at + 6, 2)?);
        let depth = match (bits, colors) {
            (0, 0 | 1) => 256,
            (0, _) => colors.next_power_of_two().ilog2() as usize,
            _ => bits,
        };
        let order = (Reverse(side(at)? * side(at + 1)?), depth);
        Some((order, bits, int(at + 8, 4)?, int(at + 12, 4)?))
    };
    let entries: Option<Vec<_>> = (0..int(4, 2)?).map(entry).collect();
    let (_, bits, size, start) = entries?.into_iter().min_by_key(|entry| entry.0)?;
    if data.get(start..)?.starts_with(PNG_MAGIC) {
        let mut image = png_pixels(&data[start..]).ok()?.into_rgba8();
        // Only an alpha channel counts here, not a transparent palette entry or key colour.
        if int(start + 25, 1)? & 4 == 0 {
            image.pixels_mut().for_each(|pixel| pixel[3] = 255);
        }
        return Some(image);
    }
    let head = int(start, 4)?;
    let field = if head == 12 { 2 } else { 4 };
    let (width, height) = (int(start + 4, field)?, int(start + 4 + field, field)? / 2);
    let sides = 1..=MAX_SOURCE as usize;
    if !sides.contains(&width) || !sides.contains(&height) {
        return None;
    }
    let deep = bits == 32;
    let row = if deep {
        width * 4
    } else {
        width.div_ceil(32) * 4
    };
    let from = if deep {
        let masks = head == 40 && int(start + 16, 4)? == 3;
        start + head + if masks { 12 } else { 0 }
    } else {
        (start + size).checked_sub(row * height)?
    };
    let alpha = data.get(from..from + row * height)?;
    // The decoder picks frames and applies masks by other rules, so it gets this frame alone, for its colours.
    let frame = &data[start..if deep { from + alpha.len() } else { data.len() }];
    let mut lone = [ICO_MAGIC, &[1, 0]].concat();
    lone.extend([width, height].map(|side| u8::try_from(side).unwrap_or(0)));
    lone.extend([0; 6]);
    lone.extend((frame.len() as u32).to_le_bytes());
    lone.extend(22u32.to_le_bytes());
    lone.extend(frame);
    let decoder = IcoDecoder::new(Cursor::new(lone)).ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let (x, line) = (x as usize, height.checked_sub(1 + y as usize)? * row);
        pixel[3] = match deep {
            true => *alpha.get(line + x * 4 + 3)?,
            false if alpha.get(line + x / 8)? >> (7 - x % 8) & 1 == 0 => 255,
            false => 0,
        };
    }
    Some(image)
}

/// The size that fits `MAX_RASTER` with the nearest aspect ratio.
fn fitted(width: u32, height: u32) -> (u32, u32) {
    let (full, aspect) = (f64::from(MAX_RASTER), f64::from(width) / f64::from(height));
    let nearest = |exact: f64, miss: &dyn Fn(f64) -> f64| {
        let (low, high) = (exact.floor(), exact.ceil());
        (if miss(high) < miss(low) { high } else { low }).max(1.0) as u32
    };
    if aspect <= 1.0 {
        let width = nearest(full * aspect, &|n| (aspect - n / full).abs());
        (width, MAX_RASTER)
    } else {
        let miss = |n: f64| {
            if n == 0.0 {
                0.0
            } else {
                (aspect - full / n).abs()
            }
        };
        (MAX_RASTER, nearest(full / aspect, &miss))
    }
}

/// An untrusted PNG, or ICO where allowed, as a PNG of at most `MAX_RASTER` a side.
fn raster(data: &[u8], ico: bool) -> Outcome<Vec<u8>> {
    if data.len() > MAX_BYTES {
        return Err("size".into());
    }
    let image = if ico && data.starts_with(ICO_MAGIC) {
        ico_pixels(data).ok_or("not a usable ICO")?
    } else {
        png_rgba(data)?
    };
    Ok(small_png(image)?.0)
}

/// An untrusted still PNG as a PNG of at most `MAX_RASTER` a side without its text and other extras, and its size.
pub fn png_icon(data: &[u8]) -> Outcome<(Vec<u8>, (u32, u32))> {
    if png::PngDecoder::new(Cursor::new(data))?.is_apng()? {
        return Err("animated source PNG".into());
    }
    small_png(png_rgba(data)?)
}

fn png_rgba(data: &[u8]) -> Outcome<RgbaImage> {
    let mut image = png_pixels(data)?.into_rgba8();
    // As before, a key colour of a 2 or 4-bit greyscale picture counts only when it is black.
    if matches!(data.get(24..26), Some([2 | 4, 0])) {
        let shades = image.pixels_mut().filter(|pixel| pixel[0] != 0);
        shades.for_each(|pixel| pixel[3] = 255);
    }
    Ok(image)
}

fn small_png(mut image: RgbaImage) -> Outcome<(Vec<u8>, (u32, u32))> {
    let (width, height) = image.dimensions();
    if width.max(height) > MAX_RASTER {
        // Averaging colours weighted by alpha keeps hidden colours out of the edges.
        for pixel in image.pixels_mut() {
            let alpha = u16::from(pixel[3]);
            for c in &mut pixel.0[..3] {
                *c = ((u16::from(*c) * alpha + 127) / 255) as u8;
            }
        }
        let (width, height) = fitted(width, height);
        image = imageops::resize(&image, width, height, imageops::FilterType::Lanczos3);
        for pixel in image.pixels_mut() {
            let alpha = u16::from(pixel[3]).max(1);
            for c in &mut pixel.0[..3] {
                *c = (u16::from(*c) * 255 / alpha).min(255) as u8;
            }
        }
    }
    let mut out = Vec::new();
    png::PngEncoder::new_with_quality(
        &mut out,
        png::CompressionType::Best,
        png::FilterType::Adaptive,
    )
    .write_image(
        &image,
        image.width(),
        image.height(),
        ExtendedColorType::Rgba8,
    )?;
    if out.len() > MAX_BYTES {
        return Err("normalized size".into());
    }
    Ok((out, image.dimensions()))
}

fn asset_name(id: &str, sha: &str) -> String {
    format!("{id}-{sha}.png")
}

/// `path.as_uri()`
fn uri(path: &Path) -> Json {
    let mut out = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'/' | b'_' | b'.' | b'-' | b'~' => out.push(char::from(*byte)),
            _ if byte.is_ascii_alphanumeric() => out.push(char::from(*byte)),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    Json::Str(out)
}

fn agent_asset(directory: &Path, app: &Json) -> Option<(String, Json)> {
    let (id, asset) = (text(app, "id"), app.get("icon_asset")?);
    let sha = text(asset, "sha256");
    let name = asset_name(id, sha);
    if !is_id(id)
        || !is_sha(sha)
        || text(app, "desktop_id") != format!("mios-agent-apps.{id}.desktop")
        || app.get("payload_present") != Some(&Json::Bool(true))
        || text(asset, "file") != name
    {
        return None;
    }
    let path = directory.join(name);
    let data = secure_read(&path, MAX_BYTES, Some(uid())).ok()?;
    if sha256(&data) != sha {
        return None;
    }
    let image = png_pixels(&data).ok()?;
    let fits =
        |key, side: u32| side <= MAX_RASTER && asset.get(key) == Some(&Json::Int(side.into()));
    (fits("width", image.width()) && fits("height", image.height())).then(|| {
        (
            id.into(),
            dict([("url", uri(&path)), ("sha256", string(sha))]),
        )
    })
}

fn verify_agent_assets(runtime: &Path) -> Json {
    let mut found = Vec::new();
    if let (Ok(directory), Ok(receipt)) = (
        private_dir(runtime.join("mios-agent-apps-icons")),
        read_json(&runtime.join("mios-agent-apps-catalog.json")),
    ) {
        let named = ["image_id", "image_digest"].iter().all(|key| {
            let digest = text(&receipt, key).strip_prefix("sha256:");
            digest.is_some_and(is_sha)
        });
        if let (Some(Json::Int(1)), true, Some(Json::List(apps))) =
            (receipt.get("schema_version"), named, receipt.get("apps"))
        {
            for app in apps.iter().take(MAX_ROWS) {
                if let Some((id, asset)) = agent_asset(&directory, app) {
                    put(&mut found, &id, asset);
                }
            }
        }
    }
    Json::Dict(found)
}

/// Scheme, host part, path, query and fragment, as urlsplit cuts them.
fn split(url: &str) -> (String, String, String, String, String) {
    let clean = url
        .trim_start_matches(|c| c <= ' ')
        .replace(['\t', '\r', '\n'], "");
    let (rest, fragment) = clean.split_once('#').unwrap_or((&clean, ""));
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (scheme, rest) = match rest.split_once(':') {
        Some((scheme, after))
            if scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b)) =>
        {
            (scheme, after)
        }
        _ => ("", rest),
    };
    let (host, path) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
        None => ("", rest),
    };
    let lower = |text: &str| text.to_ascii_lowercase();
    (
        lower(scheme),
        lower(host),
        path.into(),
        query.into(),
        fragment.into(),
    )
}

/// The path and query that `link` on page `base` names, or None when it leaves `origin`.
/// Requests are built from `origin` and this alone, so no address in a page or reply is ever dialled.
fn join(origin: &str, base: &str, link: &str) -> Option<String> {
    let (own_scheme, own_host) = origin.split_once("://")?;
    let (scheme, host, path, query, fragment) = split(link);
    if link.is_empty()
        || !(scheme.is_empty() || scheme == own_scheme)
        || !(host.is_empty() || host == own_host)
        || !fragment.is_empty()
    {
        return None;
    }
    let (base_path, base_query) = base.split_once('?').unwrap_or((base, ""));
    let (path, query) = if !host.is_empty() {
        (path, query)
    } else if path.is_empty() {
        let query = if query.is_empty() {
            base_query.into()
        } else {
            query
        };
        (base_path.into(), query)
    } else {
        let mut parts = Vec::new();
        let relative = !path.starts_with('/');
        let mut segments: Vec<&str> = path.split('/').collect();
        if relative {
            let folder = base_path.rfind('/').map_or("", |cut| &base_path[..cut]);
            segments.splice(0..0, folder.split('/'));
        }
        let last = segments.len() - 1;
        for (index, segment) in segments.into_iter().enumerate() {
            match segment {
                "" if relative && index > 0 && index < last => {}
                "." | ".." => {
                    if segment == ".." {
                        parts.pop();
                    }
                    if index == last {
                        parts.push("");
                    }
                }
                _ => parts.push(segment),
            }
        }
        (parts.join("/"), query)
    };
    let slash = if path.starts_with('/') { "" } else { "/" };
    let mark = if query.is_empty() { "" } else { "?" };
    Some(format!("{slash}{path}{mark}{query}"))
}

struct Reply {
    status: u16,
    kind: String,
    location: String,
    /// At most one byte more than was asked for.
    body: Vec<u8>,
}

const PATIENCE: Duration = Duration::from_secs(2);
const AGENT: &str = "MiOS dock icon resolver";

fn fetch_http(url: &str, limit: usize, accept: &str) -> Outcome<Reply> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(PATIENCE))
        .timeout_per_read(Some(PATIENCE))
        .timeout_per_write(Some(PATIENCE))
        .build()
        .into();
    let mut reply = agent
        .get(url)
        .header("Accept", accept)
        .header("User-Agent", AGENT)
        .call()?;
    let header = |name: &str| -> Outcome<String> {
        let value = reply.headers().get(name).map(|value| value.to_str());
        Ok(value.transpose()?.unwrap_or_default().to_owned())
    };
    let (kind, location) = (header("content-type")?, header("location")?);
    let mut body = Vec::new();
    reply
        .body_mut()
        .as_reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut body)?;
    Ok(Reply {
        status: reply.status().as_u16(),
        kind,
        location,
        body,
    })
}

/// This program links no TLS: curl checks the certificate, with no proxy, redirect, config file or cookie.
fn fetch_https(url: &str, limit: usize, accept: &str) -> Outcome<Reply> {
    let wait = PATIENCE.as_secs().to_string();
    // A redirect's query can hold a sign-in token, which the process list must not show.
    let mut config = tempfile::tempfile()?;
    let quoted = url.replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(config, "url = \"{quoted}\"")?;
    config.rewind()?;
    let mut child = Command::new("curl")
        .args(["-q", "-sSig", "--http1.1", "--path-as-is", "--noproxy", "*"])
        .args(["--proto", "=https", "--connect-timeout", &wait])
        .args(["--speed-limit", "1", "--speed-time", &wait])
        .args(["-A", AGENT, "-H", &format!("Accept: {accept}"), "-K", "-"])
        .stdin(config)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let most = MAX_HEAD + limit + 1;
    let mut raw = Vec::new();
    let read = match child.stdout.take() {
        Some(pipe) => pipe.take(most as u64).read_to_end(&mut raw),
        None => Ok(0),
    };
    let cut = raw.len() == most;
    if cut || read.is_err() {
        let _ = child.kill();
    }
    let ended = child.wait()?;
    read?;
    if !cut && !ended.success() {
        return Err("curl could not finish the request".into());
    }
    loop {
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n");
        let end = end.filter(|end| *end < MAX_HEAD).ok_or("no HTTP header")?;
        let head = String::from_utf8_lossy(&raw[..end]).into_owned();
        raw.drain(..end + 4);
        let status = head.split(' ').nth(1).ok_or("no HTTP status")?;
        let status: u16 = status.trim().get(..3).unwrap_or_default().parse()?;
        if status < 200 {
            continue;
        }
        let header = |name: &str| {
            let mut lines = head.lines().filter_map(|line| line.split_once(':'));
            let found = lines.find(|(key, _)| key.eq_ignore_ascii_case(name));
            found.map_or_else(String::new, |(_, value)| value.trim().to_owned())
        };
        raw.truncate(limit + 1);
        return Ok(Reply {
            status,
            kind: header("content-type"),
            location: header("location"),
            body: raw,
        });
    }
}

/// The body, its type and the path it came from, after at most two redirects within `origin`.
fn bounded_get(
    origin: &str,
    target: &str,
    limit: usize,
    accept: &str,
) -> Outcome<(Vec<u8>, String, String)> {
    let mut target = target.to_owned();
    for _ in 0..3 {
        if !target.starts_with('/') || !target.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("unusable address".into());
        }
        let url = format!("{origin}{target}");
        let reply = if origin.starts_with("https://") {
            fetch_https(&url, limit, accept)?
        } else {
            fetch_http(&url, limit, accept)?
        };
        match reply.status {
            200..=299 if reply.body.len() > limit => return Err("response too large".into()),
            200..=299 => {
                let kind = reply.kind.split(';').next().unwrap_or_default().trim();
                return Ok((reply.body, kind.to_ascii_lowercase(), target));
            }
            301 | 302 | 303 | 307 | 308 => {
                target = join(origin, &target, &reply.location).ok_or("cross origin")?;
            }
            status => return Err(format!("HTTP status {status}").into()),
        }
    }
    Err("redirect limit".into())
}

/// The first three icon links of a page. Comments and raw-text elements hold none.
fn icon_links(page: &str) -> Vec<String> {
    let raw: String = "script style xmp iframe noembed noframes textarea title"
        .split(' ')
        .map(|tag| format!(r"<{tag}\b(?:.*?</{tag}\b|.*)|"))
        .collect();
    let value = r#""[^"]*"|'[^']*'"#;
    let tags = format!(
        r"(?is)<!--(?:-?>|.*?--!?>|.*)|<[!?/][^>]*>|{raw}<([a-z][^\s/>]*)((?:=\s*(?:{value})|[^>])*)>"
    );
    let attributes = format!(r"([^\s/=>][^\s/=>]*)(?:\s*=\s*({value}|[^\s>]*))?");
    let (Ok(tags), Ok(attributes), Ok(entity)) = (
        Regex::new(&tags),
        Regex::new(&attributes),
        Regex::new(r"&(?:#([0-9]+)|#[xX]([0-9a-fA-F]+)|(amp|lt|gt|quot|apos)\b);?"),
    ) else {
        return Vec::new();
    };
    let plain = |raw: &str| {
        let decoded = entity.replace_all(raw, |found: &Captures| {
            let code = |group: usize, radix: u32| {
                let code = u32::from_str_radix(found.get(group)?.as_str(), radix);
                Some(code.ok().and_then(char::from_u32).unwrap_or('\u{fffd}'))
            };
            let named = || match &found[3] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                _ => '\'',
            };
            let c = code(1, 10).or_else(|| code(2, 16)).unwrap_or_else(named);
            c.to_string()
        });
        decoded.into_owned()
    };
    let link = |tag: Captures| {
        let (mut rel, mut href) = (String::new(), String::new());
        if !tag.get(1)?.as_str().eq_ignore_ascii_case("link") {
            return None;
        }
        for found in attributes.captures_iter(&tag[2]) {
            let raw = found.get(2).map_or("", |raw| raw.as_str());
            let bare = raw
                .strip_prefix(['"', '\''])
                .map_or(raw, |inner| &inner[..inner.len().saturating_sub(1)]);
            match found[1].to_ascii_lowercase().as_str() {
                "rel" => rel = plain(bare).to_lowercase(),
                "href" => href = plain(bare),
                _ => {}
            }
        }
        (!href.is_empty() && rel.split_whitespace().any(|word| word == "icon")).then_some(href)
    };
    tags.captures_iter(page).filter_map(link).take(3).collect()
}

/// The icon the page at `target` links, else the origin's /favicon.ico.
fn favicon(origin: &str, target: &str) -> Option<Vec<u8>> {
    let mut candidates = Vec::new();
    if let Ok((page, kind, target)) = bounded_get(origin, target, MAX_HTML, "text/html") {
        if kind == "text/html" {
            let links = icon_links(&String::from_utf8_lossy(&page));
            candidates.extend(links.iter().filter_map(|link| join(origin, &target, link)));
        }
    }
    candidates.push("/favicon.ico".into());
    let mut tried = Vec::new();
    candidates.into_iter().find_map(|candidate| {
        if tried.contains(&candidate) {
            return None;
        }
        let reply = bounded_get(origin, &candidate, MAX_BYTES, &ICON_KINDS[..3].join(","));
        tried.push(candidate);
        let (data, kind, _) = reply.ok()?;
        ICON_KINDS.contains(&kind.as_str()).then_some(())?;
        raster(&data, true).ok()
    })
}

fn local(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

fn port_of(cfg: &toml::Value, key: &str) -> Option<u16> {
    let port = at(cfg, "ports")?.get(key)?.as_integer()?;
    u16::try_from(port).ok().filter(|port| *port > 0)
}

#[derive(Default)]
struct Meta {
    icon: String,
    ports: Vec<u16>,
    /// A favicon proves this service's identity.
    own_page: bool,
    /// The first port is the app's own, behind its gateway.
    direct: bool,
}

fn service_meta(cfg: &toml::Value, service: &str, row: &Json) -> Option<Meta> {
    let specs = at(cfg, "tailscale.services")?.as_table()?;
    let routes = |spec: &toml::Value| spec.get("routes").and_then(|r| r.as_array()).cloned();
    let route = |id: &str| at(cfg, "tailscale.serve.routes").and_then(|all| all.get(id));
    let field = |table: Option<&toml::Value>, key: &str| -> Option<String> {
        table?.get(key)?.as_str().map(str::to_owned)
    };
    let own = routes(specs.get(service)?)?;
    let id = own.iter().filter_map(|id| id.as_str()).find(|id| {
        route(id)
            .and_then(|route| route.get("proto"))
            .is_none_or(|proto| proto.as_str() == Some("https"))
    })?;
    let upstream = field(route(id), "upstream").unwrap_or_default();
    let route_port = port_of(cfg, &upstream);
    let mut ports: Vec<u16> = route_port
        .filter(|port| row.get("local_port") == Some(&Json::Int(i64::from(*port))))
        .into_iter()
        .collect();
    let semantic = service.replace('-', "_");
    let launchers = at(cfg, "desktop.launchers").and_then(|all| all.as_table());
    let named = [format!("mios-{service}"), format!("mios-svc-{service}")]
        .iter()
        .find_map(|key| launchers?.get(key).filter(|launcher| launcher.is_table()))
        .filter(|launcher| launcher.as_table().is_some_and(|table| !table.is_empty()));
    let launcher = named.or_else(|| {
        let mut same = launchers?.values().filter(|launcher| {
            let key = launcher.get("port_key").and_then(|key| key.as_str());
            key.is_some_and(|key| key == upstream || key == semantic)
        });
        same.next().filter(|_| same.next().is_none())
    });
    let mut icon = field(launcher, "icon")
        .filter(|icon| !icon.is_empty())
        .unwrap_or_else(|| text(row, "icon").into());
    // A service with no launcher wears the glyph of its Portal navigation group.
    if launcher.is_none() && (icon.is_empty() || icon == "applications-internet") {
        let under = format!("{semantic}_");
        let nav = at(cfg, "portal.home.nav").and_then(|nav| nav.as_array());
        let group = nav.into_iter().flatten().find_map(|group| {
            let keys = group.get("services")?.as_array()?;
            let mut keys = keys.iter().filter_map(|key| key.as_str());
            let glyph = field(Some(group), "icon").filter(|icon| is_theme(icon))?;
            keys.any(|key| key == upstream || key == semantic || key.starts_with(&under))
                .then_some(glyph)
        });
        icon = group.unwrap_or(icon);
    }
    let app_port = field(launcher, "port_key").and_then(|key| port_of(cfg, &key));
    if let Some(port) = app_port.filter(|port| !ports.contains(port)) {
        ports.insert(0, port);
    }
    // A front door that several services share cannot prove the icon of one of them.
    let users = specs.values().filter_map(routes);
    let shared = users
        .filter(|ids| ids.iter().any(|other| other.as_str() == Some(id)))
        .count()
        > 1;
    let front = route(id).and_then(|route| route.get("front_door"));
    Some(Meta {
        icon,
        ports,
        own_page: !shared && front.is_none_or(|front| front.as_bool() == Some(false)),
        direct: app_port.is_some() && app_port != route_port,
    })
}

fn local_png(icon: &str) -> Option<Vec<u8>> {
    let path = Path::new(icon);
    ["/usr/share/mios", "/usr/share/pixmaps", "/usr/share/icons"]
        .iter()
        .any(|root| path.starts_with(root))
        .then(|| raster(&secure_read(path, MAX_BYTES, Some(0)).ok()?, false).ok())?
}

fn authorized_rows(cfg: &toml::Value) -> Vec<Json> {
    let Some(port) = port_of(cfg, "agent_pipe") else {
        return Vec::new();
    };
    let path = "/portal/dock-catalog";
    let rows = bounded_get(&local(port), path, MAX_CATALOG, "application/json")
        .and_then(|(raw, _, _)| Json::parse(std::str::from_utf8(&raw)?));
    match rows.as_ref().map(|reply| reply.get("services")) {
        Ok(Some(Json::List(rows))) => rows.iter().take(MAX_ROWS).cloned().collect(),
        _ => Vec::new(),
    }
}

fn publisher_receipt(runtime: &Path) -> Outcome<(PathBuf, Vec<(String, Json)>)> {
    let directory = private_dir(runtime.join("mios-dock-publisher-icons"))?;
    let rows = match read_json(&directory.join("receipt.json")) {
        Ok(report) if report.get("schema_version") == Some(&Json::Int(1)) => {
            match report.get("services") {
                Some(Json::Dict(rows)) => rows.clone(),
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    };
    Ok((directory, rows))
}

fn verified_publisher(runtime: &Path, service: &str) -> Option<Vec<u8>> {
    let (directory, rows) = publisher_receipt(runtime).ok()?;
    let row = &rows.iter().find(|row| row.0 == service)?.1;
    let sha = text(row, "sha256");
    let name = asset_name(service, sha);
    if !is_sha(sha) || !is_publisher(text(row, "publisher_id")) || text(row, "file") != name {
        return None;
    }
    let data = secure_read(&directory.join(name), MAX_BYTES, Some(uid())).ok()?;
    (sha256(&data) == sha).then_some(data)
}

fn publish_service(
    runtime: &Path,
    cfg: &toml::Value,
    service: &str,
    asset: &Path,
    publisher: &str,
) -> Outcome<Json> {
    if !is_id(service) || !is_publisher(publisher) {
        return Err("invalid publisher identity".into());
    }
    let live = |row: &Json| text(row, "service") == service && text(row, "state") == "online";
    if !authorized_rows(cfg).iter().any(live) {
        return Err("no live authorized service".into());
    }
    let data = raster(&secure_read(asset, MAX_BYTES, None)?, true)?;
    let sha = sha256(&data);
    let (directory, mut rows) = publisher_receipt(runtime)?;
    let file = asset_name(service, &sha);
    atomic_asset(&directory, &file, &data)?;
    let named = |key, value| {
        let digest = ("sha256", string(&sha));
        dict([
            (key, string(value)),
            digest,
            ("publisher_id", string(publisher)),
        ])
    };
    put(&mut rows, service, named("file", &file));
    let receipt = dict([
        ("schema_version", Json::Int(1)),
        ("services", Json::Dict(rows)),
    ]);
    atomic_asset(
        &directory,
        "receipt.json",
        receipt.compact(false, true).as_bytes(),
    )?;
    Ok(named("service", service))
}

struct Resolved {
    service: String,
    href: String,
    ports: Vec<u16>,
    theme: String,
    source: String,
    fetched: Option<f64>,
    sha: Option<String>,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |time| time.as_secs_f64())
}

fn unproven(theme: &str) -> &'static str {
    if theme.is_empty() {
        "none"
    } else {
        "ssot-theme"
    }
}

fn page_path(href: &str) -> String {
    Some(split(href).2)
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "/".into())
}

/// Origin and path of an https address at the service's own tailnet name.
fn tailnet_page(service: &str, href: &str) -> Option<(String, String)> {
    let (scheme, host, _, _, fragment) = split(href);
    let name = host.strip_prefix(service)?.strip_prefix('.')?;
    let name = name.strip_suffix(".ts.net")?;
    let safe = |b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-');
    if scheme != "https" || !fragment.is_empty() || name.is_empty() || !name.bytes().all(safe) {
        return None;
    }
    let origin = format!("https://{host}");
    let target = join(&origin, "/", href)?;
    Some((origin, target))
}

/// The icon fetched for the same address in the last five minutes.
fn cached(
    directory: &Path,
    prior: &Json,
    service: &str,
    href: &str,
) -> Option<(Vec<u8>, String, f64)> {
    let fetched = match prior.get("timestamp")? {
        Json::Float(time) => *time,
        Json::Int(time) => *time as f64,
        _ => return None,
    };
    let sha = text(prior, "sha256");
    if text(prior, "href") != href || fetched <= now() - 300.0 || !is_sha(sha) {
        return None;
    }
    let path = directory.join(asset_name(service, sha));
    let data = secure_read(&path, MAX_BYTES, Some(uid())).ok()?;
    (sha256(&data) == sha).then(|| (data, text(prior, "source").into(), fetched))
}

fn resolve(
    runtime: &Path,
    directory: &Path,
    cfg: &toml::Value,
    old: &Json,
    row: &Json,
) -> Outcome<Option<Resolved>> {
    let (service, href) = (text(row, "service"), text(row, "href"));
    let known = at(cfg, "tailscale.services").is_some_and(|all| all.get(service).is_some());
    if !is_id(service) || !known {
        return Ok(None);
    }
    let meta = service_meta(cfg, service, row).unwrap_or_default();
    let theme = if is_theme(&meta.icon) {
        meta.icon.clone()
    } else {
        String::new()
    };
    let from_port = |port: &u16| favicon(&local(*port), &page_path(href));
    let mut fetched = None;
    let icon = if let Some(data) = verified_publisher(runtime, service) {
        Some((data, "verified-publisher-receipt".to_owned()))
    } else if let Some(data) = local_png(&meta.icon) {
        Some((data, "ssot-native-asset".into()))
    } else if meta.own_page && text(row, "state") == "online" {
        let app = meta.ports.first().filter(|_| meta.direct);
        app.and_then(from_port)
            .map(|data| (data, "local-publisher".into()))
            .or_else(|| {
                let (origin, target) = tailnet_page(service, href)?;
                let prior = old
                    .get(service)
                    .and_then(|prior| cached(directory, prior, service, href));
                if let Some((data, source, time)) = prior {
                    fetched = Some(time);
                    return Some((data, source));
                }
                favicon(&origin, &target)
                    .map(|data| (data, "same-origin-publisher".into()))
                    .or_else(|| {
                        let data = meta.ports.iter().find_map(from_port)?;
                        Some((data, "local-publisher".into()))
                    })
            })
    } else {
        None
    };
    let sha = icon.as_ref().map(|icon| sha256(&icon.0));
    if let (Some((data, _)), Some(sha)) = (&icon, &sha) {
        let name = asset_name(service, sha);
        let held = secure_read(&directory.join(&name), MAX_BYTES, Some(uid()));
        if !held.is_ok_and(|held| held == *data) {
            atomic_asset(directory, &name, data)?;
        }
    }
    Ok(Some(Resolved {
        service: service.into(),
        href: href.into(),
        ports: meta.ports,
        source: icon.map_or_else(|| unproven(&theme).into(), |icon| icon.1),
        theme,
        fetched,
        sha,
    }))
}

fn resolve_services(runtime: &Path, cfg: &toml::Value) -> Outcome<Json> {
    let directory = private_dir(runtime.join("mios-dock-service-icons"))?;
    let old = read_json(&directory.join("cache.json")).unwrap_or(Json::Null);
    let rows = authorized_rows(cfg);
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(row) = rows.get(index) else {
                return done;
            };
            done.push((index, resolve(runtime, &directory, cfg, &old, row)));
        }
    };
    let mut found: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..rows.len().min(3)).map(|_| scope.spawn(work)).collect();
        let done = workers.into_iter().filter_map(|worker| worker.join().ok());
        done.flatten().collect()
    });
    found.sort_by_key(|row| row.0);
    let found: Outcome<Vec<_>> = found.into_iter().map(|row| row.1).collect();
    let found: Vec<Resolved> = found?.into_iter().flatten().collect();
    let shas: Vec<_> = found.iter().filter_map(|item| item.sha.clone()).collect();
    let (mut result, mut latest) = (Vec::new(), Vec::new());
    for mut item in found {
        let fetched_icon = item.source.ends_with("-publisher");
        let users = |sha: &str| shas.iter().filter(|other| *other == sha).count();
        if fetched_icon && item.sha.as_deref().is_some_and(|sha| users(sha) > 1) {
            // One picture for several services is likely a gateway's sign-in page, not an app's identity.
            item.source = unproven(&item.theme).into();
            item.sha = None;
            for port in &item.ports {
                let Some(data) = favicon(&local(*port), &page_path(&item.href)) else {
                    continue;
                };
                let sha = sha256(&data);
                if users(&sha) == 0 {
                    atomic_asset(&directory, &asset_name(&item.service, &sha), &data)?;
                    (item.source, item.sha) = ("local-publisher".into(), Some(sha));
                    break;
                }
            }
        }
        let entry = dict([
            ("href", string(&item.href)),
            ("timestamp", Json::Float(item.fetched.unwrap_or_else(now))),
            ("sha256", string(item.sha.as_deref().unwrap_or_default())),
            ("source", string(&item.source)),
        ]);
        put(&mut latest, &item.service, entry);
        let mut meta = vec![
            ("theme".into(), Json::Str(item.theme)),
            ("source".into(), Json::Str(item.source)),
        ];
        meta.extend(
            item.fetched
                .map(|time| ("fetched_at".into(), Json::Float(time))),
        );
        if let Some(sha) = item.sha {
            let path = directory.join(asset_name(&item.service, &sha));
            meta.extend([
                ("url".into(), uri(&path)),
                ("sha256".into(), Json::Str(sha)),
            ]);
        }
        put(&mut result, &item.service, Json::Dict(meta));
    }
    let latest = Json::Dict(latest);
    atomic_asset(
        &directory,
        "cache.json",
        latest.compact(false, true).as_bytes(),
    )?;
    for entry in fs::read_dir(&directory)?.flatten() {
        let name = entry.file_name();
        let parts = name
            .to_str()
            .and_then(|name| name.strip_suffix(".png")?.rsplit_once('-'));
        let Some((service, sha)) = parts.filter(|(id, sha)| is_id(id) && is_sha(sha)) else {
            continue;
        };
        let kept = latest
            .get(service)
            .is_some_and(|row| text(row, "sha256") == sha);
        let own = |held: fs::Metadata| held.uid() == uid() && !held.is_symlink();
        if !kept && entry.metadata().is_ok_and(own) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(Json::Dict(result))
}

fn answer(publish: Option<&[String; 3]>) -> Outcome<Json> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|path| !path.is_empty());
    let runtime = runtime.map_or_else(|| format!("/run/user/{}", uid()).into(), PathBuf::from);
    if !runtime.is_absolute() {
        return Err("XDG_RUNTIME_DIR is not an absolute path".into());
    }
    let cfg = toml::Value::Table(fs::read_to_string(VENDOR)?.parse()?);
    if let Some([service, asset, publisher]) = publish {
        return publish_service(&runtime, &cfg, service, Path::new(asset), publisher);
    }
    Ok(dict([
        ("schema_version", Json::Int(1)),
        ("agent", verify_agent_assets(&runtime)),
        ("services", resolve_services(&runtime, &cfg)?),
    ]))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let publish = match args {
        [] => None,
        [help, ..] if help == "-h" || help == "--help" => {
            println!("{USAGE}");
            return 0;
        }
        [flag, rest @ ..] if flag == "--publish-service-icon" && rest.len() == 3 => {
            rest.try_into().ok()
        }
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match answer(publish) {
        Ok(report) => {
            println!("{}", report.compact(false, true));
            0
        }
        Err(e) => {
            eprintln!("mios-dock-icon-assets: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::{Arc, Mutex};

    fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        RgbaImage::from_pixel(width, height, image::Rgba(color))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    /// A bitmap frame: header, then `rows` as they lie in the file.
    fn dib(width: i32, height: i32, bits: u16, rows: &[u8]) -> Vec<u8> {
        let mut out = 40u32.to_le_bytes().to_vec();
        out.extend([width, height * 2].map(i32::to_le_bytes).concat());
        out.extend([1, bits].map(u16::to_le_bytes).concat());
        out.extend([0; 24]);
        out.extend(rows);
        out
    }

    /// Entries as (side, colours, bits, frame).
    fn ico(entries: &[(u8, u8, u16, Vec<u8>)]) -> Vec<u8> {
        let mut out = [ICO_MAGIC, &[entries.len() as u8, 0]].concat();
        let mut at = 6 + 16 * entries.len();
        for (side, colors, bits, frame) in entries {
            out.extend([*side, *side, *colors, 0, 1, 0]);
            out.extend(bits.to_le_bytes());
            out.extend((frame.len() as u32).to_le_bytes());
            out.extend((at as u32).to_le_bytes());
            at += frame.len();
        }
        entries.iter().for_each(|entry| out.extend(&entry.3));
        out
    }

    #[test]
    fn pictures_pages_and_addresses_are_read_as_before() {
        // Two pixels a row, bottom row first; the mask hides the bottom left one.
        let deep = [[9, 9, 9, 10], [9, 9, 9, 20], [9, 9, 9, 0], [9, 9, 9, 255]].concat();
        let mask = [[0x80, 0, 0, 0], [0; 4]].concat();
        let masked = |bits| ico(&[(2, 0, bits, dib(2, 2, 32, &[&deep[..], &mask[..]].concat()))]);
        let flat = dib(2, 2, 24, &[&[5; 16][..], &mask[..]].concat());
        let clear = png(8, 8, [1, 2, 3, 0]);
        let cut = &clear[..40];
        // 4-bit greyscale: 0 and 5 above 15 and 5, one of them the key colour.
        let grey = |text: &str| STANDARD.decode(text).unwrap();
        // Pillow's size and the alpha of the first four pixels for the same bytes.
        let whole = Some([255; 4]);
        for (name, data, want) in [
            ("small", png(16, 9, [1, 2, 3, 77]), Some(((16, 9), [77; 4]))),
            (
                "wide",
                png(1024, 3, [1, 2, 3, 255]),
                whole.map(|a| ((256, 1), a)),
            ),
            (
                "tall",
                png(513, 1024, [1, 2, 3, 255]),
                whole.map(|a| ((128, 256), a)),
            ),
            ("wider than allowed", png(1025, 1, [0; 4]), None),
            ("taller than allowed", png(1, 1025, [0; 4]), None),
            (
                "grey key colour",
                grey("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACBAAAAACSLb/5AAAAAnRSTlMABQb5ObcAAAAMSURBVHicY2Bl+AoAAQgA+y+FqA8AAAAASUVORK5CYII="),
                Some(((2, 2), [255; 4])),
            ),
            (
                "black key colour",
                grey("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACBAAAAACSLb/5AAAAAnRSTlMAAHaTzTgAAAAMSURBVHicY2Bl+AoAAQgA+y+FqA8AAAAASUVORK5CYII="),
                Some(((2, 2), [0, 255, 255, 255])),
            ),
            ("cut short", cut.to_vec(), None),
            (
                "too many bytes",
                [&clear[..], &[0; MAX_BYTES]].concat(),
                None,
            ),
            ("another format", b"GIF89a".to_vec(), None),
            ("32-bit entry", masked(32), Some(((2, 2), [0, 255, 10, 20]))),
            (
                "entry of unknown depth",
                masked(0),
                Some(((2, 2), [255, 255, 0, 255])),
            ),
            (
                "24-bit entry",
                ico(&[(2, 0, 24, flat.clone())]),
                Some(((2, 2), [255, 255, 0, 255])),
            ),
            (
                "bitmap cut short",
                ico(&[(2, 0, 24, flat[..50].to_vec())]),
                None,
            ),
            (
                "largest entry, then fewest colours",
                ico(&[
                    (2, 0, 32, dib(2, 2, 32, &deep)),
                    (8, 0, 32, png(8, 8, [0; 4])),
                    (8, 0, 24, png(8, 8, [7; 4])),
                ]),
                Some(((8, 8), [7; 4])),
            ),
            (
                "frame beyond its entry",
                ico(&[(16, 0, 32, png(1025, 9, [0; 4]))]),
                None,
            ),
            ("no entry", ico(&[]), None),
        ] {
            let got = raster(&data, true).ok().map(|out| {
                let image = png_pixels(&out).unwrap().into_rgba8();
                let alpha: Vec<u8> = image.pixels().take(4).map(|pixel| pixel[3]).collect();
                (image.dimensions(), <[u8; 4]>::try_from(alpha).unwrap())
            });
            assert_eq!(got, want, "{name}");
        }
        assert!(
            raster(&masked(32), false).is_err(),
            "only a PNG where ICO is not allowed"
        );

        for (page, want) in [
            ("<LINK REL='shortcut ICON' HREF=a.png?x=1&amp;y=&#50;>", &["a.png?x=1&y=2"][..]),
            ("<!-- <link rel=icon href=x> --><link rel=icon href='b'/>", &["b"]),
            ("<script>'<link rel=icon href=x>'</script><p title='<link rel=icon href=x>'>", &[]),
            ("<!-- open <link rel=icon href=x>", &[]),
            ("<link rel=mask-icon href=x><link rel=icon><link rel=icon href=c href=d>", &["d"]),
            ("<p title=don't><link rel=icon href=1><link rel=icon href=2><link rel=icon href=3><link rel=icon href=4>", &["1", "2", "3"]),
        ] {
            assert_eq!(icon_links(page), want, "{page}");
        }

        for (link, want) in [
            ("i.png", Some("/a/i.png")),
            (" ../../i.png?v=1\n", Some("/i.png?v=1")),
            ("?v=2", Some("/a/b?v=2")),
            ("HTTP://127.0.0.1:81/x", Some("/x")),
            ("//127.0.0.1:81", Some("/")),
            ("//127.0.0.1:82/x", None),
            ("//127.0.0.1/x", None),
            ("//me@127.0.0.1:81/x", None),
            ("//127.0.0.1:81@evil/x", None),
            ("https://127.0.0.1:81/x", None),
            ("data:image/png;base64,AA", None),
            ("/x#part", None),
            ("", None),
        ] {
            let got = join("http://127.0.0.1:81", "/a/b?q", link);
            assert_eq!(got.as_deref(), want, "{link:?}");
        }
        for (href, want) in [
            ("https://app.tail.ts.net", Some("/")),
            ("https://App.tail.ts.net/x?q", Some("/x?q")),
            ("http://app.tail.ts.net/", None),
            ("https://app.tail.ts.net:444/", None),
            ("https://me:pw@app.tail.ts.net/", None),
            ("https://other.tail.ts.net/", None),
            ("https://app.ts.net/", None),
            ("https://app.tail.ts.net.evil/", None),
        ] {
            let want = want.map(|path| ("https://app.tail.ts.net".into(), path.into()));
            assert_eq!(tailnet_page("app", href), want, "{href}");
        }
    }

    type Hits = Arc<Mutex<Vec<String>>>;

    /// A loopback service: each path's status, type and body, or its Location for a redirect.
    fn serve(pages: Vec<(&'static str, u16, &'static str, Vec<u8>)>, hits: &Hits) -> u16 {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let hits = Arc::clone(hits);
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let url = request.url().to_owned();
                let page = pages.iter().find(|page| page.0 == url);
                hits.lock().unwrap().push(url);
                let (status, kind, body) =
                    page.map_or((404, "text/plain", &[][..]), |p| (p.1, p.2, &p.3));
                let moved = status == 302;
                let (name, value, body) = match moved {
                    true => (
                        "Location",
                        String::from_utf8_lossy(body).into_owned(),
                        &[][..],
                    ),
                    false => ("Content-Type", kind.to_owned(), body),
                };
                let header = tiny_http::Header::from_bytes(name, value).unwrap();
                let reply = tiny_http::Response::from_data(body)
                    .with_status_code(status)
                    .with_header(header);
                let _ = request.respond(reply);
            }
        });
        port
    }

    #[test]
    fn only_proven_icons_of_authorized_services_are_published() {
        let hits = Hits::default();
        let (html, kind) = ("text/html; charset=utf-8", "image/png");
        let page = |text: &str| text.as_bytes().to_vec();
        let icon = |shade: u8| png(4, 4, [shade, 0, 0, 255]);
        let foreign_hits = Hits::default();
        let foreign = serve(vec![("/x.png", 200, kind, icon(1))], &foreign_hits);
        let away = format!("http://127.0.0.1:{foreign}/x.png");
        let link = "<link rel=icon href=/a>";
        let plain = "local-publisher";
        // Name, pages, source and red channel of the icon.
        let cases = [
            (
                "linked",
                vec![("/", 200, html, page(link)), ("/a", 200, kind, icon(10))],
                plain,
                Some(10),
            ),
            (
                "standard",
                vec![("/favicon.ico", 200, "image/x-icon", icon(20))],
                plain,
                Some(20),
            ),
            (
                "two-hops",
                vec![
                    ("/", 302, "", page("/1")),
                    ("/1", 302, "", page("2")),
                    ("/2", 200, html, page(link)),
                    ("/a", 200, kind, icon(30)),
                ],
                plain,
                Some(30),
            ),
            (
                "three-hops",
                vec![
                    ("/favicon.ico", 302, "", page("/1")),
                    ("/1", 302, "", page("/2")),
                    ("/2", 302, "", page("/3")),
                    ("/3", 200, kind, icon(1)),
                ],
                "none",
                None,
            ),
            (
                "cross-origin",
                vec![
                    (
                        "/",
                        200,
                        html,
                        page(&format!("<link rel=icon href={away}>")),
                    ),
                    ("/favicon.ico", 302, "", page(&away)),
                ],
                "none",
                None,
            ),
            (
                "long-page",
                vec![
                    (
                        "/",
                        200,
                        html,
                        page(&(link.to_owned() + &" ".repeat(MAX_HTML))),
                    ),
                    ("/a", 200, kind, icon(1)),
                    ("/favicon.ico", 200, kind, icon(40)),
                ],
                plain,
                Some(40),
            ),
            (
                "long-icon",
                vec![(
                    "/favicon.ico",
                    200,
                    kind,
                    [icon(1), vec![0; MAX_BYTES]].concat(),
                )],
                "none",
                None,
            ),
            (
                "wrong-type",
                vec![("/favicon.ico", 200, "text/plain", icon(1))],
                "none",
                None,
            ),
            (
                "shared-a",
                vec![("/favicon.ico", 200, kind, icon(50))],
                "none",
                None,
            ),
            (
                "shared-b",
                vec![("/favicon.ico", 200, kind, icon(50))],
                "ssot-theme",
                None,
            ),
            (
                "front-door",
                vec![("/favicon.ico", 200, kind, icon(1))],
                "none",
                None,
            ),
            (
                "offline",
                vec![("/favicon.ico", 200, kind, icon(1))],
                "none",
                None,
            ),
            (
                "published",
                vec![("/favicon.ico", 200, kind, icon(1))],
                "verified-publisher-receipt",
                Some(60),
            ),
            (
                "fetched-before",
                vec![("/favicon.ico", 200, kind, icon(1))],
                "same-origin-publisher",
                Some(70),
            ),
        ];
        let (mut rows, mut toml) = (Vec::new(), String::new());
        let mut wanted = Vec::new();
        for (name, pages, source, red) in cases {
            let port = serve(pages, &hits);
            // The fetched one has only its gateway's port: its tailnet page comes first.
            let app = if name == "fetched-before" {
                "route"
            } else {
                "app"
            };
            toml += &format!(
                "[ports.x]\n[tailscale.services.{name}]\nroutes = ['{name}']\n\
                 [tailscale.serve.routes.{name}]\nupstream = 'route-{name}'\nfront_door = {}\n\
                 [desktop.launchers.mios-{name}]\nport_key = '{app}-{name}'\nicon = '{}'\n",
                name == "front-door",
                if name == "shared-b" { "glyph" } else { "" },
            )
            .replace("[ports.x]\n", "");
            toml.insert_str(0, &format!("app-{name} = {port}\nroute-{name} = 9\n"));
            rows.push(dict([
                ("service", string(name)),
                ("href", string(&format!("https://{name}.tail.ts.net/"))),
                (
                    "state",
                    string(if name == "offline" {
                        "offline"
                    } else {
                        "online"
                    }),
                ),
            ]));
            wanted.push((name.to_owned(), source, red));
        }
        rows.push(dict([
            ("service", string("unlisted")),
            ("state", string("online")),
        ]));
        let catalog = dict([("services", Json::List(rows))]).compact(false, true);
        let pipe = serve(
            vec![(
                "/portal/dock-catalog",
                200,
                "application/json",
                catalog.into(),
            )],
            &hits,
        );
        let cfg = format!("[ports]\nagent_pipe = {pipe}\n{toml}");
        let cfg = toml::Value::Table(cfg.parse().unwrap());

        let held = tempfile::tempdir().unwrap();
        let runtime = held.path();
        let source = runtime.join("source.png");
        fs::write(&source, icon(60)).unwrap();
        symlink(&source, runtime.join("link.png")).unwrap();
        let identity = "a".repeat(64);
        for (service, asset, publisher, works) in [
            ("published", "source.png", identity.as_str(), true),
            ("published", "link.png", &identity, false),
            ("published", "source.png", "someone", false),
            ("offline", "source.png", &identity, false),
        ] {
            let done = publish_service(runtime, &cfg, service, &runtime.join(asset), publisher);
            assert_eq!(done.is_ok(), works, "{service} {asset} {publisher}");
        }

        let directory = private_dir(runtime.join("mios-dock-service-icons")).unwrap();
        let (seventy, stale) = (icon(70), asset_name("gone", &"0".repeat(64)));
        let sha = sha256(&seventy);
        fs::write(directory.join(asset_name("fetched-before", &sha)), &seventy).unwrap();
        fs::write(directory.join(&stale), "").unwrap();
        let prior = dict([
            ("href", string("https://fetched-before.tail.ts.net/")),
            ("timestamp", Json::Float(now() - 200.0)),
            ("sha256", string(&sha)),
            ("source", string("same-origin-publisher")),
        ]);
        let cache = directory.join("cache.json");
        fs::write(
            &cache,
            dict([("fetched-before", prior)]).compact(false, true),
        )
        .unwrap();

        let Json::Dict(found) = resolve_services(runtime, &cfg).unwrap() else {
            panic!("not an object")
        };
        let found: Vec<_> = found
            .iter()
            .map(|(name, meta)| {
                let path = directory.join(asset_name(name, text(meta, "sha256")));
                let red = meta.get("url").map(|url| {
                    assert_eq!(url, &uri(&path));
                    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777 & !0o644, 0);
                    png_pixels(&fs::read(&path).unwrap()).unwrap().into_rgba8()[(0, 0)][0]
                });
                (name.clone(), text(meta, "source"), red)
            })
            .collect();
        assert_eq!(found, wanted);
        assert!(
            foreign_hits.lock().unwrap().is_empty(),
            "another origin was asked"
        );
        assert!(!directory.join(stale).exists());
        assert_eq!(fs::metadata(cache).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            resolve_services(runtime, &cfg).is_err(),
            "others can read the directory"
        );

        // Agent icons: the receipt has to name exactly the file that is there.
        let agents = private_dir(runtime.join("mios-agent-apps-icons")).unwrap();
        let (data, digest) = (icon(80), format!("sha256:{identity}"));
        let sha = sha256(&data);
        let path = agents.join(asset_name("app", &sha));
        let digest = &digest;
        for (name, file, width, id, works) in [
            ("exact", Some(&data[..]), 4, digest, true),
            ("other size", Some(&data[..]), 5, digest, false),
            (
                "changed",
                Some(source.as_os_str().as_bytes()),
                4,
                digest,
                false,
            ),
            ("link", None, 4, digest, false),
            ("unnamed image", Some(&data[..]), 4, &sha, false),
        ] {
            let _ = fs::remove_file(&path);
            match file {
                Some(data) => fs::write(&path, data).unwrap(),
                None => symlink(&source, &path).unwrap(),
            }
            let asset = dict([
                ("file", string(&asset_name("app", &sha))),
                ("sha256", string(&sha)),
                ("width", Json::Int(width)),
                ("height", Json::Int(4)),
            ]);
            let app = dict([
                ("id", string("app")),
                ("desktop_id", string("mios-agent-apps.app.desktop")),
                ("payload_present", Json::Bool(true)),
                ("icon_asset", asset),
            ]);
            let receipt = dict([
                ("schema_version", Json::Int(1)),
                ("image_id", string(id)),
                ("image_digest", string(digest)),
                ("apps", Json::List(vec![app])),
            ]);
            let catalog = runtime.join("mios-agent-apps-catalog.json");
            fs::write(catalog, receipt.compact(false, true)).unwrap();
            assert_eq!(
                verify_agent_assets(runtime).get("app").is_some(),
                works,
                "{name}"
            );
        }
    }
}
