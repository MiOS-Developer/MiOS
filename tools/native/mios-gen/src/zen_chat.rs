// AI-hint: Verify and stage one private Flatpak browser cohort with exact chat-provider metadata; no deployment, profile, permission or security preference changes.
// AI-related: usr/share/mios/mios.toml [browser.zen.chat_metadata], usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, main.rs application-exec

use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn relative(path: &str) -> Result<&Path, String> {
    let value = Path::new(path);
    if path.is_empty()
        || path.contains(['\\', '\n', '\r', '\0'])
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !value
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err("unsafe browser resource path".into());
    }
    Ok(value)
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, String> {
    let end = at.checked_add(2).ok_or("ZIP offset overflow")?;
    Ok(u16::from_le_bytes(
        data.get(at..end)
            .ok_or("truncated ZIP")?
            .try_into()
            .unwrap(),
    ))
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, String> {
    let end = at.checked_add(4).ok_or("ZIP offset overflow")?;
    Ok(u32::from_le_bytes(
        data.get(at..end)
            .ok_or("truncated ZIP")?
            .try_into()
            .unwrap(),
    ))
}

fn put16(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(data: &mut [u8], at: usize, value: usize) -> Result<(), String> {
    let value = u32::try_from(value).map_err(|_| "ZIP64 is unsupported")?;
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn extras(bytes: &[u8]) -> Result<(), String> {
    let mut at = 0;
    while at < bytes.len() {
        let kind = u16_at(bytes, at)?;
        let size = usize::from(u16_at(bytes, at + 2)?);
        if kind == 1 {
            return Err("ZIP64 is unsupported".into());
        }
        at = at.checked_add(4 + size).ok_or("ZIP extra overflow")?;
        if at > bytes.len() {
            return Err("truncated ZIP extra".into());
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct ZipEntry {
    name: String,
    central: Vec<u8>,
    local: Range<usize>,
    data: Range<usize>,
    method: u16,
    crc: u32,
    size: usize,
}

#[derive(Debug)]
struct Archive {
    entries: Vec<ZipEntry>,
    end: Vec<u8>,
}

impl Archive {
    fn parse(bytes: &[u8], max_bytes: usize) -> Result<Self, String> {
        if bytes.len() < 22 || bytes.len() > max_bytes {
            return Err("browser archive exceeds its declared bounds".into());
        }
        let earliest = bytes.len().saturating_sub(22 + usize::from(u16::MAX));
        let end = (earliest..=bytes.len() - 22)
            .rev()
            .find(|at| {
                bytes.get(*at..*at + 4) == Some(b"PK\x05\x06")
                    && u16_at(bytes, *at + 20)
                        .is_ok_and(|n| *at + 22 + usize::from(n) == bytes.len())
            })
            .ok_or("ZIP end record unavailable")?;
        let count = u16_at(bytes, end + 10)?;
        let directory_len = u32_at(bytes, end + 12)?;
        let directory_at = u32_at(bytes, end + 16)?;
        if count == u16::MAX || directory_len == u32::MAX || directory_at == u32::MAX {
            return Err("ZIP64 is unsupported".into());
        }
        if u16_at(bytes, end + 4)? != 0
            || u16_at(bytes, end + 6)? != 0
            || u16_at(bytes, end + 8)? != count
            || count == 0
        {
            return Err("multi-disk or empty ZIP is unsupported".into());
        }
        let directory = directory_at as usize
            ..(directory_at as usize)
                .checked_add(directory_len as usize)
                .ok_or("ZIP directory overflow")?;
        if directory.end > end {
            return Err("ZIP directory overlaps its end record".into());
        }
        let mut at = directory.start;
        let mut entries = Vec::with_capacity(usize::from(count));
        let mut names = HashSet::new();
        for _ in 0..count {
            if u32_at(bytes, at)? != 0x0201_4b50 {
                return Err("invalid ZIP central directory".into());
            }
            let flags = u16_at(bytes, at + 8)?;
            let method = u16_at(bytes, at + 10)?;
            let crc = u32_at(bytes, at + 16)?;
            let compressed = u32_at(bytes, at + 20)?;
            let size = u32_at(bytes, at + 24)?;
            let name_len = usize::from(u16_at(bytes, at + 28)?);
            let extra_len = usize::from(u16_at(bytes, at + 30)?);
            let comment_len = usize::from(u16_at(bytes, at + 32)?);
            let local_at = u32_at(bytes, at + 42)?;
            if [compressed, size, local_at].contains(&u32::MAX) {
                return Err("ZIP64 is unsupported".into());
            }
            if flags & 1 != 0 || ![0, 8].contains(&method) || u16_at(bytes, at + 34)? != 0 {
                return Err("encrypted or unsupported ZIP member".into());
            }
            let entry_end = at
                .checked_add(46 + name_len + extra_len + comment_len)
                .ok_or("ZIP entry overflow")?;
            if entry_end > directory.end {
                return Err("truncated ZIP directory member".into());
            }
            let name_bytes = &bytes[at + 46..at + 46 + name_len];
            let name = std::str::from_utf8(name_bytes)
                .map_err(|_| "non-UTF8 ZIP member")?
                .to_owned();
            relative(name.strip_suffix('/').unwrap_or(&name))?;
            if !names.insert(name.clone()) {
                return Err("duplicate ZIP member".into());
            }
            extras(&bytes[at + 46 + name_len..at + 46 + name_len + extra_len])?;
            let local_at = local_at as usize;
            if u32_at(bytes, local_at)? != 0x0403_4b50
                || u16_at(bytes, local_at + 6)? != flags
                || u16_at(bytes, local_at + 8)? != method
            {
                return Err("ZIP local/central header mismatch".into());
            }
            let local_name = usize::from(u16_at(bytes, local_at + 26)?);
            let local_extra = usize::from(u16_at(bytes, local_at + 28)?);
            let data_at = local_at
                .checked_add(30 + local_name + local_extra)
                .ok_or("ZIP local overflow")?;
            if bytes.get(local_at + 30..local_at + 30 + local_name) != Some(name_bytes)
                || data_at > end
            {
                return Err("ZIP local name mismatch".into());
            }
            extras(&bytes[local_at + 30 + local_name..data_at])?;
            let data_end = data_at
                .checked_add(compressed as usize)
                .ok_or("ZIP data overflow")?;
            let mut local_end = data_end;
            if flags & 8 != 0 {
                let descriptor = if u32_at(bytes, data_end)? == 0x0807_4b50 {
                    data_end + 4
                } else {
                    data_end
                };
                if u32_at(bytes, descriptor)? != crc
                    || u32_at(bytes, descriptor + 4)? != compressed
                    || u32_at(bytes, descriptor + 8)? != size
                {
                    return Err("ZIP data descriptor mismatch".into());
                }
                local_end = descriptor + 12;
            } else if u32_at(bytes, local_at + 14)? != crc
                || u32_at(bytes, local_at + 18)? != compressed
                || u32_at(bytes, local_at + 22)? != size
            {
                return Err("ZIP local size mismatch".into());
            }
            if local_end > end || (local_at < directory.end && directory.start < local_end) {
                return Err("ZIP data overlaps directory or end record".into());
            }
            entries.push(ZipEntry {
                name,
                central: bytes[at..entry_end].to_vec(),
                local: local_at..local_end,
                data: data_at..data_end,
                method,
                crc,
                size: size as usize,
            });
            at = entry_end;
        }
        if at != directory.end {
            return Err("unclaimed ZIP directory bytes".into());
        }
        let mut ranges: Vec<_> = entries.iter().map(|entry| entry.local.clone()).collect();
        ranges.sort_by_key(|range| range.start);
        if ranges.windows(2).any(|pair| pair[0].end > pair[1].start) {
            return Err("overlapping ZIP members".into());
        }
        Ok(Self {
            entries,
            end: bytes[end..].to_vec(),
        })
    }

    fn member(&self, bytes: &[u8], name: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .ok_or("chat module is absent")?;
        if entry.size > max_bytes {
            return Err("chat module exceeds its declared bounds".into());
        }
        let mut body = Vec::new();
        if entry.method == 0 {
            if entry.data.len() != entry.size {
                return Err("stored module size mismatch".into());
            }
            body.extend_from_slice(&bytes[entry.data.clone()]);
        } else {
            let mut decoder = DeflateDecoder::new(&bytes[entry.data.clone()]);
            decoder
                .by_ref()
                .take(max_bytes as u64 + 1)
                .read_to_end(&mut body)
                .map_err(|_| "invalid chat module deflate")?;
            if decoder.total_in() != entry.data.len() as u64 {
                return Err("unclaimed compressed module data".into());
            }
        }
        if body.len() != entry.size || body.len() > max_bytes || crc32(&body) != entry.crc {
            return Err("chat module integrity mismatch".into());
        }
        Ok(body)
    }

    fn replace(
        &self,
        bytes: &[u8],
        name: &str,
        body: &[u8],
        max_bytes: usize,
    ) -> Result<Vec<u8>, String> {
        let mut output = Vec::new();
        let mut central: Vec<Vec<u8>> = self
            .entries
            .iter()
            .map(|entry| entry.central.clone())
            .collect();
        let mut order: Vec<_> = (0..self.entries.len()).collect();
        order.sort_by_key(|index| self.entries[*index].local.start);
        let mut changed = 0;
        for index in order {
            let entry = &self.entries[index];
            put32(&mut central[index], 42, output.len())?;
            if entry.name == name {
                changed += 1;
                let mut local = bytes[entry.local.start..entry.data.start].to_vec();
                let crc = crc32(body);
                let flags = u16_at(&local, 6)? & !0x0e;
                put16(&mut local, 6, flags);
                put16(&mut local, 8, 0);
                put32(&mut local, 14, crc as usize)?;
                put32(&mut local, 18, body.len())?;
                put32(&mut local, 22, body.len())?;
                output.extend(local);
                output.extend_from_slice(body);
                let flags = u16_at(&central[index], 8)? & !0x0e;
                put16(&mut central[index], 8, flags);
                put16(&mut central[index], 10, 0);
                put32(&mut central[index], 16, crc as usize)?;
                put32(&mut central[index], 20, body.len())?;
                put32(&mut central[index], 24, body.len())?;
            } else {
                output.extend_from_slice(&bytes[entry.local.clone()]);
            }
        }
        if changed != 1 {
            return Err("chat patch must change exactly one member".into());
        }
        let directory_at = output.len();
        for record in central {
            output.extend(record);
        }
        let mut end = self.end.clone();
        put32(&mut end, 12, output.len() - directory_at)?;
        put32(&mut end, 16, directory_at)?;
        output.extend(end);
        let checked = Self::parse(&output, max_bytes)?;
        if checked.entries.len() != self.entries.len() {
            return Err("chat patch changed the ZIP catalogue".into());
        }
        for entry in &self.entries {
            let after = checked
                .entries
                .iter()
                .find(|item| item.name == entry.name)
                .ok_or("ZIP member disappeared")?;
            if entry.name != name && bytes[entry.data.clone()] != output[after.data.clone()] {
                return Err("chat patch changed an unrelated member".into());
            }
        }
        Ok(output)
    }
}

struct Policy {
    app: String,
    launcher: String,
    launcher_file: String,
    app_dir: String,
    binary: String,
    archive: String,
    member: String,
    cache_dir: String,
    max_archive: usize,
    max_member: usize,
    max_app: u64,
    max_cache: u64,
    max_files: usize,
}

fn table<'a>(value: &'a toml::Value, keys: &[&str]) -> Option<&'a toml::value::Table> {
    let mut at = value;
    for key in keys {
        at = at.get(key)?;
    }
    at.as_table()
}

impl Policy {
    fn parse(doc: &toml::Value) -> Result<Option<Self>, String> {
        let Some(zen) = table(doc, &["browser", "zen"]) else {
            return Ok(None);
        };
        let Some(config) = zen.get("chat_metadata").and_then(toml::Value::as_table) else {
            return Ok(None);
        };
        match config.get("enabled").and_then(toml::Value::as_bool) {
            Some(false) => return Ok(None),
            Some(true) => {}
            None => return Err("browser.zen.chat_metadata.enabled must be a boolean".into()),
        }
        let text = |key: &str| -> Result<String, String> {
            let value = config
                .get(key)
                .and_then(toml::Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("browser.zen.chat_metadata.{key} is required"))?;
            relative(value)?;
            Ok(value.to_owned())
        };
        let count = |key: &str, unit: u64, max: u64| -> Result<u64, String> {
            let value = config
                .get(key)
                .and_then(toml::Value::as_integer)
                .and_then(|n| u64::try_from(n).ok())
                .filter(|n| *n > 0 && *n <= max)
                .ok_or_else(|| format!("browser.zen.chat_metadata.{key} is outside its bounds"))?;
            value
                .checked_mul(unit)
                .ok_or_else(|| "browser cache bound overflow".into())
        };
        let app = zen
            .get("flatpak")
            .and_then(toml::Value::as_str)
            .ok_or("browser.zen.flatpak is required")?;
        if app.len() > 255
            || app.split('.').count() < 3
            || app.split('.').any(str::is_empty)
            || !app
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err("invalid browser Flatpak ID".into());
        }
        let policy = Self {
            app: app.to_owned(),
            launcher: text("launcher")?,
            launcher_file: text("launcher_file")?,
            app_dir: text("app_dir")?,
            binary: text("binary")?,
            archive: text("archive")?,
            member: text("member")?,
            cache_dir: text("cache_subdir")?,
            max_archive: count("max_archive_mib", 1 << 20, 512)? as usize,
            max_member: count("max_member_kib", 1 << 10, 4096)? as usize,
            max_app: count("max_app_mib", 1 << 20, 8192)?,
            max_cache: count("max_cache_mib", 1 << 20, 32768)?,
            max_files: count("max_files", 1, 65534)? as usize,
        };
        if Path::new(&policy.cache_dir).components().count() != 1
            || policy.max_cache < policy.max_app
        {
            return Err("invalid private browser cache policy".into());
        }
        Ok(Some(policy))
    }
}

fn endpoint_identity(value: &str) -> Result<String, String> {
    // Only the exact configured MiOS web endpoint is patched. No arbitrary
    // provider is renamed, and no browser/model credential enters the receipt.
    let valid = regex::Regex::new(
        r"^(https?)://(?:localhost|127\.0\.0\.1|\[::1\])(?::([0-9]{1,5}))?(/[^\s?#@]*)?$",
    )
    .map_err(|e| e.to_string())?;
    let matched = valid
        .captures(value)
        .ok_or("chat metadata endpoint is not a local web URL")?;
    let scheme = &matched[1];
    let port = matched
        .get(2)
        .map(|m| m.as_str().parse::<u16>())
        .transpose()
        .map_err(|_| "invalid chat metadata endpoint port")?
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    if port == 0 {
        return Err("invalid chat metadata endpoint port".into());
    }
    let path = matched
        .get(3)
        .map(|m| m.as_str())
        .unwrap_or("")
        .trim_end_matches('/');
    Ok(format!("{scheme}://localhost:{port}{path}"))
}

fn metadata_block(root: &Path, url: &str, name: &str) -> Result<(String, String), String> {
    let path = root.join("usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl");
    let source = fs::read_to_string(path).map_err(|_| "chat metadata template is unavailable")?;
    if source.len() > (1 << 20) || name.is_empty() || name.chars().any(char::is_control) {
        return Err("chat metadata template/name exceeds its bounds".into());
    }
    let start = source
        .find("function ensureMiOSChatProvider() {\n")
        .ok_or("chat metadata template marker is absent")?;
    let end = source[start..]
        .find("\n}\n")
        .ok_or("chat metadata template is incomplete")?
        + start
        + 3;
    let body = &source[start..end];
    let import = "    const { GenAI } = ChromeUtils.importESModule(\"moz-src:///browser/components/genai/GenAI.sys.mjs\");\n";
    if body.matches(import).count() != 1 {
        return Err("chat metadata template API changed".into());
    }
    // Run in the existing GenAI module's own realm; do not enable privileged
    // autoconfig or change any content sandbox, policy or signature preference.
    let body = body
        .replace(import, "")
        .replace("Cu.reportError(", "console.error(");
    let block = format!("\n/* MiOS native chat provider metadata */\n{{\nconst miosChatUrl = {};\nconst miosChatName = {};\n{body}\nensureMiOSChatProvider();\n}}\n",
        serde_json::to_string(url).map_err(|e| e.to_string())?, serde_json::to_string(name).map_err(|e| e.to_string())?);
    Ok((block, digest(source.as_bytes())))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Resource {
    path: String,
    sha256: String,
    bytes: u64,
    mode: u32,
    link: Option<String>,
    directory: bool,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    schema_version: u8,
    app_id: String,
    deployment: String,
    source_launcher_sha256: String,
    source_tree_sha256: String,
    source_archive_sha256: String,
    patched_archive_sha256: String,
    member: String,
    source_member_sha256: String,
    patched_member_sha256: String,
    template_sha256: String,
    changed_members: u8,
    resources: Vec<Resource>,
}

fn resource_tree(path: &Path, policy: &Policy) -> Result<Vec<Resource>, String> {
    use std::os::unix::fs::PermissionsExt;
    let mut records = Vec::new();
    let mut bytes = 0_u64;
    for item in walkdir::WalkDir::new(path).follow_links(false) {
        let item = item.map_err(|_| "browser resource tree is unreadable")?;
        let name = item
            .path()
            .strip_prefix(path)
            .map_err(|_| "browser resource escaped its source")?
            .to_str()
            .ok_or("non-UTF8 browser path")?
            .to_owned();
        if !name.is_empty() {
            relative(&name)?;
        }
        let metadata = fs::symlink_metadata(item.path())
            .map_err(|_| "browser resource metadata unavailable")?;
        let mode = metadata.permissions().mode() & 0o777;
        let directory = metadata.is_dir();
        let (hash, size, link) = if directory {
            (digest(b""), 0, None)
        } else if metadata.file_type().is_symlink() {
            let target = fs::read_link(item.path()).map_err(|_| "browser link unavailable")?;
            let text = target.to_str().ok_or("non-UTF8 browser link")?.to_owned();
            (digest(text.as_bytes()), 0, Some(text))
        } else if metadata.is_file() {
            let mut file =
                fs::File::open(item.path()).map_err(|_| "browser resource unavailable")?;
            let mut hash = Sha256::new();
            let mut buffer = [0_u8; 65536];
            let mut size = 0_u64;
            loop {
                let n = file
                    .read(&mut buffer)
                    .map_err(|_| "browser resource read failed")?;
                if n == 0 {
                    break;
                }
                size = size.checked_add(n as u64).ok_or("browser size overflow")?;
                bytes = bytes.checked_add(n as u64).ok_or("browser size overflow")?;
                if bytes > policy.max_app {
                    return Err("browser application exceeds cache admission".into());
                }
                hash.update(&buffer[..n]);
            }
            if size != metadata.len() {
                return Err("browser resource changed during verification".into());
            }
            (format!("{:x}", hash.finalize()), size, None)
        } else {
            return Err("unsupported browser resource type".into());
        };
        records.push(Resource {
            path: name,
            sha256: hash,
            bytes: size,
            mode,
            link,
            directory,
        });
        if records.len() > policy.max_files {
            return Err("browser resource count exceeds its bound".into());
        }
    }
    records.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(records)
}

fn copy_resources(source: &Path, dest: &Path, records: &[Resource]) -> Result<(), String> {
    use std::os::unix::fs::{symlink, PermissionsExt};
    fs::create_dir(dest).map_err(|_| "private browser staging directory unavailable")?;
    for record in records {
        let path = if record.path.is_empty() && record.directory {
            Path::new("")
        } else {
            relative(&record.path)?
        };
        let target = dest.join(path);
        if record.directory {
            fs::create_dir_all(&target).map_err(|_| "browser staging directory unavailable")?;
            continue;
        }
        fs::create_dir_all(target.parent().ok_or("browser target parent missing")?)
            .map_err(|_| "browser staging parent unavailable")?;
        if let Some(link) = &record.link {
            symlink(link, target).map_err(|_| "browser resource link copy failed")?;
        } else {
            fs::copy(source.join(path), &target).map_err(|_| "browser resource copy failed")?;
            fs::set_permissions(target, fs::Permissions::from_mode(record.mode))
                .map_err(|_| "browser resource mode copy failed")?;
        }
    }
    // Keep staging writable until every child has been copied, then restore
    // upstream directory modes (including empty directories) from leaves up.
    for record in records.iter().rev().filter(|record| record.directory) {
        fs::set_permissions(
            dest.join(&record.path),
            fs::Permissions::from_mode(record.mode),
        )
        .map_err(|_| "browser directory mode copy failed")?;
    }
    Ok(())
}

fn write_private_archive(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .map_err(|_| "private browser archive metadata unavailable")?
        .permissions()
        .mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200))
        .map_err(|_| "private browser archive staging mode failed")?;
    let result =
        fs::write(path, bytes).map_err(|_| "private browser archive write failed".to_owned());
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|_| "private browser archive mode restore failed")?;
    result
}

fn read_manifest(cohort: &Path) -> Result<Manifest, String> {
    let path = cohort.join("manifest.json");
    let metadata = fs::symlink_metadata(&path).map_err(|_| "browser cohort receipt unavailable")?;
    if !metadata.is_file() || metadata.len() > (16 << 20) {
        return Err("browser cohort receipt is invalid".into());
    }
    serde_json::from_slice(&fs::read(path).map_err(|_| "browser cohort receipt unreadable")?)
        .map_err(|_| "browser cohort receipt does not parse".into())
}

fn verify_cohort(cohort: &Path, policy: &Policy, expected: &Manifest) -> Result<(), String> {
    let metadata = fs::symlink_metadata(cohort).map_err(|_| "browser cohort unavailable")?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("browser cohort is not a private directory".into());
    }
    let actual = read_manifest(cohort)?;
    if actual.schema_version != 1
        || actual.app_id != expected.app_id
        || actual.deployment != expected.deployment
        || actual.source_launcher_sha256 != expected.source_launcher_sha256
        || actual.source_tree_sha256 != expected.source_tree_sha256
        || actual.template_sha256 != expected.template_sha256
        || actual.source_archive_sha256 != expected.source_archive_sha256
        || actual.patched_archive_sha256 != expected.patched_archive_sha256
        || actual.member != expected.member
        || actual.source_member_sha256 != expected.source_member_sha256
        || actual.patched_member_sha256 != expected.patched_member_sha256
        || actual.changed_members != 1
        || actual.resources != expected.resources
        || resource_tree(&cohort.join("app"), policy)? != expected.resources
    {
        return Err("browser cohort content does not match its receipt".into());
    }
    Ok(())
}

