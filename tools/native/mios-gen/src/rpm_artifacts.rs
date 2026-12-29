// AI-hint: Sign, retain and seal exact custom RPMs for verified mutable fleet transactions.
// AI-related: automation/65-bake-hyprland.sh, tools/native/mios-install, usr/share/mios/mios.toml
// AI-functions: run, policy, checked_signature, validate_manifest, complete_package_scope, copy_unique, mkdir
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use toml::Value;

/// Upper bounds for every input this producer opens. RPMs stream through a
/// fixed buffer; only keys, receipts and manifests are read whole.
const MAX_RPM: u64 = 2 * 1024 * 1024 * 1024;
const MAX_KEY: u64 = 256 * 1024;
const MAX_MANIFEST: u64 = 32 * 1024 * 1024;
const MAX_RECEIPT: u64 = 16 * 1024;
const BUFFER: usize = 64 * 1024;
/// Characters a retained artifact basename may use (RPM NEVRA filenames).
const NAME_BYTES: &[u8] = b"+._~^-";

#[derive(Clone)]
struct Policy {
    directory: PathBuf,
    public_key: PathBuf,
    fingerprint: String,
    secret: PathBuf,
    packages: BTreeSet<String>,
    optional_packages: BTreeSet<String>,
}
impl Policy {
    fn accepts(&self, name: &str) -> bool {
        self.packages.contains(name) || self.optional_packages.contains(name)
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRecord {
    file: String,
    sha256: String,
    bytes: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    arch: String,
    evr: String,
    nevra: String,
    file: String,
    sha256: String,
    bytes: u64,
    unsigned_sha256: String,
    producer: String,
    sources: Vec<FileRecord>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    release_commit: String,
    signing_fingerprint: String,
    public_key_sha256: String,
    packages: Vec<Package>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignReceipt {
    schema: u32,
    fingerprint: String,
    unsigned_sha256: String,
    signed_sha256: String,
}

fn run_output(mut command: Command) -> Result<Output, String> {
    command.stdin(Stdio::null()).stderr(Stdio::inherit());
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command.output().map_err(|e| format!("{name}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{name} failed ({}); no unsigned artifact is accepted",
            output.status
        ));
    }
    Ok(output)
}
fn text(command: Command) -> Result<String, String> {
    String::from_utf8(run_output(command)?.stdout)
        .map(|s| s.trim().into())
        .map_err(|_| "command output is not UTF-8".into())
}
fn command(program: &str, args: &[&str]) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}
fn rooted(root: &Path, path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if !p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return Err("artifact paths must be absolute and normalized".into());
    }
    Ok(root.join(p.strip_prefix("/").map_err(|e| e.to_string())?))
}
fn policy(root: &Path, data: &Value) -> Result<Policy, String> {
    let p = data
        .get("build")
        .and_then(|v| v.get("rpm_artifacts"))
        .ok_or("missing build.rpm_artifacts")?;
    let get = |key: &str| {
        p.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing build.rpm_artifacts.{key}"))
    };
    let fingerprint = get("fingerprint")?.to_owned();
    if fingerprint.len() != 40
        || !fingerprint
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
    {
        return Err("release key must have a full uppercase primary fingerprint".into());
    }
    let secret_name = get("secret_name")?;
    if secret_name.is_empty()
        || !secret_name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err("invalid build secret name".into());
    }
    let packages = p
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("missing scoped custom packages")?
        .iter()
        .map(|v| {
            v.as_str()
                .ok_or("invalid custom package")
                .map(str::to_owned)
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let optional_packages = match p.get("optional_packages") {
        None => BTreeSet::new(),
        Some(value) => value
            .as_array()
            .ok_or("optional package scope must be a list")?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or("invalid optional custom package")
            })
            .collect::<Result<BTreeSet<_>, _>>()?,
    };
    if packages.is_empty()
        || packages.iter().chain(&optional_packages).any(|p| {
            p.is_empty()
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+._-".contains(&b))
        })
        || !packages.is_disjoint(&optional_packages)
    {
        return Err("invalid exact custom package scope".into());
    }
    Ok(Policy {
        directory: rooted(root, get("directory")?)?,
        public_key: rooted(root, get("public_key")?)?,
        fingerprint,
        secret: rooted(root, &format!("/run/secrets/{secret_name}"))?,
        packages,
        optional_packages,
    })
}

