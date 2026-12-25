// AI-hint: Install and verify the agent CLIs and the vendored native tools, and resolve a trusted native executable.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::common::*;
use crate::obj;
use mios_runtime::support::{self, Json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env::consts::ARCH,
    ffi::OsString,
    fs::{self, File, FileTimes, Permissions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, FileExt, MetadataExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, UNIX_EPOCH},
};

/// Version 2 prefixes its number with the program name.
pub fn is_opencode_v2_banner(version: &str) -> bool {
    matches(
        r"\s*(?:opencode\s+)?v?2\.\d+\.\d+(?:[-+][a-zA-Z0-9.+-]+)?\s*",
        version,
    )
}

pub(super) fn near<T>(path: &Path, result: io::Result<T>) -> Res<T> {
    result.map_err(|error| Fail::Other(format!("{}: {error}", path.display())))
}
pub(super) fn word<'a>(table: &'a Json, dotted: &str) -> Res<&'a str> {
    need(table, dotted)?
        .as_str()
        .ok_or_else(|| Fail::Other(format!("[{dotted}] is not a string")))
}
pub(super) fn lexists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}
pub(super) fn set_mode(path: &Path, mode: u32) -> Res<()> {
    near(
        path,
        fs::set_permissions(path, Permissions::from_mode(mode)),
    )
}
pub(super) fn json_file(path: &Path) -> Res<Json> {
    Ok(strict_json(&near(path, fs::read_to_string(path))?)?)
}
pub(super) fn sha256(path: &Path) -> Res<String> {
    let mut hash = Sha256::new();
    near(
        path,
        File::open(path).and_then(|mut file| io::copy(&mut file, &mut hash)),
    )?;
    Ok(format!("{:x}", hash.finalize()))
}
/// `subprocess.run(…, check=True)`: what it wrote to a piped stdout.
pub(super) fn run(cmd: &mut Command) -> Res<String> {
    let words: Vec<String> = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|word| format!("'{}'", word.to_string_lossy()))
        .collect();
    let done = cmd.spawn().and_then(|child| child.wait_with_output());
    let done = near(Path::new(cmd.get_program()), done)?;
    match done.status.code() {
        Some(0) => Ok(text(&done.stdout)),
        Some(code) => fail(format!(
            "Command '[{}]' returned non-zero exit status {code}.",
            words.join(", ")
        )),
        None => fail(format!(
            "Command '[{}]' died with signal {}.",
            words.join(", "),
            done.status.signal().unwrap_or(0)
        )),
    }
}
/// A private directory, whatever the umask.
fn scratch(prefix: &str) -> Res<tempfile::TempDir> {
    scratch_in(&std::env::temp_dir(), prefix)
}
pub(super) fn scratch_in(parent: &Path, prefix: &str) -> Res<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?)
}
/// Save URL to DESTINATION; STALL seconds without data end it.
fn fetch(url: &str, destination: &Path, stall: &str) -> Res<()> {
    let mut curl = Command::new("curl");
    curl.args([
        "-q",
        "-g",
        "-fsSL",
        "-A",
        "MiOS-build",
        "--max-redirs",
        "10",
    ])
    .args(["--proto-redir", "=http,https", "--connect-timeout", stall])
    .args(["--speed-limit", "1", "--speed-time", stall, "--url", url])
    .arg("-o")
    .arg(destination);
    let done = near(Path::new("curl"), curl.output())?;
    if !done.status.success() {
        return fail(format!("{url}: {}", text(&done.stderr).trim()));
    }
    Ok(())
}
/// Verify a complete upstream payload before anything in it is used.
pub(super) fn download_agent_asset(url: &str, digest: &str, destination: &Path) -> Res<()> {
    if !matches("[a-fA-F0-9]{64}", digest) {
        return fail("SSOT agent asset SHA-256 is missing or invalid");
    }
    fetch(url, destination, "120")?;
    if sha256(destination)? != digest.to_lowercase() {
        return fail(format!("Agent asset SHA-256 mismatch: {url}"));
    }
    Ok(())
}

/// `os.path.normpath`
fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/').filter(|part| !matches!(*part, "" | ".")) {
        if part != ".."
            || parts
                .last()
                .map_or(!path.starts_with('/'), |last| *last == "..")
        {
            parts.push(part);
        } else {
            parts.pop();
        }
    }
    match (path.starts_with('/'), parts.is_empty()) {
        (true, _) => format!("/{}", parts.join("/")),
        (false, true) => ".".into(),
        _ => parts.join("/"),
    }
}
/// Every link followed, missing parts kept, as `Path.resolve()` does.
pub(super) fn realpath(path: &Path) -> io::Result<PathBuf> {
    fn push(rest: &mut Vec<OsString>, path: &Path) {
        rest.extend(path.components().rev().map(|part| part.as_os_str().into()));
    }
    let (mut done, mut rest, mut hops) = (PathBuf::from("/"), Vec::new(), 0);
    push(&mut rest, &std::path::absolute(path)?);
    while let Some(part) = rest.pop() {
        match Path::new(&part).components().next() {
            Some(Component::RootDir) => done = "/".into(),
            Some(Component::ParentDir) => {
                done.pop();
            }
            Some(Component::Normal(name)) => {
                let next = done.join(name);
                match fs::read_link(&next) {
                    Ok(_) if hops >= 40 => return Err(io::Error::from_raw_os_error(libc::ELOOP)),
                    Ok(target) => {
                        hops += 1;
                        push(&mut rest, &target);
                    }
                    // InvalidInput: it exists and is not a link.
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
                        ) =>
                    {
                        done = next
                    }
                    Err(error) => return Err(error),
                }
            }
            _ => {}
        }
    }
    Ok(done)
}

#[derive(Clone, Debug)]
struct Member {
    name: String,
    /// The type byte, with every regular form as b'0'.
    kind: u8,
    mode: u32,
    mtime: f64,
    size: u64,
    offset: u64,
    link: String,
}

