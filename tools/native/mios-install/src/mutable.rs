// AI-hint: Artifact-first mutable-host deployment with preserved hardware/state, exact Git source and durable rollback.
// AI-related: mutable_rpm.rs, usr/share/doc/mios/concepts/deploy-model.md
// AI-functions: seal, inventory, plan, apply, rollback, cli
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{lchown, symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const PRESERVE: &[&str] = &[
    "etc",
    "var",
    "home",
    "root",
    "boot",
    "srv",
    "run",
    "proc",
    "sys",
    "dev",
    "tmp",
    "mnt",
    "media",
    "opt",
    "usr/local",
    "usr/lib/modules",
    "usr/lib/firmware",
    "usr/lib/kernel",
    "usr/lib/sysimage",
    "usr/lib/containers/storage",
    "usr/lib/bootc/storage",
    ".git",
];
static SERIAL: AtomicU64 = AtomicU64::new(0);
fn id() -> String {
    format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}
pub fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .ok_or_else(|| format!("missing string field: {k}").into())
}
pub fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().ok_or_else(|| "expected JSON array".into())
}
pub fn object(v: &Value) -> Result<&Map<String, Value>> {
    v.as_object().ok_or_else(|| "expected JSON object".into())
}
pub fn doc(p: &Path) -> Result<Value> {
    Ok(serde_json::from_reader(File::open(p)?)?)
}
pub fn hash(v: &Value) -> Result<String> {
    fn ordered(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let sorted: BTreeMap<_, _> =
                    map.iter().map(|(k, v)| (k.clone(), ordered(v))).collect();
                Value::Object(sorted.into_iter().collect())
            }
            Value::Array(values) => Value::Array(values.iter().map(ordered).collect()),
            other => other.clone(),
        }
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&ordered(v))?)
    ))
}
pub fn sha(p: &Path) -> Result<String> {
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    let mut b = [0u8; 65536];
    loop {
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn sync_dir(p: &Path) -> Result<()> {
    File::open(p)?.sync_all()?;
    Ok(())
}
fn mkdir(p: &Path, mode: u32) -> Result<()> {
    if let Ok(m) = fs::symlink_metadata(p) {
        if !m.is_dir() || m.file_type().is_symlink() {
            return Err(format!("unsafe directory {}", p.display()).into());
        }
        return Ok(());
    }
    let parent = p.parent().ok_or("directory has no parent")?;
    mkdir(parent, mode)?;
    fs::create_dir(p)?;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))?;
    sync_dir(parent)
}
pub fn atomic_json(p: &Path, v: &Value) -> Result<()> {
    let parent = p.parent().ok_or("JSON destination needs parent")?;
    mkdir(parent, 0o700)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut tmp, v)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(p).map_err(|e| e.error)?;
    sync_dir(parent)
}
pub fn relative(p: &str) -> Result<&str> {
    if p.is_empty()
        || p.starts_with('/')
        || p.chars().any(char::is_control)
        || p.split('/').any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err(format!("noncanonical relative path: {p:?}").into());
    }
    Ok(p)
}
pub fn preserved(p: &str) -> bool {
    PRESERVE
        .iter()
        .any(|b| p == *b || p.starts_with(&format!("{b}/")))
}
// Both RPMs can cause an enforcement gap during replacement. Unlike
// hardware exclusions, a version mismatch must remain a visible blocker.
pub(crate) const ENFORCEMENT_RPMS: [&str; 2] = ["fapolicyd", "fapolicyd-selinux"];
pub(crate) const ENFORCEMENT_HOLD: &str = "fapolicyd requires offline recovery or a verified staged image and reviewed reboot with enforcement ready before workloads. Live RPM replay, restart and downgrade are unsafe. Mutable activation is unsupported";

pub(crate) fn enforcement_change(desired: &[Value], installed: &[Value]) -> bool {
    desired.iter().any(|row| {
        row["name"]
            .as_str()
            .is_some_and(|n| ENFORCEMENT_RPMS.contains(&n))
            && !installed.contains(row)
    })
}

fn enforcement_file(name: &str) -> bool {
    matches!(
        name,
        "usr/bin/fapolicyd" | "usr/sbin/fapolicyd" | "usr/lib/systemd/system/fapolicyd.service"
    ) || name.starts_with("usr/lib/systemd/system/fapolicyd.service.d/")
}

