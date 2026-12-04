// AI-hint: Stage missing root-overlay source and a self-contained exact-release Git seed.
// AI-related: Containerfile, tools/native/mios-gen/src/main.rs
// AI-functions: stage
#[cfg(unix)]
use serde_json::json;
use serde_json::Value;
#[cfg(unix)]
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::path::Component;
use std::path::Path;
#[cfg(unix)]
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// Persistent/host-specific paths are owned by provisioning and the mutable updater.
pub const PRESERVED_PREFIXES: &[&str] = &[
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
    ".git",
];
#[cfg(unix)]
const RECEIPT_ROOT: &str = "usr/share/mios/source";

#[cfg(unix)]
fn git(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("--no-replace-objects")
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
        ])
        .arg(format!("safe.directory={}", repo.display()))
        .arg("-C")
        .arg(repo);
    cmd
}
#[cfg(unix)]
fn output(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "Git failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}
#[cfg(unix)]
fn text(cmd: &mut Command) -> Result<String, String> {
    String::from_utf8(output(cmd)?)
        .map(|s| s.trim().to_owned())
        .map_err(|e| e.to_string())
}
#[cfg(unix)]
fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
#[cfg(unix)]
fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}
#[cfg(unix)]
fn valid_path(path: &str) -> Result<(), String> {
    if path.is_empty()
        || path.contains('\\')
        || Path::new(path)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || path
            .split('/')
            .any(|c| c == ".git" || c == "." || c == ".." || c.is_empty())
    {
        return Err(format!("unsafe tracked path: {path}"));
    }
    if [
        "etc/mios/globalsettings.toml",
        "etc/mios/globalsettings.json",
        "etc/mios/install.env",
        "etc/mios/keys",
        "etc/mios/credentials",
    ]
    .iter()
    .any(|p| path == *p || path.starts_with(&format!("{p}/")))
    {
        return Err(format!(
            "operator-only path cannot enter release source: {path}"
        ));
    }
    if path == RECEIPT_ROOT || path.starts_with(&format!("{RECEIPT_ROOT}/")) {
        return Err(format!("source metadata path is reserved: {path}"));
    }
    Ok(())
}
#[cfg(unix)]
fn preserved(path: &str) -> bool {
    PRESERVED_PREFIXES
        .iter()
        .any(|p| path == *p || path.starts_with(&format!("{p}/")))
}
/// Never follow an existing parent symlink, even if it happens to point inside this root.
#[cfg(unix)]
fn parents(root: &Path, path: &Path, create: bool) -> Result<(), String> {
    let mut at = root.to_path_buf();
    for component in path.parent().unwrap_or(Path::new("")).components() {
        if !matches!(component, Component::Normal(_)) {
            return Err("unsafe parent path".into());
        }
        at.push(component);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => (),
            Ok(_) => return Err(format!("non-directory or symlink parent: {}", at.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    fs::create_dir(&at).map_err(|e| e.to_string())?;
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}
#[derive(Debug)]
#[cfg(unix)]
struct Entry {
    path: String,
    oid: String,
    mode: String,
}
#[cfg(unix)]
fn entries(repo: &Path, commit: &str) -> Result<(Vec<Entry>, BTreeSet<String>), String> {
    let data = output(git(repo).args(["ls-tree", "-r", "-t", "-z", commit]))?;
    let mut entries = Vec::new();
    let mut objects = BTreeSet::from([commit.to_owned()]);
    for row in data.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let row = std::str::from_utf8(row).map_err(|e| e.to_string())?;
        let (header, path) = row.split_once('\t').ok_or("invalid tree record")?;
        valid_path(path)?;
        let fields: Vec<_> = header.split_whitespace().collect();
        if fields.len() != 3 {
            return Err("invalid tree header".into());
        }
        let (mode, kind, oid) = (fields[0], fields[1], fields[2]);
        if !((mode == "040000" && kind == "tree")
            || (["100644", "100755", "120000"].contains(&mode) && kind == "blob"))
        {
            return Err(format!("unsupported source entry {mode} {kind}: {path}"));
        }
        objects.insert(oid.to_owned());
        if kind != "tree" {
            entries.push(Entry {
                path: path.into(),
                oid: oid.into(),
                mode: mode.into(),
            });
        }
    }
    if entries.is_empty() {
        return Err("source tree is empty".into());
    }
    Ok((entries, objects))
}
#[cfg(unix)]
struct Blobs {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
#[cfg(unix)]
impl Blobs {
    fn new(repo: &Path) -> Result<Self, String> {
        let mut child = git(repo)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        })
    }
    fn read(&mut self, oid: &str) -> Result<Vec<u8>, String> {
        writeln!(self.input, "{oid}")
            .and_then(|_| self.input.flush())
            .map_err(|e| e.to_string())?;
        let mut line = String::new();
        self.output
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 3 || fields[0] != oid || fields[1] != "blob" {
            return Err(format!("source blob unavailable locally: {oid}"));
        }
        let n: usize = fields[2].parse().map_err(|_| "invalid blob length")?;
        let mut data = vec![0; n];
        self.output
            .read_exact(&mut data)
            .map_err(|e| e.to_string())?;
        let mut delimiter = [0];
        self.output
            .read_exact(&mut delimiter)
            .map_err(|e| e.to_string())?;
        if delimiter != *b"\n" {
            return Err("invalid blob framing".into());
        }
        Ok(data)
    }
}
#[cfg(unix)]
impl Drop for Blobs {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
fn artifact(root: &Path, entry: &Entry) -> Result<Option<(String, String, bool)>, String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    parents(root, Path::new(&entry.path), false)?;
    let path = root.join(&entry.path);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let link = fs::read_link(&path).map_err(|e| e.to_string())?;
            Ok(Some((
                "symlink".into(),
                hash(link.as_os_str().as_bytes()),
                false,
            )))
        }
        Ok(meta) if meta.is_file() => Ok(Some((
            "file".into(),
            hash_file(&path)?,
            meta.permissions().mode() & 0o111 != 0,
        ))),
        Ok(_) => Err(format!("unsupported existing artifact: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
#[cfg(unix)]
fn matches(entry: &Entry, actual: &(String, String, bool), digest: &str) -> bool {
    actual.1 == digest
        && if entry.mode == "120000" {
            actual.0 == "symlink"
        } else {
            actual.0 == "file" && actual.2 == (entry.mode == "100755")
        }
}

#[cfg(unix)]
fn source_matches(
    repo: &Path,
    entry: &Entry,
    actual: &(String, String, bool),
    digest: &str,
) -> Result<bool, String> {
    if matches(entry, actual, digest) {
        return Ok(true);
    }
    if actual.0 != "file" || entry.mode == "120000" || actual.2 != (entry.mode == "100755") {
        return Ok(false);
    }
    // Honor committed text attributes, but never execute a clean/smudge filter.
    let attrs = output(git(repo).args([
        "check-attr",
        "--cached",
        "-z",
        "text",
        "eol",
        "--",
        &entry.path,
    ]))?;
    let fields: Vec<_> = attrs.split(|b| *b == 0).filter(|x| !x.is_empty()).collect();
    let mut text_attr = b"unspecified".as_slice();
    let mut eol_attr = b"unspecified".as_slice();
    for row in fields.as_chunks::<3>().0 {
        if row[1] == b"text" {
            text_attr = row[2];
        }
        if row[1] == b"eol" {
            eol_attr = row[2];
        }
    }
    if text_attr == b"unset"
        || !(text_attr == b"set"
            || text_attr == b"auto"
            || eol_attr == b"crlf"
            || eol_attr == b"lf")
    {
        return Ok(false);
    }
    let data = fs::read(repo.join(&entry.path)).map_err(|e| e.to_string())?;
    if text_attr == b"auto" && data.contains(&0) {
        return Ok(false);
    }
    let normalized: Vec<u8> = data
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            if *b == b'\r' && data.get(i + 1) == Some(&b'\n') {
                None
            } else {
                Some(*b)
            }
        })
        .collect();
    Ok(hash(&normalized) == digest)
}
#[cfg(unix)]
fn root_git_marker(metadata_path: &Path) -> Result<Vec<u8>, String> {
    let text = metadata_path
        .to_str()
        .ok_or("root Git path must be UTF-8")?;
    if !text.starts_with("/var/")
        || text.contains(['\n', '\r', '\0', '\\'])
        || metadata_path
            .components()
            .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
        || text
            .split('/')
            .skip(1)
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err("root Git metadata must be a normalized absolute path under /var".into());
    }
    Ok(format!("gitdir: {text}\n").into_bytes())
}

