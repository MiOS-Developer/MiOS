// AI-hint: Signs an image with cosign and checks the signature before a switch to it; also puts a checked image, both source repositories and a signed manifest into one release folder for the Field stick.
// AI-related: installation/field-image.sh, src/mios-rs/mios-runtime/src/port/mios_build_step/media.rs, src/mios-rs/mios-tests/src/security_accounts/signatures.rs
// AI-doc: usr/share/doc/mios/manual/ch05-build-and-pipeline.md
use crate::support::{run, which, Finished, Json, Outcome};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::FileExt,
    path::{Component, Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-cosign-publish", main)];

/// The installed public keys, as in [security.sigstore.scopes]. Keys on the stick prove nothing.
const ANCHORS: [&str; 2] = [
    "/usr/share/pki/containers/mios-cosign.pub",
    "/usr/share/pki/containers/mios-cosign-backup.pub",
];

const USAGE: &str = "usage: mios-cosign-publish [-h] [--image IMAGE] [--field-release REPO ARCHIVE OUTPUT] [--key KEY] [--pubkey PUBKEY] [--registry REGISTRY] [--verify-only] [--mock] [--dry-run] [--json]";
const HELP: &str = "
MiOS Cosign Image Sign and Publish Tool

  --image IMAGE         OCI image reference
  --field-release REPO ARCHIVE OUTPUT
                        verify the pinned image and sign a fresh offline Field release directory
  --key KEY             path to the signing key
  --pubkey PUBKEY       path to the public verification key
  --registry REGISTRY   registry host and port ([ports].registry)
  --verify-only         only verify the existing signature
  --mock                simulate without signing or authorizing deployment
  --dry-run             preview without signing or authorizing deployment
  --json                output machine-readable JSON";

#[derive(Clone)]
struct Publisher {
    image: String,
    key: String,
    pubkey: String,
    mock: bool,
    dry_run: bool,
    cosign: Option<PathBuf>,
}

struct Options {
    publisher: Publisher,
    release: Option<[PathBuf; 3]>,
    verify_only: bool,
    json: bool,
}

/// None when the help was asked for.
fn options(args: &[String]) -> Result<Option<Options>, String> {
    // mios-registry listens on the loopback address at this port.
    let port = std::env::var("MIOS_PORTS_REGISTRY").unwrap_or_default();
    let port = if port.is_empty() { "8420" } else { &port };
    let mut options = Options {
        publisher: Publisher {
            image: format!("localhost:{port}/mios:latest"),
            key: "/etc/pki/containers/cosign.key".into(),
            pubkey: "/etc/pki/containers/cosign.pub".into(),
            mock: false,
            dry_run: false,
            cosign: which("cosign"),
        },
        release: None,
        verify_only: false,
        json: false,
    };
    let publisher = &mut options.publisher;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let (name, mut inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (arg, None),
        };
        let mut value = || {
            let value = inline.take().or_else(|| args.next());
            let value = value.filter(|value| !value.starts_with("--"));
            value
                .map(str::to_owned)
                .ok_or(format!("argument {name}: expected an argument"))
        };
        match name {
            "--image" => publisher.image = value()?,
            "--key" => publisher.key = value()?,
            "--pubkey" => publisher.pubkey = value()?,
            // The image names its registry; this only stays accepted.
            "--registry" => drop(value()?),
            "--field-release" => {
                options.release = Some([value()?.into(), value()?.into(), value()?.into()])
            }
            _ if inline.is_some() => return Err(format!("unrecognized arguments: {arg}")),
            "-h" | "--help" => return Ok(None),
            "--verify-only" => options.verify_only = true,
            "--mock" => publisher.mock = true,
            "--dry-run" => publisher.dry_run = true,
            "--json" => options.json = true,
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    if options.release.is_some() && (options.verify_only || publisher.mock || publisher.dry_run) {
        return Err("--field-release requires explicit publication".into());
    }
    Ok(Some(options))
}

fn main(args: &[String]) -> i32 {
    let options = match options(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(e) => {
            eprintln!("{USAGE}\nmios-cosign-publish: error: {e}");
            return 2;
        }
    };
    let publisher = &options.publisher;
    if let Some(paths) = &options.release {
        let paths = paths.each_ref().map(PathBuf::as_path);
        return match publish(publisher, &ANCHORS.map(Path::new), paths) {
            Ok(record) => {
                print!("{record}");
                0
            }
            // The cause can quote what a tool printed, and that can name the signer.
            Err(_) => {
                eprintln!(
                    "Field release rejected. Check source, signed image and publisher setup."
                );
                1
            }
        };
    }
    let (ready, report, checks) = if options.verify_only {
        let checked = publisher.verify();
        let ready = checked["permitted_for_switch"] == true;
        (ready, checked.clone(), vec![checked])
    } else {
        let signing = publisher.sign();
        let verification = if signing["success"] == true {
            publisher.verify()
        } else {
            json!({
                "verified": false,
                "image_ref": publisher.image,
                "digest": null,
                "pubkey": publisher.pubkey,
                "permitted_for_switch": false,
                "error": "Verification was not attempted because signing did not succeed.",
            })
        };
        let ready = signing["success"] == true && verification["permitted_for_switch"] == true;
        let report =
            json!({"signing": signing, "verification": verification, "ready_for_switch": ready});
        (ready, report, vec![signing, verification])
    };
    if options.json {
        match text(report) {
            Ok(report) => println!("{}", report.pretty(2, false, true)),
            Err(e) => {
                eprintln!("mios-cosign-publish: {e}");
                return 1;
            }
        }
    } else {
        let said = if ready { "PASSED" } else { "FAILED" };
        println!("Cosign Publish & Verify: {said}");
        let errors = checks.iter().filter_map(|check| check["error"].as_str());
        errors.for_each(|error| eprintln!("{error}"));
    }
    i32::from(!ready)
}

fn text(value: Value) -> Outcome<Json> {
    Ok(serde_json::from_value(value)?)
}

/// The one image that all these verified signatures are for, when it is the one asked for.
fn proof(output: &str, image: &str) -> Option<String> {
    let payloads: Value = serde_json::from_str(output).ok()?;
    let digest = |payload: &Value| {
        let digest = payload.pointer("/critical/image/docker-manifest-digest");
        digest.and_then(Value::as_str).map(str::to_owned)
    };
    let digests: Option<Vec<String>> = payloads.as_array()?.iter().map(digest).collect();
    let digests = digests?;
    let first = digests.first()?;
    let form = Regex::new(r"^(?:sha256:[0-9a-f]{64}|sha512:[0-9a-f]{128})$").ok()?;
    let asked = image
        .rsplit_once('@')
        .is_none_or(|(_, asked)| asked == first);
    (form.is_match(first) && digests.iter().all(|one| one == first) && asked).then(|| first.clone())
}

impl Publisher {
    /// Runs cosign. What it prints can hold the signer's credentials, so an error tells only how it ended.
    fn cosign(&self, action: &str, key: &str, options: &[&str]) -> Result<String, String> {
        let Some(cosign) = &self.cosign else {
            return Err("cosign is unavailable; install the configured signing tool.".into());
        };
        let readable = Path::new(key).is_file()
            && File::open(key).is_ok_and(|mut key| key.read(&mut [0]).is_ok_and(|size| size > 0));
        if !readable {
            return Err(format!(
                "The {action} key must be a readable, non-empty file."
            ));
        }
        let cosign = cosign.to_string_lossy();
        let words = [
            &[&*cosign, action, "--key", key],
            options,
            &[self.image.as_str()],
        ]
        .concat();
        let could_not =
            || format!("cosign {action} could not run; check the executable and key access.");
        let done = run(&words, None, None).map_err(|_| could_not())?;
        if done.code != 0 {
            return Err(format!("cosign {action} failed (exit {}); check the key, registry access, and image reference.", done.code));
        }
        String::from_utf8(done.stdout).map_err(|_| could_not())
    }

    /// `base` for a mere simulation, which proves nothing.
    fn simulated(&self, mut base: Value, error: &str) -> Option<Value> {
        (self.mock || self.dry_run).then(|| {
            base["simulated"] = true.into();
            base["error"] = error.into();
            base
        })
    }

    /// A signature that was made is not yet one that was verified.
    fn sign(&self) -> Value {
        let mut result = json!({
            "success": false,
            "action": "sign",
            "image_ref": self.image,
            "digest": null,
            "signature_ref": null,
            "key_used": self.key,
            "verified": false,
            "permitted_for_switch": false,
            "mock": self.mock,
            "dry_run": self.dry_run,
        });
        let error = "Simulation performs no signing and cannot authorize deployment.";
        if let Some(simulated) = self.simulated(result.clone(), error) {
            return simulated;
        }
        match self.cosign("sign", &self.key, &["--tlog-upload=false", "--yes"]) {
            Ok(_) => result["success"] = true.into(),
            Err(error) => result["error"] = error.into(),
        }
        result
    }

    /// Only a verified signature on exactly one image permits a switch to it.
    fn verify(&self) -> Value {
        let mut result = json!({
            "verified": false,
            "image_ref": self.image,
            "digest": null,
            "pubkey": self.pubkey,
            "permitted_for_switch": false,
            "mock": self.mock,
            "dry_run": self.dry_run,
        });
        let error = "Simulation provides no signature proof and cannot authorize deployment.";
        if let Some(simulated) = self.simulated(result.clone(), error) {
            return simulated;
        }
        let output = self.cosign("verify", &self.pubkey, &["--output", "json"]);
        let digest = output.and_then(|output| {
            proof(&output, &self.image).ok_or_else(|| {
                "cosign verify returned no unambiguous manifest proof for the requested image."
                    .into()
            })
        });
        match digest {
            Ok(digest) => {
                result["verified"] = true.into();
                result["permitted_for_switch"] = true.into();
                result["digest"] = digest.into();
            }
            Err(error) => result["error"] = error.into(),
        }
        result
    }
}

fn need(ok: bool, why: &str) -> Outcome<()> {
    ok.then_some(()).ok_or_else(|| why.into())
}

fn hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn sum(mut from: impl Read) -> Outcome<String> {
    let mut sum = Sha256::new();
    std::io::copy(&mut from, &mut sum)?;
    Ok(format!("{:x}", sum.finalize()))
}

/// The files of a tar archive, by name: where each begins, and its size.
struct Archive {
    file: File,
    files: HashMap<String, (u64, u64)>,
}

/// A part of a file, read from `at` on.
struct Part<'a> {
    file: &'a File,
    at: u64,
    left: u64,
}

impl Read for Part<'_> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let most = into
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let got = self.file.read_at(&mut into[..most], self.at)?;
        self.at += got as u64;
        self.left -= got as u64;
        Ok(got)
    }
}

