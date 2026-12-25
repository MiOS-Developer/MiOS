// AI-hint: The MiOS identity of the Windows image: accent, theme, cursor scheme, fonts and OEM branding as a spec record plus registry rows, the bitmaps they name, and the tracked OEM logo with its sidecar.
// AI-related: usr/libexec/mios/win/xbox/render_spec.py, usr/share/mios/branding/mios-oem-logo.bmp, tools/native/mios-install/src/xbox/base.rs
use super::{
    base::{
        checked_path, checked_relative, checked_tree_file, full, load_merged, rel, resolve_ref,
        sha256_bytes, sha256_file, SpecError, ROOT,
    },
    value::{repr, Value},
};
use crate::dict;
use flate2::{Crc, Decompress, FlushDecompress, Status};
use mios_runtime::support::Outcome;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Permissions},
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

const CURSOR_FILE: &str = r"[A-Za-z0-9][A-Za-z0-9_.\-]*\.(cur|ani)";
const CURSOR_ASSET: &str = r"[A-Za-z0-9][\w.\-]*\.zip";
const FONT_FILE: &str = r"(?i)[A-Za-z0-9][A-Za-z0-9_.\-]*\.(otf|ttf)";
const GITHUB_SLUG: &str = r"[\w.-]+/[\w.-]+";
const CURSOR_KEY: &str = r"Control Panel\Cursors";
const CURSOR_SCHEMES_KEY: &str = r"Microsoft\Windows\CurrentVersion\Control Panel\Cursors\Schemes";
const FONTS_KEY: &str = r"Microsoft\Windows NT\CurrentVersion\Fonts";
const DWM_KEY: &str = r"Software\Microsoft\Windows\DWM";
const ACCENT_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const OEM_KEY: &str = r"Microsoft\Windows\CurrentVersion\OEMInformation";
/// Control Panel\Cursors "Scheme Source": a scheme registered system-wide (HKLM).
const SCHEME_SOURCE_SYSTEM: i64 = 2;
/// A solid colour scales to any screen identically; small keeps the payload small.
const BACKGROUND_PX: usize = 64;
const OEM_VALUES: [(&str, &str); 4] = [
    ("Manufacturer", "manufacturer"),
    ("Model", "model"),
    ("SupportURL", "support_url"),
    ("SupportHours", "support_hours"),
];
/// Windows scales a larger OEMInformation logo to this size.
const OEM_LOGO_PX: usize = 120;
/// The longest logo path Windows takes.
const OEM_LOGO_MAX_PATH: usize = 256;
const OEM_LOGO_SIDECAR: &str = "mios-oem-logo/1";
const PNG_MAX_SIDE: usize = 4096;

pub type Rgb = [u8; 3];

/// Whether `pattern` matches the whole of `text`.
fn is(pattern: &str, text: &str) -> bool {
    Regex::new(&format!("^(?:{pattern})$")).is_ok_and(|re| re.is_match(text))
}

/// `pixels` is BGR(A), bottom row first; 24-bit rows must need no padding.
fn bmp(px: usize, bits: u16, pixels: &[u8]) -> Vec<u8> {
    let (side, size) = (px as u32, pixels.len() as u32);
    let mut out = b"BM".to_vec();
    for field in [54 + size, 0, 54, 40, side, side, 1 | u32::from(bits) << 16] {
        out.extend(field.to_le_bytes());
    }
    for field in [0, size, 2835, 2835, 0, 0] {
        out.extend(field.to_le_bytes());
    }
    out.extend(pixels);
    out
}

/// A px x px 24-bit BMP of one colour, byte-identical on every host; px is a multiple of 4.
pub fn solid_bmp([r, g, b]: Rgb, px: usize) -> Vec<u8> {
    bmp(px, 24, &[b, g, r].repeat(px * px))
}

/// The colour `#RRGGBB`; `key` is the setting a refusal names.
pub fn rgb(value: &str, key: &str) -> Result<Rgb, SpecError> {
    value
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .map(|colour| {
            let [_, r, g, b] = colour.to_be_bytes();
            [r, g, b]
        })
        .ok_or_else(|| SpecError::new(key, format!("{} is not #RRGGBB", repr(value))))
}

/// The colour a setting holds; a refusal shows the value as written, also when it is not text.
fn colour(value: &Value, key: &str) -> Result<Rgb, SpecError> {
    match value.as_str() {
        Some(text) => rgb(text, key),
        None => Err(SpecError::new(
            key,
            format!("{} is not #RRGGBB", value.repr()),
        )),
    }
}

fn hex([r, g, b]: Rgb) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn be16(data: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?).into())
}

fn be32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// (width, height, RGBA bytes) of an 8-bit RGB or RGBA non-interlaced PNG; any other PNG, or a bad chunk, is refused.
fn png_rgba(data: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    let mut rest = data
        .strip_prefix(b"\x89PNG\r\n\x1a\n")
        .ok_or("not a PNG file")?;
    let (mut ihdr, mut idat) = (None, Vec::new());
    loop {
        if rest.is_empty() {
            return Err("PNG has no IEND chunk".into());
        }
        let size = be32(rest, 0).ok_or("truncated PNG chunk")?;
        let crc = be32(rest, size + 8).ok_or("truncated PNG chunk")?;
        let (tag, body) = rest[4..size + 8].split_at(4);
        let mut sum = Crc::new();
        sum.update(&rest[4..size + 8]);
        if sum.sum() as usize != crc {
            let tag = tag.escape_ascii();
            return Err(format!("PNG chunk b'{tag}' fails its CRC"));
        }
        match tag {
            b"IHDR" => {
                ihdr = Some(<[u8; 13]>::try_from(body).map_err(|_| "malformed PNG IHDR")?);
            }
            b"IDAT" => idat.extend(body),
            b"IEND" => break,
            _ => {}
        }
        rest = &rest[size + 12..];
    }
    let ihdr = ihdr
        .filter(|_| !idat.is_empty())
        .ok_or("PNG has no IHDR/IDAT chunk")?;
    let [depth, colour, compression, filter, interlace] = [8, 9, 10, 11, 12].map(|i| ihdr[i]);
    let bpp = match (depth, colour, compression, filter, interlace) {
        (8, 2, 0, 0, 0) => 3,
        (8, 6, 0, 0, 0) => 4,
        _ => {
            return Err(format!(
                "unsupported PNG (bit depth {depth}, colour type {colour}, interlace {interlace}): \
                 only 8-bit RGB/RGBA, non-interlaced"
            ))
        }
    };
    let (w, h) = (
        be32(&ihdr, 0).unwrap_or_default(),
        be32(&ihdr, 4).unwrap_or_default(),
    );
    if !(1..=PNG_MAX_SIDE).contains(&w) || !(1..=PNG_MAX_SIDE).contains(&h) {
        return Err(format!("PNG size {w}x{h} is outside 1..{PNG_MAX_SIDE}"));
    }
    let stride = w * bpp;
    let size = h * (stride + 1);
    // One spare byte: data that is too long shows without inflating all of it.
    let mut raw = Vec::with_capacity(size + 1);
    let state = Decompress::new(true)
        .decompress_vec(&idat, &mut raw, FlushDecompress::Finish)
        .map_err(|e| format!("PNG image data does not inflate: {e}"))?;
    if raw.len() > size || (state == Status::StreamEnd && raw.len() < size) {
        return Err("PNG image data has the wrong size".into());
    }
    if state != Status::StreamEnd {
        return Err("PNG image data does not inflate: it is cut short".into());
    }
    let mut out = Vec::with_capacity(w * h * 4);
    let mut above = vec![0; stride];
    for (y, row) in raw.chunks_exact_mut(stride + 1).enumerate() {
        let (kind, line) = (row[0], &mut row[1..]);
        if kind > 4 {
            return Err(format!("PNG row {y} has filter type {kind}"));
        }
        for i in 0..stride {
            let (left, corner) = if i < bpp {
                (0, 0)
            } else {
                (line[i - bpp], above[i - bpp])
            };
            let up: u8 = above[i];
            let guess = match kind {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                _ => {
                    let [a, b, c] = [left, up, corner].map(i16::from);
                    let (to_left, to_up) = ((b - c).abs(), (a - c).abs());
                    let to_corner = (a + b - 2 * c).abs();
                    if to_left <= to_up && to_left <= to_corner {
                        left
                    } else if to_up <= to_corner {
                        up
                    } else {
                        corner
                    }
                }
            };
            line[i] = line[i].wrapping_add(guess);
        }
        for pixel in line.chunks_exact(bpp) {
            out.extend(&pixel[..3]);
            out.push(if bpp == 4 { pixel[3] } else { 255 });
        }
        above.copy_from_slice(line);
    }
    Ok((w, h, out))
}

/// Per destination pixel, (source index, weight) of the exact box filter; each row's weights sum to `from`.
fn box_taps(from: usize, to: usize) -> Vec<Vec<(usize, u64)>> {
    let taps = |d: usize| {
        let (lo, hi) = (d * from, (d + 1) * from);
        (lo / to..hi.div_ceil(to))
            .map(|s| (s, (hi.min((s + 1) * to) - lo.max(s * to)) as u64))
            .collect()
    };
    (0..to).map(taps).collect()
}