/// An archive's own name for a log line: control characters cannot reach the terminal.
fn printable(name: &str) -> String {
    name.chars()
        .map(|ch| match ch.is_control() {
            true => ch.escape_default().to_string(),
            false => ch.into(),
        })
        .collect()
}
fn c_text(bytes: &[u8]) -> String {
    text(bytes.split(|b| *b == 0).next().unwrap_or_default())
}
fn number(field: &[u8]) -> Option<i64> {
    // A first byte of 0o200 or 0o377 starts a big-endian two's complement number.
    if matches!(field[0], 0o200 | 0o377) {
        let sign = if field[0] == 0o377 { -1i128 } else { 0 };
        let value = field[1..]
            .iter()
            .fold(sign, |n, b| n.saturating_mul(256) + i128::from(*b));
        return value.try_into().ok();
    }
    match c_text(field).trim() {
        "" => Some(0),
        digits => i64::from_str_radix(digits, 8).ok(),
    }
}
/// The header block at AT, or why there is none; an all-zero block is the archive's end.
fn header(file: &File, at: u64, follows: bool) -> Res<Result<Member, &'static str>> {
    let mut block = [0; 512];
    match file.read_exact_at(&mut block, at) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(Err("truncated")),
        other => other?,
    }
    if block.iter().all(|b| *b == 0) {
        return Ok(Err("end"));
    }
    let counted = || block[..148].iter().chain(&block[156..]);
    let unsigned: i64 = 256 + counted().map(|b| i64::from(*b)).sum::<i64>();
    let signed: i64 = 256 + counted().map(|b| i64::from(*b as i8)).sum::<i64>();
    let parsed = || {
        let sum = number(&block[148..156])?;
        let mut name = c_text(&block[..100]);
        let mut kind = block[156];
        if kind == 0 && name.ends_with('/') && !follows {
            kind = b'5';
        }
        let prefix = c_text(&block[345..500]);
        if !prefix.is_empty() && !matches!(kind, b'L' | b'K' | b'S') {
            name = format!("{prefix}/{name}");
        }
        (sum == unsigned || sum == signed).then_some(Member {
            name,
            kind: if matches!(kind, 0 | b'7') { b'0' } else { kind },
            mode: number(&block[100..108])? as u32,
            mtime: number(&block[136..148])? as f64,
            size: number(&block[124..136])?.try_into().ok()?,
            offset: at + 512,
            link: c_text(&block[157..257]),
        })
    };
    Ok(parsed().ok_or("bad checksum"))
}
fn pax_rows(bytes: &[u8], into: &mut BTreeMap<String, String>) -> Option<()> {
    let mut rest = bytes;
    while rest.first().is_some_and(|b| *b != 0) {
        let digits = rest.iter().position(|b| *b == b' ')?;
        let size: usize = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
        let row = rest.get(digits + 1..size)?.strip_suffix(b"\n")?;
        let cut = row.iter().position(|b| *b == b'=').filter(|cut| *cut > 0)?;
        into.insert(text(&row[..cut]), text(&row[cut + 1..]));
        rest = &rest[size..];
    }
    Some(())
}
/// Every member of a plain tar file, read before any is written.
fn tar_members(file: &File) -> Res<Vec<Member>> {
    let whole = file.metadata()?.len();
    let blocks = |size: u64| size.div_ceil(512).saturating_mul(512);
    let (mut rows, mut global, mut at) = (Vec::new(), BTreeMap::new(), 0u64);
    loop {
        let (mut name, mut link, mut pax) = (None, None, BTreeMap::new());
        let mut follows = false;
        let mut member = loop {
            if at > whole {
                return fail("unexpected end of data");
            }
            let member = match header(file, at, follows)? {
                Ok(member) => member,
                Err("end") if !follows => return Ok(rows),
                Err(why) if at == 0 || follows => return fail(format!("{why} header")),
                Err(_) => return Ok(rows),
            };
            at += 512;
            if !matches!(member.kind, b'L' | b'K' | b'x' | b'X' | b'g') {
                break member;
            }
            // A long name or an attribute list; a bigger one is not a real archive.
            if member.size > 1 << 20 {
                return fail("oversized extended header");
            }
            let mut bytes = vec![0; member.size as usize];
            if file.read_exact_at(&mut bytes, at).is_err() {
                return fail("unexpected end of data");
            }
            at += blocks(member.size);
            follows = true;
            match member.kind {
                // Of two names for one member, the first one read counts.
                b'L' if !pax.contains_key("path") => name = Some(c_text(&bytes)),
                b'K' if !pax.contains_key("linkpath") => link = Some(c_text(&bytes)),
                b'L' | b'K' => {}
                b'g' => pax_rows(&bytes, &mut global).ok_or("invalid header")?,
                _ => pax_rows(&bytes, &mut pax).ok_or("invalid header")?,
            }
        };
        let field = |key: &str| pax.get(key).or_else(|| global.get(key));
        if member.kind == b'S' || pax.keys().any(|key| key.starts_with("GNU.sparse.")) {
            return fail(format!("'{}' is a sparse member", member.name));
        }
        member.name = name
            .or_else(|| field("path").cloned())
            .unwrap_or(member.name);
        member.link = link
            .or_else(|| field("linkpath").cloned())
            .unwrap_or(member.link);
        if let Some(size) = field("size") {
            member.size = size.parse().unwrap_or(0);
        }
        if let Some(mtime) = field("mtime") {
            member.mtime = mtime.parse().unwrap_or(0.0);
        }
        if member.kind == b'5' || field("path").is_some() {
            member
                .name
                .truncate(member.name.trim_end_matches('/').len());
        }
        if !(b'1'..=b'6').contains(&member.kind) {
            at = at.saturating_add(blocks(member.size));
        }
        rows.push(member);
    }
}
/// Python's tar "data" filter: the member as it may be written under ROOT, or why it may not.
fn data_filter(member: &Member, root: &Path) -> Res<Member> {
    let mut safe = member.clone();
    let shown = printable(&member.name);
    safe.name = member.name.trim_start_matches('/').to_owned();
    // Parents are made from the name as given, so it must not leave ROOT part-way either.
    if safe.name.split('/').any(|part| part == "..") {
        safe.name = normpath(&safe.name);
    }
    let outside = |path: &Path| {
        fail(format!(
            "'{shown}' would be extracted to '{}', which is outside the destination",
            path.display()
        ))
    };
    let target = realpath(&root.join(&safe.name))?;
    let is_link = matches!(member.kind, b'1' | b'2');
    if !target.starts_with(root) || is_link && normpath(&safe.name) == "." {
        return outside(&target);
    }
    match member.kind {
        b'0' | b'1' => {
            safe.mode &= 0o755;
            if safe.mode & 0o100 == 0 {
                safe.mode &= !0o111;
            }
            safe.mode |= 0o600;
        }
        b'2' | b'5' => {}
        _ => return fail(format!("'{shown}' is a special file")),
    }
    if is_link {
        if member.link.starts_with('/') {
            return fail(format!("'{shown}' is a link to an absolute path"));
        }
        safe.link = normpath(&member.link);
        let from = match member.kind {
            b'2' => root.join(Path::new(&safe.name).parent().unwrap_or(Path::new(""))),
            _ => root.into(),
        };
        let target = realpath(&from.join(&safe.link))?;
        if !target.starts_with(root) {
            return fail(format!(
                "'{shown}' would link to '{}', which is outside the destination",
                target.display()
            ));
        }
    }
    Ok(safe)
}
/// Write a member data_filter() returned.
fn extract(mut file: &File, safe: &Member, root: &Path) -> Res<()> {
    let target = root.join(safe.name.trim_end_matches('/'));
    if let Some(parent) = target.parent() {
        near(parent, fs::create_dir_all(parent))?;
    }
    if matches!(safe.kind, b'1' | b'2') {
        let linked = root.join(&safe.link);
        if safe.kind == b'1' && !linked.exists() {
            return fail(format!("linkname '{}' not found", safe.link));
        }
        if lexists(&target) {
            near(&target, fs::remove_file(&target))?;
        }
        if safe.kind == b'2' {
            return near(&target, symlink(&safe.link, &target));
        }
        // Resolved, so the new name is the file itself and never a second copy of a link.
        near(&target, fs::hard_link(realpath(&linked)?, &target))?;
    } else if safe.kind == b'5' {
        near(
            &target,
            fs::create_dir(&target).or_else(|e| if target.is_dir() { Ok(()) } else { Err(e) }),
        )?;
    } else {
        file.seek(SeekFrom::Start(safe.offset))?;
        let mut out = near(&target, File::create(&target))?;
        if near(&target, io::copy(&mut file.take(safe.size), &mut out))? != safe.size {
            return fail("unexpected end of data");
        }
    }
    if safe.kind != b'5' {
        set_mode(&target, safe.mode)?;
    }
    let age = Duration::try_from_secs_f64(safe.mtime.abs()).unwrap_or_default();
    let mtime = match safe.mtime < 0.0 {
        true => UNIX_EPOCH.checked_sub(age),
        false => UNIX_EPOCH.checked_add(age),
    }
    .unwrap_or(UNIX_EPOCH);
    let times = FileTimes::new().set_accessed(mtime).set_modified(mtime);
    near(
        &target,
        File::open(&target).and_then(|made| made.set_times(times)),
    )
}
/// PATH as a plain tar file, whatever compressed it.
fn open_tar(path: &Path) -> Res<File> {
    let mut file = near(path, File::open(path))?;
    let mut magic = [0; 6];
    let tool = match file.read_at(&mut magic, 0)? {
        2.. if magic.starts_with(b"\x1f\x8b") => "gzip",
        3.. if magic.starts_with(b"BZh") => "bzip2",
        6 if magic == *b"\xfd7zXZ\0" => "xz",
        _ => return Ok(file),
    };
    file.rewind()?;
    let plain = tempfile::tempfile()?;
    run(Command::new(tool)
        .arg("-dc")
        .stdin(file)
        .stdout(plain.try_clone()?))?;
    Ok(plain)
}
pub(super) fn extract_all(archive: &Path, root: &Path) -> Res<()> {
    near(root, fs::create_dir(root))?;
    let (file, root) = (open_tar(archive)?, realpath(root)?);
    for member in tar_members(&file)? {
        extract(&file, &data_filter(&member, &root)?, &root)?;
    }
    Ok(())
}
fn only_directory(tree: &Path) -> Res<PathBuf> {
    let mut found: Vec<PathBuf> = near(tree, fs::read_dir(tree))?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.is_dir())
        .collect();
    match (found.pop(), found.is_empty()) {
        (Some(only), true) => Ok(only),
        _ => fail("Unexpected upstream agent archive layout"),
    }
}
fn write_program(path: &Path, words: [&Path; 2]) -> Res<()> {
    let words = words.map(|word| word.to_string_lossy().into_owned());
    let line = sh_join(&[&words[0], &words[1]]);
    near(
        path,
        fs::write(path, format!("#!/bin/sh\nexec {line} \"$@\"\n")),
    )?;
    set_mode(path, 0o755)
}

