// AI-hint: Sign, retain and seal exact custom RPMs for verified mutable fleet transactions.
// AI-related: automation/65-bake-hyprland.sh, tools/native/mios-install, usr/share/mios/mios.toml
// AI-functions: run, policy, checked_signature, validate_manifest
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use toml::Value;

#[derive(Clone)]
struct Policy {
    directory: PathBuf,
    public_key: PathBuf,
    fingerprint: String,
    secret: PathBuf,
    packages: BTreeSet<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct FileRecord {
    file: String,
    sha256: String,
    bytes: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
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
struct Manifest {
    schema: u32,
    release_commit: String,
    signing_fingerprint: String,
    public_key_sha256: String,
    packages: Vec<Package>,
}
#[derive(Debug, Serialize, Deserialize)]
struct SignReceipt {
    schema: u32,
    fingerprint: String,
    unsigned_sha256: String,
    signed_sha256: String,
}

fn run_output(mut command: Command) -> Result<Output, String> {
    command.stdin(Stdio::null());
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
    if packages.is_empty()
        || packages.iter().any(|p| {
            p.is_empty()
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+._-".contains(&b))
        })
    {
        return Err("invalid exact custom package scope".into());
    }
    Ok(Policy {
        directory: rooted(root, get("directory")?)?,
        public_key: rooted(root, get("public_key")?)?,
        fingerprint,
        secret: rooted(root, &format!("/run/secrets/{secret_name}"))?,
        packages,
    })
}
fn regular(path: &Path, maximum: u64) -> Result<fs::Metadata, String> {
    let m = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !m.file_type().is_file() || m.len() > maximum {
        return Err("artifact input is not a bounded regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 || m.mode() & 0o022 != 0 {
            return Err("artifact input is linked or writable by another account".into());
        }
    }
    Ok(m)
}
fn sha(path: &Path) -> Result<String, String> {
    regular(path, 2 * 1024 * 1024 * 1024)?;
    let mut f = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn mkdir(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok() {
        let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !m.file_type().is_dir() {
            return Err("artifact directory is linked or not a directory".into());
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        mkdir(parent)?;
    }
    fs::create_dir(path).map_err(|e| e.to_string())
}
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("artifact has no parent")?;
    mkdir(parent)?;
    if fs::symlink_metadata(path).is_ok() {
        regular(path, 32 * 1024 * 1024)?;
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    use std::io::Write;
    temporary.write_all(bytes).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|e| e.to_string())?;
    }
    temporary.as_file().sync_all().map_err(|e| e.to_string())?;
    temporary.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}
fn json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write(
        path,
        &serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?,
    )
}
fn copy_unique(source: &Path, destination: &Path) -> Result<FileRecord, String> {
    let digest = sha(source)?;
    let bytes = regular(source, 2 * 1024 * 1024 * 1024)?.len();
    if fs::symlink_metadata(destination).is_ok() {
        if sha(destination)? != digest {
            return Err("existing retained artifact has different bytes; preserved".into());
        }
    } else {
        let data = fs::read(source).map_err(|e| e.to_string())?;
        write(destination, &data)?;
    }
    Ok(FileRecord {
        file: destination
            .file_name()
            .ok_or("artifact basename")?
            .to_string_lossy()
            .into_owned(),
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
struct Keys {
    temp: tempfile::TempDir,
    home: PathBuf,
    db: PathBuf,
    fingerprint: String,
}
impl Keys {
    fn new(p: &Policy, private: bool) -> Result<Self, String> {
        regular(&p.public_key, 256 * 1024)?;
        let temp = tempfile::Builder::new()
            .prefix("mios-rpm-signing-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let home = temp.path().join("gnupg");
        fs::create_dir(&home).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let db = temp.path().join("rpmdb");
        fs::create_dir(&db).map_err(|e| e.to_string())?;
        let keys = Self {
            temp,
            home,
            db,
            fingerprint: p.fingerprint.clone(),
        };
        let public = fs::read_to_string(&p.public_key).map_err(|e| e.to_string())?;
        if public.contains("PRIVATE KEY") || public.contains("SECRET KEY") {
            return Err("release key is not public-only".into());
        }
        let mut c = keys.gpg();
        c.args(["--with-colons", "--show-keys"]).arg(&p.public_key);
        if primary_fingerprints(&text(c)?)? != [p.fingerprint.clone()] {
            return Err("release public key fingerprint mismatch".into());
        }
        let mut c = command("rpm", &["--dbpath"]);
        c.arg(&keys.db).arg("--initdb");
        run_output(c)?;
        let mut c = command("rpmkeys", &["--dbpath"]);
        c.arg(&keys.db).arg("--import").arg(&p.public_key);
        run_output(c)?;
        if private {
            let m = regular(&p.secret, 256 * 1024)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.mode() & 0o077 != 0 {
                    return Err("signing build secret must be private".into());
                }
            }
            let mut c = keys.gpg();
            c.arg("--import").arg(&p.secret);
            run_output(c)?;
            let mut c = keys.gpg();
            c.args(["--with-colons", "--list-secret-keys"]);
            let listing = text(c)?;
            let mut primary = Vec::new();
            let mut pending = false;
            for line in listing.lines() {
                let f = line.split(':').collect::<Vec<_>>();
                if f[0] == "sec" {
                    pending = true;
                } else if f[0] == "fpr" && pending {
                    primary.push(f.get(9).unwrap_or(&"").to_string());
                    pending = false;
                }
            }
            if primary != [p.fingerprint.clone()] {
                return Err("build secret does not contain only the reviewed release key".into());
            }
        }
        Ok(keys)
    }
    fn gpg(&self) -> Command {
        let mut c = command("gpg", &["--homedir"]);
        c.arg(&self.home)
            .args(["--batch", "--no-tty", "--pinentry-mode", "loopback"]);
        c
    }
    fn verify(&self, rpm: &Path) -> Result<(), String> {
        let mut c = command("rpmkeys", &["--dbpath"]);
        c.arg(&self.db).args(["--checksig", "--verbose"]).arg(rpm);
        let out = text(c)?;
        checked_signature(&out)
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
    fn detach(&self, path: &Path) -> Result<(), String> {
        let mut c = self.gpg();
        c.args([
            "--yes",
            "--armor",
            "--digest-algo",
            "SHA256",
            "--local-user",
        ])
        .arg(&self.fingerprint)
        .arg("--output")
        .arg(format!("{}.asc", path.display()))
        .arg("--detach-sign")
        .arg(path);
        run_output(c)?;
        Ok(())
    }
}
impl Drop for Keys {
    fn drop(&mut self) {
        let _ = Command::new("gpgconf")
            .arg("--homedir")
            .arg(&self.home)
            .args(["--kill", "gpg-agent"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = &self.temp;
    }
}
fn checked_signature(out: &str) -> Result<(), String> {
    if out.lines().any(|l| {
        ["NOKEY", "NOT OK", "BAD", "NOTTRUSTED"]
            .iter()
            .any(|s| l.contains(s))
    }) || !out
        .lines()
        .any(|l| l.contains("Signature") && l.trim_end().ends_with(": OK"))
    {
        return Err("RPM does not have a verified signature from the scoped release key".into());
    }
    Ok(())
}
fn package(rpm: &Path, p: &Policy) -> Result<Package, String> {
    regular(rpm, 2 * 1024 * 1024 * 1024)?;
    let mut c = command(
        "rpm",
        &[
            "-qp",
            "--qf",
            "%{NAME}\t%{ARCH}\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}\n",
        ],
    );
    c.arg(rpm);
    let value = text(c)?;
    let parts = value.split('\t').collect::<Vec<_>>();
    if parts.len() != 3
        || !p.packages.contains(parts[0])
        || parts[1] == "src"
        || parts
            .iter()
            .any(|x| x.is_empty() || x.chars().any(char::is_control))
    {
        return Err("RPM is outside the exact custom package scope".into());
    }
    let filename = rpm
        .file_name()
        .ok_or("missing RPM basename")?
        .to_str()
        .ok_or("invalid RPM basename")?;
    if !filename.ends_with(".rpm")
        || !filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+._~-".contains(&b))
    {
        return Err("invalid RPM basename".into());
    }
    Ok(Package {
        name: parts[0].into(),
        arch: parts[1].into(),
        evr: parts[2].into(),
        nevra: format!("{}-{}.{}", parts[0], parts[2], parts[1]),
        file: format!("packages/{filename}"),
        sha256: sha(rpm)?,
        bytes: fs::metadata(rpm).map_err(|e| e.to_string())?.len(),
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
fn validate_manifest(m: &Manifest, p: &Policy, revision: &str) -> Result<(), String> {
    if m.schema != 1
        || m.release_commit != revision
        || m.signing_fingerprint != p.fingerprint
        || m.public_key_sha256 != sha(&p.public_key)?
    {
        return Err("retained artifact provenance conflicts with this source/release key".into());
    }
    let mut names = BTreeSet::new();
    for pkg in &m.packages {
        if !p.packages.contains(&pkg.name)
            || !names.insert((&pkg.name, &pkg.arch))
            || Path::new(&pkg.file)
                .components()
                .any(|x| !matches!(x, Component::Normal(_)))
            || !pkg.file.starts_with("packages/")
        {
            return Err("invalid or duplicate retained custom package".into());
        }
    }
    Ok(())
}
fn receipt_path(rpm: &Path) -> PathBuf {
    PathBuf::from(format!("{}.mios-signature.json", rpm.display()))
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
        let keys = Keys::new(&p, true)?;
        for rpm in rpms {
            let _ = package(rpm, &p)?;
            let before = sha(rpm)?;
            keys.sign(rpm)?;
            json(
                &receipt_path(rpm),
                &SignReceipt {
                    schema: 1,
                    fingerprint: p.fingerprint.clone(),
                    unsigned_sha256: before,
                    signed_sha256: sha(rpm)?,
                },
            )?;
        }
        return Ok(format!(
            "signed and verified {} scoped custom RPM(s)\n",
            rpms.len()
        ));
    }
    let path = p.directory.join("manifest.json");
    let mut manifest = if path.exists() {
        regular(&path, 32 * 1024 * 1024)?;
        serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?
    } else {
        Manifest {
            schema: 1,
            release_commit: revision.clone(),
            signing_fingerprint: p.fingerprint.clone(),
            public_key_sha256: sha(&p.public_key)?,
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
        let keys = Keys::new(&p, false)?;
        mkdir(&p.directory)?;
        let mut source_records = Vec::new();
        for source in sources {
            let name = source
                .file_name()
                .ok_or("missing source RPM basename")?
                .to_str()
                .ok_or("invalid source RPM basename")?;
            if !name.ends_with(".src.rpm")
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+._~-".contains(&b))
            {
                return Err("invalid source RPM name".into());
            }
            let mut record = copy_unique(source, &p.directory.join("sources").join(name))?;
            record.file = format!("sources/{name}");
            source_records.push(record);
        }
        for rpm in rpms {
            let mut pkg = package(rpm, &p)?;
            keys.verify(rpm)?;
            installed(&root, &pkg)?;
            let receipt = receipt_path(rpm);
            regular(&receipt, 16384)?;
            let receipt: SignReceipt =
                serde_json::from_slice(&fs::read(receipt).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            if receipt.schema != 1
                || receipt.fingerprint != p.fingerprint
                || receipt.signed_sha256 != pkg.sha256
                || receipt.unsigned_sha256.len() != 64
            {
                return Err("RPM signing receipt does not match retained bytes".into());
            }
            pkg.unsigned_sha256 = receipt.unsigned_sha256;
            pkg.producer = producer.into();
            pkg.sources = source_records.clone();
            copy_unique(rpm, &p.directory.join(&pkg.file))?;
            if let Some(old) = manifest
                .packages
                .iter()
                .find(|old| old.name == pkg.name && old.arch == pkg.arch)
            {
                if serde_json::to_value(old).map_err(|e| e.to_string())?
                    != serde_json::to_value(&pkg).map_err(|e| e.to_string())?
                {
                    return Err(
                        "conflicting retained package; previous provenance preserved".into(),
                    );
                }
            } else {
                manifest.packages.push(pkg);
            }
        }
        manifest
            .packages
            .sort_by(|a, b| (&a.name, &a.arch).cmp(&(&b.name, &b.arch)));
        json(&path, &manifest)?;
        return Ok(format!(
            "retained {} exact installed custom RPM(s)\n",
            manifest.packages.len()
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
    if names != p.packages {
        return Err("complete custom RPM set is required before repository sealing".into());
    }
    let keys = Keys::new(&p, true)?;
    for pkg in &manifest.packages {
        let file = p.directory.join(&pkg.file);
        if sha(&file)? != pkg.sha256 {
            return Err("retained RPM bytes changed".into());
        }
        keys.verify(&file)?;
        installed(&root, &pkg)?;
        for source in &pkg.sources {
            if sha(&p.directory.join(&source.file))? != source.sha256 {
                return Err("source provenance bytes changed".into());
            }
        }
    }
    let public = p.directory.join("mios-release.asc");
    copy_unique(&p.public_key, &public)?;
    json(
        &p.directory.join("trusted-keys.json"),
        &serde_json::json!({"schema":1,"keys":[{"file":"mios-release.asc","sha256":sha(&public)?,"fingerprint":p.fingerprint}]}),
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
    let repo=format!("[mios-local-fleet-custom]\nname=MiOS local fleet exact custom RPMs\nbaseurl=file:///{}/packages\nenabled=1\ngpgcheck=1\nrepo_gpgcheck=1\ngpgkey=file:///{}/mios-release.asc\nincludepkgs={}\n",installed_dir.display(),installed_dir.display(),p.packages.iter().cloned().collect::<Vec<_>>().join(" "));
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
    #[test]
    fn unsigned_and_unknown_key_are_not_signatures() {
        for value in [
            "digests OK",
            "Header SHA256 digest: OK",
            "Header V4 RSA/SHA256 Signature, key ID abcd: NOKEY",
            "Header V4 RSA/SHA256 Signature, key ID abcd: BAD",
        ] {
            assert!(checked_signature(value).is_err());
        }
        assert!(checked_signature(
            "Header V4 RSA/SHA256 Signature, key ID abcd: OK\nHeader SHA256 digest: OK"
        )
        .is_ok());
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
        assert!(primary_fingerprints("pub:::::::::").is_err());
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
        let mut bad = d;
        bad["build"]["rpm_artifacts"]["fingerprint"] = Value::String("short".into());
        assert!(policy(Path::new("/"), &bad).is_err());
    }
    #[test]
    fn existing_artifact_and_symlink_are_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("target");
        fs::write(&source, b"new").unwrap();
        fs::write(&destination, b"old").unwrap();
        assert!(copy_unique(&source, &destination).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"old");
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&source, &link).unwrap();
            assert!(sha(&link).is_err());
        }
    }
}