/// A px x px 32-bit BMP: an exact box-filter downscale of premultiplied RGBA laid over `bg`, in integers only.
fn rgba_to_bmp32(w: usize, h: usize, rgba: &[u8], px: usize, bg: Rgb) -> Vec<u8> {
    let columns = box_taps(w, px);
    // Per source row and destination column: red, green and blue times alpha, then alpha.
    let mut across: Vec<[u64; 4]> = Vec::with_capacity(h * px);
    for line in rgba.chunks_exact(w * 4) {
        across.extend(columns.iter().map(|taps| {
            taps.iter().fold([0; 4], |mut sum, (s, weight)| {
                let pixel = &line[s * 4..s * 4 + 4];
                let alpha = u64::from(pixel[3]) * weight;
                for (sum, colour) in sum.iter_mut().zip(&pixel[..3]) {
                    *sum += u64::from(*colour) * alpha;
                }
                sum[3] += alpha;
                sum
            })
        }));
    }
    // A pixel's weights sum to w * h; the colour sums carry one more factor of alpha.
    let whole = 255 * (w * h) as u64;
    let mut pixels = Vec::with_capacity(px * px * 4);
    for taps in box_taps(h, px).iter().rev() {
        for x in 0..px {
            let mut sum = [0; 4];
            for (s, weight) in taps {
                for (sum, part) in sum.iter_mut().zip(across[s * px + x]) {
                    *sum += part * weight;
                }
            }
            let bare = whole - sum[3];
            pixels.extend(
                [2, 1, 0].map(|i| ((sum[i] + u64::from(bg[i]) * bare + whole / 2) / whole) as u8),
            );
            pixels.push(255);
        }
    }
    bmp(px, 32, &pixels)
}

/// The OEM logo: a square PNG mark at least px wide as a px x px 32-bit BMP over `bg`, byte-identical on every host.
pub fn oem_logo_bmp(png: &[u8], px: usize, bg: Rgb) -> Result<Vec<u8>, String> {
    let (w, h, rgba) = png_rgba(png)?;
    if w != h || w < px {
        return Err(format!(
            "the mark is {w}x{h}: it must be square and at least {px}x{px} (no stretching, no upscaling)"
        ));
    }
    Ok(rgba_to_bmp32(w, h, &rgba, px, bg))
}

/// The strings of an OpenType 'name' table by name id (Windows platform, Unicode BMP, en-US first).
fn font_names(data: &[u8]) -> Option<BTreeMap<usize, String>> {
    let table = (0..be16(data, 4)?)
        .map(|i| 12 + 16 * i)
        .find(|at| data.get(*at..at + 4) == Some(b"name"))?;
    let table = data.get(be32(data, table + 8)?..)?;
    let strings = table.get(be16(table, 4)?..)?;
    let mut out = BTreeMap::new();
    for i in 0..be16(table, 2)? {
        let field = |n: usize| be16(table, 6 + 12 * i + 2 * n);
        let (language, id, size, at) = (field(2)?, field(3)?, field(4)?, field(5)?);
        if field(0)? == 3 && field(1)? <= 1 && (language == 0x409 || !out.contains_key(&id)) {
            let (text, _) = strings.get(at..at + size)?.as_chunks();
            let text: Vec<_> = text.iter().map(|c| u16::from_be_bytes(*c)).collect();
            out.insert(id, String::from_utf16_lossy(&text));
        }
    }
    Some(out)
}

/// The fonts of the vendored archive whose typographic family (name id 16, else 1) is `family`.
fn font_members(family: &str, archive: &Path) -> Outcome<Vec<Value>> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    let members: BTreeSet<String> = zip.file_names().map(str::to_owned).collect();
    let mut rows = Vec::new();
    for member in members {
        let file = member.rsplit('/').next().unwrap_or_default();
        if !is(FONT_FILE, file) {
            continue;
        }
        let mut data = Vec::new();
        zip.by_name(&member)?.read_to_end(&mut data)?;
        let names = font_names(&data).ok_or_else(|| format!("{member}: no readable name table"))?;
        let name = |id| names.get(&id).map(String::as_str).filter(|n| !n.is_empty());
        if name(16).or(name(1)).unwrap_or_default() != family {
            continue;
        }
        let (stem, kind) = file.rsplit_once('.').unwrap_or((file, ""));
        let full_name = name(4).unwrap_or(stem);
        let kind = if kind.eq_ignore_ascii_case("otf") {
            "OpenType"
        } else {
            "TrueType"
        };
        rows.push(dict! {
            "member" => &member, "file" => file, "full_name" => full_name,
            "registry_name" => format!("{full_name} ({kind})"),
            "sha256" => sha256_bytes(&data), "size" => data.len() as i64,
        });
    }
    Ok(rows)
}

/// The mark's PNG bytes and its logo bitmap; a refusal names `key`.
fn oem_logo_bitmap(source: &str, bg: Rgb, root: &Path, key: &str) -> Outcome<(Vec<u8>, Vec<u8>)> {
    let mark = fs::read(checked_tree_file(root, source, key, false)?)?;
    let logo = oem_logo_bmp(&mark, OEM_LOGO_PX, bg)
        .map_err(|why| SpecError::new(key, format!("{source}: {why}")))?;
    Ok((mark, logo))
}

/// The tracked logo and its sidecar as (tree path, bytes), rendered from the vendor layer of `root`: operator layers
/// drive an image's identity but cannot grade a checkout's asset.
fn oem_logo_projection(root: &Path) -> Outcome<[(String, Vec<u8>); 2]> {
    let vendor = checked_tree_file(root, "usr/share/mios/mios.toml", "vendor SSOT", false)?;
    let merged = load_merged(Some(&[vendor]))?;
    let idn = merged
        .at(&format!("{ROOT}.identity"))
        .filter(|idn| idn.as_dict().is_some())
        .ok_or_else(|| SpecError::new(full("identity"), "missing"))?;
    let (setting, path) = (
        full("identity.oem_logo_projection"),
        &idn["oem_logo_projection"],
    );
    if !path.text().ends_with(".bmp") || path.text().contains('\\') {
        let why = format!("{} must be a tree-relative .bmp path", path.repr());
        return Err(SpecError::new(setting, why).into());
    }
    let path = checked_relative(path.text(), &setting, false)?;
    let target = |name: &str| {
        let key = idn[name].text();
        resolve_ref(&merged, &format!("identity.{name}"), key, false).map(|value| (key, value))
    };
    let (bg_key, bg) = target("background_color_ref")?;
    let bg = colour(&bg, bg_key)?;
    let (source_key, source) = target("oem_logo_source_ref")?;
    let source = checked_relative(source.text(), source_key, true)?;
    let (mark, logo) = oem_logo_bitmap(&source, bg, root, source_key)?;
    let sidecar = dict! {
        "schema" => OEM_LOGO_SIDECAR, "file" => path.rsplit('/').next(),
        "sha256" => sha256_bytes(&logo), "size" => logo.len() as i64, "px" => OEM_LOGO_PX as i64,
        "background" => hex(bg), "background_key" => bg_key,
        "source" => source, "source_sha256" => sha256_bytes(&mark),
    };
    let sidecar = sidecar.json().pretty(2, true, true) + "\n";
    let beside = format!("{path}.json");
    Ok([(path, logo), (beside, sidecar.into_bytes())])
}

/// Problems with the tracked logo and sidecar: each must equal its render from the vendor layer.
pub fn check_oem_logo_projection(root: &Path) -> Outcome<Vec<String>> {
    const AGAIN: &str = "regenerate with render_spec.py --write-oem-logo";
    let mut bad = Vec::new();
    for (path, want) in oem_logo_projection(root)? {
        let file = checked_path(root, &path, &full("identity.oem_logo_projection"), false)?;
        match fs::read(file) {
            Err(_) => bad.push(format!("{path}: missing; {AGAIN}")),
            Ok(have) if have != want => bad.push(format!(
                "{path}: sha256 {} differs from its render {}; {AGAIN}",
                sha256_bytes(&have),
                sha256_bytes(&want)
            )),
            Ok(_) => {}
        }
    }
    Ok(bad)
}

/// Render the tracked logo and sidecar in place; returns the tree paths written.
pub fn write_oem_logo_projection(root: &Path) -> Outcome<Vec<String>> {
    let setting = full("identity.oem_logo_projection");
    // Both destinations are checked before either is written.
    let mut files = Vec::new();
    for (path, data) in oem_logo_projection(root)? {
        files.push((checked_path(root, &path, &setting, false)?, path, data));
    }
    let mut written = Vec::new();
    for (file, path, data) in files {
        let mut made = tempfile::Builder::new()
            .prefix(".oem-logo.")
            .tempfile_in(file.parent().unwrap_or(root))?;
        made.as_file()
            .set_permissions(Permissions::from_mode(0o644))?;
        made.write_all(&data)?;
        made.as_file().sync_all()?;
        made.persist(file)?;
        written.push(path);
    }
    Ok(written)
}