impl Archive {
    fn open(path: &Path) -> Outcome<Archive> {
        let mut files = HashMap::new();
        let mut tar = tar::Archive::new(File::open(path)?);
        for entry in tar.entries_with_seek()? {
            let entry = entry?;
            let kind = entry.header().entry_type();
            if kind.is_dir() {
                continue;
            }
            let name = String::from_utf8(entry.path_bytes().into_owned())?;
            let name = name.strip_prefix("./").unwrap_or(&name);
            let safe = !name.starts_with('/') && !name.split('/').any(|part| part == "..");
            need(kind.is_file() && safe, "unsafe OCI entry")?;
            let place = (entry.raw_file_position(), entry.size());
            let known = files.insert(name.to_owned(), place);
            need(known.is_none(), "an OCI entry twice")?;
        }
        Ok(Archive {
            file: File::open(path)?,
            files,
        })
    }

    fn part(&self, name: &str) -> Outcome<Part<'_>> {
        let place = self.files.get(name);
        let (at, left) = *place.ok_or_else(|| format!("no {name} in the archive"))?;
        Ok(Part {
            file: &self.file,
            at,
            left,
        })
    }

    fn document(&self, name: &str) -> Outcome<Value> {
        let part = self.part(name)?;
        need(part.left <= 16 * 1024 * 1024, "oversize OCI metadata")?;
        Ok(serde_json::from_reader(part)?)
    }

    /// The name of the file this descriptor means, which has its size and digest.
    fn checked(&self, descriptor: &Value) -> Outcome<String> {
        let digest = descriptor["digest"].as_str().unwrap_or_default();
        let digest = digest.strip_prefix("sha256:").unwrap_or_default();
        need(hex(digest, 64), "invalid OCI digest")?;
        let name = format!("blobs/sha256/{digest}");
        let part = self.part(&name)?;
        let same = descriptor["size"] == part.left && sum(part)? == digest;
        need(same, "OCI descriptor mismatch")?;
        Ok(name)
    }
}

