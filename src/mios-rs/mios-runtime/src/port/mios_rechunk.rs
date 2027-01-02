// AI-hint: mios-rechunk: writes a signed tar holding only the 1 MiB blocks of a new OCI layout that the old layout lacks.
// AI-related: usr/libexec/mios/build/mios-rechunk, usr/libexec/mios/mios-oci-delta-apply
use crate::support::{run, Outcome};
use ed25519_dalek::{pkcs8::DecodePrivateKey, Signer, SigningKey};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const TOOLS: &[crate::Tool] = &[("mios-rechunk", main)];

const BLOCK: u64 = 1 << 20;
const USAGE: &str = "usage: mios-rechunk [-h] --key KEY old_dir new_dir out_tar";
const HELP: &str = "
Create a signed block-level delta between two OCI directories

positional arguments:
  old_dir     Previous OCI directory
  new_dir     New OCI directory
  out_tar     Output delta tar file

options:
  -h, --help  show this help message and exit
  --key KEY   PEM file holding the PKCS8 Ed25519 private key that signs the manifest";

/// Every file under `root` with its path relative to it, sorted. `strict` refuses what a delta cannot carry.
fn files(root: &Path, strict: bool) -> Outcome<Vec<(String, PathBuf)>> {
    let (mut found, mut folders) = (Vec::new(), vec![root.to_owned()]);
    while let Some(folder) = folders.pop() {
        let entries =
            std::fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        for entry in entries {
            let entry = entry?;
            let (path, kind) = (entry.path(), entry.file_type()?);
            if kind.is_dir() {
                folders.push(path);
                continue;
            }
            match path.strip_prefix(root)?.to_str() {
                Some(name) if kind.is_file() => found.push((name.to_owned(), path)),
                _ if strict => return Err(format!("{} is not a plain file", path.display()).into()),
                _ => {}
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Hand each block of `path` with its SHA-256 to `each`; returns the bytes read.
fn blocks(path: &Path, mut each: impl FnMut(u64, String, &[u8]) -> Outcome<()>) -> Outcome<u64> {
    let mut file = File::open(path)?;
    let (mut size, mut data) = (0, Vec::new());
    for index in 0.. {
        data.clear();
        if (&mut file).take(BLOCK).read_to_end(&mut data)? == 0 {
            break;
        }
        size += data.len() as u64;
        each(index, format!("{:x}", Sha256::digest(&data)), &data)?;
    }
    Ok(size)
}

/// A ustar header for a root-owned entry; `kind` is b'0' for a file or b'5' for a directory.
fn header(name: &str, size: u64, kind: u8) -> [u8; 512] {
    let mut out = [0; 512];
    let mode = if kind == b'5' { "0000755" } else { "0000644" };
    let mut put = |at: usize, text: &str| out[at..at + text.len()].copy_from_slice(text.as_bytes());
    put(0, name);
    put(100, mode);
    put(108, "0000000");
    put(116, "0000000");
    put(124, &format!("{size:011o}"));
    put(136, "00000000000");
    put(148, "        ");
    put(257, "ustar\x0000");
    out[156] = kind;
    let sum: u32 = out.iter().map(|byte| u32::from(*byte)).sum();
    out[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    out
}

fn member(tar: &mut impl Write, name: &str, data: &[u8]) -> std::io::Result<()> {
    tar.write_all(&header(name, data.len() as u64, b'0'))?;
    tar.write_all(data)?;
    tar.write_all(&[0; 512][..data.len().wrapping_neg() % 512])
}

fn compress(data: &[u8]) -> Outcome<Vec<u8>> {
    let done = match run(&["zstd", "-c", "-19", "--quiet"], Some(data), None) {
        // The reader tells a plain block from a compressed one by the zstd magic number.
        Err(e) if e.kind() == ErrorKind::NotFound => {
            eprintln!("WARNING: zstd not found, storing uncompressed");
            return Ok(data.to_vec());
        }
        done => done.map_err(|e| format!("cannot run zstd: {e}"))?,
    };
    if done.code != 0 {
        let why = String::from_utf8_lossy(&done.stderr);
        return Err(format!("zstd failed ({}): {}", done.code, why.trim()).into());
    }
    Ok(done.stdout)
}

/// Progress lines only: a reader that went away must not stop the bundle.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// The first PKCS8 block of a PEM file, which may hold other text around it.
fn signing_key(pem: &[u8]) -> Option<SigningKey> {
    let (begin, end) = ("-----BEGIN PRIVATE KEY-----", "-----END PRIVATE KEY-----");
    let pem = String::from_utf8_lossy(pem);
    let block = &pem[pem.find(begin)?..];
    let block = &block[..block.find(end)? + end.len()];
    SigningKey::from_pkcs8_pem(block).ok()
}

fn create(old: &Path, new: &Path, out: &Path, key: &str) -> Outcome<()> {
    let pem = std::fs::read(key).map_err(|e| format!("--key {key}: {e}"))?;
    let key = signing_key(&pem)
        .ok_or_else(|| format!("--key {key} is not a PEM file with a PKCS8 Ed25519 private key"))?;

    say("Scanning old directory...");
    let mut known: HashMap<String, (String, u64)> = HashMap::new();
    for (name, path) in files(old, false)? {
        let read = blocks(&path, |index, hash, _| {
            known.entry(hash).or_insert_with(|| (name.clone(), index));
            Ok(())
        });
        // An old file that cannot be read only makes the delta larger.
        if let Err(e) = read {
            eprintln!("WARNING: {}: {e}", path.display());
        }
    }
    say(&format!(
        "Found {} unique blocks in old directory.",
        known.len()
    ));

    let folder = match out.parent() {
        Some(parent) if parent != Path::new("") => parent,
        _ => Path::new("."),
    };
    let listed = files(new, true)?;
    // The manifest leads the bundle but is complete only after the last block, so the blocks wait in a spool.
    let mut spool = tempfile::tempfile_in(folder)?;
    let (mut manifest, mut stored) = (Map::new(), 0);
    for (name, path) in listed {
        let mut parts = Vec::new();
        let size = blocks(&path, |_, hash, data| {
            parts.push(match known.get(&hash) {
                Some((source, index)) => {
                    json!({"type": "copy", "source": source, "index": index, "sha256": hash})
                }
                None => {
                    let file = format!("data_{stored}.zst");
                    member(&mut spool, &format!("data/{file}"), &compress(data)?)?;
                    stored += 1;
                    json!({"type": "data", "file": file, "sha256": hash})
                }
            });
            Ok(())
        })
        .map_err(|e| format!("{}: {e}", path.display()))?;
        manifest.insert(name, json!({"size": size, "blocks": parts}));
    }
    let manifest = serde_json::to_vec_pretty(&json!({"files": Value::Object(manifest)}))?;

    // The umask still applies to the mode.
    let mut tar = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o666))
        .tempfile_in(folder)?;
    member(&mut tar, "manifest.json", &manifest)?;
    let signature = key.sign(&manifest).to_bytes();
    member(&mut tar, "signature.ed25519", &signature)?;
    tar.write_all(&header("data/", 0, b'5'))?;
    spool.seek(SeekFrom::Start(0))?;
    std::io::copy(&mut spool, &mut tar)?;
    tar.write_all(&[0; 1024])?;
    tar.persist(out)?;
    say(&format!("Delta created at {}", out.display()));
    Ok(())
}

fn main(args: &[String]) -> i32 {
    // SIGPIPE stays ignored: a zstd that dies early must end in an error, not kill this program.
    let (mut key, mut paths, mut only_paths) = (None, Vec::new(), false);
    let mut rest = args.iter();
    let refuse = |why: String| {
        eprintln!("{USAGE}\nmios-rechunk: error: {why}");
        2
    };
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            _ if only_paths => paths.push(arg),
            "--" => only_paths = true,
            "-h" | "--help" => {
                say(&format!("{USAGE}\n{HELP}"));
                return 0;
            }
            "--key" => match rest.next() {
                Some(path) => key = Some(path.as_str()),
                None => return refuse("argument --key: expected one argument".into()),
            },
            _ if arg.starts_with("--key=") => key = Some(&arg["--key=".len()..]),
            _ if arg.len() > 1 && arg.starts_with('-') => {
                return refuse(format!("unrecognized arguments: {arg}"))
            }
            _ => paths.push(arg),
        }
    }
    let Some(key) = key else {
        return refuse("the following arguments are required: --key".into());
    };
    let [old, new, out] = paths[..] else {
        return refuse("old_dir, new_dir and out_tar are required".into());
    };
    match create(old.as_ref(), new.as_ref(), out.as_ref(), key) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ERROR: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{pkcs8::spki::EncodePublicKey, pkcs8::EncodePrivateKey, Signature};
    use std::fs;

    fn arg(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    #[test]
    fn a_bundle_rebuilds_the_new_layout_and_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let [old, new, key, out, got] =
            ["old", "new", "key.pem", "delta.tar", "got"].map(|name| dir.path().join(name));
        for folder in [&old, &new.join("sub"), &got] {
            fs::create_dir_all(folder).unwrap();
        }
        let mut large = vec![b'A'; 2_000_000];
        fs::write(old.join("one"), &large).unwrap();
        large[1_500_000] = b'B';
        fs::write(new.join("sub/one"), &large).unwrap();
        fs::write(new.join("empty"), "").unwrap();
        let signer = SigningKey::from_bytes(&[7; 32]);
        let pem = signer.to_pkcs8_pem(Default::default()).unwrap();
        fs::write(&key, pem.as_bytes()).unwrap();
        let args = [&old, &new, &out].map(|path| arg(path));
        assert_eq!(main(&args), 2, "an unsigned delta must be refused");
        assert!(!out.exists());

        let signed = [&args[..], &["--key".into(), arg(&key)]].concat();
        assert_eq!(main(&signed), 0);
        let untar = run(&["tar", "xf", &args[2], "-C", &arg(&got)], None, None).unwrap();
        assert_eq!(untar.code, 0, "{}", String::from_utf8_lossy(&untar.stderr));
        let members = run(&["tar", "tf", &args[2]], None, None).unwrap().stdout;
        assert_eq!(
            String::from_utf8(members).unwrap(),
            "manifest.json\nsignature.ed25519\ndata/\ndata/data_0.zst\n"
        );
        let manifest = fs::read(got.join("manifest.json")).unwrap();
        let signature = fs::read(got.join("signature.ed25519")).unwrap();
        let signature = Signature::from_slice(&signature).unwrap();
        signer.verify(&manifest, &signature).unwrap();

        let listed: Value = serde_json::from_slice(&manifest).unwrap();
        assert_eq!(listed["files"]["empty"], json!({"size": 0, "blocks": []}));
        let one = &listed["files"]["sub/one"];
        assert_eq!(one["size"], 2_000_000);
        assert_eq!(one["blocks"][0]["source"], "one");
        assert_eq!(one["blocks"][0]["index"], 0);
        assert_eq!(one["blocks"][1]["type"], "data");
        let data = arg(&got
            .join("data")
            .join(one["blocks"][1]["file"].as_str().unwrap()));
        let mut plain = fs::read(&data).unwrap();
        if plain.starts_with(b"\x28\xb5\x2f\xfd") {
            let unpacked = run(&["zstd", "-dc", "--quiet", &data], None, None);
            plain = unpacked.unwrap().stdout;
        }
        assert_eq!(plain, large[BLOCK as usize..]);
        let hash = format!("{:x}", Sha256::digest(&plain));
        assert_eq!(one["blocks"][1]["sha256"], hash.as_str());
    }

    #[test]
    fn a_bad_key_or_a_link_leaves_no_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let [tree, key, out] = ["tree", "key.pem", "delta.tar"].map(|name| dir.path().join(name));
        fs::create_dir(&tree).unwrap();
        let signer = SigningKey::from_bytes(&[7; 32]);
        let public = signer.verifying_key();
        let public = public.to_public_key_pem(Default::default()).unwrap();
        let pem = signer.to_pkcs8_pem(Default::default()).unwrap();
        // The same bytes with the X25519 algorithm number.
        let other = pem.replacen("K2Vw", "K2Vu", 1);
        assert_ne!(other, *pem);
        for bad in ["not a key", &public, &other] {
            fs::write(&key, bad).unwrap();
            let error = create(&tree, &tree, &out, &arg(&key)).unwrap_err();
            assert!(error.to_string().contains("PKCS8"), "{bad}: {error}");
            assert!(!out.exists());
        }
        let around = [
            b"# \xe9\n".as_slice(),
            public.as_bytes(),
            pem.as_bytes(),
            b"\n\nend\n",
        ];
        assert_eq!(signing_key(&around.concat()), Some(signer));
        fs::write(&key, pem.as_bytes()).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", tree.join("link")).unwrap();
        assert!(create(&tree, &tree, &out, &arg(&key)).is_err());
        assert!(!out.exists());
    }
}