pub fn protected_package(n: &str) -> bool {
    n == "gpg-pubkey"
        || n == "kernel"
        || n.starts_with("kernel-")
        || n == "linux-ps5"
        || n.starts_with("linux-ps5-")
        || n.ends_with("firmware")
        || n.contains("firmware-")
}
pub fn leaf(root: &Path, name: &str) -> Result<PathBuf> {
    relative(name)?;
    let mut p = root.to_path_buf();
    let parts: Vec<_> = name.split('/').collect();
    for c in &parts[..parts.len() - 1] {
        p.push(c);
        match fs::symlink_metadata(&p) {
            Ok(m) if !m.is_dir() || m.file_type().is_symlink() => {
                return Err(format!("symlink or non-directory ancestor: {}", p.display()).into())
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(root.join(name))
}
fn b64(bytes: &[u8]) -> String {
    const C: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let a = c[0] as usize;
        let b = *c.get(1).unwrap_or(&0) as usize;
        let d = *c.get(2).unwrap_or(&0) as usize;
        out.push(C[a >> 2] as char);
        out.push(C[((a & 3) << 4) | (b >> 4)] as char);
        out.push(if c.len() > 1 {
            C[((b & 15) << 2) | (d >> 6)] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 { C[d & 63] as char } else { '=' });
    }
    out
}
fn unb64(text: &str) -> Result<Vec<u8>> {
    const C: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if !text.len().is_multiple_of(4) {
        return Err("invalid base64 xattr".into());
    }
    let mut out = Vec::new();
    for c in text.as_bytes().chunks(4) {
        let mut n = [0u8; 4];
        for i in 0..4 {
            n[i] = if c[i] == b'=' {
                0
            } else {
                C.iter()
                    .position(|x| *x == c[i])
                    .ok_or("invalid base64 xattr")? as u8
            };
        }
        out.push((n[0] << 2) | (n[1] >> 4));
        if c[2] != b'=' {
            out.push((n[1] << 4) | (n[2] >> 2));
        }
        if c[3] != b'=' {
            out.push((n[2] << 6) | n[3]);
        }
    }
    if b64(&out) != text {
        return Err("noncanonical base64 xattr".into());
    }
    Ok(out)
}
pub fn describe(p: &Path) -> Result<Value> {
    let m = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(e) => return Err(e.into()),
    };
    let mut v = json!({"mode":m.mode()&0o7777,"uid":m.uid(),"gid":m.gid()});
    if m.is_file() {
        v["kind"] = json!("file");
        v["sha256"] = json!(sha(p)?);
        v["size"] = json!(m.len());
        let mut attrs = BTreeMap::new();
        for name in xattr::list(p)? {
            let key = name.to_str().ok_or("non-UTF8 xattr")?.to_owned();
            let value = xattr::get(p, &name)?.ok_or("xattr disappeared")?;
            attrs.insert(key, b64(&value));
        }
        v["xattrs"] = json!(attrs);
    } else if m.file_type().is_symlink() {
        v["kind"] = json!("symlink");
        v["target"] = json!(fs::read_link(p)?.to_str().ok_or("non-UTF8 link")?);
    } else if m.is_dir() {
        v["kind"] = json!("directory");
    } else {
        return Err(format!("special file outside payload: {}", p.display()).into());
    }
    Ok(v)
}
pub fn run(args: &[String]) -> Result<String> {
    let (program, rest) = args.split_first().ok_or("empty command")?;
    let out = Command::new(program)
        .args(rest)
        .env("LC_ALL", "C")
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "{} failed: {}",
            program,
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(600)
                .collect::<String>()
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}
fn git(gd: &Path, wt: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GIT_")) {
        cmd.env_remove(k);
    }
    // `git fetch` otherwise spawns a detached `git maintenance run --auto`
    // that keeps rewriting packs after the swap, outside the journal.
    cmd.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.file.allow=always",
        "-c",
        "maintenance.auto=false",
        "-c",
        "gc.auto=0",
        "-c",
        "gc.autoDetach=false",
    ])
    .arg(format!("--git-dir={}", gd.display()));
    if args.first() != Some(&"init") {
        cmd.arg(format!("--work-tree={}", wt.display()));
    }
    let out = cmd
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", "/dev/null")
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(500)
                .collect::<String>()
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}
fn walk_filtered(
    p: &Path,
    base: &Path,
    out: &mut Vec<String>,
    directories: bool,
    skip_preserved: bool,
) -> Result<()> {
    if !p.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(p)? {
        let q = entry?.path();
        let m = fs::symlink_metadata(&q)?;
        let n = q
            .strip_prefix(base)?
            .to_str()
            .ok_or("non-UTF8 path")?
            .to_owned();
        if m.is_dir() {
            if skip_preserved && preserved(&n) {
                out.push(n);
                continue;
            }
            if directories {
                out.push(n);
            }
            walk_filtered(&q, base, out, directories, skip_preserved)?;
        } else {
            out.push(n);
        }
    }
    Ok(())
}
fn walk(p: &Path, base: &Path, out: &mut Vec<String>, directories: bool) -> Result<()> {
    walk_filtered(p, base, out, directories, false)
}
pub fn git_state(root: &Path, override_dir: Option<&Path>) -> Result<Value> {
    let default = root.join(".git");
    let gd = override_dir.unwrap_or(&default);
    let m = match fs::symlink_metadata(gd) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(e) => return Err(e.into()),
    };
    if !m.is_dir() || m.file_type().is_symlink() {
        return Err("root .git must be a real directory (bootc pointers use firstboot, not mutable updater)".into());
    }
    let mut entries = Vec::new();
    walk(gd, gd, &mut entries, true)?;
    entries.sort();
    let mut hashes = vec![json!([".", null, m.uid(), m.gid(), m.mode() & 0o7777])];
    for n in entries {
        let p = gd.join(&n);
        let m = fs::symlink_metadata(&p)?;
        if m.file_type().is_symlink() {
            return Err("Git metadata contains a symlink".into());
        }
        hashes.push(json!([
            n,
            if m.is_file() { Some(sha(&p)?) } else { None },
            m.uid(),
            m.gid(),
            m.mode() & 0o7777
        ]));
    }
    Ok(
        json!({"head":git(gd,root,&["rev-parse","HEAD"])?.trim(),"branch":git(gd,root,&["symbolic-ref","--quiet","HEAD"]).ok().map(|v|v.trim().to_owned()),
        "staged":!git(gd,root,&["diff","--cached","--no-ext-diff","--no-textconv","--name-only","HEAD"])?.trim().is_empty(),"sha256":hash(&json!(hashes))?}),
    )
}
fn oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64)
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn add_boundary(bundle: &Path, commit: &str, gd: &Path) -> Result<()> {
    let side = bundle
        .parent()
        .ok_or("bundle parent")?
        .join("source.shallow");
    if !side.exists() {
        return Ok(());
    }
    if fs::read_to_string(side)? != format!("{commit}\n") {
        return Err("source.shallow must contain only exact release commit".into());
    }
    let p = gd.join("shallow");
    let old = fs::read_to_string(&p).unwrap_or_default();
    let mut lines: BTreeSet<_> = old.lines().map(str::to_owned).collect();
    lines.insert(commit.into());
    fs::write(p, lines.into_iter().collect::<Vec<_>>().join("\n") + "\n")?;
    Ok(())
}
/// True when every parent of `commit` is present, so no shallow boundary is
/// needed to keep the repository connected. A root commit has no parents.
fn parents_present(gd: &Path, wt: &Path, commit: &str) -> Result<bool> {
    let raw = git(gd, wt, &["cat-file", "commit", commit])?;
    for line in raw.lines().take_while(|l| !l.is_empty()) {
        if let Some(parent) = line.strip_prefix("parent ") {
            if !oid(parent) {
                return Err("malformed release commit parent".into());
            }
            if git(gd, wt, &["cat-file", "-e", &format!("{parent}^{{commit}}")]).is_err() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn source_repository(bundle: &Path, commit: &str, dst: &Path) -> Result<Vec<String>> {
    if !oid(commit) {
        return Err("release_commit must be exact Git OID".into());
    }
    mkdir(dst, 0o700)?;
    git(dst, dst, &["init", "--bare"])?;
    add_boundary(bundle, commit, dst)?;
    let b = bundle.to_str().ok_or("bundle path")?;
    git(dst, dst, &["bundle", "verify", b])?;
    git(
        dst,
        dst,
        &[
            "fetch",
            "--no-auto-gc",
            "--no-tags",
            b,
            "HEAD:refs/heads/main",
        ],
    )?;
    if git(dst, dst, &["rev-parse", "refs/heads/main"])?.trim() != commit {
        return Err("source bundle HEAD does not match release_commit".into());
    }
    git(dst, dst, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
    git(dst, dst, &["read-tree", commit])?;
    git(dst, dst, &["fsck", "--full", "--strict"])?;
    git(dst, dst, &["ls-tree", "-rz", "--name-only", commit])?
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(|s| Ok(relative(s)?.to_owned()))
        .collect()
}
fn verified_seed(root: &Path, commit: &str) -> Result<PathBuf> {
    let seed = leaf(root, "usr/share/mios/source/git-seed")?;
    if !fs::symlink_metadata(&seed)?.is_dir() {
        return Err("invalid baked source seed".into());
    }
    let mut paths = Vec::new();
    walk(&seed, &seed, &mut paths, true)?;
    let mut packs = BTreeMap::new();
    for n in paths {
        let p = seed.join(&n);
        let m = fs::symlink_metadata(&p)?;
        if m.file_type().is_symlink() {
            return Err("source seed contains symlink".into());
        }
        if m.is_dir() {
            if !["refs", "refs/heads", "objects", "objects/pack"].contains(&n.as_str()) {
                return Err("source seed contains private directory".into());
            }
        } else if n.starts_with("objects/pack/pack-")
            && (n.ends_with(".pack") || n.ends_with(".idx"))
        {
            packs.insert(
                p.file_name()
                    .ok_or("pack name")?
                    .to_str()
                    .ok_or("pack name UTF8")?
                    .to_owned(),
                sha(&p)?,
            );
        } else if !["HEAD", "shallow", "refs/heads/main"].contains(&n.as_str()) {
            return Err("source seed contains private metadata".into());
        }
    }
    let receipt = doc(&seed.parent().ok_or("seed parent")?.join("revision.json"))?;
    if packs.len() != 2
        || receipt["pack_sha256"] != json!(packs)
        || receipt["commit"] != commit
        || fs::read_to_string(seed.join("HEAD"))? != "ref: refs/heads/main\n"
        || fs::read_to_string(seed.join("refs/heads/main"))?.trim() != commit
        || fs::read_to_string(seed.join("shallow"))? != format!("{commit}\n")
    {
        return Err("source seed revision/pack receipt mismatch".into());
    }
    if receipt["tree"] != git(&seed, root, &["rev-parse", &format!("{commit}^{{tree}}")])?.trim() {
        return Err("source seed tree mismatch".into());
    }
    Ok(seed)
}
/// Verify a baked sanitized seed without declaring the rootfs a complete image.
pub fn check_source(root: &Path, commit: &str) -> Result<Value> {
    let seed = verified_seed(root, commit)?;
    let temp = tempfile::tempdir()?;
    let bundle = temp.path().join("source.bundle");
    git(
        &seed,
        root,
        &[
            "bundle",
            "create",
            bundle.to_str().ok_or("bundle path")?,
            "HEAD",
        ],
    )?;
    fs::copy(seed.join("shallow"), temp.path().join("source.shallow"))?;
    let tracked = source_repository(&bundle, commit, &temp.path().join("git"))?;
    Ok(
        json!({"source_verified":true, "release_commit":commit, "tracked_paths":tracked.len(), "complete_image_verified":false}),
    )
}

pub fn rpm_inventory(root: &Path) -> Result<Value> {
    let out = run(&[
        "rpm".into(),
        "--root".into(),
        root.canonicalize()?.display().to_string(),
        "-qa".into(),
        "--qf".into(),
        "%{NAME}\t%{ARCH}\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}\n".into(),
    ])?;
    let mut rows = Vec::new();
    for line in out.lines() {
        let v: Vec<_> = line.split('\t').collect();
        if v.len() != 3 {
            return Err("malformed RPM inventory".into());
        }
        rows.push(json!({"name":v[0],"arch":v[1],"evr":v[2]}));
    }
    rows.sort_by_key(|p| {
        (
            p["name"].to_string(),
            p["arch"].to_string(),
            p["evr"].to_string(),
        )
    });
    Ok(json!(rows))
}
pub fn fedora_abi(packages: &Value) -> Result<Value> {
    let mut versions = BTreeSet::new();
    for p in array(packages)? {
        if p["name"] == "fedora-release-common" {
            let v = s(p, "evr")?
                .split(':')
                .next_back()
                .ok_or("EVR")?
                .split('-')
                .next()
                .ok_or("EVR")?;
            versions.insert(v.to_owned());
        }
    }
    if versions.len() != 1 {
        return Err("exact Fedora release package identity unavailable".into());
    }
    Ok(json!({"family":"fedora","release":versions.into_iter().next()}))
}
fn os_release(root: &Path) -> Value {
    let mut out = Map::new();
    if let Ok(text) = fs::read_to_string(root.join("usr/lib/os-release")) {
        for l in text.lines() {
            if let Some((k, v)) = l.split_once('=') {
                if ["ID", "VERSION_ID"].contains(&k) {
                    out.insert(k.into(), json!(v.trim_matches('"')));
                }
            }
        }
    }
    Value::Object(out)
}
fn rpm_owner(path: &Path, item: &Value, reference: Option<&Vec<String>>) -> Result<String> {
    let Some(r) = reference else {
        return Ok("mios".into());
    };
    if r.len() != 6 {
        return Err("RPM payload metadata malformed".into());
    }
    let mut pristine = item["mode"].as_u64() == Some(r[3].parse::<u64>()? & 0o7777);
    if item["kind"] == "symlink" {
        pristine &= item["target"] == r[2];
    } else if item["kind"] == "file" {
        let actual = match r[4].as_str() {
            "8" => s(item, "sha256")?.into(),
            "1" | "2" | "9" | "10" => {
                let tool = match r[4].as_str() {
                    "1" => "md5sum",
                    "2" => "sha1sum",
                    "9" => "sha384sum",
                    _ => "sha512sum",
                };
                run(&[tool.into(), path.display().to_string()])?
                    .split_whitespace()
                    .next()
                    .ok_or("digest unavailable")?
                    .to_owned()
            }
            _ => return Err("unsupported RPM file digest".into()),
        };
        if r[1].is_empty() {
            return Err("RPM file digest unavailable".into());
        }
        pristine &= actual == r[1];
        if !r[5].is_empty() || item["xattrs"].get("security.capability").is_some() {
            let caps = run(&["getcap".into(), path.display().to_string()])?;
            let actual = caps
                .trim()
                .strip_prefix(&path.display().to_string())
                .unwrap_or("")
                .trim();
            pristine &= actual == r[5];
        }
    }
    Ok(format!(
        "{}:{}",
        if pristine { "rpm" } else { "mios-overlay" },
        r[0]
    ))
}
/// Every RPM payload row: path, package, digest, link target, mode, digest
/// algorithm and capabilities, with "(none)" read as empty.
fn rpm_file_rows(root: &Path) -> Result<Vec<Vec<String>>> {
    let rows=run(&["rpm".into(),"--root".into(),root.display().to_string(),"-qa".into(),"--qf".into(),"[%{FILENAMES}\t%{=NAME}\t%{FILEDIGESTS}\t%{FILELINKTOS}\t%{FILEMODES}\t%{=FILEDIGESTALGO}\t%{FILECAPS}\n]".into()])?;
    rows.lines()
        .map(|row| {
            let v: Vec<String> = row
                .split('\t')
                .map(|v| {
                    if v == "(none)" {
                        String::new()
                    } else {
                        v.to_owned()
                    }
                })
                .collect();
            if v.len() != 7 {
                return Err("malformed RPM payload metadata".into());
            }
            Ok(v)
        })
        .collect()
}
/// Host paths whose RPM owners stay host-owned: boot chain, kernel modules,
/// firmware and local helpers. Kernel and kmod packages still record the
/// unmerged /lib paths, which resolve into /usr/lib on a merged-usr host.
pub const HARDWARE_PREFIXES: &[&str] = &[
    "boot/",
    "usr/lib/modules/",
    "lib/modules/",
    "usr/lib/firmware/",
    "lib/firmware/",
    "usr/local/",
];
/// Packages owning a regular file under `HARDWARE_PREFIXES`. Directories and
/// symlinks such as filesystem's /usr/local/sbin do not make an owner.
pub fn hardware_owners(root: &Path) -> Result<Value> {
    let mut owners = BTreeSet::new();
    for v in rpm_file_rows(root)? {
        let path = v[0].trim_start_matches('/');
        let regular = v[4].parse::<u32>().is_ok_and(|m| m & 0o170000 == 0o100000);
        let hardware = HARDWARE_PREFIXES.iter().any(|p| path.starts_with(p));
        if hardware && regular && !v[1].is_empty() {
            owners.insert(v[1].clone());
        }
    }
    Ok(json!(owners))
}
fn hardware_set(live: &Value) -> BTreeSet<&str> {
    live["hardware_package_owners"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
pub fn seal(artifact: &Path, commit: &str, digest: &str) -> Result<Value> {
    let artifact = artifact.canonicalize()?;
    let root = artifact.join("rootfs");
    let bundle = artifact.join("source.bundle");
    if !root.is_dir() || root.is_symlink() {
        return Err("artifact requires real rootfs directory".into());
    }
    if digest.len() != 71
        || !digest.starts_with("sha256:")
        || !digest[7..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("image_digest must be verified OCI sha256".into());
    }
    if !bundle.exists() {
        let seed = verified_seed(&root, commit)?;
        git(
            &seed,
            &root,
            &[
                "bundle",
                "create",
                bundle.to_str().ok_or("bundle path")?,
                "HEAD",
            ],
        )?;
        fs::copy(seed.join("shallow"), artifact.join("source.shallow"))?;
    }
    let tmp = tempfile::tempdir()?;
    let tracked = source_repository(&bundle, commit, &tmp.path().join("git"))?;
    let packages = rpm_inventory(&root)?;
    if array(&packages)?.is_empty() {
        return Err("full image RPM inventory missing".into());
    }
    let mut ownership = BTreeMap::new();
    for v in rpm_file_rows(&root)? {
        ownership.insert(v[0].trim_start_matches('/').to_owned(), v[1..].to_vec());
    }
    let mut candidates: BTreeSet<String> = tracked.into_iter().filter(|n| !preserved(n)).collect();
    for name in ["bin", "sbin", "lib", "lib64"] {
        if fs::symlink_metadata(root.join(name)).is_ok() {
            candidates.insert(name.into());
        }
    }
    for prefix in ["usr", "v1"] {
        let mut paths = Vec::new();
        walk_filtered(&root.join(prefix), &root, &mut paths, false, true)?;
        candidates.extend(paths);
    }
    let mut files = Map::new();
    let mut omitted = Vec::new();
    for name in candidates {
        let reference = ownership.get(&name);
        if preserved(&name) || reference.is_some_and(|r| protected_package(&r[0])) {
            omitted.push(name);
            continue;
        }
        let p = leaf(&root, &name)?;
        let item = describe(&p)?;
        if item.is_null() {
            return Err(format!("source-tracked payload missing: {name}").into());
        }
        if item["kind"] == "directory" {
            continue;
        }
        let owner = rpm_owner(&p, &item, reference)?;
        files.insert(name, json!({"expected":item,"owner":owner}));
    }
    let shallow = artifact.join("source.shallow");
    let v = json!({"schema":1,"release_commit":commit,"image_digest":digest,"source_bundle_sha256":sha(&bundle)?,"source_shallow_sha256":if shallow.exists(){Some(sha(&shallow)?)}else{None},"os_release":os_release(&root),"abi":fedora_abi(&packages)?,"files":files,"packages":packages,"preserved_image_paths":omitted,"scope":"full-image-owned-files-and-rpm","activation":"separate coordinated service/trust/container refresh; no automatic restart"});
    atomic_json(&artifact.join("release.json"), &v)?;
    Ok(v)
}
pub fn validate_artifact(artifact: &Path) -> Result<Value> {
    if !fs::symlink_metadata(artifact.join("rootfs"))?.is_dir() {
        return Err("artifact rootfs must be a real directory".into());
    }
    let v = doc(&artifact.join("release.json"))?;
    if v["schema"] != 1 || v["scope"] != "full-image-owned-files-and-rpm" {
        return Err("unsupported or incomplete release manifest".into());
    }
    let digest = s(&v, "image_digest")?;
    if digest.len() != 71
        || !digest.starts_with("sha256:")
        || !digest[7..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("verified OCI digest missing".into());
    }
    if v["source_bundle_sha256"] != sha(&artifact.join("source.bundle"))? {
        return Err("source bundle digest changed".into());
    }
    let sh = artifact.join("source.shallow");
    if v["source_shallow_sha256"] != json!(if sh.exists() { Some(sha(&sh)?) } else { None }) {
        return Err("source shallow digest changed".into());
    }
    if array(&v["packages"])?.is_empty() || object(&v["files"])?.is_empty() {
        return Err("full artifact inventory missing".into());
    }
    for (name, entry) in object(&v["files"])? {
        relative(name)?;
        let owner = s(entry, "owner")?;
        if preserved(name)
            || owner.strip_prefix("rpm:").is_some_and(protected_package)
            || owner
                .strip_prefix("mios-overlay:")
                .is_some_and(protected_package)
        {
            return Err(format!("preserved path/package in manifest: {name}").into());
        }
        if describe(&leaf(&artifact.join("rootfs"), name)?)? != entry["expected"] {
            return Err(format!("artifact payload changed: {name}").into());
        }
    }
    let tmp = tempfile::tempdir()?;
    source_repository(
        &artifact.join("source.bundle"),
        s(&v, "release_commit")?,
        &tmp.path().join("git"),
    )?;
    Ok(v)
}
pub fn inventory(root: &Path, manifest: &Value) -> Result<Value> {
    let root = root.canonicalize()?;
    let mut files = Map::new();
    let mut errors = Map::new();
    for name in object(&manifest["files"])?.keys() {
        match leaf(&root, name).and_then(|p| describe(&p)) {
            Ok(v) => {
                files.insert(name.clone(), v);
            }
            Err(e) => {
                errors.insert(name.clone(), json!(e.to_string()));
            }
        }
    }
    let repository = git_state(&root, None).unwrap_or_else(|e| json!({"error":e.to_string()}));
    let packages = rpm_inventory(&root)?;
    let identity = root.join("etc/machine-id");
    Ok(
        json!({"schema":1,"root":root,"host_id":if identity.is_file(){Some(sha(&identity)?)}else{None},"os_release":os_release(&root),"abi":fedora_abi(&packages)?,"bootc":root.join("run/ostree-booted").exists()||root.join("sysroot/ostree/repo").exists(),"packages":packages,"hardware_package_owners":hardware_owners(&root)?,"dnf_state":crate::mutable_rpm::dnf_state(&root)?,"files":files,"errors":errors,"git":repository}),
    )
}
pub fn package_plan(manifest: &Value, live: &Value) -> Result<Value> {
    let mut result = Vec::new();
    let hardware = hardware_set(live);
    for p in array(&manifest["packages"])? {
        let name = s(p, "name")?;
        if protected_package(name) || hardware.contains(name) {
            continue;
        }
        if array(&live["packages"])?.contains(p) {
            continue;
        }
        let current: Vec<_> = array(&live["packages"])?
            .iter()
            .filter(|v| v["name"] == p["name"] && v["arch"] == p["arch"])
            .map(|v| v["evr"].clone())
            .collect();
        let mut entry = p.clone();
        entry["action"] = json!(if current.is_empty() {
            "install"
        } else {
            "replace"
        });
        entry["current"] = json!(current);
        entry["requires_reviewed_rpm_transaction"] = json!(true);
        result.push(entry);
    }
    Ok(json!(result))
}
pub fn plan(manifest: &Value, live: &Value, baseline: &Value, reviews: &Value) -> Result<Value> {
    let mut actions = Vec::new();
    let mut blockers = Vec::new();
    if manifest["scope"] != "full-image-owned-files-and-rpm"
        || array(&manifest["packages"])?.is_empty()
    {
        blockers.push("complete verified image artifact absent".to_owned());
    }
    if live["bootc"] == true {
        blockers.push("host is bootc-managed".into());
    }
    if manifest["abi"].is_null() || manifest["abi"] != live["abi"] {
        blockers.push(
            "Fedora userspace identity differs; reviewed package/ABI migration required".into(),
        );
    }
    let packages = package_plan(manifest, live)?;
    if enforcement_change(array(&manifest["packages"])?, array(&live["packages"])?) {
        blockers.push(ENFORCEMENT_HOLD.into());
    } else if !array(&packages)?.is_empty() {
        blockers.push("RPM transaction required before owned-file apply".into());
    }
    let hardware = hardware_set(live);
    let mut hardware_preserved = Vec::new();
    for (name, entry) in object(&manifest["files"])? {
        relative(name)?;
        if preserved(name) {
            return Err("preserved manifest path".into());
        }
        let owner = s(entry, "owner")?;
        // Packages owning the host's boot chain, modules or firmware stay at
        // the host version, so their image payload is never applied.
        if owner
            .split_once(':')
            .is_some_and(|(_, package)| hardware.contains(package))
        {
            hardware_preserved.push(name.clone());
            continue;
        }
        let before = &live["files"][name];
        let after = &entry["expected"];
        if let Some(error) = live["errors"].get(name) {
            blockers.push(format!("{name}: {error}"));
            continue;
        }
        if before == after {
            actions.push(json!({"path":name,"action":"keep","before":before,"after":after}));
            continue;
        }
        if enforcement_file(name)
            || owner
                .split_once(':')
                .is_some_and(|(_, p)| ENFORCEMENT_RPMS.contains(&p))
        {
            blockers.push(format!("{name}: {ENFORCEMENT_HOLD}"));
            continue;
        }
        if owner.starts_with("rpm:") {
            blockers.push(format!(
                "{name}: RPM-owned bytes differ; package repair required"
            ));
            continue;
        }
        if before["kind"] == "directory" {
            blockers.push(format!("{name}: refuses directory replacement"));
            continue;
        }
        if !before.is_null()
            && *before != baseline["files"][name]
            && *before != reviews["files"][name]
        {
            blockers.push(format!(
                "{name}: live change has no matching baseline or reviewed fingerprint"
            ));
            continue;
        }
        actions.push(json!({"path":name,"action":if before.is_null(){"install"}else{"replace"},"before":before,"after":after}));
    }
    let g = &live["git"];
    if g["staged"] == true {
        blockers.push("root Git index has staged operator changes".into());
    }
    if !g.is_null() && g["branch"] != "refs/heads/main" {
        blockers.push("root Git HEAD is not owned main branch".into());
    }
    if !g.is_null() && (g.get("error").is_some() || *g != baseline["git"] && *g != reviews["git"]) {
        blockers.push("root Git metadata has no matching baseline or reviewed fingerprint".into());
    }
    Ok(
        json!({"schema":1,"manifest_sha256":hash(manifest)?,"inventory_sha256":hash(live)?,"release_commit":manifest["release_commit"],"image_digest":manifest["image_digest"],"root":live["root"],"actions":actions,"hardware_preserved":hardware_preserved,"package_plan":packages,"ready":blockers.is_empty(),"blockers":blockers,"before_git":g,"preserve_prefixes":PRESERVE,"deletions":[],"restarts":[],"baseline":baseline,"reviews":reviews}),
    )
}

fn copy_leaf(
    source: &Path,
    destination: &Path,
    expected: &Value,
    before: Option<&Value>,
) -> Result<()> {
    let parent = destination.parent().ok_or("leaf parent")?;
    mkdir(parent, 0o755)?;
    let temp = parent.join(format!(".mios-stage-{}", id()));
    let work = (|| -> Result<()> {
        match s(expected, "kind")? {
            "symlink" => symlink(s(expected, "target")?, &temp)?,
            "file" => {
                let mut src = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(source)?;
                let mut dst = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&temp)?;
                std::io::copy(&mut src, &mut dst)?;
            }
            _ => return Err("unsupported payload leaf".into()),
        }
        lchown(
            &temp,
            Some(expected["uid"].as_u64().ok_or("uid missing")?.try_into()?),
            Some(expected["gid"].as_u64().ok_or("gid missing")?.try_into()?),
        )?;
        if expected["kind"] == "file" {
            fs::set_permissions(
                &temp,
                fs::Permissions::from_mode(
                    expected["mode"]
                        .as_u64()
                        .ok_or("mode missing")?
                        .try_into()?,
                ),
            )?;
            // Ownership changes clear file capabilities; restore all xattrs afterwards.
            for (name, value) in object(&expected["xattrs"])? {
                xattr::set(
                    &temp,
                    name,
                    &unb64(value.as_str().ok_or("xattr encoding")?)?,
                )?;
            }
            File::open(&temp)?.sync_all()?;
        }
        if describe(&temp)? != *expected {
            return Err(format!("staged copy differs: {}", destination.display()).into());
        }
        if let Some(before) = before {
            if describe(destination)? != *before {
                return Err(format!(
                    "destination changed during staging: {}",
                    destination.display()
                )
                .into());
            }
        }
        fs::rename(&temp, destination)?;
        sync_dir(parent)
    })();
    if fs::symlink_metadata(&temp).is_ok() {
        let _ = fs::remove_file(&temp);
    }
    work
}
fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    mkdir(destination, 0o700)?;
    for e in fs::read_dir(source)? {
        let p = e?.path();
        let q = destination.join(p.file_name().ok_or("tree name")?);
        let m = fs::symlink_metadata(&p)?;
        if m.is_dir() {
            copy_tree(&p, &q)?;
            fs::set_permissions(&q, m.permissions())?;
        } else if m.is_file() {
            copy_leaf(&p, &q, &describe(&p)?, None)?;
        } else {
            return Err("Git metadata must not contain links/special files".into());
        }
    }
    let metadata = fs::symlink_metadata(source)?;
    lchown(destination, Some(metadata.uid()), Some(metadata.gid()))?;
    fs::set_permissions(destination, metadata.permissions())?;
    for name in xattr::list(source)? {
        let value = xattr::get(source, &name)?.ok_or("directory xattr disappeared")?;
        xattr::set(destination, &name, &value)?;
    }
    sync_dir(destination)
}
fn lock(root: &Path) -> Result<File> {
    let dir = leaf(root, "run/lock")?;
    mkdir(&dir, 0o755)?;
    let path = dir.join("mios-mutable-deploy.lock");
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let m = f.metadata()?;
    let uid = run(&["id".into(), "-u".into()])?.trim().parse::<u32>()?;
    if m.uid() != uid || m.mode() & 0o022 != 0 || !m.is_file() {
        return Err("unsafe deployment lock ownership/permissions".into());
    }
    f.try_lock()
        .map_err(|_| "another mutable deployment/rollback is running")?;
    Ok(f)
}
fn free_space(path: &Path) -> Result<u64> {
    let mut p = path;
    while !p.exists() {
        p = p.parent().ok_or("space-check ancestor")?;
    }
    run(&[
        "df".into(),
        "-B1".into(),
        "--output=avail".into(),
        p.display().to_string(),
    ])?
    .lines()
    .last()
    .ok_or("df output")?
    .trim()
    .parse::<u64>()
    .map_err(Into::into)
}
fn private_transaction(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok() {
        return Err("transaction directory already exists".into());
    }
    mkdir(path, 0o700)?;
    private_existing(path)
}
fn private_existing(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    let uid = run(&["id".into(), "-u".into()])?.trim().parse::<u32>()?;
    if !m.is_dir() || m.uid() != uid || m.mode() & 0o077 != 0 {
        return Err("transaction is not private".into());
    }
    Ok(())
}
pub fn rollback(transaction: &Path, root: &Path) -> Result<Value> {
    if !transaction.is_absolute() {
        return Err("transaction path must be absolute".into());
    }
    let root = root.canonicalize()?;
    let _guard = lock(&root)?;
    rollback_locked(transaction, &root)
}
fn rollback_locked(transaction: &Path, root: &Path) -> Result<Value> {
    private_existing(transaction)?;
    let mut j = doc(&transaction.join("journal.json"))?;
    if s(&j, "root")? != root.to_str().ok_or("root UTF8")? {
        return Err("rollback root differs from journal".into());
    }
    let tid = s(&j, "id")?.to_owned();
    if tid.is_empty() || !tid.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return Err("invalid journal id".into());
    }
    let backup_git = root.join(format!(".git.mios-backup-{tid}"));
    let mut blockers = Vec::new();
    for (index, item) in array(&j["applied"])?.iter().enumerate() {
        let name = s(item, "path")?;
        if preserved(name) {
            return Err("journal touches preserved path".into());
        }
        if enforcement_file(name) {
            return Err(ENFORCEMENT_HOLD.into());
        }
        if s(item, "backup")? != index.to_string() {
            return Err("noncanonical journal backup".into());
        }
        let current = describe(&leaf(root, name)?)?;
        if current != item["before"] && current != item["after"] {
            blockers.push(name.to_owned());
        }
        if !item["before"].is_null()
            && describe(&transaction.join("backup").join(index.to_string()))? != item["before"]
        {
            blockers.push(format!("{name} backup"));
        }
    }
    let current_git = git_state(root, None)?;
    if j["git_intent"] == true {
        if current_git != j["before_git"] && current_git != j["after_git"] && !current_git.is_null()
        {
            blockers.push(".git".into());
        }
        if current_git != j["before_git"]
            && !j["before_git"].is_null()
            && git_state(root, Some(&backup_git))? != j["before_git"]
        {
            blockers.push(".git backup".into());
        }
    } else if current_git != j["before_git"] {
        blockers.push(".git".into());
    }
    if !blockers.is_empty() {
        return Err(format!(
            "rollback preserves post-deploy edits: {}",
            blockers.join(", ")
        )
        .into());
    }
    if j["git_intent"] == true && current_git != j["before_git"] {
        if !current_git.is_null() {
            fs::rename(
                root.join(".git"),
                root.join(format!(".git.mios-rolled-back-{tid}")),
            )?;
            sync_dir(root)?;
        }
        if !j["before_git"].is_null() {
            fs::rename(backup_git, root.join(".git"))?;
            sync_dir(root)?;
        }
        j["git_installed"] = json!(false);
        atomic_json(&transaction.join("journal.json"), &j)?;
    }
    for item in array(&j["applied"])?.iter().rev() {
        let p = leaf(root, s(item, "path")?)?;
        if describe(&p)? == item["before"] {
            continue;
        }
        if item["before"].is_null() {
            fs::remove_file(&p)?;
            sync_dir(p.parent().ok_or("rollback parent")?)?;
        } else {
            copy_leaf(
                &transaction.join("backup").join(s(item, "backup")?),
                &p,
                &item["before"],
                Some(&item["after"]),
            )?;
        }
    }
    j["state"] = json!("rolled-back");
    atomic_json(&transaction.join("journal.json"), &j)?;
    Ok(j)
}
pub fn apply(artifact: &Path, root: &Path, saved: &Value, transaction: &Path) -> Result<Value> {
    if !transaction.is_absolute() {
        return Err("transaction path must be absolute".into());
    }
    let root = root.canonicalize()?;
    let artifact = artifact.canonicalize()?;
    let _guard = lock(&root)?;
    let manifest = validate_artifact(&artifact)?;
    let live = inventory(&root, &manifest)?;
    let fresh = plan(&manifest, &live, &saved["baseline"], &saved["reviews"])?;
    if fresh["ready"] != true || fresh != *saved {
        return Err("plan blocked or stale; inventory and review again".into());
    }
    // On a live root ("/") the artifact is always inside the root; it must
    // then sit under a preserved prefix that apply never writes.
    if let Ok(inside) = artifact.strip_prefix(&root) {
        let inside = inside.to_str().ok_or("artifact path")?;
        if inside.is_empty() || !preserved(inside) || inside.split('/').next() == Some(".git") {
            return Err("artifact must be outside the root or under a preserved prefix".into());
        }
    }
    let mut bytes = 16 * 1024 * 1024 + 3 * fs::metadata(artifact.join("source.bundle"))?.len();
    bytes += serde_json::to_vec(saved)?.len() as u64 * 3
        + serde_json::to_vec(&manifest)?.len() as u64 * 2
        + serde_json::to_vec(&live)?.len() as u64;
    for item in array(&fresh["actions"])? {
        if item["action"] != "keep" {
            bytes += item["after"]["size"].as_u64().unwrap_or(0)
                + item["before"]["size"].as_u64().unwrap_or(0);
        }
    }
    // Include existing Git history, not merely the incoming release pack.
    if !live["git"].is_null() {
        let mut files = Vec::new();
        walk(&root.join(".git"), &root.join(".git"), &mut files, false)?;
        for name in files {
            bytes += fs::metadata(root.join(".git").join(name))?.len();
        }
    }
    if free_space(&root)?.min(free_space(transaction)?) < bytes {
        return Err("insufficient space for payload and rollback backups".into());
    }
    private_transaction(transaction)?;
    mkdir(&transaction.join("backup"), 0o700)?;
    let source_git = transaction.join("source.git");
    source_repository(
        &artifact.join("source.bundle"),
        s(&manifest, "release_commit")?,
        &source_git,
    )?;
    for (key, value) in [
        ("core.bare", "false"),
        ("core.worktree", root.to_str().ok_or("root path")?),
        ("core.hooksPath", "/dev/null"),
        ("core.fsmonitor", "false"),
    ] {
        git(&source_git, &root, &["config", key, value])?;
    }
    let tid = id();
    let mut j = json!({"schema":1,"id":tid,"root":root,"release_commit":manifest["release_commit"],"before_git":live["git"],"applied":[],"state":"prepared","git_installed":false});
    atomic_json(&transaction.join("plan.json"), saved)?;
    atomic_json(&transaction.join("journal.json"), &j)?;
    let result = (|| -> Result<Value> {
        for item in array(&fresh["actions"])? {
            if item["action"] == "keep" {
                continue;
            }
            let name = s(item, "path")?;
            let dest = leaf(&root, name)?;
            if describe(&dest)? != item["before"] {
                return Err(format!("live file changed during apply: {name}").into());
            }
            let n = array(&j["applied"])?.len().to_string();
            if !item["before"].is_null() {
                copy_leaf(
                    &dest,
                    &transaction.join("backup").join(&n),
                    &item["before"],
                    None,
                )?;
            }
            let mut record = item.clone();
            record["backup"] = json!(n);
            j["applied"]
                .as_array_mut()
                .ok_or("journal applied")?
                .push(record);
            atomic_json(&transaction.join("journal.json"), &j)?;
            copy_leaf(
                &leaf(&artifact.join("rootfs"), name)?,
                &dest,
                &item["after"],
                Some(&item["before"]),
            )?;
        }
        if git_state(&root, None)? != live["git"] {
            return Err("root Git metadata changed during apply".into());
        }
        let staged = root.join(format!(".git.mios-stage-{tid}"));
        let backup = root.join(format!(".git.mios-backup-{tid}"));
        if fs::symlink_metadata(&staged).is_ok() || fs::symlink_metadata(&backup).is_ok() {
            return Err("Git staging collision".into());
        }
        if live["git"].is_null() {
            copy_tree(&source_git, &staged)?;
        } else {
            copy_tree(&root.join(".git"), &staged)?;
            let shallow = staged.join("shallow");
            let shallow_before = match fs::read(&shallow) {
                Ok(v) => Some(v),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            add_boundary(
                &artifact.join("source.bundle"),
                s(&manifest, "release_commit")?,
                &staged,
            )?;
            git(
                &staged,
                &root,
                &[
                    "fetch",
                    "--no-auto-gc",
                    "--no-tags",
                    "--no-write-fetch-head",
                    artifact
                        .join("source.bundle")
                        .to_str()
                        .ok_or("bundle path")?,
                    "HEAD",
                ],
            )?;
            // The release boundary is only needed when the host history lacks
            // the release commit's parents; otherwise keep the host's own
            // shallow state so its existing history stays connected.
            if parents_present(&staged, &root, s(&manifest, "release_commit")?)? {
                match shallow_before {
                    Some(v) => fs::write(&shallow, v)?,
                    None if fs::symlink_metadata(&shallow).is_ok() => fs::remove_file(&shallow)?,
                    None => {}
                }
            }
            git(
                &staged,
                &root,
                &[
                    "update-ref",
                    &format!("refs/mios/deploy-backup/{tid}"),
                    s(&live["git"], "head")?,
                ],
            )?;
            git(
                &staged,
                &root,
                &[
                    "update-ref",
                    "refs/heads/main",
                    s(&manifest, "release_commit")?,
                    s(&live["git"], "head")?,
                ],
            )?;
            git(
                &staged,
                &root,
                &["read-tree", s(&manifest, "release_commit")?],
            )?;
            git(&staged, &root, &["fsck", "--full", "--strict"])?;
        }
        // Sync every file after Git's own metadata mutations.
        let mut paths = Vec::new();
        walk(&staged, &staged, &mut paths, true)?;
        for p in paths {
            File::open(staged.join(p))?.sync_all()?;
        }
        sync_dir(&staged)?;
        j["state"] = json!("git-swap-prepared");
        j["git_intent"] = json!(true);
        j["after_git"] = git_state(&root, Some(&staged))?;
        atomic_json(&transaction.join("journal.json"), &j)?;
        if git_state(&root, None)? != live["git"] {
            return Err("root Git changed during staging".into());
        }
        if !live["git"].is_null() {
            fs::rename(root.join(".git"), backup)?;
            sync_dir(&root)?;
        }
        fs::rename(staged, root.join(".git"))?;
        sync_dir(&root)?;
        j["git_installed"] = json!(true);
        atomic_json(&transaction.join("journal.json"), &j)?;
        let verified = inventory(&root, &manifest)?;
        let host_owned: BTreeSet<&str> = array(&fresh["hardware_preserved"])?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if verified["git"] != j["after_git"]
            || verified["git"]["head"] != manifest["release_commit"]
            || verified["git"]["branch"] != "refs/heads/main"
            || verified["git"]["staged"] != false
            || object(&verified["errors"])?
                .keys()
                .any(|n| !host_owned.contains(n.as_str()))
            || !array(&package_plan(&manifest, &verified)?)?.is_empty()
            || object(&manifest["files"])?.iter().any(|(n, e)| {
                !host_owned.contains(n.as_str()) && verified["files"][n] != e["expected"]
            })
        {
            return Err("post-apply artifact parity failed".into());
        }
        let receipt = json!({"schema":1,"release_commit":manifest["release_commit"],"image_digest":manifest["image_digest"],"files":verified["files"],"git":verified["git"],"host_id":verified["host_id"],"package_parity":true,"activation_complete":false,"transaction":transaction});
        atomic_json(&transaction.join("receipt.json"), &receipt)?;
        j["state"] = json!("installed-awaiting-coordinated-activation");
        atomic_json(&transaction.join("journal.json"), &j)?;
        Ok(receipt)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(error) => {
            if let Err(recovery) = rollback_locked(transaction, &root) {
                return Err(format!(
                    "{error}; automatic rollback refused: {recovery}; inspect durable journal"
                )
                .into());
            }
            Err(error)
        }
    }
}
pub fn cli(args: &[String]) -> Result<Value> {
    let (verb, rest) = args
        .split_first()
        .ok_or("mutable requires seal|inventory|plan|apply|rollback|rpm-plan|rpm-prepare")?;
    let mut options = BTreeMap::new();
    let mut it = rest.iter();
    while let Some(k) = it.next() {
        if !k.starts_with("--") {
            return Err(format!("unexpected argument {k}").into());
        }
        let v = it.next().ok_or("missing option value")?;
        if options.insert(k.as_str(), v.as_str()).is_some() {
            return Err(format!("duplicate option {k}").into());
        }
    }
    let get = |k: &str| -> Result<&str> {
        options
            .get(k)
            .copied()
            .ok_or_else(|| format!("missing {k}").into())
    };
    let p = |k: &str| -> Result<PathBuf> { Ok(PathBuf::from(get(k)?)) };
    let root = PathBuf::from(options.get("--root").copied().unwrap_or("/"));
    let optional =
        |k: &str| -> Result<Value> { options.get(k).map_or(Ok(json!({})), |p| doc(Path::new(p))) };
    let allowed: &[&str] = match verb.as_str() {
        "source-check" => &["--root", "--commit", "--output"],
        "seal" => &["--artifact", "--commit", "--image-digest", "--output"],
        "inventory" => &["--manifest", "--root", "--output"],
        "plan" => &[
            "--artifact",
            "--inventory",
            "--baseline",
            "--reviews",
            "--output",
        ],
        "apply" => &[
            "--artifact",
            "--root",
            "--plan",
            "--transaction",
            "--output",
        ],
        "rollback" => &["--root", "--transaction", "--output"],
        "rpm-plan" => &[
            "--artifact",
            "--inventory",
            "--workspace",
            "--repos",
            "--snapshot",
            "--output",
        ],
        "rpm-prepare" => &["--plan", "--output"],
        _ => &[],
    };
    for k in options.keys() {
        if !allowed.contains(k) {
            return Err(format!("unknown option {k}").into());
        }
    }
    let value = match verb.as_str() {
        "source-check" => check_source(&root, get("--commit")?)?,
        "seal" => seal(&p("--artifact")?, get("--commit")?, get("--image-digest")?)?,
        "inventory" => inventory(&root, &doc(&p("--manifest")?)?)?,
        "plan" => plan(
            &validate_artifact(&p("--artifact")?)?,
            &doc(&p("--inventory")?)?,
            &optional("--baseline")?,
            &optional("--reviews")?,
        )?,
        "apply" => apply(
            &p("--artifact")?,
            &root,
            &doc(&p("--plan")?)?,
            &p("--transaction")?,
        )?,
        "rollback" => rollback(&p("--transaction")?, &root)?,
        "rpm-plan" => crate::mutable_rpm::plan(
            &validate_artifact(&p("--artifact")?)?,
            &doc(&p("--inventory")?)?,
            &p("--workspace")?,
            &p("--repos")?,
            &p("--snapshot")?,
        )?,
        "rpm-prepare" => crate::mutable_rpm::prepare(&doc(&p("--plan")?)?)?,
        _ => return Err(format!("unknown mutable verb {verb}").into()),
    };
    if let Some(output) = options.get("--output") {
        if *output != "-" {
            atomic_json(Path::new(output), &value)?;
        }
    }
    Ok(value)
}