/// Build the first-party CLI distribution once; keep its Windows TUI assets.
fn install_zcode(cfg: &Json) -> Res<()> {
    let recipe = need(cfg, "zcode")?;
    let prefix = Path::new(word(cfg, "linux_prefix")?);
    let root = prefix.join("zcode");
    let (revision, node_version) = (
        word(recipe, "source_revision")?,
        word(recipe, "node_version")?,
    );
    let short = revision.get(..12).unwrap_or(revision);
    let destination = root
        .join("versions")
        .join(format!("{short}-node{node_version}"));
    let arch = match ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return fail("No SSOT zcode runtime for this architecture"),
    };
    let node_asset = need(recipe, &format!("node_assets.linux-{arch}"))?;
    let native = prefix.join("native");
    near(&root, fs::create_dir_all(&root))?;
    near(&native, fs::create_dir_all(&native))?;
    let expected = obj! {
        "source_revision" => revision,
        "source_sha256" => word(recipe, "source_sha256")?,
        "node_version" => node_version,
        "pnpm_version" => word(recipe, "pnpm_version")?,
    };
    let proof_path = destination.join("mios-provenance.json");
    let reusable = proof_path.is_file() && {
        let proof = json_file(&proof_path)?;
        expected
            .rows()
            .iter()
            .all(|(key, value)| proof.get(key) == Some(value))
    };
    if !reusable {
        if destination.exists() {
            return fail("Existing zcode payload has different or missing provenance");
        }
        build_zcode(recipe, node_asset, &expected, &root, &destination)?;
    }
    run(Command::new(destination.join("node/bin/node"))
        .arg(destination.join("runtime/bin/zcode.mjs"))
        .arg("--version"))?;
    let (link, current) = (
        root.join(format!("current.new-{}", token_hex(6)?)),
        root.join("current"),
    );
    near(&link, symlink(&destination, &link))?;
    near(&current, fs::rename(&link, &current))?;
    write_program(
        &native.join("zcode"),
        [
            &current.join("node/bin/node"),
            &current.join("runtime/bin/zcode.mjs"),
        ],
    )
}
fn build_zcode(
    recipe: &Json,
    node_asset: &Json,
    expected: &Json,
    root: &Path,
    destination: &Path,
) -> Res<()> {
    let temporary = scratch("mios-zcode-build-")?;
    let stage = temporary.path();
    let (node_archive, source_archive) = (stage.join("node.tar.xz"), stage.join("source.tar.gz"));
    download_agent_asset(
        word(node_asset, "url")?,
        word(node_asset, "sha256")?,
        &node_archive,
    )?;
    download_agent_asset(
        word(recipe, "source_url")?,
        word(recipe, "source_sha256")?,
        &source_archive,
    )?;
    let (node_tree, source_tree) = (stage.join("node-extract"), stage.join("source-extract"));
    extract_all(&node_archive, &node_tree)?;
    extract_all(&source_archive, &source_tree)?;
    let (node_root, source) = (only_directory(&node_tree)?, only_directory(&source_tree)?);
    let node = node_root.join("bin/node");
    let found = run(Command::new(&node).arg("--version").stdout(Stdio::piped()))?;
    if found.trim().strip_prefix('v') != Some(word(recipe, "node_version")?) {
        return fail("Verified Node payload has an unexpected version");
    }
    if word(&json_file(&source.join("package.json"))?, "version")? != word(recipe, "version")? {
        return fail("Pinned zcode source version does not match SSOT");
    }
    let shim = stage.join("pnpm-bin");
    let path = format!(
        "{}:{}",
        node_root.join("bin").display(),
        env("PATH").unwrap_or_default()
    );
    let shimmed = format!("{}:{path}", shim.display());
    let command = |path: &str| {
        let mut cmd = Command::new(&node);
        cmd.env("PATH", path)
            .env("ELECTRON_SKIP_BINARY_DOWNLOAD", "1")
            .env("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", "1")
            .env("HUSKY", "0");
        cmd
    };
    let pnpm_root = stage.join("pnpm");
    run(command(&path)
        .arg(node_root.join("lib/node_modules/npm/bin/npm-cli.js"))
        .args(["install", "--prefix"])
        .arg(&pnpm_root)
        .args(["--no-audit", "--no-fund"])
        .arg(format!("pnpm@{}", word(recipe, "pnpm_version")?)))?;
    let pnpm = pnpm_root.join("node_modules/pnpm/bin/pnpm.cjs");
    // Upstream build scripts spawn a bare "pnpm"; this is the pinned one.
    near(&shim, fs::create_dir(&shim))?;
    write_program(&shim.join("pnpm"), [&node, &pnpm])?;
    let base = root.join("current/distribution");
    let base = base
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(String::from("file://"), |uri, byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' | b'/' => {
                uri + &char::from(*byte).to_string()
            }
            _ => uri + &format!("%{byte:02X}"),
        })
        + "/";
    for args in [
        &[
            "--filter",
            "@zcode/cli...",
            "--filter",
            "@zcode/server...",
            "--filter",
            "@zcode/web...",
            "install",
            "--frozen-lockfile",
        ][..],
        // The TUI asset collector needs packages/shared/dist/index.js, which no build script makes.
        &[
            "--filter",
            "@zcode/shared",
            "exec",
            "tsc",
            "-p",
            "tsconfig.json",
        ],
        &["build:zcode", "--base-url", &base],
    ] {
        run(command(&shimmed).arg(&pnpm).args(args).current_dir(&source))?;
    }
    let distribution = source.join("dist/zcode");
    let index = json_file(&distribution.join("latest.json"))?;
    let (version, digest) = (word(&index, "version")?, word(&index, "sha256")?);
    let bundle = distribution
        .join("releases")
        .join(version)
        .join(word(&index, "tarball")?);
    if sha256(&bundle)? != digest {
        return fail("Built zcode distribution checksum does not match its index");
    }
    let runtime_tree = stage.join("runtime-extract");
    extract_all(&bundle, &runtime_tree)?;
    let runtime = runtime_tree.join("zcode");
    let probe = command(&shimmed)
        .arg(runtime.join("bin/zcode.mjs"))
        .arg("--version")
        .output()?;
    if !probe.status.success() {
        let shown = text(&probe.stderr);
        let from = shown.char_indices().rev().nth(1999).map_or(0, |at| at.0);
        return fail(format!(
            "Built zcode version probe failed: {}",
            &shown[from..]
        ));
    }
    let completed = stage.join("completed");
    near(&completed, fs::create_dir(&completed))?;
    for (from, to) in [
        (&node_root, "node"),
        (&runtime, "runtime"),
        (&distribution, "distribution"),
    ] {
        near(from, fs::rename(from, completed.join(to)))?;
    }
    let proof = expected.clone().with(&obj! {
        "version" => version,
        "distribution_sha256" => digest,
        "version_probe" => text(&probe.stdout).trim(),
    });
    let proof_path = completed.join("mios-provenance.json");
    near(
        &proof_path,
        fs::write(&proof_path, proof.pretty(2, false, true) + "\n"),
    )?;
    let mut candidate = destination.as_os_str().to_owned();
    candidate.push(format!(".new-{}", token_hex(6)?));
    let candidate = PathBuf::from(candidate);
    if let Some(versions) = destination.parent() {
        near(versions, fs::create_dir_all(versions))?;
    }
    // Links become the files they name, so the payload stands without the build tree.
    let placed = run(Command::new("cp")
        .args(["-rLT", "--preserve=mode,timestamps", "--"])
        .args([&completed, &candidate]))
    .and_then(|_| near(destination, fs::rename(&candidate, destination)));
    if candidate.exists() {
        near(&candidate, fs::remove_dir_all(&candidate))?;
    }
    placed
}

/// Each Python payload the global wrapper projection needs.
fn python_agent_packages(cfg: &Json) -> Res<Vec<&str>> {
    let mut packages = Vec::new();
    for row in cfg.list("tools") {
        if row.s("kind") != "python" || row.is_true("system_owned") {
            continue;
        }
        let named = cfg
            .get(&format!("{}_package", row.s("name")))
            .filter(|value| value.truthy());
        let package = named
            .or(row.get("package"))
            .and_then(Json::as_str)
            .unwrap_or_default();
        if package.trim().is_empty() || package.starts_with('-') {
            return fail(format!(
                "Missing or invalid agent package for {}",
                row.s("name")
            ));
        }
        if !packages.contains(&package) {
            packages.push(package);
        }
    }
    Ok(packages)
}

/// Global immutable Linux payload; a run refreshes only its caller's configuration.
pub fn install_agent_clis() -> Res<()> {
    let status = fs::read_to_string("/proc/self/status")?;
    let ids = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .unwrap_or_default();
    if ids.split_whitespace().nth(1) != Some("0") {
        return fail(
            "Global CLI installation needs root; image builds install this payload by default",
        );
    }
    let cfg = agent_cli_config()?;
    let failed = install_into(&cfg, Path::new("/usr/bin"), Path::new("/usr/local"))?;
    let missing = match failed.is_empty() {
        true => String::new(),
        false => format!("; not installed: {}", failed.join(", ")),
    };
    println!("Installed global agent CLIs{missing}");
    Ok(())
}

/// Payloads first: a CLI that is not installed gets no entry in BIN.
fn install_into(cfg: &Json, bin: &Path, local: &Path) -> Res<Vec<String>> {
    let failed = install_payloads(cfg, bin)?;
    super::clients::wrap(cfg, bin, local)?;
    // Every account must also be able to reach the interpreters the tools link to.
    run(Command::new("chmod").args(["-R", "a+rX", word(cfg, "linux_prefix")?]))?;
    Ok(failed)
}