#[cfg(unix)]
fn account() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Open an input without following a final symlink and validate the opened
/// handle itself, so the checked file is the file that is read.
fn open_regular(path: &Path, maximum: u64) -> Result<(fs::File, fs::Metadata), String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let m = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !m.file_type().is_file() || m.len() > maximum {
        return Err(format!(
            "{}: artifact input is not a bounded regular file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 || m.mode() & 0o022 != 0 {
            return Err(format!(
                "{}: artifact input is linked or writable by another account",
                path.display()
            ));
        }
    }
    Ok((file, m))
}
fn regular(path: &Path, maximum: u64) -> Result<fs::Metadata, String> {
    open_regular(path, maximum).map(|(_, m)| m)
}
/// Hash a reader through a fixed buffer, optionally teeing every byte into `sink`.
fn digest_reader(
    mut reader: impl Read,
    mut sink: Option<&mut dyn Write>,
) -> Result<(String, u64), String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; BUFFER];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        if let Some(sink) = sink.as_mut() {
            sink.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        }
        total += n as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), total))
}
fn sha_len(path: &Path, maximum: u64) -> Result<(String, u64), String> {
    let (file, m) = open_regular(path, maximum)?;
    let (digest, total) = digest_reader(file.take(maximum + 1), None)?;
    if total != m.len() {
        return Err(format!("{}: artifact changed while read", path.display()));
    }
    Ok((digest, total))
}
fn sha(path: &Path) -> Result<String, String> {
    sha_len(path, MAX_RPM).map(|(digest, _)| digest)
}
fn read_bounded(path: &Path, maximum: u64) -> Result<Vec<u8>, String> {
    let (file, m) = open_regular(path, maximum)?;
    let mut data = Vec::new();
    file.take(maximum + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() as u64 != m.len() {
        return Err(format!("{}: artifact changed while read", path.display()));
    }
    Ok(data)
}

/// One artifact directory component: a real directory owned by root or this
/// account that no other account can rewrite (a root-owned sticky directory,
/// such as /tmp, is the only shared-writable ancestor accepted).
fn protected_dir(path: &Path) -> Result<(), String> {
    let m = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !m.file_type().is_dir() {
        return Err(format!(
            "{}: artifact directory is linked or not a directory",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let shared = m.mode() & 0o022 != 0;
        let sticky_root = m.mode() & 0o1000 != 0 && m.uid() == 0;
        if (m.uid() != 0 && m.uid() != account()) || (shared && !sticky_root) {
            return Err(format!(
                "{}: artifact directory is changeable by another account",
                path.display()
            ));
        }
    }
    Ok(())
}
/// Create an absolute, normalized directory and check every component from the
/// filesystem root down; new components are created 0755.
fn mkdir(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("artifact directories must be absolute".into());
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                current.push(component)
            }
            _ => return Err("artifact directories must be normalized".into()),
        }
        if fs::symlink_metadata(&current).is_err() {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o755);
            }
            builder
                .create(&current)
                .map_err(|e| format!("{}: {e}", current.display()))?;
        }
        protected_dir(&current)?;
    }
    Ok(())
}
/// Make a completed temporary file world-readable, durable and visible under
/// `path`. A unique publication never replaces an existing entry.
fn publish(temporary: tempfile::NamedTempFile, path: &Path, unique: bool) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|e| e.to_string())?;
    }
    temporary.as_file().sync_all().map_err(|e| e.to_string())?;
    if unique {
        temporary
            .persist_noclobber(path)
            .map_err(|e| format!("{}: {}", path.display(), e.error))?;
    } else {
        temporary
            .persist(path)
            .map_err(|e| format!("{}: {}", path.display(), e.error))?;
    }
    Ok(())
}
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("artifact has no parent")?;
    mkdir(parent)?;
    if fs::symlink_metadata(path).is_ok() {
        regular(path, MAX_MANIFEST)?;
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    temporary.write_all(bytes).map_err(|e| e.to_string())?;
    publish(temporary, path, false)
}
fn json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write(
        path,
        &serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?,
    )
}
/// Stream `source` into `destination` once. An existing destination must hold
/// the same bytes and is never rewritten. With `expected`, the streamed digest
/// must equal the digest verified earlier, so a file swapped after verification
/// is refused before anything is published.
fn copy_unique(
    source: &Path,
    destination: &Path,
    expected: Option<&str>,
) -> Result<FileRecord, String> {
    let name = destination
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("artifact basename")?
        .to_owned();
    let parent = destination.parent().ok_or("artifact has no parent")?;
    mkdir(parent)?;
    let (file, m) = open_regular(source, MAX_RPM)?;
    let check = |digest: &str, bytes: u64| -> Result<(), String> {
        if bytes != m.len() {
            return Err(format!(
                "{}: artifact changed while copied",
                source.display()
            ));
        }
        if expected.is_some_and(|e| e != digest) {
            return Err(format!(
                "{}: artifact bytes differ from the verified package",
                source.display()
            ));
        }
        Ok(())
    };
    let (digest, bytes) = if fs::symlink_metadata(destination).is_ok() {
        let (digest, bytes) = digest_reader(file.take(MAX_RPM + 1), None)?;
        check(&digest, bytes)?;
        if sha(destination)? != digest {
            return Err(format!(
                "{}: existing retained artifact has different bytes; preserved",
                destination.display()
            ));
        }
        (digest, bytes)
    } else {
        let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        let (digest, bytes) = digest_reader(file.take(MAX_RPM + 1), Some(temporary.as_file_mut()))?;
        check(&digest, bytes)?;
        publish(temporary, destination, true)?;
        (digest, bytes)
    };
    Ok(FileRecord {
        file: name,
        sha256: digest,
        bytes,
    })
}
fn primary_fingerprints(output: &str) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    let mut pending = false;
    for line in output.lines() {
        let fields = line.split(':').collect::<Vec<_>>();
        match fields.first().copied() {
            Some("sec") | Some("ssb") => {
                return Err("release public key file contains private key material".into())
            }
            Some("pub") => {
                if pending {
                    return Err("missing primary fingerprint".into());
                }
                pending = true;
            }
            Some("fpr") if pending => {
                result.push(fields.get(9).ok_or("missing fingerprint")?.to_string());
                pending = false;
            }
            _ => {}
        }
    }
    if pending {
        return Err("missing primary fingerprint".into());
    }
    Ok(result)
}
fn secret_primaries(output: &str) -> Vec<String> {
    let mut primary = Vec::new();
    let mut pending = false;
    for line in output.lines() {
        let f = line.split(':').collect::<Vec<_>>();
        match f.first().copied() {
            Some("sec") => pending = true,
            Some("fpr") if pending => {
                primary.push(f.get(9).copied().unwrap_or("").to_string());
                pending = false;
            }
            _ => {}
        }
    }
    primary
}
/// Signing and verification state lives in memory-backed /dev/shm when the
/// builder has it, so imported key material never reaches a layer's disk.
fn state_directory() -> Result<tempfile::TempDir, String> {
    let builder = || {
        let mut b = tempfile::Builder::new();
        b.prefix("mios-rpm-signing-");
        b
    };
    let shm = Path::new("/dev/shm");
    if fs::symlink_metadata(shm).is_ok_and(|m| m.file_type().is_dir()) {
        if let Ok(dir) = builder().tempdir_in(shm) {
            return Ok(dir);
        }
    }
    builder().tempdir().map_err(|e| e.to_string())
}
struct Keys {
    home: PathBuf,
    db: PathBuf,
    public: PathBuf,
    fingerprint: String,
    temp: tempfile::TempDir,
}
impl Keys {
    fn new(p: &Policy, private: bool) -> Result<Self, String> {
        let public = read_bounded(&p.public_key, MAX_KEY)?;
        let armored = String::from_utf8_lossy(&public);
        if armored.contains("PRIVATE KEY") || armored.contains("SECRET KEY") {
            return Err("release key is not public-only".into());
        }
        let temp = state_directory()?;
        let home = temp.path().join("gnupg");
        let db = temp.path().join("rpmdb");
        for directory in [&home, &db] {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(directory).map_err(|e| e.to_string())?;
        }
        // Every tool reads this private copy: the bytes checked are the bytes used.
        let copy = temp.path().join("release.asc");
        fs::write(&copy, public).map_err(|e| e.to_string())?;
        let keys = Self {
            home,
            db,
            public: copy,
            fingerprint: p.fingerprint.clone(),
            temp,
        };
        let mut c = keys.gpg();
        c.args(["--with-colons", "--show-keys"]).arg(&keys.public);
        if primary_fingerprints(&text(c)?)? != [p.fingerprint.clone()] {
            return Err("release public key fingerprint mismatch".into());
        }
        let mut c = keys.rpmkeys("rpm");
        c.arg("--initdb");
        run_output(c)?;
        let mut c = keys.rpmkeys("rpmkeys");
        c.arg("--import").arg(&keys.public);
        run_output(c)?;
        if private {
            let m = regular(&p.secret, MAX_KEY)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.mode() & 0o077 != 0 {
                    return Err("signing build secret must be private".into());
                }
                if m.uid() != 0 && m.uid() != account() {
                    return Err("signing build secret must belong to the build account".into());
                }
            }
            #[cfg(not(unix))]
            let _ = m;
            let mut c = keys.gpg();
            c.arg("--import").arg(&p.secret);
            run_output(c)?;
            let mut c = keys.gpg();
            c.args(["--with-colons", "--list-secret-keys"]);
            if secret_primaries(&text(c)?) != [p.fingerprint.clone()] {
                return Err("build secret does not contain only the reviewed release key".into());
            }
        }
        Ok(keys)
    }
    fn gpg(&self) -> Command {
        let mut c = command("gpg", &["--homedir"]);
        c.arg(&self.home)
            .args(["--batch", "--no-tty", "--pinentry-mode", "loopback"])
            .env("GNUPGHOME", &self.home)
            .env_remove("GPG_AGENT_INFO");
        c
    }
    /// rpm/rpmkeys bound to the private database and its own keyring, so no
    /// host keystore is read or written.
    fn rpmkeys(&self, program: &str) -> Command {
        let mut c = command(program, &["--dbpath"]);
        c.arg(&self.db)
            .args(["--define", "_keyring rpmdb", "--define"])
            .arg(format!("_keyringpath {}/pubkeys/", self.db.display()));
        c
    }
    fn verify(&self, rpm: &Path) -> Result<(), String> {
        let mut c = self.rpmkeys("rpmkeys");
        c.args(["--checksig", "--verbose"]).arg(rpm);
        let out = text(c)?;
        checked_signature(&out, &self.fingerprint)
    }
    fn sign(&self, rpm: &Path) -> Result<(), String> {
        let mut c = command("rpmsign", &["--define", "_openpgp_sign gpg", "--define"]);
        c.arg(format!("_openpgp_sign_id {}", self.fingerprint))
            .arg("--define")
            .arg(format!("_gpg_name {}", self.fingerprint))
            .arg("--define")
            .arg(format!("_gpg_path {}", self.home.display()))
            .args(["--define", "_gpg_digest_algo sha256", "--addsign"])
            .arg(rpm)
            .env("GNUPGHOME", &self.home);
        run_output(c)?;
        self.verify(rpm)
    }
    /// Write `<path>.asc` and prove it verifies as a SHA-256 signature by the
    /// release primary before it is published.
    fn detach(&self, path: &Path) -> Result<(), String> {
        let signature = PathBuf::from(format!("{}.asc", path.display()));
        let mut c = self.gpg();
        c.args([
            "--yes",
            "--armor",
            "--digest-algo",
            "SHA256",
            "--local-user",
        ])
        .arg(format!("{}!", self.fingerprint))
        .arg("--output")
        .arg(&signature)
        .arg("--detach-sign")
        .arg(path);
        run_output(c)?;
        let mut c = self.gpg();
        c.args(["--status-fd", "1", "--verify"])
            .arg(signature)
            .arg(path);
        let status = text(c)?;
        let valid = status.lines().any(|line| {
            let f = line.split_whitespace().collect::<Vec<_>>();
            // [GNUPG:] VALIDSIG <fpr> <date> <ts> <exp> <ver> <rsv> <pkalgo> <hashalgo> <class> <primary>
            f.len() >= 12
                && f[0] == "[GNUPG:]"
                && f[1] == "VALIDSIG"
                && f[9] == "8"
                && f[11] == self.fingerprint
        });
        if !valid {
            return Err(format!(
                "{}: detached signature is not a SHA-256 signature by the release key",
                path.display()
            ));
        }
        Ok(())
    }
}
impl Drop for Keys {
    fn drop(&mut self) {
        // Stop every daemon the private home started before the directory goes.
        let _ = Command::new("gpgconf")
            .arg("--homedir")
            .arg(&self.home)
            .args(["--kill", "all"])
            .env("GNUPGHOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.temp.path();
    }
}
/// `rpmkeys --checksig --verbose` output against the private keyring that holds
/// only the release key. Every reported line must be OK, both SHA-256 digests
/// must be present, and an RSA/SHA-256 OpenPGP signature must name the release
/// key: RPM 6 prints its full fingerprint, RPM 4 its key ID.
fn checked_signature(out: &str, fingerprint: &str) -> Result<(), String> {
    let refuse = || -> Result<(), String> {
        Err("RPM does not have a verified signature from the scoped release key".into())
    };
    let fingerprint = fingerprint.to_ascii_lowercase();
    if fingerprint.len() != 40 {
        return refuse();
    }
    let long_id = &fingerprint[24..];
    let short_id = &fingerprint[32..];
    let results = out
        .lines()
        .filter(|line| line.starts_with(char::is_whitespace))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if results.is_empty() || results.iter().any(|line| !line.ends_with(": OK")) {
        return refuse();
    }
    let digests = ["Header SHA256 digest: OK", "Payload SHA256 digest: OK"]
        .iter()
        .all(|d| results.contains(d));
    let signed = results.iter().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("signature")
            && lower.contains("rsa/sha256")
            && (lower.contains(&format!("key fingerprint: {fingerprint}:"))
                || lower.contains(&format!("key id {long_id}:"))
                || lower.contains(&format!("key id {short_id}:")))
    });
    if !digests || !signed {
        return refuse();
    }
    Ok(())
}
/// Build the reviewed Fedora source package and its SELinux companion in a
/// disposable, unprivileged builder. This is deliberately outside signing,
/// retention and installation: promotion requires separate enforcing evidence.
pub fn build_fapolicyd(root: &Path, srpm: &Path, out: &Path) -> Result<String, String> {
    #[cfg(unix)]
    if account() == 0 {
        return Err("run the fapolicyd build as an unprivileged user".into());
    }
    if !Path::new("/run/.containerenv").is_file() || std::env::consts::ARCH != "x86_64" {
        return Err("fapolicyd requires an isolated x86_64 Fedora builder".into());
    }
    let data = mios_resolver::resolve_vendor_projection(root).map_err(|e| e.to_string())?;
    let cfg = data
        .get("build")
        .and_then(|v| v.get("fapolicyd"))
        .ok_or("missing build.fapolicyd")?;
    let get = |k: &str| {
        cfg.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("missing build.fapolicyd.{k}"))
    };
    let dist = text(command("rpm", &["-E", "%dist"]))?;
    if dist != get("dist")? {
        return Err("fapolicyd builder distribution mismatch".into());
    }

    let work = tempfile::Builder::new()
        .prefix("mios-fapolicyd-")
        .tempdir_in("/var/tmp")
        .map_err(|e| e.to_string())?;
    let top = work.path();
    let sources = top.join("SOURCES");
    let input = top.join("vendor.src.rpm");
    copy_unique(srpm, &input, Some(get("source_sha256")?))?;
    let mut keys = command("rpmkeys", &["--checksig", "--verbose"]);
    keys.env("LC_ALL", "C").arg(&input);
    checked_signature(&text(keys)?, get("source_fingerprint")?)?;
    let (name, _, evr) = query(&input, false)?;
    if name != "fapolicyd" || evr != get("source_evr")? {
        return Err("unexpected fapolicyd source identity".into());
    }

    // Work only from the private copy whose digest and signature we verified.
    mkdir(&sources)?;
    let mut extract = command("rpm2cpio", &[]);
    extract.arg(&input).stdout(Stdio::piped());
    let mut rpm = extract.spawn().map_err(|e| e.to_string())?;
    let unpack = command("cpio", &["-id", "--quiet", "--no-absolute-filenames"])
        .current_dir(&sources)
        .stdin(rpm.stdout.take().ok_or("rpm2cpio pipe")?)
        .status();
    if !rpm.wait().map_err(|e| e.to_string())?.success()
        || !unpack.map_err(|e| e.to_string())?.success()
    {
        return Err("could not extract fapolicyd source".into());
    }
    let patch = get("patch")?;
    if !artifact_name(patch, ".patch") {
        return Err("invalid fapolicyd patch name".into());
    }
    copy_unique(
        &root.join("tools/patches").join(patch),
        &sources.join(patch),
        Some(get("patch_sha256")?),
    )?;
    let spec = sources.join("fapolicyd.spec");
    let before = fs::read_to_string(&spec).map_err(|e| e.to_string())?;
    let suffix = get("release_suffix")?;
    let after=before.replacen("Release: 1%{?dist}\n",&format!("Release: 1%{{?dist}}.{suffix}\n"),1)
        .replacen("# Patch list end",&format!("# MiOS review backport: monotonic deferred permission rechecks.\nPatch: {patch}\n# Patch list end"),1);
    if format!("{:x}", Sha256::digest(after.as_bytes())) != get("spec_sha256")? {
        return Err("fapolicyd spec differs from the reviewed backport".into());
    }
    write(&spec, after.as_bytes())?;
    let status = command(
        "rpmbuild",
        &[
            "-ba",
            "--define",
            &format!("_topdir {}", top.display()),
            "--define",
            "_smp_mflags -j2",
        ],
    )
    .arg(spec)
    .current_dir(top)
    .status()
    .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("fapolicyd build or vendor checks failed: {status}"));
    }

    // Publish only a complete unsigned set into a fresh review directory.
    let version = evr.strip_prefix("0:").ok_or("unexpected source epoch")?;
    let package = format!("fapolicyd-{version}.{suffix}.src.rpm");
    let pair = [("fapolicyd", "x86_64"), ("fapolicyd-selinux", "noarch")];
    let mut outputs = vec![top.join("SRPMS").join(&package)];
    for (name, arch) in pair {
        let path = top
            .join("RPMS")
            .join(arch)
            .join(format!("{name}-{version}.{suffix}.{arch}.rpm"));
        if query(&path, true)? != (name.into(), arch.into(), format!("{evr}.{suffix}")) {
            return Err(format!("unexpected {name} build result"));
        }
        outputs.push(path);
    }
    let out = std::path::absolute(out).map_err(|e| e.to_string())?;
    let parent = out.parent().ok_or("invalid output directory")?;
    mkdir(parent)?;
    if out.try_exists().map_err(|e| e.to_string())? {
        return Err("use a new fapolicyd output directory".into());
    }
    let stage = tempfile::Builder::new()
        .prefix("mios-review-")
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let mut records = Vec::new();
    for path in outputs {
        records.push(copy_unique(
            &path,
            &stage.path().join(path.file_name().ok_or("artifact name")?),
            None,
        )?);
    }
    json(&stage.path().join("unsigned.json"), &records)?;
    fs::rename(stage.path(), &out).map_err(|e| e.to_string())?;
    Ok(format!(
        "Unsigned fapolicyd review set: {}\n",
        out.display()
    ))
}