/// Whether the archive holds exactly the image `digest`, whole, for a PC, and built from `commit`.
fn check_archive(path: &Path, digest: &str, commit: &str) -> Outcome<()> {
    let archive = Archive::open(path)?;
    let layout = archive.document("oci-layout")?;
    need(
        layout["imageLayoutVersion"] == "1.0.0",
        "unexpected OCI layout",
    )?;
    let index = archive.document("index.json")?;
    let Some([image]) = index["manifests"].as_array().map(Vec::as_slice) else {
        return Err("expected one image in the archive".into());
    };
    let signed = image["digest"] == digest;
    need(signed, "archive differs from the signed image")?;
    let manifest = archive.document(&archive.checked(image)?)?;
    let config = archive.document(&archive.checked(&manifest["config"])?)?;
    let source = &config["config"]["Labels"]["org.opencontainers.image.revision"];
    let wanted = config["os"] == "linux" && config["architecture"] == "amd64" && source == commit;
    need(wanted, "wrong Field image platform or source")?;
    let layers = manifest["layers"].as_array().filter(|all| !all.is_empty());
    for layer in layers.ok_or("empty Field image")? {
        archive.checked(layer)?;
    }
    Ok(())
}

fn real_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|file| file.is_file())
}

/// Copies a folder of plain files and folders; anything else is refused.
fn copy_folder(from: &Path, to: &Path) -> Outcome<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (kind, to) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            copy_folder(&entry.path(), &to)?;
        } else {
            need(kind.is_file(), "indirect repository path")?;
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// The output of a program that succeeds in time.
fn output(words: &[&str], seconds: u64) -> Outcome<Vec<u8>> {
    let limit = Some(Duration::from_secs(seconds));
    let Finished {
        code,
        stdout,
        timed_out,
        ..
    } = run(words, Some(b""), limit)?;
    need(code == 0 && !timed_out, "a program failed")?;
    Ok(stdout)
}

/// The commits RELEASE.txt names and the settings of this MiOS, each checked against the copied repositories.
fn check_source(target: &Path, release: &[u8]) -> Outcome<([String; 2], toml::Value)> {
    let lines: Vec<&str> = std::str::from_utf8(release)?.lines().collect();
    need(
        lines.len() == 2,
        "expected MiOS and bootstrap release entries",
    )?;
    let commit = |line: &str| {
        let (commit, location) = line.trim_start().split_once(char::is_whitespace)?;
        (hex(commit, 40) && !location.trim().is_empty()).then(|| commit.to_owned())
    };
    let commits = [lines[0], lines[1]].map(commit);
    let [Some(mios), Some(bootstrap)] = commits else {
        return Err("invalid release revision".into());
    };
    let git = |name: &str, words: &[&str], seconds| {
        let folder = target.join("repos").join(name).display().to_string();
        let git = ["git", "--no-replace-objects", "--git-dir", &folder];
        output(&[&git[..], words].concat(), seconds)
    };
    for (name, commit) in [("MiOS.git", &mios), ("mios-bootstrap.git", &bootstrap)] {
        let head = git(name, &["rev-parse", "--verify", "HEAD^{commit}"], 30)?;
        let same = head.trim_ascii() == commit.as_bytes();
        need(same, "release and staged repository differ")?;
        git(name, &["fsck", "--no-dangling"], 300)?;
    }
    let vendor = git("MiOS.git", &["show", "HEAD:usr/share/mios/mios.toml"], 30)?;
    let same = vendor == fs::read(target.join("mios.toml"))?;
    need(same, "release settings differ from the staged commit")?;
    Ok((
        [mios, bootstrap],
        toml::from_str(&String::from_utf8(vendor)?)?,
    ))
}

/// Makes the folder `output` of a checked image, both repositories and a signed manifest, all or nothing; gives the
/// manifest. Nothing signs in anywhere, and no folder that is already there is changed.
fn publish(
    publisher: &Publisher,
    anchors: &[&Path],
    [repo, archive, output_folder]: [&Path; 3],
) -> Outcome<String> {
    let simulated = publisher.mock || publisher.dry_run;
    need(!simulated, "simulations cannot publish")?;
    let pinned = Regex::new(r"^ghcr\.io/mios-(?:dev|developer)/mios@(sha256:[0-9a-f]{64})$")?;
    let digest = pinned.captures(&publisher.image);
    let digest = digest.ok_or("a pinned MiOS image is required")?;
    let digest = &digest[1];
    let output_folder = std::path::absolute(output_folder)?;
    let parent = output_folder
        .parent()
        .ok_or("use a fresh release directory")?;
    let inputs = real_file(archive) && !repo.is_symlink() && repo.is_dir();
    need(inputs, "invalid release inputs")?;
    let fresh = output_folder.symlink_metadata().is_err()
        && !parent.canonicalize()?.starts_with(repo.canonicalize()?);
    need(fresh, "use a fresh release directory")?;
    let trusted = anchors.iter().find(|anchor| {
        let check = Publisher {
            pubkey: anchor.display().to_string(),
            ..publisher.clone()
        };
        check.verify()["digest"] == digest
    });
    let anchor = trusted.ok_or("no trusted image signature")?;

    // Removed with all it holds, unless it is renamed to the output at the end.
    let scratch = tempfile::Builder::new()
        .prefix(".field-")
        .tempdir_in(parent)?;
    let tree = scratch.path().join("release");
    let target = tree.join("MiOS-Repo");
    fs::create_dir_all(&target)?;
    for name in ["RELEASE.txt", "mios.toml", "install-mios.sh", "gitconfig"] {
        need(real_file(&repo.join(name)), "incomplete Field repository")?;
        fs::copy(repo.join(name), target.join(name))?;
    }
    for name in ["MiOS.git", "mios-bootstrap.git"] {
        let from = repo.join("repos").join(name);
        let whole = !from.is_symlink() && !from.join("objects/info/alternates").exists();
        need(whole, "external repository objects")?;
        copy_folder(&from, &target.join("repos").join(name))?;
    }
    let release = fs::read(target.join("RELEASE.txt"))?;
    let ([mios, bootstrap], settings) = check_source(&target, &release)?;
    let policy = |key: &str| {
        let value = settings.get("field")?.get("data_partition")?.get(key)?;
        value.as_str()
    };
    let label = policy("label").ok_or("no [field.data_partition].label")?;
    let place = policy("image_archive").ok_or("no [field.data_partition].image_archive")?;
    let place = Path::new(place);
    let simple = |part| matches!(part, Component::Normal(_) | Component::CurDir);
    let named = place.file_name().is_some() && place.components().all(simple);
    need(
        label == "MiOS-Data" && named,
        "invalid Field archive policy",
    )?;
    let root = tree.join(label);
    let payload = root.join(place);
    fs::create_dir_all(payload.parent().ok_or("invalid Field archive policy")?)?;
    // Without the archive's own mode: everyone may read a release.
    std::io::copy(&mut File::open(archive)?, &mut File::create_new(&payload)?)?;
    check_archive(&payload, digest, &mios)?;
    let checksum = sum(File::open(&payload)?)?;
    let inside: PathBuf = Path::new(label).join(place).components().collect();
    let record = json!({
        "release_commit": mios,
        "bootstrap_commit": bootstrap,
        "release_sha256": sum(&release[..])?,
        "image_digest": digest,
        "gate_passed": true,
        "oci_archive": {
            "path": inside.to_str().ok_or("invalid Field archive policy")?,
            "size_bytes": payload.metadata()?.len(),
            "sha256": checksum,
        },
    });
    let record = text(record)?.dumps(true, true) + "\n";
    let manifest = root.join("manifest.json");
    let bundle = root.join("manifest.json.bundle");
    File::create_new(&manifest)?.write_all(record.as_bytes())?;
    need(bundle.symlink_metadata().is_err(), "invalid output")?;
    let cosign = publisher.cosign.as_ref().ok_or("missing signer")?;
    let [cosign, key, manifest_path, bundle_path] =
        [cosign, Path::new(&publisher.key), &manifest, &bundle]
            .map(|path| path.display().to_string());
    let anchor = anchor.display().to_string();
    // Only cosign opens the signing key. The bundle gets a proof from the public log, so that it can be checked offline.
    let sign = ["sign-blob", "--key", &key, "--yes", "--tlog-upload=true"];
    let verify = ["verify-blob", "--offline", "--key", &anchor];
    let files = ["--bundle", &bundle_path, &manifest_path];
    for action in [&sign[..], &verify] {
        output(&[&[cosign.as_str()], action, &files].concat(), 180)?;
        let made = real_file(&bundle) && bundle.metadata()?.len() > 0;
        need(made, "missing release bundle")?;
    }
    let same = fs::read(&manifest)? == record.as_bytes()
        && fs::read(target.join("RELEASE.txt"))? == release
        && sum(File::open(&payload)?)? == checksum;
    need(same, "release changed while signing")?;
    fs::rename(&tree, &output_folder)?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::mios_build_step::media;
    use std::{os::unix::fs::PermissionsExt, process::Command};

    const SETTINGS: &str = "[field.data_partition]\nlabel = \"MiOS-Data\"\nimage_archive = \"images/mios-latest.tar\"\n";
    /// A stand-in cosign that notes each call; $DIR/refuse names an action that fails.
    const COSIGN: &str = r#"#!/bin/sh
dir=${0%/*}
echo "$*" >>"$dir/calls"
[ "$1" != "$(cat "$dir/refuse")" ] || exit 7
[ ! -e "$dir/out/RELEASE.txt" ] || exit 8
last=$1
case $1 in
verify) cat "$dir/proof" ;;
sign-blob) while [ "$1" != --bundle ]; do shift; done; printf signature >"$2" ;;
esac
[ ! -e "$dir/$last.sh" ] || . "$dir/$last.sh"
"#;

    fn git(folder: &Path, words: &[&str]) -> String {
        let mut git = Command::new("git");
        git.args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-C",
        ]);
        let done = git.arg(folder).args(words).output().unwrap();
        assert!(done.status.success(), "{words:?}: {done:?}");
        String::from_utf8(done.stdout).unwrap().trim().to_owned()
    }

    type Files = Vec<(String, Vec<u8>)>;

    /// A tar with these files; the digest of a blob is its name.
    fn tar(path: &Path, files: &[(String, Vec<u8>)]) {
        let mut tar = tar::Builder::new(File::create(path).unwrap());
        for (name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, name, &bytes[..]).unwrap();
        }
        tar.finish().unwrap();
    }

    fn blob(files: &mut Files, bytes: Vec<u8>) -> Value {
        let digest = sum(&bytes[..]).unwrap();
        let descriptor = json!({"digest": format!("sha256:{digest}"), "size": bytes.len()});
        files.push((format!("blobs/sha256/{digest}"), bytes));
        descriptor
    }

    /// The files of an image of `config`, and its digest.
    fn image(config: &Value, layers: &[&str]) -> (Files, String) {
        let mut files = vec![];
        let config = blob(&mut files, config.to_string().into());
        let layers = layers.iter().map(|layer| (*layer).into());
        let layers: Vec<Value> = layers.map(|layer| blob(&mut files, layer)).collect();
        let manifest = json!({"config": config, "layers": layers}).to_string();
        let manifest = blob(&mut files, manifest.into());
        let index = json!({"manifests": [manifest]}).to_string();
        files.push(("index.json".into(), index.into()));
        let layout = r#"{"imageLayoutVersion": "1.0.0"}"#;
        files.push(("./oci-layout".into(), layout.into()));
        (files, manifest["digest"].as_str().unwrap().to_owned())
    }

    fn config(commit: &str) -> Value {
        let labels = json!({"org.opencontainers.image.revision": commit});
        json!({"os": "linux", "architecture": "amd64", "config": {"Labels": labels}})
    }

    #[test]
    fn an_archive_holds_exactly_the_signed_image_of_this_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.tar");
        let check = |files: &[(String, Vec<u8>)], digest: &str| {
            tar(&path, files);
            check_archive(&path, digest, "c").map_err(|e| e.to_string())
        };
        let (good, digest) = image(&config("c"), &["one", "two"]);
        check(&good, &digest).unwrap();
        let other = format!("sha256:{}", "0".repeat(64));
        assert_eq!(
            check(&good, &other).unwrap_err(),
            "archive differs from the signed image"
        );
        let with = |change: &dyn Fn(&mut Files)| {
            let mut files = good.clone();
            change(&mut files);
            check(&files, &digest).unwrap_err()
        };
        for (why, change) in [
            (
                "OCI descriptor mismatch",
                &(|files: &mut Files| files[1].1 = b"new".to_vec()) as &dyn Fn(&mut Files),
            ),
            ("OCI descriptor mismatch", &|files| {
                files[1].1 = b"longer".to_vec()
            }),
            ("no blobs/sha256/", &|files| drop(files.remove(2))),
            ("an OCI entry twice", &|files| files.push(files[1].clone())),
            ("no oci-layout", &|files| drop(files.pop())),
            ("unexpected OCI layout", &|files| {
                files[5].1 = b"{}".to_vec()
            }),
            ("expected one image", &|files| {
                files[4].1 = br#"{"manifests": []}"#.to_vec()
            }),
        ] {
            let told = with(change);
            assert!(told.contains(why), "{why}: {told}");
        }
        let broken = std::fs::read(&path).unwrap();
        std::fs::write(&path, &broken[..700]).unwrap();
        assert!(check_archive(&path, &digest, "c").is_err());
        for (config, layers, why) in [
            (config("other"), &["one"][..], "wrong Field image"),
            (
                json!({"os": "linux", "architecture": "arm64"}),
                &["one"],
                "wrong Field image",
            ),
            (config("c"), &[], "empty Field image"),
        ] {
            let (files, digest) = image(&config, layers);
            assert!(check(&files, &digest).unwrap_err().contains(why), "{why}");
        }
        // Neither a link nor a path that leads out.
        let mut tar = tar::Builder::new(File::create(&path).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "oci-layout", "/etc/passwd")
            .unwrap();
        tar.finish().unwrap();
        let told = check_archive(&path, &digest, "c").unwrap_err().to_string();
        assert_eq!(told, "unsafe OCI entry");
    }

    #[test]
    fn a_release_appears_only_whole_checked_and_signed() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let put = |name: &str, text: &str| {
            fs::create_dir_all(at(name).parent().unwrap()).unwrap();
            fs::write(at(name), text).unwrap();
        };
        // Both repositories, as `field-image.sh` prepares them.
        let mut commits = vec![];
        for name in ["MiOS", "mios-bootstrap"] {
            put(&format!("{name}/usr/share/mios/mios.toml"), SETTINGS);
            git(&at(name), &["init", "-q"]);
            git(&at(name), &["add", "."]);
            git(&at(name), &["commit", "-q", "-m", name]);
            commits.push(git(&at(name), &["rev-parse", "HEAD"]));
            let bare = at(&format!("repo/repos/{name}.git"));
            git(
                &at(name),
                &["clone", "-q", "--bare", ".", bare.to_str().unwrap()],
            );
        }
        let release = format!("{} MiOS\n{} mios-bootstrap\n", commits[0], commits[1]);
        for (name, text) in [
            ("repo/RELEASE.txt", &*release),
            ("repo/mios.toml", SETTINGS),
            ("repo/install-mios.sh", "x"),
            ("repo/gitconfig", "x"),
            ("anchor", "key"),
            ("refuse", ""),
        ] {
            put(name, text);
        }
        let (files, digest) = image(&config(&commits[0]), &["layer"]);
        tar(&at("image.tar"), &files);
        fs::set_permissions(at("image.tar"), fs::Permissions::from_mode(0o600)).unwrap();
        let proof = json!([{"critical": {"image": {"docker-manifest-digest": digest}}}]);
        put("proof", &proof.to_string());
        // Written by a shell: a test that starts a program meanwhile must not hold it open.
        let made = Command::new("sh")
            .args(["-c", r#"printf %s "$1" >"$0" && chmod +x "$0""#])
            .arg(at("cosign"))
            .arg(COSIGN)
            .status();
        assert!(made.unwrap().success());
        let publisher = Publisher {
            image: format!("ghcr.io/mios-developer/mios@{digest}"),
            key: at("key").display().to_string(),
            pubkey: String::new(),
            mock: false,
            dry_run: false,
            cosign: Some(at("cosign")),
        };
        let go_with = |publisher: &Publisher| {
            fs::write(at("calls"), "").unwrap();
            // The first key is not installed, so the second decides.
            let anchors = [at("absent"), at("anchor")];
            let anchors = anchors.each_ref().map(PathBuf::as_path);
            let (repo, archive, out) = (at("repo"), at("image.tar"), at("out"));
            let done = publish(publisher, &anchors, [&repo, &archive, &out]);
            let left = fs::read_dir(dir.path()).unwrap().flatten();
            let mut left = left.map(|entry| entry.file_name().into_string().unwrap());
            assert!(!left.any(|name| name.starts_with(".field-")));
            done.map_err(|e| e.to_string())
        };
        let go = || go_with(&publisher);
        let calls = || {
            let calls = fs::read_to_string(at("calls")).unwrap();
            let actions = calls.lines().filter_map(|call| call.split(' ').next());
            actions.collect::<Vec<_>>().join(" ")
        };
        let refused = |why: &str, ran: &str| {
            let told = go().unwrap_err();
            assert!(told.contains(why), "{why}: {told}");
            assert!(!at("out").exists(), "{why}");
            assert_eq!(calls(), ran, "{why}");
        };

        for (action, why, ran) in [
            ("verify", "no trusted image signature", "verify"),
            ("sign-blob", "a program failed", "verify sign-blob"),
            (
                "verify-blob",
                "a program failed",
                "verify sign-blob verify-blob",
            ),
        ] {
            put("refuse", action);
            refused(why, ran);
        }
        put("refuse", "");

        // Every other input that is not as it must be, and back again.
        let pack = at("repo/repos/MiOS.git");
        type Change<'a> = &'a dyn Fn();
        let same_settings = "release settings differ from the staged commit";
        let changes: [(&str, Change, Change); 9] = [
            (
                "release and staged repository differ",
                &|| {
                    put(
                        "repo/RELEASE.txt",
                        &release.replace(&commits[0], &"c".repeat(40)),
                    )
                },
                &|| put("repo/RELEASE.txt", &release),
            ),
            (
                "release and staged repository differ",
                &|| {
                    put(
                        "repo/RELEASE.txt",
                        &release.replace(&commits[1], &"c".repeat(40)),
                    )
                },
                &|| put("repo/RELEASE.txt", &release),
            ),
            (
                "expected MiOS and bootstrap",
                &|| put("repo/RELEASE.txt", &format!("{} MiOS\n", commits[0])),
                &|| put("repo/RELEASE.txt", &release),
            ),
            (
                "invalid release revision",
                &|| put("repo/RELEASE.txt", &release.replace(" MiOS", "")),
                &|| put("repo/RELEASE.txt", &release),
            ),
            (
                same_settings,
                &|| put("repo/mios.toml", &SETTINGS.replace("latest", "other")),
                &|| put("repo/mios.toml", SETTINGS),
            ),
            (
                "incomplete Field repository",
                &|| fs::remove_file(at("repo/gitconfig")).unwrap(),
                &|| put("repo/gitconfig", "x"),
            ),
            (
                "external repository objects",
                &|| fs::write(pack.join("objects/info/alternates"), "/x").unwrap(),
                &|| fs::remove_file(pack.join("objects/info/alternates")).unwrap(),
            ),
            (
                "indirect repository path",
                &|| std::os::unix::fs::symlink("HEAD", pack.join("link")).unwrap(),
                &|| fs::remove_file(pack.join("link")).unwrap(),
            ),
            (
                "OCI descriptor mismatch",
                &|| {
                    let mut files = files.clone();
                    files[1].1 = b"other".to_vec();
                    tar(&at("image.tar"), &files);
                },
                &|| tar(&at("image.tar"), &files),
            ),
        ];
        for (why, change, back) in changes {
            change();
            refused(why, "verify");
            back();
        }
        // A file that changes while cosign has its hands on it.
        for (path, why) in [
            ("MiOS-Repo/RELEASE.txt", "release changed while signing"),
            (
                "MiOS-Data/images/mios-latest.tar",
                "release changed while signing",
            ),
            ("MiOS-Data/manifest.json", "release changed while signing"),
        ] {
            put(
                "verify-blob.sh",
                &format!(
                    "for file in \"$dir\"/.field-*/release/{path}; do echo x >>\"$file\"; done\n"
                ),
            );
            refused(why, "verify sign-blob verify-blob");
        }
        fs::remove_file(at("verify-blob.sh")).unwrap();
        for (publisher, why) in [
            (
                Publisher {
                    mock: true,
                    ..publisher.clone()
                },
                "simulations cannot publish",
            ),
            (
                Publisher {
                    image: "ghcr.io/mios-dev/mios:latest".into(),
                    ..publisher.clone()
                },
                "a pinned MiOS image is required",
            ),
            (
                Publisher {
                    image: format!("ghcr.io/other/mios@{digest}"),
                    ..publisher.clone()
                },
                "a pinned MiOS image is required",
            ),
        ] {
            assert_eq!(go_with(&publisher).unwrap_err(), why);
            assert_eq!(calls(), "", "{why}");
        }

        let record = go().unwrap();
        let called = fs::read_to_string(at("calls")).unwrap();
        for part in [
            &format!(
                "sign-blob --key {} --yes --tlog-upload=true --bundle ",
                at("key").display()
            ),
            &format!(
                "verify-blob --offline --key {} --bundle ",
                at("anchor").display()
            ),
        ] {
            assert!(called.contains(part), "{called}");
        }
        let read = |name: &str| fs::read(at("out").join(name)).unwrap();
        assert_eq!(read("MiOS-Data/manifest.json"), record.as_bytes());
        assert_eq!(read("MiOS-Data/manifest.json.bundle"), b"signature");
        let archive = fs::read(at("image.tar")).unwrap();
        let wanted = format!(
            r#"{{"bootstrap_commit": "{}", "gate_passed": true, "image_digest": "{digest}", "oci_archive": {{"path": "MiOS-Data/images/mios-latest.tar", "sha256": "{}", "size_bytes": {}}}, "release_commit": "{}", "release_sha256": "{}"}}
"#,
            commits[1],
            sum(&archive[..]).unwrap(),
            archive.len(),
            commits[0],
            sum(release.as_bytes()).unwrap(),
        );
        assert_eq!(record, wanted);
        assert_eq!(read("MiOS-Data/images/mios-latest.tar"), archive);
        let published = at("out/MiOS-Data/images/mios-latest.tar").metadata();
        let own = at("out/MiOS-Data/manifest.json").metadata();
        let mode = |file: std::io::Result<fs::Metadata>| file.unwrap().permissions().mode();
        assert_eq!(mode(published), mode(own));
        let copied = at("out/MiOS-Repo/repos/MiOS.git");
        assert_eq!(git(&copied, &["rev-parse", "HEAD"]), commits[0]);

        // A second release never replaces the first.
        assert_eq!(go().unwrap_err(), "use a fresh release directory");

        // The restager takes what was published, and nothing of another release.
        let target = at("out/MiOS-Data/images/mios-latest.tar");
        let restage = || {
            fs::write(&target, "incomplete").unwrap();
            let (from, data) = (at("image.tar"), at("out/MiOS-Data"));
            let signed = |_: &[u8], bundle: &[u8]| Ok(bundle == b"signature");
            let files = [&*from, &*data, &*target];
            media::stage(files, "MiOS-Data", &at("out/MiOS-Repo"), signed)
        };
        restage().unwrap();
        assert_eq!(fs::read(&target).unwrap(), archive);
        let other = release.replace(&commits[1], &"d".repeat(40));
        put("out/MiOS-Repo/RELEASE.txt", &other);
        let told = restage().unwrap_err().to_string();
        assert_eq!(told, "different Field release");
        assert_eq!(fs::read(&target).unwrap(), b"incomplete");
    }
}