/// Each CLI installs on its own: one that fails warns and the rest go on, unless its row says required = true.
/// Returns those that failed; LINKS is where a cloud row's own command is linked.
fn install_payloads(cfg: &Json, links: &Path) -> Res<Vec<String>> {
    let prefix = Path::new(word(cfg, "linux_prefix")?);
    near(prefix, fs::create_dir_all(prefix))?;
    let node = run(Command::new("node").arg("--version").stdout(Stdio::piped()))?;
    let major = node
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()
        .unwrap_or_default();
    let major: i64 = major
        .parse()
        .map_err(|_| format!("node reported version {}", node.trim()))?;
    let least = cfg
        .int("node_min_major")
        .ok_or("[agent_cli].node_min_major is not an integer")?;
    if major < least {
        return fail("Node is older than [agent_cli].node_min_major");
    }
    let mut failed: Vec<String> = Vec::new();
    let mut attempt = |what: &str, done: Res<()>| {
        if let Err(error) = done {
            eprintln!("WARNING: agent CLI {what} not installed: {error}");
            failed.push(what.into());
        }
    };
    let tools = cfg.list("tools");
    let mut packages: Vec<&str> = Vec::new();
    for row in tools
        .iter()
        .filter(|row| row.s("kind") == "npm" && row.has("package"))
    {
        let package = word(row, "package")?;
        if !packages.contains(&package) {
            packages.push(package);
        }
    }
    // A cloud row's own package installs beside them and its command is linked, never into /usr/local.
    let mut cloud: Vec<(&str, &str)> = Vec::new();
    for row in tools
        .iter()
        .filter(|row| row.s("kind") == "cloud" && row.get("package").is_some_and(Json::truthy))
    {
        let package = word(row, "package")?;
        if !packages.contains(&package) {
            let command = word(row, "launch_template")?
                .split_whitespace()
                .next()
                .ok_or("a cloud agent's launch_template is empty")?;
            match cloud.iter_mut().find(|row| row.0 == command) {
                Some(row) => row.1 = package,
                None => cloud.push((command, package)),
            }
        }
    }
    for (_, package) in &cloud {
        if !packages.contains(package) {
            packages.push(package);
        }
    }
    for package in packages {
        let mut npm = Command::new("npm");
        npm.args(["install", "--global", "--prefix"])
            .arg(prefix.join("npm"))
            .arg(package);
        attempt(package, run(&mut npm).map(drop));
    }
    super::release::normalize_npm_owner(prefix)?;
    for (command, _) in cloud {
        let (real, link) = (prefix.join("npm/bin").join(command), links.join(command));
        if real.is_file() {
            if lexists(&link) {
                near(&link, fs::remove_file(&link))?;
            }
            near(&link, symlink(&real, &link))?;
        }
    }
    let python = which(word(cfg, "python")?).ok_or("[packages.agent_cli] Python is missing")?;
    run(Command::new(&python)
        .args(["-m", "venv"])
        .arg(prefix.join("uv")))?;
    run(Command::new(prefix.join("uv/bin/python")).args([
        "-m",
        "pip",
        "install",
        "--no-cache-dir",
        word(cfg, "uv_package")?,
    ]))?;
    for package in python_agent_packages(cfg)? {
        let mut uv = Command::new(prefix.join("uv/bin/uv"));
        uv.args(["tool", "install", "--python"])
            .arg(&python)
            .arg(package)
            .env("UV_TOOL_DIR", prefix.join("tools"))
            .env("UV_TOOL_BIN_DIR", prefix.join("bin"))
            .env("UV_CACHE_DIR", prefix.join("cache"));
        attempt(package, run(&mut uv).map(drop));
    }
    let native = prefix.join("native");
    near(&native, fs::create_dir_all(&native))?;
    if !native.join("agy").exists() {
        let install = || {
            let temporary = scratch("mios-agy-install-")?;
            let script = temporary.path().join("install.sh");
            fetch(word(cfg, "antigravity_linux_installer")?, &script, "60")?;
            let mut bash = Command::new("bash");
            bash.arg(&script)
                .arg("--dir")
                .arg(&native)
                .env("HOME", temporary.path());
            run(&mut bash).map(drop)
        };
        attempt("agy", install());
    }
    if tools.iter().any(|row| row.s("name") == "zcode") {
        attempt("zcode", install_zcode(cfg));
    }
    for name in tools.iter().map(|row| row.s("name")) {
        if cfg.get("native_assets").is_some_and(|rows| rows.has(name)) {
            attempt(name, super::release::install_release(cfg, name));
        }
    }
    let mut required: Vec<&str> = tools
        .iter()
        .filter(|row| row.is_true("required"))
        .map(|row| {
            row.get("package")
                .and_then(Json::as_str)
                .unwrap_or(row.s("name"))
        })
        .filter(|name| failed.iter().any(|what| what == name))
        .collect();
    required.sort_unstable();
    required.dedup();
    if !required.is_empty() {
        return fail(format!(
            "Required agent CLIs failed to install: {}",
            required.join(", ")
        ));
    }
    Ok(failed)
}

/// Unpack only the vendored bundle members the tree does not carry yet.
///
/// A file already there is never overwritten: each member is judged by the path it would really be
/// written to, and presence is tested without following links. A refused member or an unreadable
/// bundle is reported and skipped; the ones after it still unpack.
fn unpack_vendored_bundles(vendored: &Path) -> Res<()> {
    let root = realpath(vendored)?;
    let mut bundles: Vec<PathBuf> = near(vendored, fs::read_dir(vendored))?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.as_os_str().as_bytes().ends_with(b".tar") && path.is_file())
        .collect();
    bundles.sort();
    for bundle in bundles {
        let shown = bundle
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let read = open_tar(&bundle).and_then(|file| Ok((tar_members(&file)?, file)));
        let (members, file) = match read {
            Ok(read) => read,
            Err(error) => {
                eprintln!("[mios-mcp] vendored bundle {shown} unreadable: {error}");
                continue;
            }
        };
        for member in members {
            let mut safe = match data_filter(&member, &root) {
                Ok(safe) => safe,
                Err(error) => {
                    eprintln!(
                        "[mios-mcp] vendored {shown}: refused '{}': {error}",
                        printable(&member.name)
                    );
                    continue;
                }
            };
            safe.name = normpath(&safe.name);
            if safe.name == "." || lexists(&root.join(&safe.name)) {
                continue;
            }
            // The name changed, so it is judged again as it will be written.
            if let Err(error) =
                data_filter(&safe, &root).and_then(|safe| extract(&file, &safe, &root))
            {
                eprintln!(
                    "[mios-mcp] vendored {shown}: '{}' not unpacked: {error}",
                    printable(&member.name)
                );
            }
        }
    }
    Ok(())
}