/// Query one RPM file's identity; `binary` selects binary versus source package.
fn query(rpm: &Path, binary: bool) -> Result<(String, String, String), String> {
    let mut c = command(
        "rpm",
        &[
            "-qp",
            "--qf",
            "%{NAME}\t%{ARCH}\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}\t%{SOURCERPM}\n",
        ],
    );
    c.arg(rpm);
    let value = text(c)?;
    let parts = value.split('\t').collect::<Vec<_>>();
    if parts.len() != 4
        || parts
            .iter()
            .any(|x| x.is_empty() || x.chars().any(char::is_control))
    {
        return Err(format!("{}: unreadable RPM identity", rpm.display()));
    }
    // A source package has no SOURCERPM; every binary package names one.
    let is_source = parts[3] == "(none)";
    if binary == is_source || (binary && !parts[3].ends_with(".src.rpm")) {
        return Err(format!(
            "{}: expected a {} RPM",
            rpm.display(),
            if binary { "binary" } else { "source" }
        ));
    }
    Ok((parts[0].into(), parts[1].into(), parts[2].into()))
}
fn package(rpm: &Path, p: &Policy) -> Result<Package, String> {
    let (digest, bytes) = sha_len(rpm, MAX_RPM)?;
    let (name, arch, evr) = query(rpm, true)?;
    if !p.accepts(&name) || arch == "src" || !safe_token(&arch) {
        return Err(format!(
            "{}: RPM is outside the exact custom package scope",
            rpm.display()
        ));
    }
    let filename = rpm
        .file_name()
        .ok_or("missing RPM basename")?
        .to_str()
        .ok_or("invalid RPM basename")?;
    if !artifact_name(filename, ".rpm") || filename.ends_with(".src.rpm") {
        return Err("invalid RPM basename".into());
    }
    Ok(Package {
        nevra: format!("{name}-{evr}.{arch}"),
        name,
        arch,
        evr,
        file: format!("packages/{filename}"),
        sha256: digest,
        bytes,
        unsigned_sha256: String::new(),
        producer: String::new(),
        sources: Vec::new(),
    })
}
fn installed(root: &Path, package: &Package) -> Result<(), String> {
    let mut c = command("rpm", &["--root"]);
    c.arg(root)
        .args([
            "-q",
            "--qf",
            "%{NAME}\t%{ARCH}\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}\n",
            "--",
        ])
        .arg(&package.name);
    if text(c)? != format!("{}\t{}\t{}", package.name, package.arch, package.evr) {
        return Err("retained RPM does not match the exact installed NEVRA".into());
    }
    Ok(())
}
fn commit(source: &Path) -> Result<String, String> {
    let mut c = command("git", &["-c"]);
    c.arg(format!("safe.directory={}", source.display()))
        .arg("-C")
        .arg(source)
        .args(["rev-parse", "--verify", "HEAD^{commit}"]);
    let sha = text(c)?;
    if sha.len() != 40 || !sha.bytes().all(|x| x.is_ascii_hexdigit()) {
        return Err("source commit is not a full Git revision".into());
    }
    Ok(sha)
}
fn sha256_text(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn safe_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || NAME_BYTES.contains(&b))
}
/// A single-component artifact basename: no separators, no leading dot.
fn artifact_name(name: &str, suffix: &str) -> bool {
    name.len() > suffix.len()
        && name.ends_with(suffix)
        && !name.starts_with('.')
        && safe_token(name)
}
/// `directory/<basename>` exactly; anything else (traversal, nesting, absolute
/// paths, foreign suffixes) is not a retained artifact path.
fn artifact_path(file: &str, directory: &str, suffix: &str) -> bool {
    file.strip_prefix(directory)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|name| artifact_name(name, suffix))
}
fn validate_record(record: &FileRecord, directory: &str, suffix: &str) -> bool {
    artifact_path(&record.file, directory, suffix)
        && sha256_text(&record.sha256)
        && record.bytes > 0
        && record.bytes <= MAX_RPM
}
fn validate_manifest(m: &Manifest, p: &Policy, revision: &str) -> Result<(), String> {
    if m.schema != 1
        || m.release_commit != revision
        || m.signing_fingerprint != p.fingerprint
        || !sha256_text(&m.public_key_sha256)
        || m.public_key_sha256 != sha_len(&p.public_key, MAX_KEY)?.0
    {
        return Err("retained artifact provenance conflicts with this source/release key".into());
    }
    let mut identities = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut source_digests = BTreeMap::new();
    for pkg in &m.packages {
        let record = FileRecord {
            file: pkg.file.clone(),
            sha256: pkg.sha256.clone(),
            bytes: pkg.bytes,
        };
        if !p.accepts(&pkg.name)
            || !identities.insert((&pkg.name, &pkg.arch))
            || !files.insert(&pkg.file)
            || !validate_record(&record, "packages", ".rpm")
            || pkg.file.ends_with(".src.rpm")
            || !sha256_text(&pkg.unsigned_sha256)
            || pkg.unsigned_sha256 == pkg.sha256
            || !safe_token(&pkg.arch)
            || pkg.arch == "src"
            || pkg.evr.is_empty()
            || pkg.evr.chars().any(char::is_control)
            || pkg.nevra != format!("{}-{}.{}", pkg.name, pkg.evr, pkg.arch)
            || pkg.producer.is_empty()
            || !pkg
                .producer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || pkg.sources.is_empty()
        {
            return Err("invalid or duplicate retained custom package".into());
        }
        let mut own = BTreeSet::new();
        for source in &pkg.sources {
            if !validate_record(source, "sources", ".src.rpm") || !own.insert(&source.file) {
                return Err("invalid retained source RPM record".into());
            }
            let known = source_digests
                .entry(&source.file)
                .or_insert((&source.sha256, source.bytes));
            if *known != (&source.sha256, source.bytes) {
                return Err("conflicting retained source RPM records".into());
            }
        }
    }
    Ok(())
}
/// Providers with an SDK in the main package need only the required cohort;
/// providers with a split SDK may additionally retain that explicitly scoped RPM.
fn complete_package_scope(names: &BTreeSet<String>, policy: &Policy) -> bool {
    policy.packages.is_subset(names) && names.iter().all(|name| policy.accepts(name))
}
fn receipt_path(rpm: &Path) -> PathBuf {
    PathBuf::from(format!("{}.mios-signature.json", rpm.display()))
}
fn unique_inputs(paths: &[PathBuf], what: &str) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for path in paths {
        let key = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path.file_name().map(|n| n.to_os_string());
        if !seen.insert(key) || !seen.insert(PathBuf::from(name.unwrap_or_default())) {
            return Err(format!("duplicate {what} input {}", path.display()));
        }
    }
    Ok(())
}