fn flatpak_info(
    program: &str,
    selectors: &[String],
    app: &str,
    branch: Option<&str>,
    field: &str,
) -> Result<String, String> {
    let mut cmd = std::process::Command::new(program);
    cmd.arg("info").args(selectors).arg(field).arg(app);
    if let Some(branch) = branch {
        cmd.arg(branch);
    }
    let result = cmd
        .output()
        .map_err(|_| "Flatpak deployment query failed")?;
    if !result.status.success() {
        return Err("Flatpak deployment is unavailable".into());
    }
    let text =
        String::from_utf8(result.stdout).map_err(|_| "invalid Flatpak deployment response")?;
    if text.trim().is_empty() || text.trim().contains(['\n', '\r']) {
        return Err("ambiguous Flatpak deployment response".into());
    }
    Ok(text.trim().to_owned())
}

pub fn prepare_launch(
    root: &Path,
    doc: &toml::Value,
    args: &[String],
) -> Result<Vec<String>, String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if args.first().map(String::as_str) != Some("/usr/bin/flatpak")
        || args.get(1).map(String::as_str) != Some("run")
    {
        return Ok(args.to_vec());
    }
    let configured = table(doc, &["browser", "zen"])
        .and_then(|zen| zen.get("flatpak"))
        .and_then(toml::Value::as_str);
    if configured.is_none_or(|app| !args.iter().skip(2).any(|arg| arg == app)) {
        return Ok(args.to_vec());
    }
    let Some(policy) = Policy::parse(doc)? else {
        return Ok(args.to_vec());
    };
    let Some(app_at) = args
        .iter()
        .enumerate()
        .skip(2)
        .find_map(|(i, arg)| (arg == &policy.app).then_some(i))
    else {
        return Ok(args.to_vec());
    };
    let mut command_at = None;
    let mut selectors = Vec::new();
    let mut branch = None;
    for (i, arg) in args.iter().enumerate().take(app_at).skip(2) {
        if let Some(command) = arg.strip_prefix("--command=") {
            if command != policy.launcher {
                return Ok(args.to_vec());
            }
            command_at = Some(i);
        } else if let Some(value) = arg.strip_prefix("--branch=") {
            branch = Some(value);
        } else if arg.starts_with("--arch=")
            || arg.starts_with("--installation=")
            || ["--user", "--system"].contains(&arg.as_str())
        {
            selectors.push(arg.clone());
        } else if !["--file-forwarding", "--verbose", "-v"].contains(&arg.as_str()) {
            return Err("unsupported managed browser launch option".into());
        }
    }
    let exports = mios_resolver::resolve_env(Some(root)).map_err(|e| e.to_string())?;
    let setting = |key: &str| {
        exports
            .get(key)
            .filter(|v| !v.is_empty())
            .map(String::as_str)
            .ok_or_else(|| format!("{key} does not resolve for browser metadata"))
    };
    let url = setting("MIOS_BROWSER_AI_PROVIDER_URL")?;
    let expected_url = setting("MIOS_URLS_OPEN_WEBUI")?;
    if endpoint_identity(url).ok() != endpoint_identity(expected_url).ok()
        || endpoint_identity(url).is_err()
    {
        // An explicitly configured foreign provider remains the operator's own.
        return Ok(args.to_vec());
    }
    let (block, template_sha256) = metadata_block(root, url, setting("MIOS_AI_AGENT_MODEL")?)?;
    let deployment = flatpak_info(&args[0], &selectors, &policy.app, branch, "--show-commit")?;
    if deployment.len() != 64 || !deployment.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid Flatpak deployment commit".into());
    }
    let location = PathBuf::from(flatpak_info(
        &args[0],
        &selectors,
        &policy.app,
        branch,
        "--show-location",
    )?);
    if !location.is_absolute()
        || location.file_name().and_then(|s| s.to_str()) != Some(deployment.as_str())
        || !location
            .components()
            .any(|part| part.as_os_str() == policy.app.as_str())
    {
        return Err("Flatpak deployment identity does not match its location".into());
    }
    let source = location.join("files").join(relative(&policy.app_dir)?);
    let launcher_path = location
        .join("files")
        .join(relative(&policy.launcher_file)?);
    let launcher_meta = fs::symlink_metadata(&launcher_path)
        .map_err(|_| "upstream browser launcher unavailable")?;
    if !launcher_meta.is_file()
        || launcher_meta.file_type().is_symlink()
        || launcher_meta.len() > 16384
    {
        return Err("upstream browser launcher is unsupported".into());
    }
    let launcher =
        fs::read_to_string(&launcher_path).map_err(|_| "upstream browser launcher unreadable")?;
    let expected_launcher = format!(
        "#!/bin/bash\nexport TMPDIR=$XDG_CACHE_HOME/tmp\n\nexec /app/{}/{} --name {} \"$@\"\n",
        policy.app_dir, policy.binary, policy.app
    );
    if launcher != expected_launcher {
        return Err("upstream browser launcher semantics changed".into());
    }
    let source_metadata =
        fs::symlink_metadata(&source).map_err(|_| "browser application tree unavailable")?;
    if !source_metadata.is_dir() || source_metadata.file_type().is_symlink() {
        return Err("browser application tree is not a directory".into());
    }
    let original = resource_tree(&source, &policy)?;
    let archive_path = source.join(relative(&policy.archive)?);
    let archive_metadata =
        fs::symlink_metadata(&archive_path).map_err(|_| "browser archive unavailable")?;
    if !archive_metadata.is_file()
        || archive_metadata.file_type().is_symlink()
        || archive_metadata.len() > policy.max_archive as u64
    {
        return Err("browser archive exceeds its declared bounds".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(&archive_path)
        .map_err(|_| "browser archive unreadable")?
        .take(policy.max_archive as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "browser archive read failed")?;
    if original
        .iter()
        .find(|item| item.path == policy.archive)
        .is_none_or(|item| item.sha256 != digest(&bytes))
    {
        return Err("browser archive changed during verification".into());
    }
    let archive = Archive::parse(&bytes, policy.max_archive)?;
    let module = archive.member(&bytes, &policy.member, policy.max_member)?;
    let text = std::str::from_utf8(&module).map_err(|_| "chat module is not UTF8")?;
    if !(text.contains("export const GenAI") || text.contains("export var GenAI"))
        || !text.contains("chatProviders: new Map(")
        || !text.contains("get currentChatProviderInfo()")
        || text.contains("MiOS native chat provider metadata")
    {
        return Err("upstream chat metadata API is unsupported".into());
    }
    let patched_module = [module.as_slice(), block.as_bytes()].concat();
    if patched_module.len() > policy.max_member {
        return Err("patched chat module exceeds its bound".into());
    }
    let patched = archive.replace(&bytes, &policy.member, &patched_module, policy.max_archive)?;
    let tree_sha = digest(&serde_json::to_vec(&original).map_err(|e| e.to_string())?);
    let mut resources = original.clone();
    let record = resources
        .iter_mut()
        .find(|r| r.path == policy.archive && r.link.is_none())
        .ok_or("browser archive is not a regular owned resource")?;
    record.sha256 = digest(&patched);
    record.bytes = patched.len() as u64;
    let receipt = Manifest {
        schema_version: 1,
        app_id: policy.app.clone(),
        deployment: deployment.clone(),
        source_launcher_sha256: digest(launcher.as_bytes()),
        source_tree_sha256: tree_sha,
        source_archive_sha256: digest(&bytes),
        patched_archive_sha256: digest(&patched),
        member: policy.member.clone(),
        source_member_sha256: digest(&module),
        patched_member_sha256: digest(&patched_module),
        template_sha256,
        changed_members: 1,
        resources,
    };
    let receipt_bytes = serde_json::to_vec_pretty(&receipt).map_err(|e| e.to_string())?;
    let key = digest(&receipt_bytes);
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("browser home is unavailable")?;
    let app_cache = home.join(".var/app").join(&policy.app).join("cache");
    let cache = app_cache.join(relative(&policy.cache_dir)?);
    fs::create_dir_all(&cache).map_err(|_| "private browser cache unavailable")?;
    let metadata =
        fs::symlink_metadata(&cache).map_err(|_| "private browser cache metadata unavailable")?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
    {
        return Err("browser cache is not caller-owned".into());
    }
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700))
        .map_err(|_| "browser cache mode failed")?;
    let cohort = cache.join(key);
    if cohort.exists() {
        verify_cohort(&cohort, &policy, &receipt)?;
    } else {
        let usage = walkdir::WalkDir::new(&cache)
            .follow_links(false)
            .into_iter()
            .try_fold(0_u64, |sum, item| {
                let item = item.map_err(|_| "private cache inventory failed")?;
                let size = if item.file_type().is_file() {
                    item.metadata()
                        .map_err(|_| "private cache size unavailable")?
                        .len()
                } else {
                    0
                };
                sum.checked_add(size).ok_or("private cache size overflow")
            })?;
        let required = receipt
            .resources
            .iter()
            .map(|r| r.bytes)
            .try_fold(0_u64, |sum, n| {
                sum.checked_add(n).ok_or("browser cohort size overflow")
            })?;
        if usage
            .checked_add(required)
            .is_none_or(|n| n > policy.max_cache)
        {
            return Err(
                "private browser cache budget exhausted; existing cohorts preserved".into(),
            );
        }
        let free =
            rustix::fs::statvfs(&cache).map_err(|_| "browser cache disk admission unavailable")?;
        if free
            .f_bavail
            .checked_mul(free.f_frsize)
            .is_none_or(|n| n < required.saturating_add(64 << 20))
        {
            return Err("insufficient private browser cache disk headroom".into());
        }
        let stage = tempfile::Builder::new()
            .prefix("mios-chat-stage-")
            .tempdir_in(&cache)
            .map_err(|_| "private browser stage unavailable")?;
        copy_resources(&source, &stage.path().join("app"), &original)?;
        if resource_tree(&stage.path().join("app"), &policy)? != original {
            return Err("copied browser differs from upstream deployment".into());
        }
        let target = stage.path().join("app").join(relative(&policy.archive)?);
        write_private_archive(&target, &patched)?;
        let mut manifest = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(stage.path().join("manifest.json"))
            .map_err(|_| "browser cohort receipt write failed")?;
        manifest
            .write_all(&receipt_bytes)
            .and_then(|_| manifest.sync_all())
            .map_err(|_| "browser cohort receipt sync failed")?;
        verify_cohort(stage.path(), &policy, &receipt)?;
        if flatpak_info(&args[0], &selectors, &policy.app, branch, "--show-commit")? != deployment {
            return Err("Flatpak deployment changed during staging".into());
        }
        match fs::rename(stage.path(), &cohort) {
            Ok(()) => {}
            Err(_) if cohort.exists() => verify_cohort(&cohort, &policy, &receipt)?,
            Err(_) => return Err("browser cohort publication failed".into()),
        }
    }
    let binary = cohort.join("app").join(relative(&policy.binary)?);
    let metadata =
        fs::symlink_metadata(&binary).map_err(|_| "cohort browser executable missing")?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.permissions().mode() & 0o111 == 0
    {
        return Err("cohort browser executable is invalid".into());
    }
    let mut output = args.to_vec();
    let command = format!(
        "--command={}",
        binary.to_str().ok_or("non-UTF8 cohort executable")?
    );
    if let Some(index) = command_at {
        output[index] = command;
    } else {
        output.insert(app_at, command);
    }
    let app_at = output
        .iter()
        .position(|arg| arg == &policy.app)
        .ok_or("managed browser app disappeared")?;
    output.insert(
        app_at,
        format!(
            "--env=TMPDIR={}",
            app_cache
                .join("tmp")
                .to_str()
                .ok_or("non-UTF8 browser cache")?
        ),
    );
    // Preserve the verified upstream launcher's extra argument, including its
    // ordering before operator arguments and existing-window remoting identity.
    output.splice(app_at + 2..app_at + 2, ["--name".to_owned(), policy.app]);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> toml::Value {
        r#"[browser.zen]
flatpak="app.zen_browser.zen"
[browser.zen.chat_metadata]
enabled=true
launcher="launch-script.sh"
launcher_file="bin/launch-script.sh"
app_dir="zen"
binary="zen"
archive="omni.ja"
member="moz-src/browser/components/genai/GenAI.sys.mjs"
cache_subdir="mios-chat-provider"
max_archive_mib=128
max_member_kib=1024
max_app_mib=1024
max_cache_mib=4096
max_files=10000
"#
        .parse()
        .unwrap()
    }

    fn fixture(optimized: bool, files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut local = Vec::new();
        let mut central = Vec::new();
        for (name, body) in files {
            let offset = local.len();
            let mut header = vec![0; 30];
            put32(&mut header, 0, 0x0403_4b50).unwrap();
            put16(&mut header, 4, 20);
            put32(&mut header, 14, crc32(body) as usize).unwrap();
            put32(&mut header, 18, body.len()).unwrap();
            put32(&mut header, 22, body.len()).unwrap();
            put16(&mut header, 26, name.len() as u16);
            local.extend(header);
            local.extend(name.as_bytes());
            local.extend_from_slice(body);
            let mut record = vec![0; 46];
            put32(&mut record, 0, 0x0201_4b50).unwrap();
            put16(&mut record, 4, 20);
            put16(&mut record, 6, 20);
            put32(&mut record, 16, crc32(body) as usize).unwrap();
            put32(&mut record, 20, body.len()).unwrap();
            put32(&mut record, 24, body.len()).unwrap();
            put16(&mut record, 28, name.len() as u16);
            put32(&mut record, 42, offset).unwrap();
            record.extend(name.as_bytes());
            central.push(record);
        }
        let directory_len: usize = central.iter().map(Vec::len).sum();
        let mut end = vec![0; 22];
        put32(&mut end, 0, 0x0605_4b50).unwrap();
        put16(&mut end, 8, files.len() as u16);
        put16(&mut end, 10, files.len() as u16);
        put32(&mut end, 12, directory_len).unwrap();
        if optimized {
            let prefix = 4 + directory_len + end.len();
            for record in &mut central {
                let at = u32_at(record, 42).unwrap() as usize;
                put32(record, 42, at + prefix).unwrap();
            }
            put32(&mut end, 16, 4).unwrap();
            let mut out = vec![0; 4];
            put32(&mut out, 0, prefix + local.len()).unwrap();
            for record in central {
                out.extend(record);
            }
            out.extend_from_slice(&end);
            out.extend(local);
            out.extend(end);
            out
        } else {
            put32(&mut end, 16, local.len()).unwrap();
            for record in central {
                local.extend(record);
            }
            local.extend(end);
            local
        }
    }

    #[test]
    fn standard_and_optimized_archives_change_exactly_one_member() {
        for optimized in [false, true] {
            let original = fixture(
                optimized,
                &[("module.mjs", b"original"), ("other.txt", b"unchanged")],
            );
            let archive = Archive::parse(&original, 1 << 20).unwrap();
            let patched = archive
                .replace(&original, "module.mjs", b"replacement", 1 << 20)
                .unwrap();
            assert_eq!(&patched[..4], b"PK\x03\x04");
            let after = Archive::parse(&patched, 1 << 20).unwrap();
            assert_eq!(after.entries.len(), 2);
            assert_eq!(
                after.member(&patched, "module.mjs", 100).unwrap(),
                b"replacement"
            );
            assert_eq!(
                after.member(&patched, "other.txt", 100).unwrap(),
                b"unchanged"
            );
            assert_eq!(
                archive.member(&original, "module.mjs", 100).unwrap(),
                b"original"
            );
        }
    }

    #[test]
    fn malformed_or_ambiguous_zip_never_becomes_a_browser_cohort() {
        for names in [
            vec![("same", b"a".as_slice()), ("same", b"b".as_slice())],
            vec![("../escape", b"x".as_slice())],
            vec![("a//b", b"x".as_slice())],
        ] {
            assert!(Archive::parse(&fixture(false, &names), 1 << 20).is_err());
        }
        let original = fixture(false, &[("module", b"body")]);
        for n in 0..original.len() {
            assert!(Archive::parse(&original[..n], 1 << 20).is_err());
        }
        let mut zip64 = original.clone();
        let end = zip64.len() - 22;
        put32(&mut zip64, end + 16, u32::MAX as usize).unwrap();
        assert!(Archive::parse(&zip64, 1 << 20)
            .unwrap_err()
            .contains("ZIP64"));
        let archive = Archive::parse(&original, 1 << 20).unwrap();
        assert!(archive.member(&original, "module", 1).is_err());
        assert!(archive
            .replace(&original, "missing", b"x", 1 << 20)
            .is_err());
        let mut corrupt = original.clone();
        corrupt[archive.entries[0].data.start] ^= 1;
        assert!(archive.member(&corrupt, "module", 100).is_err());
    }

    #[test]
    fn disabled_metadata_preserves_launch_without_resource_preparation() {
        // No launcher/resource settings exist and the root is unreadable as a
        // source tree. Disabled launch must return before consulting either,
        // querying Flatpak or creating a browser cache/cohort.
        let doc: toml::Value = r#"[browser.zen]
flatpak="app.zen_browser.zen"
[browser.zen.chat_metadata]
enabled=false
"#
        .parse()
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let unavailable_root = temp.path().join("unavailable-root");
        let args = vec![
            "/usr/bin/flatpak".into(),
            "run".into(),
            "--arch=x86_64".into(),
            "app.zen_browser.zen".into(),
            "--new-window".into(),
            "about:blank".into(),
        ];
        assert!(Policy::parse(&doc).unwrap().is_none());
        assert_eq!(
            prepare_launch(&unavailable_root, &doc, &args).unwrap(),
            args
        );
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn policy_and_provider_boundaries_preserve_foreign_launches() {
        let mut doc = settings();
        assert!(Policy::parse(&doc).unwrap().is_some());
        doc["browser"]["zen"]["chat_metadata"]["enabled"] = toml::Value::String("true".into());
        assert!(Policy::parse(&doc).is_err());
        let foreign = vec![
            "/usr/bin/flatpak".into(),
            "run".into(),
            "org.operator.App".into(),
        ];
        assert_eq!(
            prepare_launch(Path::new("/unread"), &doc, &foreign).unwrap(),
            foreign
        );
        let custom = vec![
            "/usr/bin/flatpak".into(),
            "run".into(),
            "--command=sh".into(),
            "app.zen_browser.zen".into(),
        ];
        assert_eq!(
            prepare_launch(Path::new("/unread"), &settings(), &custom).unwrap(),
            custom
        );
        assert_eq!(
            endpoint_identity("http://127.0.0.1:8200/").unwrap(),
            endpoint_identity("http://localhost:8200").unwrap()
        );
        for bad in [
            "https://operator.example/",
            "http://user:password@localhost:8200",
            "http://localhost:99999",
            "http://localhost:0",
            "javascript:alert(1)",
        ] {
            assert!(endpoint_identity(bad).is_err());
        }
        for path in [
            "../escape",
            "/absolute",
            "x/../escape",
            "x/./same",
            "x//same",
            "x\\same",
        ] {
            assert!(relative(path).is_err());
        }
    }

    #[test]
    fn shared_metadata_template_is_scoped_and_quotes_values() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let (block, _) = metadata_block(&root, "http://localhost:8200", "Operator \"AI\"").unwrap();
        assert!(block.contains("Operator \\\"AI\\\""));
        assert!(!block.contains("ChromeUtils.importESModule"));
        assert!(block.contains("GenAI.chatProviders.set(miosChatUrl"));
        for forbidden in [
            "sandbox_enabled",
            "setStringPref",
            "setBoolPref",
            "Services.prefs",
            "filesystem",
        ] {
            assert!(!block.contains(forbidden));
        }
        assert!(block.contains("previous.name ?? miosChatName"));
    }

    #[test]
    fn private_receipt_is_idempotent_and_detects_other_resource_changes() {
        use std::os::unix::fs::PermissionsExt;
        let policy = Policy::parse(&settings()).unwrap().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("omni.ja"), b"fixture archive").unwrap();
        fs::set_permissions(source.join("omni.ja"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::write(source.join("other"), b"preserved").unwrap();
        fs::create_dir(source.join("empty")).unwrap();
        fs::set_permissions(source.join("empty"), fs::Permissions::from_mode(0o750)).unwrap();
        let records = resource_tree(&source, &policy).unwrap();
        let cohort = temp.path().join("cohort");
        fs::create_dir(&cohort).unwrap();
        copy_resources(&source, &cohort.join("app"), &records).unwrap();
        let receipt = Manifest {
            schema_version: 1,
            app_id: policy.app.clone(),
            deployment: "a".repeat(64),
            source_launcher_sha256: "launcher".into(),
            source_tree_sha256: "tree".into(),
            source_archive_sha256: "before".into(),
            patched_archive_sha256: "after".into(),
            member: policy.member.clone(),
            source_member_sha256: "before".into(),
            patched_member_sha256: "after".into(),
            template_sha256: "template".into(),
            changed_members: 1,
            resources: records,
        };
        fs::write(
            cohort.join("manifest.json"),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        verify_cohort(&cohort, &policy, &receipt).unwrap();
        verify_cohort(&cohort, &policy, &receipt).unwrap();
        assert!(cohort.join("app/empty").is_dir());
        assert_eq!(
            fs::metadata(cohort.join("app/empty"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o750
        );
        write_private_archive(&cohort.join("app/omni.ja"), b"fixture archive").unwrap();
        assert_eq!(
            fs::metadata(cohort.join("app/omni.ja"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
        verify_cohort(&cohort, &policy, &receipt).unwrap();
        fs::set_permissions(cohort.join("app/empty"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(verify_cohort(&cohort, &policy, &receipt).is_err());
        fs::set_permissions(cohort.join("app/empty"), fs::Permissions::from_mode(0o750)).unwrap();
        fs::write(cohort.join("app/other"), b"operator change").unwrap();
        assert!(verify_cohort(&cohort, &policy, &receipt).is_err());
        assert_eq!(fs::read(source.join("other")).unwrap(), b"preserved");
        assert_eq!(
            fs::read(cohort.join("app/other")).unwrap(),
            b"operator change"
        );
    }
}
