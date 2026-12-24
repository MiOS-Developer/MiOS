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
            let value = resolve_ref(&merged, &path, key.text(), false).unwrap();
            (path, value)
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
        assert_eq!(
            sha256_bytes(&solid_bmp([1, 2, 3], 64)),
            "fc494c6476b0a76bd829b7f2f53f567f4bb8b7bb81a9f2272759413bad338bdd"
        );
    }

    #[test]
    fn a_png_it_cannot_read_is_refused() {
        let why = |data: &[u8]| png_rgba(data).unwrap_err();
        let good = png(4, 4);
        assert_eq!(why(b"BM"), "not a PNG file");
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
        assert!(oem_logo_bmp(&good, 5, [0; 3])
            .unwrap_err()
            .contains("at least 5x5"));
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
        assert_eq!(record["accent_abgr"], Value::Int(4286529562));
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

    #[test]
    fn a_setting_windows_would_not_honour_is_refused_by_its_key() {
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
        ] {
            let (dir, x, resolved) = tree(&[(from, to)]);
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
}