/// This review covers one unsigned binary pair only. It does not admit either
/// name to the general signing, installed-package retention or sealing policy.
const FAIRNESS_SOURCE: &str = "4b95f98d306c8424dcd13197ac05f51c527ae1ad";
const FAIRNESS_PAIR: [(&str, &str, &str); 2] = [
    (
        "fapolicyd",
        "x86_64",
        "4c0742b8d2ba045559fec011d2338c86d152e8f433d3277d89f8d054773998c7",
    ),
    (
        "fapolicyd-selinux",
        "noarch",
        "0aa5982e1d2c8c2c18a05e1f78fa22ad291b1b40b4d6496c87a37fe72c7de36e",
    ),
];

fn reviewed_pair(
    p: &Policy,
    revision: &str,
    rpms: &[PathBuf],
    sources: &[PathBuf],
    stage: &Path,
) -> Result<Vec<PathBuf>, String> {
    if revision != FAIRNESS_SOURCE
        || rpms.len() != FAIRNESS_PAIR.len()
        || !sources.is_empty()
        || read_bounded(&p.public_key, MAX_KEY)?
            != include_bytes!("../../../../usr/share/mios/pki/mios-local-fleet-rpm.asc")
    {
        return Err("expected the reviewed fapolicyd pair, source commit and fleet key".into());
    }
    let mut approved = BTreeSet::new();
    let mut copies = Vec::new();
    for rpm in rpms {
        let hash = sha(rpm)?;
        let &(name, arch, digest) = FAIRNESS_PAIR
            .iter()
            .find(|row| row.2 == hash)
            .ok_or("unreviewed fapolicyd RPM bytes")?;
        if !approved.insert(name) {
            return Err("duplicate fapolicyd pair member".into());
        }
        // Only these private copies can reach rpmsign. Recheck while copying
        // so a replacement after the first read cannot inherit the approval.
        let copy = stage.join(rpm.file_name().ok_or("missing RPM basename")?);
        copy_unique(rpm, &copy, Some(digest))?;
        let (actual, target, evr) = query(&copy, true)?;
        let version = evr.strip_prefix("0:").ok_or("unexpected fapolicyd epoch")?;
        let filename = format!("{name}-{version}.{arch}.rpm");
        if actual != name
            || target != arch
            || copy.file_name().and_then(|n| n.to_str()) != Some(&filename)
        {
            return Err("incorrect fapolicyd pair identity".into());
        }
        copies.push(copy);
    }
    Ok(copies)
}