/// The identity record and its registry rows. Every value comes from the key a [windows.xbox.identity] reference names,
/// read from `resolved` by the reference's own path; the font archive is checked against its sha256 here.
pub fn render_identity(x: &Value, resolved: &Value, root: &Path) -> Outcome<(Value, Vec<Value>)> {
    let idn = &x["identity"];
    let of = |name: &str| &resolved[format!("identity.{name}").as_str()];
    let refuse = |key: &str, why: String| Err(SpecError::new(key, why).into());

    let accent = of("accent_ref");
    let [r, g, b] = colour(accent, idn["accent_ref"].text())?;
    let abgr = u32::from_be_bytes([0xff, b, g, r]);
    let argb = u32::from_be_bytes([0xff, r, g, b]);
    let light = (f64::from(r.max(g).max(b)) + f64::from(r.min(g).min(b))) / 2.0 / 255.0;
    // Windows lightens or darkens an accent outside these.
    if !(0.25..=0.75).contains(&light) {
        let why = format!(
            "{} has HSL luminosity {:.0}%: Windows replaces a WindowColor outside 25%..75%, so the image would not \
             show the SSOT accent",
            accent.repr(),
            light * 100.0
        );
        return refuse(idn["accent_ref"].text(), why);
    }

    let cur = of("cursor_ref");
    if cur.as_dict().is_none() {
        let why = "must reference a table ([theme.cursor_windows])".into();
        return refuse(&full("identity.cursor_ref"), why);
    }
    let cursor_ref = idn["cursor_ref"].text();
    let cursor_key = |name: &str| format!("{cursor_ref}.{name}");
    for name in [
        "channel",
        "asset",
        "variant_dir",
        "scheme_name",
        "install_dir",
        "scheme_files",
        "roles",
        "base_size",
    ] {
        let scalar = matches!(cur[name], Value::Int(_) | Value::Bool(_) | Value::Float(_));
        if !scalar && !cur[name].truthy() {
            return refuse(&cursor_key(name), "missing".into());
        }
    }
    if cur["channel"].text() != "latest" {
        let why = format!(
            "{} pins a release; the Windows build floats ('latest')",
            cur["channel"].repr()
        );
        return refuse(&cursor_key("channel"), why);
    }
    let asset = cur["asset"].to_string();
    // A version in the name would pin the release.
    if !is(CURSOR_ASSET, &asset) || is(r".*\d\.\d.*", &asset) {
        let why = format!(
            "{} must be a plain .zip release-asset name with no version",
            repr(&asset)
        );
        return refuse(&cursor_key("asset"), why);
    }
    let repo = of("cursor_repo_ref").to_string().trim().to_owned();
    if !is(GITHUB_SLUG, &repo) {
        let why = format!("{} is not a GitHub owner/name repository", repr(&repo));
        return refuse(idn["cursor_repo_ref"].text(), why);
    }
    let files: Vec<String> = cur["scheme_files"]
        .rows()
        .iter()
        .map(Value::to_string)
        .collect();
    let Some(roles) = cur["roles"].as_dict() else {
        return refuse(&cursor_key("roles"), "must be a table".into());
    };
    // In the order the table lists them, as the record keeps them; the registry rows go by name.
    let roles: Vec<(String, String)> = roles
        .items()
        .map(|(role, file)| (role.clone(), file.to_string()))
        .collect();
    let mut by_name: Vec<_> = roles.iter().collect();
    by_name.sort();
    let role_files = || roles.iter().map(|role| &role.1);
    if let Some(file) = files
        .iter()
        .chain(role_files())
        .find(|f| !is(CURSOR_FILE, f))
    {
        let why = format!("cursor file {} is not a plain .cur/.ani name", repr(file));
        return refuse(cursor_ref, why);
    }
    let outside: BTreeSet<_> = role_files().filter(|f| !files.contains(f)).collect();
    if !outside.is_empty() {
        let outside: Vec<_> = outside.into_iter().map(String::as_str).collect();
        let why = format!(
            "names files outside scheme_files: {}",
            Value::from(outside).repr()
        );
        return refuse(&cursor_key("roles"), why);
    }
    let Some(size) = cur["base_size"].as_int().filter(|n| (16..=256).contains(n)) else {
        return refuse(
            &cursor_key("base_size"),
            "must be an integer 16..256".into(),
        );
    };
    let theme = of("cursor_theme_ref").to_string();
    let scheme = cur["scheme_name"].to_string();
    if !scheme.starts_with(&theme) || !cur["variant_dir"].to_string().starts_with(&theme) {
        let theme = repr(&theme);
        let why = format!("the Windows build is not of the SSOT cursor theme {theme} (parity)");
        return refuse(cursor_ref, why);
    }
    let system = rel(
        idn["system_root"].text(),
        &full("identity.system_root"),
        false,
    )?;
    let install_dir = rel(cur["install_dir"].text(), &cursor_key("install_dir"), false)?;
    let variant_dir =
        checked_relative(cur["variant_dir"].text(), &cursor_key("variant_dir"), false)?;
    let live = |file: &str| format!("C:\\{system}\\{install_dir}\\{file}");

    let font = of("font_ref");
    if !["family", "native_archive", "native_sha256"]
        .iter()
        .all(|name| font[*name].truthy())
    {
        let why = "must reference [theme.font] with family, native_archive and native_sha256";
        return refuse(&full("identity.font_ref"), why.into());
    }
    let font_key = |name: &str| format!("{}.{name}", idn["font_ref"].text());
    let archive_key = font_key("native_archive");
    let archive_rel = checked_relative(font["native_archive"].text(), &archive_key, true)?;
    let archive = checked_tree_file(root, &archive_rel, &archive_key, false)?;
    let archive_sha = sha256_file(&archive)?;
    if archive_sha != font["native_sha256"].to_string().to_lowercase() {
        let why = "the vendored font archive does not match its pinned sha256".into();
        return refuse(&font_key("native_sha256"), why);
    }
    let family = font["family"].to_string();
    let fonts = font_members(&family, &archive)?;
    if fonts.is_empty() {
        let why = format!(
            "no font of family {} in {}",
            font["family"].repr(),
            font["native_archive"]
        );
        return refuse(&font_key("family"), why);
    }
    let font_dir = checked_relative(idn["font_dir"].text(), &full("identity.font_dir"), false)?;

    let theme_name = of("theme_name_ref").to_string().trim().to_owned();
    if !(1..=259).contains(&theme_name.chars().count()) {
        let why = "must be a theme name of 1..259 characters".into();
        return refuse(idn["theme_name_ref"].text(), why);
    }
    let mode = of("theme_mode_ref").to_string().trim().to_lowercase();
    if !["dark", "light"].contains(&mode.as_str()) {
        let why = format!("{} is not one of ('dark', 'light')", repr(&mode));
        return refuse(idn["theme_mode_ref"].text(), why);
    }
    let Some(transparency) = of("transparency_ref").as_bool() else {
        return refuse(idn["transparency_ref"].text(), "must be a boolean".into());
    };
    let bg = colour(
        of("background_color_ref"),
        idn["background_color_ref"].text(),
    )?;
    // `path` is a .bmp in a folder below the Windows directory; the rest of it, when it is.
    let below_system = |path: &str| -> Option<String> {
        let (first, rest) = path.split_once('\\')?;
        (first.to_lowercase() == system.to_lowercase()
            && rest.contains('\\')
            && rest.to_lowercase().ends_with(".bmp"))
        .then(|| rest.to_owned())
    };
    let background_key = full("identity.background");
    let background = rel(idn["background"].text(), &background_key, false)?;
    let Some(below) = below_system(&background) else {
        let why = "must be a .bmp in a folder under system_root (Themes/DesktopBackground must live in a subfolder of \
                   %WINDIR%)";
        return refuse(&background_key, why.into());
    };
    let bitmap = solid_bmp(bg, BACKGROUND_PX);
    let background = dict! {
        "path" => background.replace('\\', "/"), "unattend" => format!("%WINDIR%\\{below}"),
        "color" => hex(bg), "px" => BACKGROUND_PX as i64,
        "sha256" => sha256_bytes(&bitmap), "size" => bitmap.len() as i64,
    };

    let mut oem = Vec::new();
    for (value, name) in OEM_VALUES {
        let reference = format!("oem_{name}_ref");
        let text = of(&reference).text().trim();
        if text.is_empty() {
            return refuse(idn[&reference].text(), "must be a non-empty string".into());
        }
        oem.push((value, name, text));
    }
    let logo_key = idn["oem_logo_ref"].text();
    let logo_live = of("oem_logo_ref").to_string().trim().replace('/', "\\");
    let logo_rel = match logo_live.split_at_checked(3) {
        Some((drive, path)) if drive.eq_ignore_ascii_case("C:\\") && !path.is_empty() => {
            rel(path, logo_key, false)?
        }
        _ => String::new(),
    };
    if logo_live.chars().count() > OEM_LOGO_MAX_PATH || below_system(&logo_rel).is_none() {
        let why = format!(
            "{} must be a C:\\{system}\\<folder>\\...\\<name>.bmp path of at most {OEM_LOGO_MAX_PATH} characters",
            repr(&logo_live)
        );
        return refuse(logo_key, why);
    }
    let source_key = idn["oem_logo_source_ref"].text();
    let source = checked_relative(of("oem_logo_source_ref").text(), source_key, true)?;
    let (mark, logo) = oem_logo_bitmap(&source, bg, root, source_key)?;

    let mut reg = Vec::new();
    let mut add = |owner: &str, hive: &str, key: &str, name: &str, data: Value| {
        let kind = if data.as_int().is_some() {
            "REG_DWORD"
        } else {
            "REG_SZ"
        };
        reg.push(dict! {
            "owner" => format!("identity.{owner}"), "hive" => hive, "key" => key, "name" => name,
            "type" => kind, "data" => data,
        });
    };
    let user = "DEFAULT_USER";
    // WindowColor drives Windows' palette; the Default profile pins only the values Windows keeps as given.
    add(
        "accent.dwm_accent",
        user,
        DWM_KEY,
        "AccentColor",
        abgr.into(),
    );
    add(
        "accent.dwm_prevalence",
        user,
        DWM_KEY,
        "ColorPrevalence",
        1.into(),
    );
    add(
        "accent.menu",
        user,
        ACCENT_KEY,
        "AccentColorMenu",
        abgr.into(),
    );
    let is_light = mode == "light";
    for (owner, name, on) in [
        ("accent.prevalence", "ColorPrevalence", true),
        ("theme.apps_light", "AppsUseLightTheme", is_light),
        ("theme.system_light", "SystemUsesLightTheme", is_light),
        ("theme.transparency", "EnableTransparency", transparency),
    ] {
        add(owner, user, PERSONALIZE_KEY, name, i32::from(on).into());
    }
    // The scheme as the Default profile's active cursors and as a system-wide scheme.
    add(
        "cursor.scheme_name",
        user,
        CURSOR_KEY,
        "",
        scheme.as_str().into(),
    );
    let from = SCHEME_SOURCE_SYSTEM.into();
    add(
        "cursor.scheme_source",
        user,
        CURSOR_KEY,
        "Scheme Source",
        from,
    );
    add(
        "cursor.base_size",
        user,
        CURSOR_KEY,
        "CursorBaseSize",
        size.into(),
    );
    for (role, file) in by_name {
        let owner = format!("cursor.role.{role}");
        add(&owner, user, CURSOR_KEY, role, live(file).into());
    }
    let all: Vec<_> = files.iter().map(|file| live(file)).collect();
    let all = all.join(",").into();
    add(
        "cursor.system_scheme",
        "SOFTWARE",
        CURSOR_SCHEMES_KEY,
        &scheme,
        all,
    );
    for font in &fonts {
        let owner = format!("font.{}", font["file"]);
        let name = font["registry_name"].text();
        add(&owner, "SOFTWARE", FONTS_KEY, name, font["file"].clone());
    }
    for (value, name, text) in &oem {
        add(
            &format!("oem.{name}"),
            "SOFTWARE",
            OEM_KEY,
            value,
            (*text).into(),
        );
    }
    add(
        "oem.logo",
        "SOFTWARE",
        OEM_KEY,
        "Logo",
        logo_live.as_str().into(),
    );

    let record = dict! {
        "accent" => accent.to_string(), "accent_abgr" => abgr, "accent_argb" => argb,
        "theme" => dict! {
            "name" => theme_name, "mode" => mode, "window_color" => format!("{argb:#010x}"),
            "uwp_apps_use_light_theme" => is_light, "transparency" => transparency, "background" => background,
        },
        "oem" => oem.into_iter().map(|(value, _, text)| (value, text)).collect::<Value>(),
        "oem_logo" => dict! {
            "path" => logo_rel.replace('\\', "/"), "live" => logo_live, "source" => source,
            "source_sha256" => sha256_bytes(&mark), "px" => OEM_LOGO_PX as i64, "background" => hex(bg),
            "sha256" => sha256_bytes(&logo), "size" => logo.len() as i64,
        },
        "cursor" => dict! {
            "theme" => theme, "repo" => repo, "channel" => "latest", "asset" => asset, "variant_dir" => variant_dir,
            "scheme_name" => scheme, "install_dir" => &install_dir, "scheme_files" => files,
            "roles" => roles.into_iter().collect::<Value>(),
            "base_size" => size, "dest_dir" => format!("{system}/{install_dir}").replace('\\', "/"),
        },
        "font" => dict! {
            "family" => family, "archive" => archive_rel, "archive_sha256" => archive_sha,
            "dest_dir" => font_dir, "files" => fonts,
        },
    };
    Ok((record, reg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::{base::vendored_member, testing};
    use std::os::unix::fs::symlink;

    const SETTINGS: &str = r"accent = '#1A407F'
bg = '#282262'
theme = 'Tide'
repo = 'a/b'
name = ' My theme '
mode = 'Dark'
clear = true
text = ' MiOS '
logo = 'c:/windows/Web/M/logo.BMP'
mark = '/mark.png'
[cur]
channel = 'latest'
asset = 'Tide-Windows.zip'
variant_dir = 'Tide-W'
scheme_name = 'Tide Cursors'
install_dir = 'Cursors\Tide'
scheme_files = ['P.cur', 'W.ani']
base_size = 24
roles = { Wait = 'W.ani', Arrow = 'P.cur' }
[font]
family = 'Mono'
native_archive = 'f.zip'
native_sha256 = '@SHA@'
[windows.xbox.identity]
accent_ref = 'accent'
cursor_ref = 'cur'
cursor_theme_ref = 'theme'
cursor_repo_ref = 'repo'
font_ref = 'font'
font_dir = 'Windows\Fonts'
system_root = 'Windows'
theme_name_ref = 'name'
theme_mode_ref = 'mode'
transparency_ref = 'clear'
background_color_ref = 'bg'
background = 'Windows\Web\MiOS\bg.bmp'
oem_manufacturer_ref = 'text'
oem_model_ref = 'text'
oem_support_url_ref = 'text'
oem_support_hours_ref = 'text'
oem_logo_ref = 'logo'
oem_logo_source_ref = 'mark'
oem_logo_projection = 'b/logo.bmp'
";

    fn chunks(rows: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (tag, body) in rows {
            let mut crc = Crc::new();
            crc.update(&[&tag[..], body].concat());
            out.extend((body.len() as u32).to_be_bytes());
            out.extend([&tag[..], body, &crc.sum().to_be_bytes()].concat());
        }
        out
    }
    fn deflate(raw: &[u8]) -> Vec<u8> {
        let mut to = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        to.write_all(raw).unwrap();
        to.finish().unwrap()
    }
    fn header(side: u32, depth: u8, colour: u8) -> Vec<u8> {
        let side = side.to_be_bytes();
        [&side[..], &side, &[depth, colour, 0, 0, 0]].concat()
    }
    /// Pixel bytes and their PNG, whose rows take `filters` in turn.
    fn encoded(w: usize, h: usize, bpp: usize, filters: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut seed = 7_u32;
        let mut byte = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let pixels: Vec<u8> = (0..w * h * bpp).map(|_| byte()).collect();
        // The byte `back` columns and `up` rows before (x, y); 0 outside the image.
        let at = |x: usize, y: usize, back: usize, up: usize| match (x >= back, y >= up) {
            (true, true) => i16::from(pixels[(y - up) * w * bpp + x - back]),
            _ => 0,
        };
        let mut raw = Vec::new();
        for y in 0..h {
            let kind = filters[y % filters.len()];
            raw.push(kind);
            for x in 0..w * bpp {
                let [a, b, c] = [(bpp, 0), (0, 1), (bpp, 1)].map(|(back, up)| at(x, y, back, up));
                let near = [a, b, c].into_iter().min_by_key(|v| (a + b - c - v).abs());
                let guess = [0, a, b, (a + b) / 2, near.unwrap()][usize::from(kind)];
                raw.push((at(x, y, 0, 0) - guess) as u8);
            }
        }
        let mut head = header(w as u32, 8, if bpp == 4 { 6 } else { 2 });
        head[4..8].copy_from_slice(&(h as u32).to_be_bytes());
        let png = chunks(&[(b"IHDR", &head), (b"IDAT", &deflate(&raw)), (b"IEND", b"")]);
        (pixels, png)
    }
    /// A pattern that uses every row filter.
    fn png(side: usize, bpp: usize) -> Vec<u8> {
        let mut raw = Vec::new();
        for y in 0..side {
            raw.push((y % 5) as u8);
            raw.extend((0..side * bpp).map(|x| (x * x * 7 + y * 31) as u8));
        }
        let head = header(side as u32, 8, if bpp == 4 { 6 } else { 2 });
        chunks(&[(b"IHDR", &head), (b"IDAT", &deflate(&raw)), (b"IEND", b"")])
    }
    fn font(names: &[(u16, u16, u16, &str)]) -> Vec<u8> {
        let (mut rows, mut strings) = (Vec::new(), Vec::new());
        for (platform, language, id, text) in names {
            let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let sizes = [text.len() as u16, strings.len() as u16];
            for field in [*platform, 1, *language, *id].into_iter().chain(sizes) {
                rows.extend(field.to_be_bytes());
            }
            strings.extend(text);
        }
        let mut out = b"OTTO\0\x01\0\0\0\0\0\0name\0\0\0\0\0\0\0\x1c\0\0\0\0\0\0".to_vec();
        for field in [names.len() as u16, 6 + rows.len() as u16] {
            out.extend(field.to_be_bytes());
        }
        [out, rows, strings].concat()
    }
    /// A tree with a mark, a font archive and SETTINGS, each `edits` pair replaced in them.
    fn tree(edits: &[(&str, &str)]) -> (tempfile::TempDir, Value, Value) {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        fs::create_dir_all(at("usr/share/mios")).unwrap();
        fs::create_dir(at("b")).unwrap();
        fs::write(at("mark.png"), png(130, 4)).unwrap();
        fs::write(at("small.png"), png(9, 4)).unwrap();
        fs::write(at("wide.png"), encoded(240, 120, 3, &[0]).1).unwrap();
        let mut zip = zip::ZipWriter::new(File::create(at("f.zip")).unwrap());
        let bold = [
            (1, 0x409, 16, "no"),
            (3, 0x407, 4, "Fett"),
            (3, 0x409, 4, "Mono Bold"),
            (3, 0x409, 1, "Mono Old"),
            (3, 0x409, 16, "Mono"),
        ];
        for (name, data) in [
            ("x/B.otf", font(&bold)),
            ("A.TTF", font(&[(3, 0x409, 1, "Mono")])),
            ("C.otf", font(&[(3, 0x409, 1, "Other")])),
            ("README.md", b"x".to_vec()),
        ] {
            let stored = zip::write::SimpleFileOptions::default();
            zip.start_file(name, stored).unwrap();
            zip.write_all(&data).unwrap();
        }
        zip.finish().unwrap();
        let mut text = SETTINGS.to_owned();
        for (from, to) in edits {
            assert!(text.contains(from), "{from}");
            text = text.replace(from, to);
        }
        let text = text.replace("@SHA@", &sha256_file(&at("f.zip")).unwrap());
        fs::write(at("usr/share/mios/mios.toml"), &text).unwrap();
        let merged = Value::from(text.parse::<toml::Value>().unwrap());
        let x = merged["windows"]["xbox"].clone();
        let resolved = x["identity"].as_dict().unwrap().items();
        let resolved = resolved.filter(|(name, _)| name.ends_with("_ref"));
        let resolved = resolved.map(|(name, key)| {
            let path = format!("identity.{name}");
            let value = merged.at(key.text()).unwrap();
            (path, value.clone())
        });
        let resolved = resolved.collect();
        (dir, x, resolved)
    }

    #[test]
    fn bitmaps_are_byte_identical_to_the_python_ones() {
        let logo = |side, bpp, px, bg| oem_logo_bmp(&png(side, bpp), px, bg).unwrap();
        assert_eq!(
            sha256_bytes(&logo(9, 4, 4, [1, 22, 250])),
            "518190cbe4c9ee8f7ab72527fa6fc8aa94644beda939a2838c6ea43bf7f9f470"
        );
        assert_eq!(
            sha256_bytes(&logo(9, 3, 9, [0; 3])),
            "0abb917b3cab1f6c5b0ae4934e3ca2d74eea29b4a4c27cfefacf7e29a71702c7"
        );
        assert_eq!(logo(2, 4, 1, [255, 0, 9])[54..], [0x34, 0x46, 0xbe, 0xff]);
        // Two white and two clear pixels.
        let half = [[255; 4], [0; 4], [0; 4], [255; 4]].concat();
        for (bg, want) in [
            ([0; 3], [128, 128, 128, 255]),
            ([255, 0, 0], [128, 128, 255, 255]),
        ] {
            assert_eq!(rgba_to_bmp32(2, 2, &half, 1, bg)[54..], want);
        }
        assert_eq!(
            sha256_bytes(&solid_bmp([1, 2, 3], 64)),
            "fc494c6476b0a76bd829b7f2f53f567f4bb8b7bb81a9f2272759413bad338bdd"
        );
    }

    #[test]
    fn a_png_reads_back_and_shrinks_exactly() {
        for bpp in [3, 4] {
            for filters in [&[0][..], &[1], &[2], &[3], &[4], &[0, 1, 2, 3, 4]] {
                let (pixels, png) = encoded(7, 5, bpp, filters);
                let rgba = pixels
                    .chunks(bpp)
                    .flat_map(|p| [p, &[255][..4 - bpp]].concat());
                assert_eq!(png_rgba(&png), Ok((7, 5, rgba.collect())), "{filters:?}");
            }
        }
        let bg = [10, 200, 30];
        for (w, h, px) in [(7, 7, 3), (5, 5, 5), (8, 8, 3), (6, 4, 3)] {
            let (mut rgba, _) = encoded(w, h, 4, &[0]);
            rgba.iter_mut()
                .skip(3)
                .step_by(8)
                .for_each(|alpha| *alpha = 0);
            let made = rgba_to_bmp32(w, h, &rgba, px, bg);
            assert_eq!((&made[..2], made.len()), (&b"BM"[..], 54 + px * px * 4));
            let side = (px as u32).to_le_bytes();
            assert_eq!(
                made[14..34],
                [[40, 0, 0, 0], side, side, [1, 0, 32, 0], [0; 4]].concat()
            );
            // The share of source pixel `s` in target pixel `d`, in units of 1/px.
            let share = |d: usize, s: usize, of: usize| {
                let end = ((d + 1) * of).min((s + 1) * px);
                end.saturating_sub((d * of).max(s * px))
            };
            for (at, got) in made[54..].chunks(4).enumerate() {
                let (x, y) = (at % px, px - 1 - at / px);
                let (mut sum, mut alpha) = ([0; 3], 0);
                for (s, pixel) in rgba.chunks(4).enumerate() {
                    let weight = share(x, s % w, w) * share(y, s / w, h) * usize::from(pixel[3]);
                    alpha += weight;
                    (0..3).for_each(|i| sum[i] += weight * usize::from(pixel[i]));
                }
                let whole = 255 * w * h;
                let mean = |i: usize| {
                    let sum = sum[i] + usize::from(bg[i]) * (whole - alpha);
                    ((2 * sum + whole) / (2 * whole)) as u8
                };
                assert_eq!(got, [mean(2), mean(1), mean(0), 255], "{w}x{h} {x},{y}");
            }
        }
        for (from, to) in [(512, 120), (5, 3), (3, 3)] {
            for taps in box_taps(from, to) {
                assert_eq!(taps.iter().map(|tap| tap.1).sum::<u64>(), from as u64);
                assert!(taps.windows(2).all(|pair| pair[1].0 == pair[0].0 + 1));
            }
        }
    }

    #[test]
    fn a_png_it_cannot_read_is_refused() {
        let why = |data: &[u8]| png_rgba(data).unwrap_err();
        let good = png(4, 4);
        assert_eq!(why(&[b"BM", &good[2..]].concat()), "not a PNG file");
        assert_eq!(why(&good[..good.len() - 12]), "PNG has no IEND chunk");
        for cut in [40, 60] {
            assert_eq!(why(&good[..cut]), "truncated PNG chunk");
        }
        let mut bad = good.clone();
        bad[20] ^= 1;
        assert_eq!(why(&bad), "PNG chunk b'IHDR' fails its CRC");
        let image = |head: &[u8], data: &[u8]| {
            why(&chunks(&[(b"IHDR", head), (b"IDAT", data), (b"IEND", b"")]))
        };
        let head = header(2, 8, 6);
        assert!(image(&header(2, 16, 6), b"x").starts_with("unsupported PNG (bit depth 16"));
        assert!(image(&header(2, 8, 3), b"x").contains("colour type 3"));
        let interlaced = [&head[..12], &[1]].concat();
        assert!(image(&interlaced, b"x").contains("interlace 1"));
        assert_eq!(
            image(&header(5000, 8, 6), b"x"),
            "PNG size 5000x5000 is outside 1..4096"
        );
        assert_eq!(
            image(&head, &deflate(&[5; 18])),
            "PNG row 0 has filter type 5"
        );
        for size in [1, 17, 19, 9999] {
            let data = deflate(&vec![0; size]);
            assert_eq!(image(&head, &data), "PNG image data has the wrong size");
        }
        let whole = deflate(&[0; 18]);
        for data in [&b"not zlib"[..], &whole[..whole.len() - 1]] {
            assert!(image(&head, data).starts_with("PNG image data does not inflate"));
        }
        for (png, px) in [(&good, 5), (&encoded(8, 4, 4, &[0]).1, 4)] {
            let error = oem_logo_bmp(png, px, [0; 3]).unwrap_err();
            assert!(error.contains(&format!("square and at least {px}x{px}")));
        }
    }

    #[test]
    fn the_record_and_registry_match_the_python_ones() {
        let (dir, x, resolved) = tree(&[]);
        let (record, reg) = render_identity(&x, &resolved, dir.path()).unwrap();
        assert_eq!(
            record["theme"].repr(),
            "{'name': 'My theme', 'mode': 'dark', 'window_color': '0xff1a407f', 'uwp_apps_use_light_theme': False, \
             'transparency': True, 'background': {'path': 'Windows/Web/MiOS/bg.bmp', \
             'unattend': '%WINDIR%\\\\Web\\\\MiOS\\\\bg.bmp', 'color': '#282262', 'px': 64, \
             'sha256': '21d3a5aa7d6557e5285c5fd2c085377d6a6e1e62b6b6b53a7455c37f838663e9', 'size': 12342}}"
        );
        assert_eq!(record["accent_abgr"], Value::Int(0xff7f401a));
        assert_eq!(record["accent_argb"], Value::Int(0xff1a407f));
        let logo = &record["oem_logo"];
        assert_eq!(logo["path"].text(), "windows/Web/M/logo.BMP");
        assert_eq!(
            logo["sha256"].text(),
            "33362dd76ecbcb100253dadbf959bdc8a4b5e8fd4a6805b1c82019f5b6e5d962"
        );
        assert_eq!(
            record["cursor"]["roles"].repr(),
            "{'Wait': 'W.ani', 'Arrow': 'P.cur'}"
        );
        let names = ["owner", "hive", "name", "type", "data"];
        let rows: Vec<_> = reg
            .iter()
            .map(|row| names.map(|name| row[name].to_string()).join("|"))
            .collect();
        assert_eq!(rows.len(), 20);
        for (at, row) in [
            (
                0,
                "identity.accent.dwm_accent|DEFAULT_USER|AccentColor|REG_DWORD|4286529562",
            ),
            (
                2,
                "identity.accent.menu|DEFAULT_USER|AccentColorMenu|REG_DWORD|4286529562",
            ),
            (
                6,
                "identity.theme.transparency|DEFAULT_USER|EnableTransparency|REG_DWORD|1",
            ),
            (
                10,
                r"identity.cursor.role.Arrow|DEFAULT_USER|Arrow|REG_SZ|C:\Windows\Cursors\Tide\P.cur",
            ),
            (
                12,
                r"identity.cursor.system_scheme|SOFTWARE|Tide Cursors|REG_SZ|C:\Windows\Cursors\Tide\P.cur,C:\Windows\Cursors\Tide\W.ani",
            ),
            (13, "identity.font.A.TTF|SOFTWARE|A (TrueType)|REG_SZ|A.TTF"),
            (
                14,
                "identity.font.B.otf|SOFTWARE|Mono Bold (OpenType)|REG_SZ|B.otf",
            ),
            (
                17,
                "identity.oem.support_url|SOFTWARE|SupportURL|REG_SZ|MiOS",
            ),
            (
                19,
                r"identity.oem.logo|SOFTWARE|Logo|REG_SZ|c:\windows\Web\M\logo.BMP",
            ),
        ] {
            assert_eq!(rows[at], row);
        }
    }

    /// More of the same: old text, new text, the start of the refusal.
    const REFUSED: &str = r"
#1A407F ~ #1A407 ~ accent: '#1A407' is not #RRGGBB
#1A407F ~ #05050A ~ accent: '#05050A' has HSL luminosity 3%
#1A407F ~ #F0F0FA ~ accent: '#F0F0FA' has HSL luminosity 96%
Tide-Windows ~ ../Tide ~ cur.asset: '../Tide.zip' must be a plain
'Tide-Windows.zip' ~ '' ~ cur.asset: missing
'a/b' ~ 'https://github.com/a/b' ~ repo: 'https://github.com/a/b' is not a GitHub
Arrow = 'P.cur' ~ Arrow = '..\P.cur' ~ cur: cursor file '..\\P.cur' is not a plain
Tide Cursors ~ Ebb Cursors ~ cur: the Windows build is not of the SSOT cursor theme 'Tide'
= 24 ~ = 8 ~ cur.base_size: must be an integer 16..256
Cursors\Tide ~ ..\..\Temp ~ cur.install_dir: path contains traversal
'f.zip' ~ 'usr/share/mios/vendored/fonts/absent.zip' ~ font.native_archive: source is not a file in the tree
'f.zip' ~ '../../f.zip' ~ font.native_archive: path contains traversal
'f.zip' ~ 'C:\f.zip' ~ font.native_archive: drive paths
'Windows\Fonts' ~ '../../outside' ~ windows.xbox.identity.font_dir: path contains traversal
'Windows\Fonts' ~ 'C:\Windows\Fonts' ~ windows.xbox.identity.font_dir: drive paths
'Windows\Fonts' ~ '\\host\share\Fonts' ~ windows.xbox.identity.font_dir: UNC
' My theme ' ~ ' ' ~ name: must be a theme name
= true ~ = 'yes' ~ clear: must be a boolean
MiOS\bg.bmp ~ MiOS\bg.jpg ~ windows.xbox.identity.background: must be a .bmp
'Windows\Web ~ 'ProgramData ~ windows.xbox.identity.background: must be a .bmp in a folder under system_root
'Windows\Web ~ 'Windows\..\Temp ~ windows.xbox.identity.background: path contains traversal
' MiOS ' ~ ' ' ~ text: must be a non-empty string
support_url_ref = 'text' ~ support_url_ref = 'cur.base_size' ~ cur.base_size: must be a non-empty string
'c:/ ~ 'D:/ ~ logo: 'D:\\windows
'c:/ ~ ' ~ logo: 'windows\\Web
logo.BMP ~ logo.png ~ logo: 'c:
c:/windows/Web ~ C:\ProgramData ~ logo: 'C:\\ProgramData
/Web/M/ ~ /Web// ~ logo: path contains traversal, a drive/stream, or an empty component
/Web/M/ ~ /Web/@250@/ ~ logo: 'c:
/mark.png ~ usr/share/mios/absent.png ~ mark: source is not a file in the tree
/mark.png ~ ../outside.png ~ mark: path contains traversal
/mark.png ~ /etc/hosts ~ mark: source is not a file in the tree
/mark.png ~ wide.png ~ mark: wide.png: the mark is 240x120: it must be square and at least 120x120";

    #[test]
    fn a_setting_windows_would_not_honour_is_refused_by_its_key() {
        let more = REFUSED.trim_start().lines().map(|line| {
            let row: Vec<_> = line.split(" ~ ").collect();
            (row[0], row[1], row[2])
        });
        for (from, to, want) in [
            (
                "#1A407F",
                "#FFFFFF",
                "accent: '#FFFFFF' has HSL luminosity 100%",
            ),
            ("#282262", "blue", "bg: 'blue' is not #RRGGBB"),
            ("'#282262'", "5", "bg: 5 is not #RRGGBB"),
            (
                "Tide-Windows",
                "Tide-1.2",
                "cur.asset: 'Tide-1.2.zip' must be a plain",
            ),
            ("'latest'", "'v2'", "cur.channel: 'v2' pins a release"),
            (
                "Wait = 'W.ani'",
                "Wait = 'Z.ani'",
                "cur.roles: names files outside scheme_files: ['Z.ani']",
            ),
            (
                "'W.ani']",
                "'../W.ani']",
                "cur: cursor file '../W.ani' is not",
            ),
            ("= 24", "= 0", "cur.base_size: must be an integer"),
            (
                "'Tide'",
                "'Ebb'",
                "cur: the Windows build is not of the SSOT cursor theme 'Ebb'",
            ),
            (
                "@SHA@",
                "00",
                "font.native_sha256: the vendored font archive does not match",
            ),
            (
                "'Mono'",
                "'None'",
                "font.family: no font of family 'None' in f.zip",
            ),
            (
                "'Dark'",
                "'auto'",
                "mode: 'auto' is not one of ('dark', 'light')",
            ),
            (
                r"Web\MiOS\bg",
                "bg",
                "windows.xbox.identity.background: must be a .bmp in a folder",
            ),
            ("/Web/M/", "/../M/", "logo: path contains traversal"),
            (
                "/Web/M/",
                "/",
                r"logo: 'c:\\windows\\logo.BMP' must be a C:\Windows\<folder>",
            ),
            ("mark.png", "small.png", "mark: small.png: the mark is 9x9"),
            ("mark.png", "f.zip", "mark: f.zip: not a PNG file"),
        ]
        .into_iter()
        .chain(more)
        {
            let to = to.replace("@250@", &"x".repeat(250));
            let (dir, x, resolved) = tree(&[(from, &to)]);
            let error = render_identity(&x, &resolved, dir.path())
                .unwrap_err()
                .to_string();
            assert!(error.starts_with(want), "{error}");
        }
    }

    #[test]
    fn the_tracked_logo_is_written_and_checked() {
        let (dir, ..) = tree(&[]);
        let root = dir.path();
        let absent = check_oem_logo_projection(root).unwrap();
        assert!(absent.len() == 2 && absent[1].starts_with("b/logo.bmp.json: missing"));
        assert_eq!(
            write_oem_logo_projection(root).unwrap(),
            ["b/logo.bmp", "b/logo.bmp.json"]
        );
        assert!(check_oem_logo_projection(root).unwrap().is_empty());
        let sidecar = root.join("b/logo.bmp.json");
        assert_eq!(
            fs::read_to_string(&sidecar).unwrap(),
            r##"{
  "background": "#282262",
  "background_key": "bg",
  "file": "logo.bmp",
  "px": 120,
  "schema": "mios-oem-logo/1",
  "sha256": "33362dd76ecbcb100253dadbf959bdc8a4b5e8fd4a6805b1c82019f5b6e5d962",
  "size": 57654,
  "source": "mark.png",
  "source_sha256": "@MARK@"
}
"##
            .replace("@MARK@", &sha256_file(&root.join("mark.png")).unwrap())
        );
        let logo = root.join("b/logo.bmp");
        assert_eq!(
            fs::metadata(&logo).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(fs::read_dir(root.join("b")).unwrap().count(), 2);
        // A sidecar that leads out of the tree stops the write before the bitmap changes.
        fs::write(&logo, "stale").unwrap();
        assert!(check_oem_logo_projection(root).unwrap()[0].contains("differs from its render"));
        fs::remove_file(&sidecar).unwrap();
        std::os::unix::fs::symlink("../../outside", &sidecar).unwrap();
        let error = write_oem_logo_projection(root).unwrap_err().to_string();
        assert!(
            error.ends_with("path resolves outside its tree/payload root"),
            "{error}"
        );
        assert_eq!(fs::read(&logo).unwrap(), b"stale");
        let (dir, ..) = tree(&[("'b/logo.bmp'", "'b/logo.png'")]);
        let error = check_oem_logo_projection(dir.path())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("'b/logo.png' must be a tree-relative .bmp path"),
            "{error}"
        );
    }

    #[test]
    fn the_tracked_logo_never_leaves_its_tree() {
        let why = |dir: &Path| {
            let found = check_oem_logo_projection(dir).unwrap_err();
            assert!(found.is::<SpecError>());
            found.to_string()
        };
        for path in [
            "'../outside.bmp'",
            "'/abs/logo.bmp'",
            r"'b\logo.bmp'",
            "''",
            "'C:/outside.bmp'",
            "'C:outside.bmp'",
            "'//host/share/logo.bmp'",
            "'safe/.. /logo.bmp'",
            "'safe//logo.bmp'",
            "'safe/./logo.bmp'",
            "'safe/logo:stream.bmp'",
            r#""safe/\u0000logo.bmp""#,
            "1",
        ] {
            let (dir, ..) = tree(&[("'b/logo.bmp'", path)]);
            let why = why(dir.path());
            let named = why.starts_with("windows.xbox.identity.oem_logo_projection: ");
            assert!(named, "{path}: {why}");
        }
        let (dir, ..) = tree(&[("oem_logo_projection =", "gone =")]);
        assert!(why(dir.path()).contains("identity.oem_logo_projection: None"));
        for source in [
            "../outside.png",
            "C:/outside.png",
            "//host/share/logo.png",
            "safe/.. /logo.png",
        ] {
            let (dir, ..) = tree(&[("/mark.png", source)]);
            assert!(why(dir.path()).starts_with("mark: "), "{source}");
        }

        let outside = tempfile::tempdir().unwrap();
        let kept = testing::put(outside.path(), "kept", "outside");
        for link in ["mark.png", "b/logo.bmp", "b/logo.bmp.json"] {
            let (dir, ..) = tree(&[]);
            let (root, logo) = (dir.path(), dir.path().join("b/logo.bmp"));
            write_oem_logo_projection(root).unwrap();
            let before = fs::read(&logo).unwrap();
            fs::remove_file(root.join(link)).unwrap();
            symlink(&kept, root.join(link)).unwrap();
            let write = write_oem_logo_projection(root).unwrap_err().to_string();
            assert_eq!(write, why(root));
            assert!(write.ends_with("path resolves outside its tree/payload root"));
            assert_eq!(fs::read(&kept).unwrap(), b"outside");
            assert!(link == "b/logo.bmp" || fs::read(&logo).unwrap() == before);
        }

        let (dir, ..) = tree(&[]);
        let (root, logo) = (dir.path(), dir.path().join("b/logo.bmp"));
        let trap = root.join("b/logo.bmp.tmp");
        symlink(&kept, &trap).unwrap();
        write_oem_logo_projection(root).unwrap();
        assert!(check_oem_logo_projection(root).unwrap().is_empty() && trap.is_symlink());
        assert_eq!(fs::read(&kept).unwrap(), b"outside");
        // One bit names the bitmap alone; a new colour makes both files stale.
        let mut data = fs::read(&logo).unwrap();
        data[200] ^= 1;
        fs::write(&logo, data).unwrap();
        let bad = check_oem_logo_projection(root).unwrap();
        assert!(bad.len() == 1 && bad[0].starts_with("b/logo.bmp: sha256 "));
        write_oem_logo_projection(root).unwrap();
        testing::edit(root, "usr/share/mios/mios.toml", &[("#282262", "#010203")]);
        assert_eq!(check_oem_logo_projection(root).unwrap().len(), 2);
        // A target that cannot be replaced stays, and no temporary file does.
        fs::remove_file(&logo).unwrap();
        testing::put(root, "b/logo.bmp/x", "original");
        assert!(write_oem_logo_projection(root).is_err());
        assert_eq!(fs::read(logo.join("x")).unwrap(), b"original");
        assert_eq!(fs::read_dir(root.join("b")).unwrap().count(), 3);
    }

    #[test]
    fn the_shipped_identity_follows_the_settings() {
        let (merged, doc) = testing::live();
        let set = |key: &str| merged.at(key).unwrap();
        let idn = &doc["identity"];
        let rows = doc["registry"].rows();
        let row = |owner: &str| {
            let owner = format!("identity.{owner}");
            let found = rows.iter().find(|row| row["owner"].text() == owner);
            found.unwrap_or_else(|| panic!("no {owner}"))
        };
        let data = |owner: &str| row(owner)["data"].clone();
        let small = |value: &Value| value.text().to_lowercase();

        assert_eq!(idn["accent"], *set("colors.accent"));
        // What Windows derives from WindowColor at the first sign-in is not pinned.
        let accents = rows.iter().map(|row| row["owner"].text());
        let accents = accents.filter_map(|owner| owner.strip_prefix("identity.accent."));
        let pinned = ["dwm_accent", "dwm_prevalence", "menu", "prevalence"];
        assert_eq!(accents.collect::<Vec<_>>(), pinned);

        let (cur, windows) = (&idn["cursor"], set("theme.cursor_windows"));
        assert_eq!(windows["channel"].text(), "latest");
        assert_eq!(
            (windows.get("asset_url"), windows.get("asset_sha256")),
            (None, None)
        );
        assert_eq!(cur["repo"], *set("theme.cursor_linux.source_repo"));
        assert!(!Regex::new(r"\d+\.\d+")
            .unwrap()
            .is_match(cur["asset"].text()));
        let theme = set("theme.cursor_linux.theme").text();
        assert!(cur["scheme_name"].text().starts_with(theme));
        assert_eq!(row("cursor.scheme_name")["name"].text(), "");
        assert_eq!(data("cursor.scheme_name"), cur["scheme_name"]);
        assert_eq!(
            data("cursor.scheme_source"),
            Value::Int(SCHEME_SOURCE_SYSTEM)
        );
        let live = |file: &Value| format!(r"C:\Windows\{}\{file}", cur["install_dir"]);
        for (role, file) in cur["roles"].as_dict().unwrap().items() {
            assert_eq!(data(&format!("cursor.role.{role}")).text(), live(file));
        }
        let files: Vec<_> = cur["scheme_files"].rows().iter().map(live).collect();
        assert_eq!(data("cursor.system_scheme").text(), files.join(","));

        let font = &idn["font"];
        let archive = vendored_member(&testing::repo(), font["archive"].text()).unwrap();
        let fonts = font_members(font["family"].text(), &archive).unwrap();
        assert!(!fonts.is_empty() && font["files"].rows() == fonts);
        for font in &fonts {
            assert!(is(r".*\.(otf|ttf)", font["file"].text()), "{}", font.repr());
            let row = row(&format!("font.{}", font["file"]));
            assert_eq!(
                (&row["name"], &row["data"]),
                (&font["registry_name"], &font["file"])
            );
        }

        let (look, mode) = (&idn["theme"], set("theme.mode"));
        let light = mode.text() == "light";
        assert_eq!(look["name"], *set("theme.windows.theme_name"));
        assert_eq!(look["mode"], *mode);
        assert_eq!(look["uwp_apps_use_light_theme"], Value::Bool(light));
        assert_eq!(look["transparency"], *set("theme.windows.transparency"));
        for (owner, on) in [
            ("theme.apps_light", light),
            ("theme.system_light", light),
            ("theme.transparency", look["transparency"].truthy()),
        ] {
            assert_eq!(data(owner), Value::Int(on.into()), "{owner}");
        }
        let ground = &look["background"];
        let bg = rgb(ground["color"].text(), "bg").unwrap();
        assert_eq!(small(&ground["color"]), small(set("colors.bg")));
        assert!(small(&ground["unattend"]).starts_with(r"%windir%\web\"));
        let made = solid_bmp(bg, BACKGROUND_PX);
        assert_eq!(ground["sha256"].text(), sha256_bytes(&made));
        assert_eq!(ground["size"], Value::Int(made.len() as i64));
        assert_eq!(
            (&made[..2], &made[18..30]),
            (&b"BM"[..], &[64, 0, 0, 0, 64, 0, 0, 0, 1, 0, 24, 0][..])
        );
        assert_eq!(made[54..57], [bg[2], bg[1], bg[0]]);

        for (value, name) in OEM_VALUES {
            let (row, want) = (
                row(&format!("oem.{name}")),
                set(&format!("branding.oem_{name}")),
            );
            let place = [&row["hive"], &row["key"], &row["name"]].map(Value::text);
            assert_eq!(place, ["SOFTWARE", OEM_KEY, value]);
            assert_eq!((&row["data"], &idn["oem"][value]), (want, want));
        }
        let logo = &idn["oem_logo"];
        assert_eq!(logo["live"], *set("branding.oem_logo"));
        assert_eq!(logo["source"], *set("desktop.portal.gecko.icon_source"));
        assert_eq!(
            logo["path"].text(),
            logo["live"].text()[3..].replace('\\', "/")
        );
        assert!(small(&logo["path"]).starts_with("windows/"));
        assert_eq!(
            (&logo["px"], small(&logo["background"])),
            (&Value::Int(120), small(set("colors.bg")))
        );
        let mark = fs::read(testing::repo().join(logo["source"].text())).unwrap();
        assert_eq!(logo["source_sha256"].text(), sha256_bytes(&mark));
        let made = oem_logo_bmp(&mark, OEM_LOGO_PX, bg).unwrap();
        assert_eq!(logo["sha256"].text(), sha256_bytes(&made));
        assert_eq!(logo["size"], Value::Int(made.len() as i64));
        assert_eq!(made[18..30], [120, 0, 0, 0, 120, 0, 0, 0, 1, 0, 32, 0]);
        assert!(made[54..].chunks(4).all(|pixel| pixel[3] == 255));
        let row = row("oem.logo");
        let place = ["hive", "key", "name", "type"].map(|key| row[key].text());
        assert_eq!(place, ["SOFTWARE", OEM_KEY, "Logo", "REG_SZ"]);
        assert_eq!(row["data"], logo["live"]);

        // The Windows bootstrap stages the same bitmap as the image.
        let dir = tempfile::tempdir().unwrap();
        for rel in ["usr/share/mios/mios.toml", logo["source"].text()] {
            testing::put(
                dir.path(),
                rel,
                fs::read(testing::repo().join(rel)).unwrap(),
            );
        }
        let path = set("windows.xbox.identity.oem_logo_projection").text();
        fs::create_dir_all(dir.path().join(path).parent().unwrap()).unwrap();
        let written = write_oem_logo_projection(dir.path()).unwrap();
        assert_eq!(written, [path.to_owned(), format!("{path}.json")]);
        assert_eq!(fs::read(dir.path().join(path)).unwrap(), made);
        let sidecar = fs::read_to_string(dir.path().join(&written[1])).unwrap();
        let sidecar = Value::parse_json(&sidecar).unwrap();
        for key in [
            "sha256",
            "size",
            "px",
            "background",
            "source",
            "source_sha256",
        ] {
            assert_eq!(sidecar[key], logo[key], "{key}");
        }

        let mut bad = merged.clone();
        testing::set(&mut bad, "colors.accent", "blue");
        let error = testing::render(&bad, None).unwrap_err().to_string();
        assert!(error.contains("#RRGGBB"), "{error}");
    }

    #[test]
    fn a_planted_drift_is_named_by_the_gate_and_the_probe() {
        const PART: &[&str] = &["identity."];
        let case = testing::Case::live_payload();
        let idn = &case.doc["identity"];
        let (font, theme, logo) = (&idn["font"], &idn["theme"], &idn["oem_logo"]);
        let otf = &font["files"].rows()[0];
        let cur = &idn["cursor"]["scheme_files"].rows()[0];
        let part = case.part(PART);
        let known = |id: &str| part.iter().any(|item| item["id"].text() == id);
        for file in idn["cursor"]["scheme_files"].rows() {
            assert!(known(&format!("identity.cursor.{file}")));
        }
        for font in font["files"].rows() {
            assert!(known(&format!("identity.font.{}", font["file"])));
        }

        let files = [
            format!("{}/{}", font["dest_dir"], otf["file"]),
            format!("{}/{cur}", idn["cursor"]["dest_dir"]),
            theme["background"]["path"].to_string(),
            logo["path"].to_string(),
        ];
        const REG: &str = "ProgramData/MiOS/xbox-registry.reg";
        const ANSWER: &str = "autounattend.xml";
        let line = |name: &Value, value: &Value| {
            format!("\"{name}\"=\"{}\"\r\n", value.text().replace('\\', r"\\"))
        };
        let gone = case.copy();
        for file in &files {
            fs::remove_file(gone.join(file)).unwrap();
        }
        for line in [
            format!("@=\"{}\"\r\n", idn["cursor"]["scheme_name"]),
            line(&otf["registry_name"], &otf["file"]),
            line(&"Manufacturer".into(), &idn["oem"]["Manufacturer"]),
            line(&"Logo".into(), &logo["live"]),
        ] {
            testing::edit(&gone, REG, &[(&line, "")]);
        }
        let answer = fs::read_to_string(gone.join(ANSWER)).unwrap();
        let (above, below) = answer.split_once("<Themes>").unwrap();
        let below = below.split_once("</Themes>").unwrap().1;
        fs::write(gone.join(ANSWER), format!("{above}{below}")).unwrap();
        let file_ids = [
            format!("identity.font.{}", otf["file"]),
            format!("identity.cursor.{cur}"),
            "identity.theme.background".into(),
            "identity.oem_logo".into(),
        ];
        let value_ids = [
            "reg.identity.cursor.scheme_name".into(),
            format!("reg.identity.font.{}", otf["file"]),
            "reg.identity.oem.manufacturer".into(),
            "reg.identity.oem.logo".into(),
        ];
        let sorted = |kind: &str, ids: &[&str]| {
            let mut ids: Vec<_> = ids.iter().map(|id| format!("{kind}:{id}")).collect();
            ids.sort();
            ids
        };
        let ids = file_ids.iter().chain(&value_ids).map(String::as_str);
        let ids: Vec<_> = ids.collect();
        let missing = [&ids[..], &["identity.theme"]].concat();
        assert_eq!(case.found(&gone, PART), sorted("missing", &missing));

        let light = i32::from(theme["mode"].text() == "light");
        let other = case.copy();
        for file in [&files[0], &files[3]] {
            let data = [fs::read(other.join(file)).unwrap(), vec![0]].concat();
            fs::write(other.join(file), data).unwrap();
        }
        let accent = |colour: i64| format!("\"AccentColor\"=dword:{colour:08x}");
        let system = |light: i32| format!("\"SystemUsesLightTheme\"=dword:{light:08x}");
        let edits = [
            (
                accent(idn["accent_abgr"].as_int().unwrap()),
                accent(0xff000000),
            ),
            (system(light), system(1 - light)),
        ];
        testing::edit(
            &other,
            REG,
            &edits.each_ref().map(|(a, b)| (&a[..], &b[..])),
        );
        let apps = |light: bool| format!("<UWPAppsUseLightTheme>{light}<");
        let edits = [
            (
                format!("<WindowColor>{}<", theme["window_color"]),
                "<WindowColor>0xff0078d7<".into(),
            ),
            (
                format!("<ThemeName>{}<", theme["name"]),
                "<ThemeName>Windows<".into(),
            ),
            (apps(light == 1), apps(light != 1)),
        ];
        testing::edit(
            &other,
            ANSWER,
            &edits.each_ref().map(|(a, b)| (&a[..], &b[..])),
        );
        let changed = [
            &file_ids[0],
            "identity.oem_logo",
            "reg.identity.accent.dwm_accent",
            "reg.identity.theme.system_light",
        ];
        let named = ["WindowColor", "ThemeName", "UWPAppsUseLightTheme"];
        let named = named.map(|name| format!("identity.theme.{name}"));
        let all: Vec<_> = changed
            .into_iter()
            .chain(named.iter().map(String::as_str))
            .collect();
        assert_eq!(case.found(&other, PART), sorted("off-spec", &all));

        // The same drift on a running guest, which has no answer file.
        let judge = |seen: &[(&str, Value)]| {
            let (rows, found) = case.guest(PART, seen);
            let theme = rows.iter().find(|row| row["id"].text() == "identity.theme");
            assert_eq!(theme.unwrap()["status"].text(), "skipped");
            let mut found: Vec<_> = found.into_iter().map(|finding| finding.id).collect();
            found.sort();
            (rows, found)
        };
        let (rows, found) = judge(&[]);
        assert_eq!(found, [""; 0]);
        for id in ids.iter().chain(&changed[2..]) {
            let row = rows.iter().find(|row| row["id"].text() == *id);
            assert_eq!(row.unwrap()["status"].text(), "pass", "{id}");
        }
        for id in ["apps_light", "transparency"] {
            assert!(known(&format!("reg.identity.theme.{id}")));
        }
        for id in ["model", "support_url", "support_hours"] {
            assert!(known(&format!("reg.identity.oem.{id}")));
        }
        let absent = ids.iter().map(|id| (*id, dict! {"present" => false}));
        let absent: Vec<_> = absent.collect();
        assert_eq!(judge(&absent).1, sorted("missing", &ids));
        let hash = || dict! {"present" => true, "sha256" => "0".repeat(64)};
        let is =
            |kind: &str, value: Value| dict! {"present" => true, "type" => kind, "value" => value};
        let seen = [
            (changed[0], hash()),
            (changed[1], hash()),
            (changed[2], is("dword", 0xff000000_u32.into())),
            (changed[3], is("dword", (1 - light).into())),
            (
                "reg.identity.oem.logo",
                is("sz", r"C:\Windows\OEM\logo.bmp".into()),
            ),
        ];
        let ids = seen.each_ref().map(|row| row.0);
        assert_eq!(judge(&seen).1, sorted("off-spec", &ids));
    }

    #[test]
    fn the_guest_hashes_a_pinned_file() {
        if !testing::have(&["pwsh"]) {
            return;
        }
        let case = testing::Case::live_payload();
        let script = "usr/share/mios/windows/xbox/mios-xbox-probe.ps1";
        let script = fs::read_to_string(testing::repo().join(script)).unwrap();
        let lines = script
            .lines()
            .skip_while(|line| line.trim() != "'file_hash' {");
        let mut branch: Vec<_> = lines.collect();
        let indent = &branch[0][..branch[0].find('\'').unwrap()];
        let end = branch
            .iter()
            .position(|line| *line == format!("{indent}}}"));
        branch.truncate(end.unwrap() + 1);

        let font = &case.doc["identity"]["font"];
        let id = format!("identity.font.{}", font["files"].rows()[0]["file"]);
        let mut part = case.part(&["identity.font."]);
        let item = testing::item_mut(&mut part, &id).clone();
        let mut absent = item.clone();
        testing::set(&mut absent, "id", "absent");
        testing::set(
            &mut absent,
            "path",
            format!("{}/absent.otf", font["dest_dir"]),
        );
        let dir = case.scratch();
        testing::put(
            &dir,
            item["path"].text(),
            fs::read(case.good.join(item["path"].text())).unwrap(),
        );
        let ask = dict! {"items" => vec![item.clone(), absent]};
        let ask = testing::put_json(&dir, "ask.json", &ask);
        let said = testing::pwsh(
            &dir,
            &format!(
                "$ErrorActionPreference = 'Stop'\n$env:SystemDrive = '{}'\n$obsMap = [ordered]@{{}}\n\
                 $req = Get-Content -LiteralPath '{}' -Raw | ConvertFrom-Json\n\
                 foreach ($it in @($req.items)) {{\n$id = [string]$it.id\nswitch ([string]$it.kind) {{\n{}\n}}\n}}\n\
                 $obsMap | ConvertTo-Json -Depth 4 -Compress\n",
                dir.display(),
                ask.display(),
                branch.join("\n")
            ),
        );
        let seen = dict! {
            id.as_str() => dict! {"present" => true, "sha256" => &item["sha256"]},
            "absent" => dict! {"present" => false},
        };
        assert_eq!(Value::parse_json(&said).unwrap(), seen);
    }
}