/// The files of a zip archive's central directory: (name, contents), read only when WANTED takes the name.
fn unzip(zip: &[u8], wanted: impl Fn(&str) -> bool) -> Option<Vec<(String, Vec<u8>)>> {
    let small = |at: usize| {
        Some(usize::from(u16::from_le_bytes(
            zip.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let big = |at: usize| Some(u32::from_le_bytes(zip.get(at..at + 4)?.try_into().ok()?) as usize);
    let end = zip.windows(4).rposition(|word| word == b"PK\x05\x06")?;
    let (count, mut at) = (small(end + 10)?, big(end + 16)?);
    let mut rows = Vec::new();
    for _ in 0..count {
        if zip.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let name = text(zip.get(at + 46..at + 46 + small(at + 28)?)?);
        if wanted(&name) {
            let local = big(at + 42)?;
            let from = local + 30 + small(local + 26)? + small(local + 28)?;
            let packed = zip.get(from..from + big(at + 20)?)?;
            // gzip is the same deflate stream between its own header and the CRC and size the
            // directory holds, so gzip checks both. A stored member is one stored deflate block a time.
            let mut stream = b"\x1f\x8b\x08\0\0\0\0\0\0\xff".to_vec();
            match small(at + 10)? {
                8 => stream.extend(packed),
                0 => {
                    for part in packed.chunks(0xffff) {
                        let size = part.len() as u16;
                        stream.push(0);
                        stream.extend(size.to_le_bytes().iter().chain(&(!size).to_le_bytes()));
                        stream.extend(part);
                    }
                    stream.extend(b"\x01\0\0\xff\xff");
                }
                _ => return None,
            }
            stream.extend(
                zip.get(at + 16..at + 20)?
                    .iter()
                    .chain(zip.get(at + 24..at + 28)?),
            );
            let done = support::run(&["gzip", "-dc"], Some(&stream), None).ok()?;
            if done.code != 0 {
                return None;
            }
            rows.push((name, done.stdout));
        }
        at += 46 + small(at + 28)? + small(at + 30)? + small(at + 32)?;
    }
    Some(rows)
}

const RUNTIME_FILES: [&str; 24] = [
    "usr/libexec/mios/mios-mcp-server",
    "usr/lib/mios/mios_toml.py",
    "usr/lib/mios/mios_agent_tui.py",
    "usr/share/mios/mios.toml",
    "usr/share/mios/reference/alias-derivation.tsv",
    "usr/libexec/mios/ux/theme_sync.py",
    "usr/libexec/mios/mios-dotfiles-render",
    "usr/libexec/mios/mios-terminal",
    "usr/libexec/mios/mios-ai-terminal",
    "usr/libexec/mios/mios-mon.py",
    "usr/bin/mios",
    "etc/profile.d/50-mios.sh",
    "etc/tmux.conf",
    "etc/dconf/db/local.d/10-mios-keybindings",
    "usr/share/mios/tmux/mios-bashrc",
    "usr/share/mios/tmux/mios-theme.tmux.conf",
    "usr/share/mios/tmux/mios-keys.tmux.conf",
    "usr/share/mios/theme/templates/oh-my-posh.omp.json.tmpl",
    "usr/share/mios/oh-my-posh/mios.omp.json",
    "usr/share/mios/hyprland/mios-keys.conf",
    "usr/share/mios/sway/mios-keys.conf",
    "usr/share/mios/keybindings/vscode-keybindings.json",
    "usr/share/mios/keybindings/vscode-settings.json",
    "usr/share/mios/keybindings/mobile-shortcuts.json",
];

/// `shutil.copy2`: contents, mode and times.
fn copy2(from: &Path, to: &Path) -> Res<()> {
    near(to, fs::copy(from, to))?;
    let meta = near(from, from.metadata())?;
    let times = FileTimes::new()
        .set_accessed(meta.accessed()?)
        .set_modified(meta.modified()?);
    near(to, File::open(to).and_then(|file| file.set_times(times)))
}

/// The packaged font once its digest holds; a refusal names the file and both digests.
fn verified_font(source: &Path, font: &Json) -> Res<PathBuf> {
    let archive = realpath(&source.join(word(font, "native_archive")?))?;
    let refused = |why: String| {
        fail(format!(
            "MiOS terminal font asset checksum mismatch: path='{}'; {why}",
            archive.display()
        ))
    };
    if !archive.starts_with(source) {
        return refused("outside source root".into());
    }
    let (expected, observed) = (word(font, "native_sha256")?, sha256(&archive)?);
    if observed != expected {
        return refused(format!(
            "expected_sha256='{expected}'; observed_sha256={observed}"
        ));
    }
    Ok(archive)
}

/// One offline payload installer for bootc, dev, service and agent images.
///
/// Only the named binary member is taken, never archive paths, and the SSOT digest is verified before
/// an existing executable can be replaced.
pub fn install_native(source_root: &Path, target_root: &Path) -> Res<()> {
    let (source, target) = (realpath(source_root)?, realpath(target_root)?);
    let vendored = source.join("usr/share/mios/vendored");
    if vendored.is_dir() {
        unpack_vendored_bundles(&vendored)?;
    }
    let ssot = source.join("usr/share/mios/mios.toml");
    let whole: toml::Value = toml::from_str(&near(&ssot, fs::read_to_string(&ssot))?)
        .map_err(|error| format!("{}: {error}", ssot.display()))?;
    let part = |dotted: &str| support::at(&whole, dotted).map_or(Json::Null, from_toml);
    let (config, font) = (part("mcp"), part("theme.font"));
    drop(whole);
    let asset = need(&config, &format!("tmux.assets.{ARCH}"))?;
    let archive = realpath(&source.join(word(asset, "path")?))?;
    if !archive.starts_with(&source) {
        return fail("tmux-mcp asset is outside source root");
    }
    if sha256(&archive)? != word(asset, "sha256")? {
        return fail("tmux-mcp asset checksum mismatch");
    }
    let font_archive = verified_font(&source, &font)?;
    let wheels = realpath(&source.join(word(&config, "wheelhouse")?))?;
    if !wheels.starts_with(&source) || !wheels.is_dir() {
        return fail("MCP wheelhouse is missing or outside source root");
    }
    let rows = config.list("python_packages");
    let packages: Vec<&str> = rows.iter().filter_map(Json::as_str).collect();
    if packages.is_empty() || packages.len() != rows.len() {
        return fail("[mcp].python_packages must be a list of requirements");
    }
    let python = target.join(word(&config, "python")?.trim_start_matches('/'));
    if !realpath(&python)?.starts_with(&target) {
        return fail("MCP Python is outside install root");
    }
    let binary = target.join(word(&config, "tmux.binary")?.trim_start_matches('/'));
    if !realpath(&binary)?.starts_with(&target) {
        return fail("tmux-mcp binary is outside install root");
    }
    let make_dir = |path: Option<&Path>| {
        let path = path.unwrap_or(&target);
        near(path, fs::create_dir_all(path))
    };
    make_dir(binary.parent())?;
    let package = open_tar(&archive)?;
    let members = tar_members(&package)?;
    let member = members
        .iter()
        .rfind(|member| member.name == "tmux-mcp")
        .ok_or("tmux-mcp archive has no tmux-mcp member")?;
    if member.kind != b'0' {
        return fail("tmux-mcp archive member must be a regular file");
    }
    let mut content = vec![0; member.size.min(package.metadata()?.len()) as usize];
    package.read_exact_at(&mut content, member.offset)?;
    let temporary = binary.with_extension("new");
    near(&temporary, fs::write(&temporary, content))?;
    set_mode(&temporary, 0o755)?;
    near(&binary, fs::rename(&temporary, &binary))?;
    for relative in RUNTIME_FILES {
        let (from, to) = (source.join(relative), target.join(relative));
        // A program under another name is a link, which may lead nowhere in a source tree: the
        // target gets the same link, beside the program it names.
        if let Some(names) = fs::read_link(&from)
            .ok()
            .filter(|names| names.is_relative())
        {
            make_dir(to.parent())?;
            if fs::read_link(&to).ok().as_ref() != Some(&names)
                && realpath(&from)? != realpath(&to)?
            {
                let temporary = to.with_extension("new");
                let _ = fs::remove_file(&temporary);
                near(&temporary, std::os::unix::fs::symlink(&names, &temporary))?;
                near(&to, fs::rename(&temporary, &to))?;
            }
            continue;
        }
        if !from.is_file() {
            continue;
        }
        make_dir(to.parent())?;
        if realpath(&from)? != realpath(&to)? {
            copy2(&from, &to)?;
        }
        if relative.starts_with("usr/libexec/") || relative.starts_with("usr/bin/") {
            set_mode(&to, 0o755)?;
        }
    }
    let notices = target.join("usr/share/licenses/tmux-mcp");
    make_dir(Some(&notices))?;
    for name in ["UPSTREAM-README.md", "THIRD-PARTY-NOTICES.txt"] {
        let from = vendored.join("tmux-mcp").join(name);
        if from.is_file() {
            copy2(&from, &notices.join(name))?;
        }
    }
    let fonts = target.join("usr/share/fonts/geist-nerd");
    make_dir(Some(&fonts))?;
    let base = |name: &str| {
        name.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let wanted = |name: &str| {
        let name = base(name);
        name.ends_with(".otf") || name.ends_with(".ttf") || name.to_uppercase().contains("LICENSE")
    };
    let zip = near(&font_archive, fs::read(&font_archive))?;
    for (name, bytes) in unzip(&zip, wanted).ok_or("MiOS terminal font archive is unreadable")? {
        let to = fonts.join(base(&name));
        near(&to, fs::write(&to, bytes))?;
    }
    drop(zip);
    if let Some(cache) = which("fc-cache").filter(|_| target == Path::new("/")) {
        run(Command::new(cache).arg("-f").arg(&fonts))?;
    }
    let interpreter = which("python3.13").ok_or("[packages.mcp] requires python3.13")?;
    let venv = python.parent().and_then(Path::parent).unwrap_or(&target);
    run(Command::new(interpreter).args(["-m", "venv"]).arg(venv))?;
    run(Command::new(&python)
        .args(["-m", "pip", "install", "--no-index", "--find-links"])
        .arg(&wheels)
        .args(packages))?;
    println!(
        "Installed native MiOS-MCP + tmux-mcp in {}",
        target.display()
    );
    Ok(())
}

/// An explicit native executable path, resolved, or why it is not trusted. A value that was not a string is "".
pub fn validate_native_executable(raw: &str, source: &str, name: &str) -> Res<String> {
    let refuse = |why: String| fail(format!("{name}: {source} {why}"));
    if raw.is_empty() {
        return refuse("must be a non-empty path string".into());
    }
    if raw.chars().any(|ch| (ch as u32) < 32 || ch as u32 == 127) {
        return refuse("contains control characters".into());
    }
    // As pathlib reads it: "x/" and "x/." name the entry x itself.
    let candidate: PathBuf = Path::new(raw).components().collect();
    if !candidate.is_absolute() {
        return refuse("must be an absolute path".into());
    }
    let ours = |owner: u32| owner == 0 || owner == uid();
    if candidate
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_symlink() && !ours(meta.uid()))
    {
        return refuse(format!(
            "symlink must be owned by root or current user: {raw}"
        ));
    }
    let resolved = match candidate.canonicalize() {
        Ok(path) => path,
        Err(error) => return refuse(format!("does not exist: {raw} ({error})")),
    };
    if !resolved.is_file() {
        return refuse(format!("is not a regular file: {raw}"));
    }
    if !executable(&resolved) {
        return refuse(format!("is not executable: {raw}"));
    }
    let meta = near(&resolved, resolved.metadata())?;
    if !ours(meta.uid()) {
        return refuse(format!("must be owned by root or current user: {raw}"));
    }
    if meta.mode() & 0o022 != 0 && !(meta.uid() == uid() && meta.mode() & 0o002 == 0) {
        return refuse(format!("must not be group/world-writable: {raw}"));
    }
    for parent in [candidate.parent(), resolved.parent()]
        .into_iter()
        .flatten()
    {
        // Sticky keeps others from replacing a file whose owner was checked above.
        if near(parent, parent.metadata())?.mode() & 0o1002 == 0o002 {
            return refuse(format!(
                "parent directory is world-writable: {}",
                parent.display()
            ));
        }
    }
    Ok(resolved.to_string_lossy().into_owned())
}

/// The executable of a kind = "native" agent; PATH is never a fallback.
pub fn resolve_native_agent_executable(cfg_cli: &Json, row: &Json) -> Res<String> {
    let name = word(row, "name")?;
    let check = |value: &Json, source: &str| {
        validate_native_executable(value.as_str().unwrap_or_default(), source, name)
    };
    if row.is_true("system_owned") {
        // Another MiOS package supplies this one, not the CLI installer.
        let given = |key: &str| row.get(key).unwrap_or(&Json::Null);
        check(given("payload_executable"), "system agent payload")?;
        return check(given("executable"), "system agent entry point");
    }
    let primary = Path::new(word(cfg_cli, "linux_prefix")?)
        .join("native")
        .join(name);
    let shown = primary.display();
    match primary.metadata() {
        Ok(meta) if meta.is_file() => {
            if !executable(&primary) {
                // A self-update run as root (umask 077) leaves the binary 0700: say so instead of "not installed".
                return fail(format!(
                    "{shown} is not executable by this user (mode {:o}); an update ran as root: sudo chmod 0755 {shown}",
                    meta.mode() & 0o7777
                ));
            }
            return Ok(shown.to_string());
        }
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return near(&primary, Err(error))
        }
        _ if lexists(&primary) => return fail(format!("{shown} is not a regular executable file")),
        _ => {}
    }
    let set = |value: &&Json| **value != Json::Null;
    if let Some(value) = row.get("executable").filter(set) {
        return check(value, &format!("[agent_cli].tools['{name}'].executable"));
    }
    if let Some(paths) = cfg_cli.get("native_paths").filter(set) {
        if !matches!(paths, Json::Dict(_)) {
            return fail("[agent_cli].native_paths must be a table");
        }
        if let Some(value) = paths.get(name).filter(set) {
            return check(value, &format!("[agent_cli.native_paths].{name}"));
        }
    }
    let words: Vec<String> = name
        .to_uppercase()
        .split(|ch: char| !ch.is_ascii_uppercase() && !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(Into::into)
        .collect();
    let key = format!("MIOS_AGENT_NATIVE_BIN_{}", words.join("_"));
    if let Some(value) = std::env::var_os(&key) {
        return validate_native_executable(&value.to_string_lossy(), &key, name);
    }
    if let Some(raw) = env("MIOS_AGENT_NATIVE_PATHS") {
        let map = strict_json(&raw)
            .map_err(|error| format!("MIOS_AGENT_NATIVE_PATHS must be valid JSON: {error}"))?;
        if !matches!(map, Json::Dict(_)) {
            return fail("MIOS_AGENT_NATIVE_PATHS must be a JSON object");
        }
        if let Some(value) = map.get(name).filter(set) {
            return check(value, &format!("MIOS_AGENT_NATIVE_PATHS['{name}']"));
        }
    }
    fail(format!(
        "{name} is not installed; run sudo mios agents --install"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;

    /// Archives, stub commands and cfg.json for an install whose downloads come from $2.
    const FIXTURE: &str = r#"set -eu
cd "$1"; mkdir -p stub node-v9/bin node-v9/lib/node_modules/npm/bin src-1 www
cat > node-v9/bin/node <<'X'
#!/bin/sh
case "$1" in
--version) echo v9.1.0 ;;
*npm-cli.js) echo "npm-cli $2 $5 $6 $7" >> "$LOG"; mkdir -p "$4/node_modules/pnpm/bin"; : > "$4/node_modules/pnpm/bin/pnpm.cjs" ;;
*pnpm.cjs) shift; echo "pnpm $* husky=$HUSKY" >> "$LOG"
  [ "$1" != build:zcode ] || { command -v pnpm | grep -q /pnpm-bin/pnpm; mkdir -p dist/zcode/releases/3 zcode/bin
    echo cli > zcode/bin/zcode.mjs; tar -czf dist/zcode/releases/3/z.tgz zcode
    printf '{"version":"3","tarball":"z.tgz","sha256":"%s"}' "$(sha256sum < dist/zcode/releases/3/z.tgz | cut -d' ' -f1)" > dist/zcode/latest.json; } ;;
*zcode.mjs) echo "zcode 3" ;;
esac
X
chmod 755 node-v9/bin/node; ln -s ../lib/node_modules/npm/bin/npm-cli.js node-v9/bin/npm; echo npm > node-v9/lib/node_modules/npm/bin/npm-cli.js
echo '{"version":"3"}' > src-1/package.json
tar -cJf www/node node-v9; tar -czf www/src src-1
printf '[ "$HOME" != "$OLDHOME" ] && echo "agy $1" >> "$LOG" && echo > "$2/agy"\n' > www/agy.sh
printf '#!/bin/sh\necho v22.4.0\n' > stub/node
printf '#!/bin/sh\necho "npm $*" >> "$LOG"\n[ "$5" != bad ] || exit 3\nmkdir -p "$4/bin"; echo > "$4/bin/jules"\n' > stub/npm
cat > stub/py3 <<'X'
#!/bin/sh
echo "py3 $*" >> "$LOG"; mkdir -p "$3/bin"
for name in python uv; do printf '#!/bin/sh\necho "%s $* $UV_TOOL_BIN_DIR" >> "$LOG"\n' $name > "$3/bin/$name"; chmod 755 "$3/bin/$name"; done
echo 'mkdir -p "$UV_TOOL_BIN_DIR"; cd "$UV_TOOL_BIN_DIR"; echo > aider; chmod 755 aider' >> "$3/bin/uv"
X
printf '#!/bin/sh\necho "chown $*" >> "$LOG"\n' > stub/chown
printf '#!/bin/sh\necho rel 1.0\n' > www/rel
chmod 755 stub/*
sha() { sha256sum < "www/$1" | cut -d' ' -f1; }
cat > cfg.json <<X
{"linux_prefix": "$1/pre fix", "node_min_major": 22, "python": "py3", "uv_package": "uv", "aider_package": "aider-chat",
 "antigravity_linux_installer": "$2/agy.sh",
 "tools": [{"name": "one", "kind": "npm", "package": "@a/one"}, {"name": "two", "kind": "npm", "package": "bad"},
  {"name": "one-cloud", "kind": "cloud", "package": "@a/one"},
  {"name": "jules", "kind": "cloud", "package": "@g/jules", "launch_template": "jules new"},
  {"name": "gh", "kind": "cloud", "launch_template": "gh x"},
  {"name": "aider", "kind": "python"}, {"name": "agy", "kind": "native"}, {"name": "zcode", "kind": "native"},
  {"name": "rel", "kind": "native"}, {"name": "gone", "kind": "native"}],
 "native_assets": {"rel": {"version": "1.0", "format": "binary",
   "x86_64": {"url": "$2/rel", "sha256": "$(sha rel)"}, "aarch64": {"url": "$2/rel", "sha256": "$(sha rel)"}},
  "gone": {"version": "1.0", "format": "binary"}},
 "zcode": {"version": "3", "source_revision": "0123456789abcdef", "source_url": "$2/src", "source_sha256": "$(sha src)",
  "node_version": "9.1.0", "pnpm_version": "10.0.0",
  "node_assets": {"linux-x64": {"url": "$2/node", "sha256": "$(sha node)"}, "linux-arm64": {"url": "$2/node", "sha256": "$(sha node)"}}}}
X
mkdir links; ln -s nowhere links/jules
cp stub/py3 stub/python3.13
mkdir -p src/usr/share/mios/vendored/tmux-mcp src/usr/bin src/usr/libexec/mios src/wheels target/usr/libexec/mios
echo old > target/usr/libexec/mios/mios-mcp-server; ln -s mios-agent-relay src/usr/libexec/mios/mios-mcp-server
echo new > tmux-mcp; tar -czf src/asset.tgz tmux-mcp; mv font.zip src
echo mios > src/usr/bin/mios; touch -d @1000000 src/usr/bin/mios; echo notice > src/usr/share/mios/vendored/tmux-mcp/THIRD-PARTY-NOTICES.txt
tar -cf src/usr/share/mios/vendored/one.tar --transform s,tmux-mcp,bundled, tmux-mcp
echo bad > src/usr/share/mios/vendored/a-corrupt.tar
sum() { sha256sum < "src/$1" | cut -d' ' -f1; }
cat > src/usr/share/mios/mios.toml <<X
[mcp]
wheelhouse = "wheels"
python = "/opt/venv/bin/python"
python_packages = ["mcp", "openai"]
[mcp.tmux]
binary = "/usr/libexec/mios/tmux-mcp"
[mcp.tmux.assets]
x86_64 = {path = "asset.tgz", sha256 = "$(sum asset.tgz)"}
aarch64 = {path = "asset.tgz", sha256 = "$(sum asset.tgz)"}
[theme.font]
native_archive = "font.zip"
native_sha256 = "$(sum font.zip)"
X
"#;
    /// zipfile's own output for a stored "s.ttf" ("hi") and a deflated "d/LICENSE" (40 times "a").
    fn font_zip() -> Vec<u8> {
        let hex = concat!(
            "504b030414000000000000002100ac2a93d8020000000200000005000000732e7474666869504b030414000000",
            "080000002100258a5bc9060000002800000009000000642f4c4943454e53454b4c240e0000504b010214031400",
            "0000000000002100ac2a93d80200000002000000050000000000000000000000800100000000732e747466504b",
            "0102140314000000080000002100258a5bc9060000002800000009000000000000000000000080012500000064",
            "2f4c4943454e5345504b050600000000020002006a000000520000000000",
        );
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    /// The part of the test below that needs the stub PATH, in a process of its own.
    fn install_child(base: &Path) {
        let cfg = json_file(&base.join("cfg.json")).unwrap();
        let links = base.join("links");
        let failed = install_into(&cfg, &links, &base.join("local")).unwrap();
        assert_eq!(failed, ["bad", "gone"]);
        // A first install already gives its CLI an entry; one that brought none gets none.
        let entry = |name: &str| links.join(name).is_file();
        assert_eq!(
            ["zcode", "one", "aider", "rel"].map(entry),
            [true, false, true, true]
        );
        let zcode = base.join("pre fix/zcode");
        assert_eq!(fs::read_dir(zcode.join("versions")).unwrap().count(), 1);
        // Provenance that matches is reused without a build; any other refuses.
        let log = fs::read(base.join("log")).unwrap();
        install_zcode(&cfg).unwrap();
        assert_eq!(fs::read(base.join("log")).unwrap(), log);
        fs::write(zcode.join("current/mios-provenance.json"), "{}").unwrap();
        assert_eq!(
            install_zcode(&cfg).unwrap_err().to_string(),
            "Existing zcode payload has different or missing provenance"
        );
        let mut open = cfg.clone();
        open.take("node_min_major");
        let why = install_payloads(&open, &base.join("links")).unwrap_err();
        assert_eq!(
            why.to_string(),
            "[agent_cli].node_min_major is not an integer"
        );

        let (source, target) = (base.join("src"), base.join("target"));
        install_native(&source, &target).unwrap();
        let at = base.display();
        let added = fs::read(base.join("log")).unwrap().split_off(log.len());
        fs::write(base.join("log"), log).unwrap();
        assert_eq!(
            text(&added),
            format!("py3 -m venv {at}/target/opt/venv\npython -m pip install --no-index --find-links {at}/src/wheels mcp openai \n")
        );
        for (name, want) in [
            ("libexec/mios/tmux-mcp", "new\n"),
            (
                "share/licenses/tmux-mcp/THIRD-PARTY-NOTICES.txt",
                "notice\n",
            ),
            ("share/fonts/geist-nerd/s.ttf", "hi"),
            ("share/fonts/geist-nerd/LICENSE", &"a".repeat(40)),
        ] {
            let found = fs::read_to_string(target.join("usr").join(name)).unwrap();
            assert_eq!(found, want, "{name}");
        }
        let link = fs::read_link(target.join("usr/libexec/mios/mios-mcp-server")).unwrap();
        assert_eq!(link, Path::new("mios-agent-relay"));
        let program = target.join("usr/bin/mios").metadata().unwrap();
        assert_eq!(
            (program.mode() & 0o777, program.mtime()),
            (0o755, 1_000_000)
        );
        assert!(source.join("usr/share/mios/vendored/bundled").is_file());
        // A changed font is refused with its path and both digests, one outside the tree before it is read.
        let font = source.join("font.zip");
        let (held, good) = (fs::read(&font).unwrap(), sha256(&font).unwrap());
        fs::write(&font, "changed asset").unwrap();
        let bad = sha256(&font).unwrap();
        let head = format!("MiOS terminal font asset checksum mismatch: path='{at}/");
        assert_eq!(
            install_native(&source, &target).unwrap_err().to_string(),
            format!("{head}src/font.zip'; expected_sha256='{good}'; observed_sha256={bad}")
        );
        fs::remove_file(&font).unwrap();
        symlink("../gone.zip", &font).unwrap();
        assert_eq!(
            install_native(&source, &target).unwrap_err().to_string(),
            format!("{head}gone.zip'; outside source root")
        );
        fs::remove_file(&font).unwrap();
        fs::write(&font, held).unwrap();
        // Without a package list nothing is installed.
        let ssot = source.join("usr/share/mios/mios.toml");
        let whole = fs::read_to_string(&ssot).unwrap();
        fs::write(&ssot, whole.replace("python_packages", "packages")).unwrap();
        fs::remove_dir_all(&target).unwrap();
        fs::create_dir(&target).unwrap();
        assert_eq!(
            install_native(&source, &target).unwrap_err().to_string(),
            "[mcp].python_packages must be a list of requirements"
        );
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn every_payload_installs_from_verified_downloads() {
        if let Some(base) = env("INSTALL_FIXTURE") {
            return install_child(Path::new(&base));
        }
        let held = scratch("mios-install-test-").unwrap();
        let base = held.path();
        let server = std::sync::Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}", server.server_addr());
        fs::write(base.join("font.zip"), font_zip()).unwrap();
        let (serving, www) = (server.clone(), base.join("www"));
        let worker = std::thread::spawn(move || {
            for request in serving.incoming_requests() {
                let file = File::open(www.join(request.url().trim_start_matches('/'))).unwrap();
                request
                    .respond(tiny_http::Response::from_file(file))
                    .unwrap();
            }
        });
        run(Command::new("sh")
            .args(["-c", FIXTURE, "sh"])
            .arg(base)
            .arg(&url))
        .unwrap();
        let done = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "front::install::tests::every_payload_installs_from_verified_downloads",
                "--nocapture",
            ])
            .env(
                "PATH",
                format!("{}:{}", base.join("stub").display(), env("PATH").unwrap()),
            )
            .env("INSTALL_FIXTURE", base)
            .env("LOG", base.join("log"))
            .env("OLDHOME", home())
            .env_remove("no_proxy")
            .env("NO_PROXY", "127.0.0.1")
            .output()
            .unwrap();
        server.unblock();
        worker.join().unwrap();
        assert!(
            done.status.success(),
            "{}{}",
            text(&done.stdout),
            text(&done.stderr)
        );
        let at = base.display().to_string();
        assert!(text(&done.stderr).contains(&format!(
            "WARNING: agent CLI bad not installed: Command '['npm', 'install', '--global', '--prefix', \
             '{at}/pre fix/npm', 'bad']' returned non-zero exit status 3."
        )));
        assert!(text(&done.stderr).contains("a-corrupt.tar unreadable"));
        // The commands the Python runs over the same fixture, in its order.
        let log = fs::read_to_string(base.join("log"))
            .unwrap()
            .replace(&at, "B");
        assert_eq!(
            log,
            "npm install --global --prefix B/pre fix/npm @a/one\n\
             npm install --global --prefix B/pre fix/npm bad\n\
             npm install --global --prefix B/pre fix/npm @g/jules\n\
             chown -hR -P -- 0:0 B/pre fix/npm\n\
             py3 -m venv B/pre fix/uv\n\
             python -m pip install --no-cache-dir uv \n\
             uv tool install --python B/stub/py3 aider-chat B/pre fix/bin\n\
             agy --dir\n\
             npm-cli install --no-audit --no-fund pnpm@10.0.0\n\
             pnpm --filter @zcode/cli... --filter @zcode/server... --filter @zcode/web... install --frozen-lockfile husky=0\n\
             pnpm --filter @zcode/shared exec tsc -p tsconfig.json husky=0\n\
             pnpm build:zcode --base-url file://B/pre%20fix/zcode/current/distribution/ husky=0\n"
        );
        let prefix = base.join("pre fix");
        assert_eq!(
            fs::read_link(base.join("links/jules")).unwrap(),
            prefix.join("npm/bin/jules")
        );
        assert_eq!(
            fs::read_to_string(prefix.join("native/zcode"))
                .unwrap()
                .replace(&at, "B"),
            "#!/bin/sh\nexec 'B/pre fix/zcode/current/node/bin/node' \
             'B/pre fix/zcode/current/runtime/bin/zcode.mjs' \"$@\"\n"
        );
        let npm = prefix.join("zcode/current/node/bin/npm");
        assert!(npm.symlink_metadata().unwrap().is_file());
    }

    fn tar(rows: &[(&str, u8, &str, u32, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, kind, link, mode, data) in rows {
            let mut block = [0; 512];
            block[..name.len()].copy_from_slice(name.as_bytes());
            block[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
            block[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            block[136..147].copy_from_slice(b"00003641100");
            block[156] = *kind;
            block[157..157 + link.len()].copy_from_slice(link.as_bytes());
            block[148..156].fill(b' ');
            let sum: u32 = block.iter().map(|b| u32::from(*b)).sum();
            block[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            out.extend(block);
            out.extend(data.as_bytes());
            out.resize(out.len().next_multiple_of(512), 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    fn bundles_fill_gaps_and_never_leave_the_tree(base: &Path) {
        let tree = base.join("a/b/tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("kept"), "tracked").unwrap();
        fs::write(tree.join("0-bad.tar"), "not a tar archive".repeat(64)).unwrap();
        let long = "d/".to_owned() + &"n".repeat(150);
        let attributes = format!("162 path={long}\n");
        let bundle = tar(&[
            ("../../../out", b'0', "", 0o777, "x"),
            ("kept", b'0', "", 0o644, "stale"),
            ("/kept", b'0', "", 0o644, "absolute"),
            ("none/../kept", b'0', "", 0o644, "dotted"),
            ("d/file", b'0', "", 0o4777, "data"),
            ("d/up", b'2', "../../..", 0o777, ""),
            ("d/abs", b'2', "/etc/passwd", 0o777, ""),
            ("d/link", b'2', "./file", 0o777, ""),
            ("hard", b'1', "d/link", 0o644, ""),
            ("pipe", b'6', "", 0o644, ""),
            (".", b'2', "d", 0o777, ""),
            ("x", b'x', "", 0o644, &attributes),
            ("short", b'0', "", 0o016, "named by the attributes"),
            ("x", b'L', "", 0o644, "first"),
            ("x", b'x', "", 0o644, "15 path=second\n17 mtime=-1000.0\n"),
            ("short", b'0', "", 0o644, "old"),
        ]);
        fs::write(tree.join("1-odd.tar"), &bundle).unwrap();
        fs::write(tree.join("2-cut.tar"), &bundle[..700]).unwrap();
        unpack_vendored_bundles(&tree).unwrap();
        for (name, want) in [
            ("kept", "tracked"),
            ("d/file", "data"),
            (&long, "named by the attributes"),
            ("first", "old"),
        ] {
            assert_eq!(fs::read_to_string(tree.join(name)).unwrap(), want, "{name}");
        }
        // The hard link is the file itself, so its own mode is the one both keep.
        assert!(tree.join("hard").symlink_metadata().unwrap().is_file());
        let status = |name: &str| tree.join(name).metadata().unwrap();
        for (name, mode) in [(long.as_str(), 0o604), ("d/file", 0o644)] {
            assert_eq!(status(name).mode() & 0o7777, mode, "{name}");
        }
        for (name, mtime) in [("first", -1000), ("hard", 1_000_000)] {
            assert_eq!(status(name).mtime(), mtime, "{name}");
        }
        let link = fs::read_link(tree.join("d/link")).unwrap();
        assert_eq!(link, Path::new("file"));
        for absent in ["none", "d/up", "d/abs", "pipe"] {
            assert!(!lexists(&tree.join(absent)), "{absent}");
        }
        for dir in [base, &base.join("a/b")] {
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1, "{}", dir.display());
        }
    }

    /// Trusted only when nobody else can change them. "B" stands for `base` in every row.
    fn native_executables_are_checked(base: &Path) {
        let base = base.canonicalize().unwrap();
        let at = |name: &str| base.join(name).display().to_string();
        let short = |found: Res<String>| {
            let b = |text: String| text.replace(&base.display().to_string(), "B");
            found.map(b).map_err(|why| b(why.to_string()))
        };
        fs::create_dir(base.join("native")).unwrap();
        for (name, mode) in [
            ("ok", 0o755),
            ("group", 0o775),
            ("open", 0o757),
            ("plain", 0o644),
            ("native/mine", 0o600),
        ] {
            fs::write(base.join(name), "").unwrap();
            set_mode(&base.join(name), mode).unwrap();
        }
        symlink("ok", base.join("link")).unwrap();
        symlink("nowhere", base.join("native/gone")).unwrap();
        for (mode, raw, want) in [
            (0o755, at("link"), Ok("B/ok")),
            (0o755, at("ok/"), Ok("B/ok")),
            (0o755, at("group"), Ok("B/group")),
            (0o755, "".into(), Err("must be a non-empty path string")),
            (0o755, "/a\tb".into(), Err("contains control characters")),
            (0o755, "ok".into(), Err("must be an absolute path")),
            (0o755, at("."), Err("is not a regular file: B/.")),
            (0o755, at("plain"), Err("is not executable: B/plain")),
            (
                0o755,
                at("open"),
                Err("must not be group/world-writable: B/open"),
            ),
            (
                0o777,
                at("ok"),
                Err("parent directory is world-writable: B"),
            ),
            (0o1777, at("ok"), Ok("B/ok")),
        ] {
            set_mode(&base, mode).unwrap();
            let want = want
                .map(String::from)
                .map_err(|why| format!("nm: SRC {why}"));
            let found = short(validate_native_executable(&raw, "SRC", "nm"));
            assert_eq!(found, want, "{raw} {mode:o}");
        }
        let cfg =
            obj! { "linux_prefix" => at(""), "native_paths" => obj! { "mapped" => at("ok") } };
        for (row, want) in [
            (obj! { "name" => "mapped" }, Ok("B/ok")),
            (obj! { "name" => "other", "executable" => at("ok") }, Ok("B/ok")),
            (obj! { "name" => "other" }, Err("other is not installed; run sudo mios agents --install")),
            (obj! { "name" => "gone" }, Err("B/native/gone is not a regular executable file")),
            (obj! { "name" => "mine" }, Err("B/native/mine is not executable by this user (mode 600); an update ran as root: sudo chmod 0755 B/native/mine")),
            (obj! { "name" => "sys", "system_owned" => true, "executable" => at("ok") }, Err("sys: system agent payload must be a non-empty path string")),
        ] {
            let found = short(resolve_native_agent_executable(&cfg, &row));
            assert_eq!(found, want.map(String::from).map_err(String::from), "{row:?}");
        }
    }

    #[test]
    fn only_checked_packages_archives_and_executables_are_used() {
        let held = scratch("mios-install-test-").unwrap();
        let at = |name: &str| held.path().join(name);
        for dir in [
            "bundles",
            "trust",
            "source/usr/share/mios",
            "target/usr/libexec",
        ] {
            fs::create_dir_all(at(dir)).unwrap();
        }
        bundles_fill_gaps_and_never_leave_the_tree(&at("bundles"));
        native_executables_are_checked(&at("trust"));

        fs::write(at("from"), "x").unwrap();
        let url = format!("file://{}", at("from").display());
        for (digest, want) in [
            (sha256(&at("from")).unwrap().to_uppercase(), Ok(())),
            (
                "0".repeat(64),
                fail(format!("Agent asset SHA-256 mismatch: {url}")),
            ),
            (
                "".into(),
                fail("SSOT agent asset SHA-256 is missing or invalid"),
            ),
        ] {
            assert_eq!(
                download_agent_asset(&url, &digest, &at("to")),
                want,
                "{digest:?}"
            );
        }

        // A corrupt archive leaves the old binary.
        let (source, target) = (at("source"), at("target"));
        let binary = target.join("usr/libexec/tmux-mcp");
        fs::write(source.join("asset.tgz"), "corrupt").unwrap();
        fs::write(&binary, "previous").unwrap();
        for (path, want) in [
            ("asset.tgz", "tmux-mcp asset checksum mismatch"),
            ("../elsewhere", "tmux-mcp asset is outside source root"),
        ] {
            let table = format!(
                "[mcp.tmux]\nbinary = \"/usr/libexec/tmux-mcp\"\n[mcp.tmux.assets.{ARCH}]\npath = \"{path}\"\nsha256 = \"00\"\n"
            );
            fs::write(source.join("usr/share/mios/mios.toml"), table).unwrap();
            let why = install_native(&source, &target).unwrap_err().to_string();
            assert_eq!(why, want, "{path}");
            assert_eq!(fs::read(&binary).unwrap(), b"previous", "{path}");
        }

        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let vendor: toml::Value = toml::from_str(&fs::read_to_string(vendor).unwrap()).unwrap();
        let cfg = &from_toml(&vendor["agent_cli"]);
        let wanted = python_agent_packages(cfg).unwrap();
        for key in ["aider_package", "vibe_package"] {
            assert!(wanted.contains(&word(cfg, key).unwrap()), "{key}");
        }

        let row = obj! { "name" => "example", "kind" => "python", "package" => "example" };
        let with = |more: Json| row.clone().with(&more);
        let other = with(obj! { "kind" => "cloud", "package" => "other" });
        let system = with(obj! { "system_owned" => true, "package" => "host" });
        let cfg = obj! { "tools" => arr![row.clone(), row.clone(), other, system] };
        assert_eq!(python_agent_packages(&cfg), Ok(vec!["example"]));
        for bad in [Json::Null, "".to_json(), "--help".to_json()] {
            let cfg = obj! { "tools" => arr![with(obj! { "package" => bad.clone() })] };
            let why = python_agent_packages(&cfg).unwrap_err().to_string();
            assert_eq!(
                why, "Missing or invalid agent package for example",
                "{bad:?}"
            );
        }

        let zip = font_zip();
        let mut bad = zip.clone();
        bad[36] ^= 1;
        let stored = ("s.ttf".to_string(), b"hi".to_vec());
        let deflated = ("d/LICENSE".to_string(), vec![b'a'; 40]);
        for (case, bytes, part, want) in [
            ("whole", &zip[..], "", Some(vec![stored, deflated.clone()])),
            ("one member", &zip, "LICENSE", Some(vec![deflated])),
            ("bad checksum", &bad, "", None),
            ("cut", b"PK", "", None),
        ] {
            assert_eq!(unzip(bytes, |name| name.contains(part)), want, "{case}");
        }
        assert_eq!(printable("a\x1b[2J\né"), "a\\u{1b}[2J\\né");
        for (banner, v2) in [
            ("opencode v2.5.1\n", true),
            ("2.0.0", true),
            ("opencode v2.6.0-beta.1", true),
            ("1.19.6", false),
            ("opencode v1.19.6", false),
            ("error: expected v2.5.1", false),
            ("", false),
        ] {
            assert_eq!(is_opencode_v2_banner(banner), v2, "{banner:?}");
        }
    }
}