#[cfg(unix)]
fn difference(entry: &Entry, actual: &(String, String, bool)) -> Value {
    json!({"path":entry.path,"source_oid":entry.oid,"installed_sha256":actual.1,
        "installed_kind":actual.0,"executable":actual.2})
}

/// Run only in an exclusive image root. Source index must be exactly HEAD; modified
/// present tracked files are refused. Missing context files are recovered from HEAD
/// objects, so .dockerignore never determines the completeness of the release seed.
#[cfg(unix)]
pub fn stage(source: &Path, root: &Path, projection: Option<&Path>) -> Result<Value, String> {
    let merged = mios_resolver::resolve_vendor_projection(root).map_err(|e| e.to_string())?;
    let raw = merged
        .get("paths")
        .and_then(|p| p.get("var_root_git_dir"))
        .and_then(toml::Value::as_str)
        .ok_or("missing paths.var_root_git_dir in image vendor SSOT")?;
    let exports = mios_resolver::emit::build_exports_map(&merged, 0);
    let resolved = mios_resolver::expand::expand(raw, &exports);
    if !resolved.unresolved.is_empty() {
        return Err("unresolved paths.var_root_git_dir".into());
    }
    stage_at(source, root, projection, Path::new(&resolved.text))
}
#[cfg(unix)]
fn stage_at(
    source: &Path,
    root: &Path,
    projection: Option<&Path>,
    metadata_path: &Path,
) -> Result<Value, String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{symlink, PermissionsExt};
    let marker = root_git_marker(metadata_path)?;
    let source = source.canonicalize().map_err(|e| e.to_string())?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if root == source || root.starts_with(&source) {
        return Err("image root must be outside the source checkout".into());
    }
    let commit = text(git(&source).args(["rev-parse", "--verify", "HEAD^{commit}"]))?;
    let tree = text(git(&source).args(["rev-parse", "--verify", "HEAD^{tree}"]))?;
    // The image build mounts its source read-only, where write-tree cannot lock the index.
    let staged = text(git(&source).args(["diff-index", "--cached", "HEAD"]))?;
    if !staged.is_empty() {
        return Err("source index does not match HEAD".into());
    }
    let (entries, mut objects) = entries(&source, &commit)?;
    objects.insert(tree.clone());
    let mut blobs = Blobs::new(&source)?;
    let mut missing_context = Vec::new();
    let mut copy = Vec::new();
    let mut artifacts = Vec::new();
    let mut projections = Vec::new();
    // Validate every source and destination before installing any payload.
    for entry in &entries {
        let data = blobs.read(&entry.oid)?;
        if data.starts_with(b"version https://git-lfs.github.com/spec/v1\n") {
            return Err(format!(
                "Git LFS payload is not cached in the release tree: {}",
                entry.path
            ));
        }
        let digest = hash(&data);
        match artifact(&source, entry)? {
            Some(actual) if !source_matches(&source, entry, &actual, &digest)? => {
                return Err(format!("modified tracked source file: {}", entry.path))
            }
            None => missing_context.push(entry.path.clone()),
            _ => (),
        }
        if let Some(projection) = projection {
            if let Some(actual) = artifact(projection, entry)? {
                if !matches(entry, &actual, &digest) {
                    projections.push(difference(entry, &actual));
                }
            }
        }
        if preserved(&entry.path) {
            continue;
        }
        match artifact(&root, entry)? {
            Some(actual) => {
                if !matches(entry, &actual, &digest) {
                    artifacts.push(difference(entry, &actual));
                }
            }
            None => copy.push(entry),
        }
    }
    parents(&root, Path::new(&format!("{RECEIPT_ROOT}/git-seed")), false)?;
    let receipt_dir = root.join(RECEIPT_ROOT);
    for name in ["git-seed", "revision.json"] {
        if fs::symlink_metadata(receipt_dir.join(name)).is_ok() {
            return Err(format!("refusing existing release metadata: {name}"));
        }
    }
    parents(&root, Path::new(&format!("{RECEIPT_ROOT}/git-seed")), true)?;
    let temp = tempfile::Builder::new()
        .prefix(".source-stage-")
        .tempdir_in(&receipt_dir)
        .map_err(|e| e.to_string())?;
    let seed = temp.path().join("git-seed");
    fs::create_dir_all(seed.join("objects/pack")).map_err(|e| e.to_string())?;
    fs::create_dir_all(seed.join("refs/heads")).map_err(|e| e.to_string())?;
    fs::write(seed.join("HEAD"), b"ref: refs/heads/main\n").map_err(|e| e.to_string())?;
    fs::write(seed.join("refs/heads/main"), format!("{commit}\n")).map_err(|e| e.to_string())?;
    fs::write(seed.join("shallow"), format!("{commit}\n")).map_err(|e| e.to_string())?;
    let temporary_pack = seed.join("objects/pack/release.pack");
    let temporary_index = seed.join("objects/pack/release.idx");
    // Stream into the destination filesystem. Git's named-pack mode can create
    // its temporary pack beside the source object store and fail with EXDEV.
    let pack_file = File::create(&temporary_pack).map_err(|e| e.to_string())?;
    let mut pack = git(&source)
        .args([
            "pack-objects",
            "--stdout",
            "--threads=1",
            "--compression=6",
            "--window-memory=128m",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(pack_file))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    {
        let mut input = pack.stdin.take().unwrap();
        // Deliberately no --revs: pack only this commit and its full tree, never parents.
        for oid in objects {
            writeln!(input, "{oid}").map_err(|e| e.to_string())?;
        }
    }
    let packed = pack.wait_with_output().map_err(|e| e.to_string())?;
    if !packed.status.success() {
        return Err(format!(
            "packing cached release objects failed: {}",
            String::from_utf8_lossy(&packed.stderr)
        ));
    }
    let pack_id = text(
        git(&seed)
            .args([
                "-c",
                "pack.writeReverseIndex=false",
                "index-pack",
                "--index-version=2",
                "-o",
            ])
            .arg(&temporary_index)
            .arg(&temporary_pack),
    )?;
    if pack_id.len() != commit.len() || !pack_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Git returned an invalid release pack id".into());
    }
    fs::rename(
        &temporary_pack,
        seed.join(format!("objects/pack/pack-{pack_id}.pack")),
    )
    .map_err(|e| e.to_string())?;
    fs::rename(
        &temporary_index,
        seed.join(format!("objects/pack/pack-{pack_id}.idx")),
    )
    .map_err(|e| e.to_string())?;
    output(git(&seed).args(["fsck", "--full", "--no-reflogs"]))?;
    let mut pack_sha256 = BTreeMap::new();
    for item in fs::read_dir(seed.join("objects/pack")).map_err(|e| e.to_string())? {
        let path = item.map_err(|e| e.to_string())?.path();
        let name = path
            .file_name()
            .unwrap()
            .to_str()
            .ok_or("non-UTF8 pack name")?;
        if !(name.starts_with("pack-") && (name.ends_with(".pack") || name.ends_with(".idx"))) {
            return Err(format!("unknown Git seed file: {name}"));
        }
        pack_sha256.insert(name.to_owned(), hash_file(&path)?);
    }
    if pack_sha256.len() != 2 {
        return Err("seed must contain exactly one pack and index".into());
    }
    let mut copied_paths = Vec::new();
    for entry in copy {
        let data = blobs.read(&entry.oid)?;
        parents(&root, Path::new(&entry.path), true)?;
        let path = root.join(&entry.path);
        if entry.mode == "120000" {
            symlink(std::ffi::OsStr::from_bytes(&data), &path).map_err(|e| e.to_string())?;
        } else {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| e.to_string())?;
            file.write_all(&data).map_err(|e| e.to_string())?;
            file.set_permissions(fs::Permissions::from_mode(if entry.mode == "100755" {
                0o755
            } else {
                0o644
            }))
            .map_err(|e| e.to_string())?;
        }
        copied_paths.push(entry.path.clone());
    }
    // The same list used by the updater: every non-preserved tracked path must exist.
    for entry in &entries {
        if !preserved(&entry.path) && artifact(&root, entry)?.is_none() {
            return Err(format!("missing staged root source: {}", entry.path));
        }
    }
    for item in walkdir::WalkDir::new(&seed) {
        let item = item.map_err(|e| e.to_string())?;
        fs::set_permissions(
            item.path(),
            fs::Permissions::from_mode(if item.file_type().is_dir() {
                0o755
            } else {
                0o644
            }),
        )
        .map_err(|e| e.to_string())?;
    }
    let gitfile_installed = if fs::symlink_metadata(root.join(".git")).is_ok() {
        false
    } else {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.join(".git"))
            .map_err(|e| e.to_string())?;
        file.write_all(&marker).map_err(|e| e.to_string())?;
        file.set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|e| e.to_string())?;
        true
    };
    let receipt = json!({"schema":1,"commit":commit,"tree":tree,"pack_sha256":pack_sha256,
        "preserved_prefixes":PRESERVED_PREFIXES,"tracked_paths":entries.len(),
        "missing_context_paths":missing_context,"copied_paths":copied_paths,
        "artifact_differences":artifacts,"projection_differences":projections,
        "root_git":{"metadata_path":metadata_path,"gitfile_sha256":hash(&marker),"gitfile_installed":gitfile_installed}});
    fs::write(
        temp.path().join("revision.json"),
        serde_json::to_vec_pretty(&receipt).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    fs::set_permissions(
        temp.path().join("revision.json"),
        fs::Permissions::from_mode(0o644),
    )
    .map_err(|e| e.to_string())?;
    fs::rename(&seed, receipt_dir.join("git-seed")).map_err(|e| e.to_string())?;
    fs::rename(
        temp.path().join("revision.json"),
        receipt_dir.join("revision.json"),
    )
    .map_err(|e| e.to_string())?;
    Ok(receipt)
}
#[cfg(not(unix))]
pub fn stage(_: &Path, _: &Path, _: Option<&Path>) -> Result<Value, String> {
    Err("source staging requires a Unix image root".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use tempfile::TempDir;
    fn stage(source: &Path, root: &Path, projection: Option<&Path>) -> Result<Value, String> {
        stage_at(
            source,
            root,
            projection,
            Path::new("/var/lib/mios/root-git"),
        )
    }
    fn g(path: &Path, args: &[&str]) -> String {
        text(git(path).args(args)).unwrap()
    }
    fn put(root: &Path, path: &str, data: &[u8]) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    fn fixture() -> (TempDir, TempDir) {
        let source = tempfile::tempdir().unwrap();
        let image = tempfile::tempdir().unwrap();
        g(source.path(), &["init", "-b", "main"]);
        put(source.path(), "old-history", b"not part of release");
        g(source.path(), &["add", "."]);
        g(
            source.path(),
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "parent",
            ],
        );
        fs::remove_file(source.path().join("old-history")).unwrap();
        put(source.path(), "usr/bin/miosd", b"source bootstrap shim");
        fs::set_permissions(
            source.path().join("usr/bin/miosd"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        put(
            source.path(),
            "tools/native/release.rs",
            b"exact release source",
        );
        put(
            source.path(),
            ".agents/COORDINATION.md",
            b"tracked excluded context",
        );
        put(source.path(), "MiOS.md", b"root docs");
        put(
            source.path(),
            "etc/mios/example.toml",
            b"persistent template",
        );
        symlink("MiOS.md", source.path().join("README")).unwrap();
        g(source.path(), &["add", "-A"]);
        g(
            source.path(),
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "release",
            ],
        );
        (source, image)
    }
    #[test]
    fn exact_seed_preserves_native_and_excludes_untracked_config_and_history() {
        let (source, image) = fixture();
        put(
            image.path(),
            "usr/bin/miosd",
            b"compiled native ELF fixture",
        );
        put(image.path(), "etc/mios/example.toml", b"operator value");
        put(source.path(), "untracked-secret", b"synthetic secret");
        put(source.path(), ".git/hooks/post-checkout", b"synthetic hook");
        g(
            source.path(),
            &[
                "config",
                "remote.origin.url",
                "https://synthetic-secret@example.invalid/repo",
            ],
        );
        fs::remove_file(source.path().join(".agents/COORDINATION.md")).unwrap();
        let parent = g(source.path(), &["rev-parse", "HEAD^"]);
        // The source really lacks its parent; no promisor network or parent walk is permitted.
        fs::remove_file(
            source
                .path()
                .join(".git/objects")
                .join(&parent[..2])
                .join(&parent[2..]),
        )
        .unwrap();
        let receipt = stage(source.path(), image.path(), None).unwrap();
        assert_eq!(
            fs::read(image.path().join("usr/bin/miosd")).unwrap(),
            b"compiled native ELF fixture"
        );
        assert_eq!(
            fs::read(image.path().join("etc/mios/example.toml")).unwrap(),
            b"operator value"
        );
        assert!(image.path().join(".agents/COORDINATION.md").is_file());
        assert!(!image.path().join("untracked-secret").exists());
        assert_eq!(
            fs::read_link(image.path().join("README")).unwrap(),
            Path::new("MiOS.md")
        );
        let seed = image.path().join(RECEIPT_ROOT).join("git-seed");
        let commit = receipt["commit"].as_str().unwrap();
        assert_eq!(g(&seed, &["rev-parse", "HEAD"]), commit);
        g(&seed, &["fsck", "--full"]);
        assert!(!git(&seed)
            .args(["cat-file", "-e", &parent])
            .status()
            .unwrap()
            .success());
        let mut names: Vec<_> = walkdir::WalkDir::new(&seed)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                e.path()
                    .strip_prefix(&seed)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names.len(), 5);
        assert!(names.iter().all(
            |n| ["HEAD", "shallow", "refs/heads/main"].contains(&n.as_str())
                || n.starts_with("objects/pack/pack-")
        ));
        assert_eq!(receipt["artifact_differences"].as_array().unwrap().len(), 1);
        assert_eq!(
            receipt["missing_context_paths"],
            json!([".agents/COORDINATION.md"])
        );
        // Git bundles do not transport shallow metadata; import the exact bound boundary first.
        let bundle = image.path().join("source.bundle");
        g(
            &seed,
            &["bundle", "create", bundle.to_str().unwrap(), "HEAD"],
        );
        let receiver = tempfile::tempdir().unwrap();
        g(receiver.path(), &["init", "-b", "main"]);
        fs::write(receiver.path().join(".git/shallow"), format!("{commit}\n")).unwrap();
        g(
            receiver.path(),
            &[
                "-c",
                "protocol.file.allow=always",
                "fetch",
                bundle.to_str().unwrap(),
                "HEAD",
            ],
        );
        g(receiver.path(), &["update-ref", "refs/heads/main", commit]);
        g(receiver.path(), &["read-tree", "HEAD"]);
        g(receiver.path(), &["fsck", "--full"]);
        assert_eq!(
            g(receiver.path(), &["rev-parse", "HEAD^{tree}"]),
            receipt["tree"].as_str().unwrap()
        );
        assert_eq!(
            g(receiver.path(), &["show", "HEAD:tools/native/release.rs"]),
            "exact release source"
        );
    }
    #[test]
    fn rejects_modified_source_and_staged_unknown_file_before_install() {
        let (source, image) = fixture();
        put(source.path(), "MiOS.md", b"uncommitted");
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("modified tracked"));
        assert_eq!(fs::read_dir(image.path()).unwrap().count(), 0);
        g(source.path(), &["checkout", "--", "MiOS.md"]);
        put(source.path(), "unknown", b"uncommitted unknown");
        g(source.path(), &["add", "unknown"]);
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("index does not match"));
        assert_eq!(fs::read_dir(image.path()).unwrap().count(), 0);
    }
    #[test]
    fn refuses_destination_and_source_parent_symlinks() {
        let (source, image) = fixture();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), image.path().join("tools")).unwrap();
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("symlink parent"));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        fs::remove_file(image.path().join("tools")).unwrap();
        fs::rename(source.path().join("tools"), outside.path().join("tools")).unwrap();
        symlink(outside.path().join("tools"), source.path().join("tools")).unwrap();
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("symlink parent"));
    }
    #[test]
    fn refuses_gitlinks_reserved_metadata_and_traversal() {
        let (source, image) = fixture();
        let head = g(source.path(), &["rev-parse", "HEAD"]);
        g(
            source.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{head},submodule"),
            ],
        );
        g(
            source.path(),
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "gitlink",
            ],
        );
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("unsupported source entry"));
        for p in [
            "/absolute",
            "../outside",
            "a/../b",
            "a//b",
            "a/.git/config",
            "etc/mios/globalsettings.toml",
            "etc/mios/keys/private",
            RECEIPT_ROOT,
        ] {
            assert!(valid_path(p).is_err(), "{p}");
        }
    }
    #[test]
    fn records_projection_changes_without_copying_them_or_overwriting_existing_metadata() {
        let (source, image) = fixture();
        let projection = tempfile::tempdir().unwrap();
        put(projection.path(), "MiOS.md", b"build projection");
        put(projection.path(), "untracked-output", b"must not install");
        let receipt = stage(source.path(), image.path(), Some(projection.path())).unwrap();
        assert_eq!(
            receipt["projection_differences"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            fs::read(image.path().join("MiOS.md")).unwrap(),
            b"root docs"
        );
        assert!(!image.path().join("untracked-output").exists());
        assert!(!image.path().join("etc").exists());
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("existing release metadata"));
    }

    #[test]
    fn refuses_uncached_blob_and_lfs_payload_without_installing() {
        let (source, image) = fixture();
        let blob = g(source.path(), &["rev-parse", "HEAD:MiOS.md"]);
        fs::remove_file(
            source
                .path()
                .join(".git/objects")
                .join(&blob[..2])
                .join(&blob[2..]),
        )
        .unwrap();
        g(
            source.path(),
            &[
                "config",
                "remote.origin.url",
                "https://must-not-be-contacted.invalid/repo",
            ],
        );
        g(source.path(), &["config", "remote.origin.promisor", "true"]);
        g(
            source.path(),
            &["config", "extensions.partialClone", "origin"],
        );
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("unavailable locally"));
        assert_eq!(fs::read_dir(image.path()).unwrap().count(), 0);
        let (source, image) = fixture();
        put(
            source.path(),
            "large.dat",
            b"version https://git-lfs.github.com/spec/v1\noid sha256:synthetic\nsize 10\n",
        );
        g(source.path(), &["add", "large.dat"]);
        g(
            source.path(),
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "lfs",
            ],
        );
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("LFS payload"));
        assert_eq!(fs::read_dir(image.path()).unwrap().count(), 0);
    }

    #[test]
    fn normalizes_only_declared_text_and_creates_owned_git_pointer() {
        let (source, image) = fixture();
        put(source.path(), ".gitattributes", b"*.ps1 text eol=crlf\n");
        put(source.path(), "script.ps1", b"first\nsecond\n");
        g(source.path(), &["add", "-A"]);
        g(
            source.path(),
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "text",
            ],
        );
        put(source.path(), "script.ps1", b"first\r\nsecond\r\n");
        let receipt = stage(source.path(), image.path(), None).unwrap();
        assert_eq!(
            fs::read(image.path().join("script.ps1")).unwrap(),
            b"first\nsecond\n"
        );
        let marker = b"gitdir: /var/lib/mios/root-git\n";
        assert_eq!(fs::read(image.path().join(".git")).unwrap(), marker);
        assert_eq!(receipt["root_git"]["gitfile_sha256"], hash(marker));
        assert_eq!(receipt["root_git"]["gitfile_installed"], true);
        assert!(!image.path().join("var").exists());
        let (source, image) = fixture();
        put(source.path(), "MiOS.md", b"root docs\r\n");
        assert!(stage(source.path(), image.path(), None)
            .unwrap_err()
            .contains("modified tracked"));
    }
    #[test]
    fn preserves_existing_git_entry_and_resolves_vendor_owned_mutable_path() {
        for entry_type in ["directory", "file", "symlink"] {
            let (source, image) = fixture();
            match entry_type {
                "directory" => {
                    fs::create_dir(image.path().join(".git")).unwrap();
                    put(image.path(), ".git/config", b"existing");
                }
                "file" => put(
                    image.path(),
                    ".git",
                    b"gitdir: /existing/operator/repository\n",
                ),
                _ => symlink("/existing/operator/repository", image.path().join(".git")).unwrap(),
            }
            let before = fs::symlink_metadata(image.path().join(".git"))
                .unwrap()
                .file_type();
            let receipt = stage(source.path(), image.path(), None).unwrap();
            assert_eq!(receipt["root_git"]["gitfile_installed"], false);
            assert_eq!(
                fs::symlink_metadata(image.path().join(".git"))
                    .unwrap()
                    .file_type(),
                before
            );
            if entry_type == "directory" {
                assert_eq!(
                    fs::read(image.path().join(".git/config")).unwrap(),
                    b"existing"
                );
            }
            if entry_type == "file" {
                assert_eq!(
                    fs::read(image.path().join(".git")).unwrap(),
                    b"gitdir: /existing/operator/repository\n"
                );
            }
        }
        let (source, image) = fixture();
        put(
            image.path(),
            "usr/share/mios/mios.toml",
            b"[paths]\nvar_dir='/var/lib/fixture'\nvar_root_git_dir='${MIOS_VAR_DIR}/source'\n",
        );
        let receipt = super::stage(source.path(), image.path(), None).unwrap();
        assert_eq!(
            receipt["root_git"]["metadata_path"],
            "/var/lib/fixture/source"
        );
        for path in [
            "/etc/git",
            "/var/../outside",
            "/var//git",
            "/var/git\ninjected",
            "relative",
        ] {
            assert!(root_git_marker(Path::new(path)).is_err());
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn stages_across_source_and_image_filesystems() {
        use std::os::unix::fs::MetadataExt;
        let (source, _) = fixture();
        let image = tempfile::tempdir_in("/dev/shm").unwrap();
        assert_ne!(
            fs::metadata(source.path()).unwrap().dev(),
            fs::metadata(image.path()).unwrap().dev()
        );
        let receipt = stage(source.path(), image.path(), None).unwrap();
        assert_eq!(receipt["pack_sha256"].as_object().unwrap().len(), 2);
        g(
            &image.path().join(RECEIPT_ROOT).join("git-seed"),
            &["fsck", "--full"],
        );
    }
}