pub fn run(
    root: &Path,
    source_root: &Path,
    action: &str,
    producer: Option<&str>,
    rpms: &[PathBuf],
    sources: &[PathBuf],
) -> Result<String, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let data = mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?;
    let p = policy(&root, &data)?;
    let revision = commit(source_root)?;
    if action == "sign" {
        if rpms.is_empty() {
            return Err("at least one exact custom RPM is required".into());
        }
        unique_inputs(rpms, "RPM")?;
        let mut scope = p.clone();
        let (stage, approved);
        let inputs = if producer == Some("fapolicyd") {
            stage = state_directory()?;
            approved = reviewed_pair(&p, &revision, rpms, sources, stage.path())?;
            scope.packages = FAIRNESS_PAIR.iter().map(|row| row.0.to_owned()).collect();
            scope.optional_packages.clear();
            approved.as_slice()
        } else {
            rpms
        };
        let mut checked = Vec::new();
        for rpm in inputs {
            checked.push(package(rpm, &scope)?);
        }
        let keys = Keys::new(&p, true)?;
        for ((rpm, input), unsigned) in rpms.iter().zip(inputs).zip(&checked) {
            keys.sign(input)?;
            let signed = sha(input)?;
            if input != rpm {
                if sha(rpm)? != unsigned.sha256 {
                    return Err("fapolicyd output changed during signing".into());
                }
                write(rpm, &read_bounded(input, MAX_RPM)?)?;
            }
            if signed == unsigned.sha256 || sha(rpm)? != signed {
                return Err(format!(
                    "{}: signing did not produce one new signed artifact",
                    rpm.display()
                ));
            }
            json(
                &receipt_path(rpm),
                &SignReceipt {
                    schema: 1,
                    fingerprint: p.fingerprint.clone(),
                    unsigned_sha256: unsigned.sha256.clone(),
                    signed_sha256: signed,
                },
            )?;
        }
        return Ok(format!(
            "signed and verified {} scoped custom RPM(s)\n",
            rpms.len()
        ));
    }
    let path = p.directory.join("manifest.json");
    let manifest = if fs::symlink_metadata(&path).is_ok() {
        serde_json::from_slice(&read_bounded(&path, MAX_MANIFEST)?).map_err(|e| e.to_string())?
    } else {
        Manifest {
            schema: 1,
            release_commit: revision.clone(),
            signing_fingerprint: p.fingerprint.clone(),
            public_key_sha256: sha_len(&p.public_key, MAX_KEY)?.0,
            packages: Vec::new(),
        }
    };
    validate_manifest(&manifest, &p, &revision)?;
    if action == "retain" {
        let producer = producer
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            .ok_or("retention requires a producer name")?;
        if rpms.is_empty() || sources.is_empty() {
            return Err("retention requires exact binary and source RPMs".into());
        }
        unique_inputs(rpms, "RPM")?;
        unique_inputs(sources, "source RPM")?;
        // Verify every input before the first retained byte is written.
        let mut source_records = Vec::new();
        for source in sources {
            let name = source
                .file_name()
                .ok_or("missing source RPM basename")?
                .to_str()
                .ok_or("invalid source RPM basename")?;
            if !artifact_name(name, ".src.rpm") {
                return Err("invalid source RPM name".into());
            }
            query(source, false)?;
            let (digest, bytes) = sha_len(source, MAX_RPM)?;
            source_records.push((
                source,
                FileRecord {
                    file: format!("sources/{name}"),
                    sha256: digest,
                    bytes,
                },
            ));
        }
        let keys = Keys::new(&p, false)?;
        let mut accepted = Vec::new();
        for rpm in rpms {
            let mut pkg = package(rpm, &p)?;
            keys.verify(rpm)?;
            installed(&root, &pkg)?;
            let receipt: SignReceipt =
                serde_json::from_slice(&read_bounded(&receipt_path(rpm), MAX_RECEIPT)?)
                    .map_err(|e| e.to_string())?;
            if receipt.schema != 1
                || receipt.fingerprint != p.fingerprint
                || receipt.signed_sha256 != pkg.sha256
                || !sha256_text(&receipt.unsigned_sha256)
                || receipt.unsigned_sha256 == receipt.signed_sha256
            {
                return Err("RPM signing receipt does not match retained bytes".into());
            }
            pkg.unsigned_sha256 = receipt.unsigned_sha256;
            pkg.producer = producer.into();
            pkg.sources = source_records.iter().map(|(_, r)| r.clone()).collect();
            if let Some(old) = manifest
                .packages
                .iter()
                .find(|old| old.name == pkg.name && old.arch == pkg.arch)
            {
                if *old != pkg {
                    return Err(
                        "conflicting retained package; previous provenance preserved".into(),
                    );
                }
            }
            accepted.push((rpm, pkg));
        }
        let mut candidate = manifest.packages.clone();
        for (_, pkg) in &accepted {
            if !candidate.contains(pkg) {
                candidate.push(pkg.clone());
            }
        }
        candidate.sort_by(|a, b| (&a.name, &a.arch).cmp(&(&b.name, &b.arch)));
        let next = Manifest {
            packages: candidate,
            ..manifest
        };
        validate_manifest(&next, &p, &revision)?;
        mkdir(&p.directory)?;
        for (source, record) in &source_records {
            copy_unique(
                source,
                &p.directory.join(&record.file),
                Some(record.sha256.as_str()),
            )?;
        }
        for (rpm, pkg) in &accepted {
            copy_unique(rpm, &p.directory.join(&pkg.file), Some(pkg.sha256.as_str()))?;
        }
        json(&path, &next)?;
        return Ok(format!(
            "retained {} exact installed custom RPM(s)\n",
            next.packages.len()
        ));
    }
    if action != "seal" {
        return Err("RPM artifact action must be sign, retain or seal".into());
    }
    let names = manifest
        .packages
        .iter()
        .map(|p| p.name.clone())
        .collect::<BTreeSet<_>>();
    if !complete_package_scope(&names, &p) {
        return Err("complete custom RPM set is required before repository sealing".into());
    }
    let keys = Keys::new(&p, true)?;
    for pkg in &manifest.packages {
        let file = p.directory.join(&pkg.file);
        if sha_len(&file, MAX_RPM)? != (pkg.sha256.clone(), pkg.bytes) {
            return Err("retained RPM bytes changed".into());
        }
        keys.verify(&file)?;
        installed(&root, pkg)?;
        for source in &pkg.sources {
            if sha_len(&p.directory.join(&source.file), MAX_RPM)?
                != (source.sha256.clone(), source.bytes)
            {
                return Err("source provenance bytes changed".into());
            }
        }
    }
    let public = p.directory.join("mios-release.asc");
    copy_unique(
        &p.public_key,
        &public,
        Some(manifest.public_key_sha256.as_str()),
    )?;
    json(
        &p.directory.join("trusted-keys.json"),
        &serde_json::json!({"schema":1,"keys":[{"file":"mios-release.asc","sha256":sha_len(&public, MAX_KEY)?.0,"fingerprint":p.fingerprint}]}),
    )?;
    let mut c = command(
        "createrepo_c",
        &["--checksum", "sha256", "--unique-md-filenames"],
    );
    c.arg(p.directory.join("packages"));
    run_output(c)?;
    keys.detach(&p.directory.join("packages/repodata/repomd.xml"))?;
    keys.detach(&path)?;
    let installed_dir = p.directory.strip_prefix(&root).map_err(|e| e.to_string())?;
    let repo = format!(
        "[mios-local-fleet-custom]\nname=MiOS local fleet exact custom RPMs\nbaseurl=file:///{dir}/packages\nenabled=1\ngpgcheck=1\nrepo_gpgcheck=1\ngpgkey=file:///{dir}/mios-release.asc\nincludepkgs={pkgs}\n",
        dir = installed_dir.display(),
        pkgs = names.iter().cloned().collect::<Vec<_>>().join(" ")
    );
    write(&p.directory.join("mios-custom.repo"), repo.as_bytes())?;
    Ok(format!(
        "sealed {} signed custom RPM(s), source {}, key {}\n",
        manifest.packages.len(),
        revision,
        p.fingerprint
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPR: &str = "F107B048D5ACE8EFBB62D751EA55C2EF48D9DE82";
    /// Verbatim RPM 6.1 (Fedora 45) `rpmkeys --checksig --verbose` outputs.
    const RPM6_OK: &str = "/w/hyprland-0.0.1-1.fixture.noarch.rpm:\n    Header OpenPGP V4 RSA/SHA256 signature, key fingerprint: f107b048d5ace8efbb62d751ea55c2ef48d9de82: OK\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n";
    const RPM6_NOKEY: &str = "/w/x.rpm:\n    Header OpenPGP DSA signature: NOTFOUND\n    Header OpenPGP V4 RSA/SHA256 signature, key ID ea55c2ef48d9de82: NOKEY\n    Header OpenPGP signature: NOTFOUND\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n    Legacy OpenPGP DSA signature: NOTFOUND\n    Legacy OpenPGP RSA signature: NOTFOUND\n";
    const RPM6_UNSIGNED: &str = "/w/x.rpm:\n    Header OpenPGP DSA signature: NOTFOUND\n    Header OpenPGP RSA signature: NOTFOUND\n    Header OpenPGP signature: NOTFOUND\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n    Legacy OpenPGP DSA signature: NOTFOUND\n    Legacy OpenPGP RSA signature: NOTFOUND\n";

    #[test]
    fn unsigned_and_unknown_key_are_not_signatures() {
        assert!(checked_signature(RPM6_OK, FPR).is_ok());
        for value in [
            RPM6_NOKEY,
            RPM6_UNSIGNED,
            "",
            "x.rpm:\n    digests OK\n",
            "x.rpm:\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n",
            "x.rpm:\n    Header V4 RSA/SHA256 Signature, key ID abcd: BAD\n",
        ] {
            assert!(checked_signature(value, FPR).is_err(), "{value}");
        }
        // A good signature by another key, or a weaker digest, is not the release key's.
        let other = RPM6_OK.replace("f107b048", "0107b048");
        assert!(checked_signature(&other, FPR).is_err());
        let sha1 = RPM6_OK.replace("RSA/SHA256", "RSA/SHA1");
        assert!(checked_signature(&sha1, FPR).is_err());
        // The payload digest is required too.
        let partial = RPM6_OK.replace("    Payload SHA256 digest: OK\n", "");
        assert!(checked_signature(&partial, FPR).is_err());
        // The path line is not a result line, even when it carries signature text.
        let path = "/w/Header OpenPGP V4 RSA/SHA256 signature, key fingerprint: f107b048d5ace8efbb62d751ea55c2ef48d9de82: OK\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n";
        assert!(checked_signature(path, FPR).is_err());
        // RPM 4 reports the key ID instead of the fingerprint.
        let rpm4 = "x.rpm:\n    Header V4 RSA/SHA256 Signature, key ID 48d9de82: OK\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n";
        assert!(checked_signature(rpm4, FPR).is_ok());
        assert!(checked_signature(RPM6_OK, "short").is_err());
    }
    #[test]
    fn only_one_public_primary_identity_is_accepted() {
        assert_eq!(
            primary_fingerprints(
                "pub:::::::::\nfpr:::::::::ABCD:\nsub:::::::::\nfpr:::::::::OTHER:"
            )
            .unwrap(),
            vec!["ABCD"]
        );
        assert!(primary_fingerprints("sec:::::::::\nfpr:::::::::ABCD:").is_err());
        assert!(primary_fingerprints("pub:::::::::\nssb:::::::::").is_err());
        assert!(primary_fingerprints("pub:::::::::").is_err());
        assert_eq!(
            secret_primaries("sec:::::::::\nfpr:::::::::ABCD:\nssb:::::::::\nfpr:::::::::SUB:"),
            vec!["ABCD"]
        );
    }
    #[test]
    fn paths_and_package_scope_fail_closed() {
        assert!(rooted(Path::new("/"), "/usr/share/../outside").is_err());
        assert!(rooted(Path::new("/"), "relative").is_err());
        let d: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let p = policy(Path::new("/"), &d).unwrap();
        assert_eq!(
            p.packages,
            BTreeSet::from(["hyprland".into(), "mios-tuigreet".into()])
        );
        assert_eq!(
            p.optional_packages,
            BTreeSet::from(["hyprland-devel".into()])
        );
        assert_eq!(p.directory, Path::new("/usr/share/mios/artifacts/rpm"));
        assert_eq!(p.secret, Path::new("/run/secrets/mios_rpm_signing_key"));
        for (name, _, hash) in FAIRNESS_PAIR {
            assert!(!p.accepts(name));
            assert!(sha256_text(hash));
        }
        assert!(reviewed_pair(&p, FAIRNESS_SOURCE, &[], &[], Path::new("/")).is_err());
        let mut optional_bad = d.clone();
        optional_bad["build"]["rpm_artifacts"]["optional_packages"] =
            Value::String("hyprland-devel".into());
        assert!(policy(Path::new("/"), &optional_bad).is_err());
        for invalid in ["../foreign", "hyprland"] {
            optional_bad["build"]["rpm_artifacts"]["optional_packages"] =
                Value::Array(vec![Value::String(invalid.into())]);
            assert!(policy(Path::new("/"), &optional_bad).is_err());
        }
        let mut bad = d.clone();
        bad["build"]["rpm_artifacts"]["fingerprint"] = Value::String("short".into());
        assert!(policy(Path::new("/"), &bad).is_err());
        let mut bad = d.clone();
        bad["build"]["rpm_artifacts"]["secret_name"] = Value::String("../key".into());
        assert!(policy(Path::new("/"), &bad).is_err());
        let mut bad = d;
        bad["build"]["rpm_artifacts"]["directory"] = Value::String("/usr/../tmp".into());
        assert!(policy(Path::new("/"), &bad).is_err());
    }
    #[test]
    fn artifact_paths_are_single_components_in_their_directory() {
        assert!(artifact_path(
            "sources/hyprland-0.57.2-1.fc45.src.rpm",
            "sources",
            ".src.rpm"
        ));
        assert!(artifact_path(
            "packages/q-0.2.1^git1-5.fc45.x86_64.rpm",
            "packages",
            ".rpm"
        ));
        for bad in [
            "sources/../hyprland.src.rpm",
            "sources/a/b.src.rpm",
            "/sources/a.src.rpm",
            "sources/.src.rpm",
            "sources/.hidden.src.rpm",
            "sources/a.rpm",
            "sourcesx/a.src.rpm",
            "packages/a.src.rpm",
            "sources/a b.src.rpm",
            "sources/a\\b.src.rpm",
            "sources/",
            "",
        ] {
            assert!(!artifact_path(bad, "sources", ".src.rpm"), "{bad}");
        }
        assert!(sha256_text(&"a".repeat(64)));
        for bad in [
            "A".repeat(64),
            "a".repeat(63),
            "a".repeat(65),
            "g".repeat(64),
        ] {
            assert!(!sha256_text(&bad));
        }
    }

    struct ManifestFixture {
        _dir: tempfile::TempDir,
        policy: Policy,
        manifest: Manifest,
    }
    #[test]
    fn required_cohort_accepts_both_sdk_providers_without_weakening_scope() {
        let fixture = manifest_fixture();
        let names = |values: &[&str]| values.iter().map(|s| (*s).to_owned()).collect();
        assert!(complete_package_scope(
            &names(&["hyprland", "mios-tuigreet"]),
            &fixture.policy
        ));
        assert!(complete_package_scope(
            &names(&["hyprland", "mios-tuigreet", "hyprland-devel"]),
            &fixture.policy
        ));
        assert!(!complete_package_scope(
            &names(&["hyprland", "hyprland-devel"]),
            &fixture.policy
        ));
        assert!(!complete_package_scope(
            &names(&["hyprland-devel"]),
            &fixture.policy
        ));
        assert!(!complete_package_scope(
            &names(&["hyprland", "mios-tuigreet", "foreign"]),
            &fixture.policy
        ));
    }

    fn manifest_fixture() -> ManifestFixture {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("release.asc");
        fs::write(&key, "public key bytes").unwrap();
        let policy = Policy {
            directory: dir.path().join("rpm"),
            public_key: key.clone(),
            fingerprint: FPR.into(),
            secret: dir.path().join("secret"),
            packages: BTreeSet::from(["hyprland".into(), "mios-tuigreet".into()]),
            optional_packages: BTreeSet::from(["hyprland-devel".into()]),
        };
        let source = FileRecord {
            file: "sources/hyprland-0.1-1.src.rpm".into(),
            sha256: "1".repeat(64),
            bytes: 10,
        };
        let manifest = Manifest {
            schema: 1,
            release_commit: "c".repeat(40),
            signing_fingerprint: FPR.into(),
            public_key_sha256: sha_len(&key, MAX_KEY).unwrap().0,
            packages: vec![Package {
                name: "hyprland".into(),
                arch: "x86_64".into(),
                evr: "0:0.1-1".into(),
                nevra: "hyprland-0:0.1-1.x86_64".into(),
                file: "packages/hyprland-0.1-1.x86_64.rpm".into(),
                sha256: "2".repeat(64),
                bytes: 20,
                unsigned_sha256: "3".repeat(64),
                producer: "hyprland".into(),
                sources: vec![source],
            }],
        };
        ManifestFixture {
            _dir: dir,
            policy,
            manifest,
        }
    }
    #[test]
    fn manifest_validation_normalizes_sources_and_digests() {
        let f = manifest_fixture();
        let revision = "c".repeat(40);
        validate_manifest(&f.manifest, &f.policy, &revision).unwrap();
        type ManifestMutation = Box<dyn Fn(&mut Manifest)>;
        let mutations: Vec<ManifestMutation> = vec![
            Box::new(|m: &mut Manifest| {
                m.packages[0].sources[0].file = "sources/../../etc/x.src.rpm".into()
            }),
            Box::new(|m: &mut Manifest| {
                m.packages[0].sources[0].file = "packages/hyprland-0.1-1.src.rpm".into()
            }),
            Box::new(|m: &mut Manifest| {
                m.packages[0].sources[0].file = "/sources/hyprland-0.1-1.src.rpm".into()
            }),
            Box::new(|m: &mut Manifest| {
                m.packages[0].sources[0].file = "sources/nested/h.src.rpm".into()
            }),
            Box::new(|m: &mut Manifest| {
                m.packages[0].sources[0].file = "sources/hyprland.rpm".into()
            }),
            Box::new(|m: &mut Manifest| m.packages[0].sources[0].sha256 = "1".repeat(63)),
            Box::new(|m: &mut Manifest| m.packages[0].sources[0].sha256 = "A".repeat(64)),
            Box::new(|m: &mut Manifest| m.packages[0].sources[0].bytes = 0),
            Box::new(|m: &mut Manifest| m.packages[0].sources.clear()),
            Box::new(|m: &mut Manifest| {
                let again = m.packages[0].sources[0].clone();
                m.packages[0].sources.push(again)
            }),
            Box::new(|m: &mut Manifest| m.packages[0].sha256 = "G".repeat(64)),
            Box::new(|m: &mut Manifest| m.packages[0].unsigned_sha256 = "z".repeat(64)),
            Box::new(|m: &mut Manifest| {
                m.packages[0].unsigned_sha256 = m.packages[0].sha256.clone()
            }),
            Box::new(|m: &mut Manifest| {
                m.packages[0].file = "packages/../hyprland-0.1-1.x86_64.rpm".into()
            }),
            Box::new(|m: &mut Manifest| {
                m.packages[0].file = "sources/hyprland-0.1-1.x86_64.rpm".into()
            }),
            Box::new(|m: &mut Manifest| {
                m.packages[0].file = "packages/hyprland-0.1-1.src.rpm".into()
            }),
            Box::new(|m: &mut Manifest| m.packages[0].nevra = "hyprland-0:0.2-1.x86_64".into()),
            Box::new(|m: &mut Manifest| m.packages[0].arch = "src".into()),
            Box::new(|m: &mut Manifest| m.packages[0].name = "other".into()),
            Box::new(|m: &mut Manifest| m.packages[0].producer = "bad producer".into()),
            Box::new(|m: &mut Manifest| m.packages[0].bytes = 0),
            Box::new(|m: &mut Manifest| {
                let again = m.packages[0].clone();
                m.packages.push(again)
            }),
            Box::new(|m: &mut Manifest| {
                // A second package may not reuse a source name with other bytes.
                let mut other = m.packages[0].clone();
                other.name = "mios-tuigreet".into();
                other.nevra = "mios-tuigreet-0:0.1-1.x86_64".into();
                other.file = "packages/mios-tuigreet-0.1-1.x86_64.rpm".into();
                other.sources[0].sha256 = "4".repeat(64);
                m.packages.push(other)
            }),
            Box::new(|m: &mut Manifest| m.release_commit = "d".repeat(40)),
            Box::new(|m: &mut Manifest| m.signing_fingerprint = FPR.to_lowercase()),
            Box::new(|m: &mut Manifest| m.public_key_sha256 = "0".repeat(64)),
            Box::new(|m: &mut Manifest| m.schema = 2),
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let mut m = manifest_fixture().manifest;
            m.public_key_sha256 = f.manifest.public_key_sha256.clone();
            mutate(&mut m);
            assert!(
                validate_manifest(&m, &f.policy, &revision).is_err(),
                "mutation {index} was accepted"
            );
        }
        // Unknown fields fail closed at parse time.
        let mut value = serde_json::to_value(&f.manifest).unwrap();
        value["packages"][0]["sources"][0]["path"] = serde_json::json!("../x");
        assert!(serde_json::from_value::<Manifest>(value).is_err());
    }

    #[cfg(unix)]
    fn mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    #[test]
    fn existing_artifact_and_symlink_are_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("target");
        fs::write(&source, b"new").unwrap();
        fs::write(&destination, b"old").unwrap();
        assert!(copy_unique(&source, &destination, None).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"old");
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&source, &link).unwrap();
            assert!(sha(&link).is_err());
            assert!(copy_unique(&link, &tmp.path().join("copy"), None).is_err());
            assert!(!tmp.path().join("copy").exists());
            let hard = tmp.path().join("hard");
            fs::hard_link(&source, &hard).unwrap();
            assert!(sha(&source).is_err());
            fs::remove_file(hard).unwrap();
            mode(&source, 0o666);
            assert!(sha(&source).is_err());
        }
    }
    #[test]
    fn copies_stream_exact_bytes_and_refuse_swapped_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("big.rpm");
        let data = (0..(3 * BUFFER + 17))
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>();
        fs::write(&source, &data).unwrap();
        let expected = format!("{:x}", Sha256::digest(&data));
        let destination = tmp.path().join("out/packages/big.rpm");
        // A digest other than the verified one never publishes the file.
        assert!(copy_unique(&source, &destination, Some("0".repeat(64).as_str())).is_err());
        assert!(!destination.exists());
        let record = copy_unique(&source, &destination, Some(expected.as_str())).unwrap();
        assert_eq!(record.sha256, expected);
        assert_eq!(record.bytes, data.len() as u64);
        assert_eq!(record.file, "big.rpm");
        assert_eq!(fs::read(&destination).unwrap(), data);
        // Re-retaining identical bytes is idempotent.
        assert_eq!(
            copy_unique(&source, &destination, Some(expected.as_str())).unwrap(),
            record
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&destination).unwrap().mode() & 0o777, 0o644);
            assert_eq!(
                fs::metadata(tmp.path().join("out/packages"))
                    .unwrap()
                    .mode()
                    & 0o777,
                0o755
            );
        }
        assert_eq!(read_bounded(&source, data.len() as u64).unwrap(), data);
        assert!(read_bounded(&source, data.len() as u64 - 1).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn artifact_directories_reject_links_and_shared_ancestors() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(mkdir(&link.join("rpm")).is_err());
        assert!(!real.join("rpm").exists());
        assert!(mkdir(Path::new("relative/rpm")).is_err());
        let shared = tmp.path().join("shared");
        fs::create_dir(&shared).unwrap();
        mode(&shared, 0o777);
        assert!(mkdir(&shared.join("rpm")).is_err());
        assert!(!shared.join("rpm").exists());
        mode(&shared, 0o775);
        assert!(mkdir(&shared.join("rpm")).is_err());
        mode(&shared, 0o755);
        mkdir(&shared.join("rpm/packages")).unwrap();
        // A later write below a directory that became shared is refused too.
        mode(&shared.join("rpm"), 0o757);
        assert!(write(&shared.join("rpm/packages/x.json"), b"{}").is_err());
        mode(&shared.join("rpm"), 0o755);
        write(&shared.join("rpm/packages/x.json"), b"{}").unwrap();
    }
    #[test]
    fn duplicate_inputs_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.rpm");
        fs::write(&a, b"a").unwrap();
        fs::create_dir(tmp.path().join("other")).unwrap();
        let b = tmp.path().join("other/a.rpm");
        fs::write(&b, b"b").unwrap();
        assert!(unique_inputs(std::slice::from_ref(&a), "RPM").is_ok());
        assert!(unique_inputs(&[a.clone(), a.clone()], "RPM").is_err());
        // The same basename from two places would collide in the retained tree.
        assert!(unique_inputs(&[a, b], "RPM").is_err());
    }
}
