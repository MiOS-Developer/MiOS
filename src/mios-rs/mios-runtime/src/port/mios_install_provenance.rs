// AI-hint: Records the digest of the media an install came from, read from the media and never a registry, and checks the running image against it.
// AI-related: usr/share/mios/mios.toml [verbs.verify_install_image]
use crate::support::{self, Json, Outcome};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    os::unix::fs::FileExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-install-provenance", main)];

const USAGE: &str = "\
mios-install-provenance {record <media> | verify | show}

record: digest of local media = its OCI index/manifest digest (oci-archive or
  OCI layout dir with index.json) else sha256 of the file. Never asks a registry.
verify: exit 0 match, 1 mismatch, 2 no record / no running digest.
MIOS_INSTALL_PROVENANCE_RECORD and MIOS_INSTALL_PROVENANCE_BOOTC replace the
record path and the bootc command.
";

const BLOCK: u64 = 512;

fn sha256(mut from: impl Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut from, &mut hasher)?;
    Ok(format!("sha256:{:x}", hasher.finalize()))
}

/// The media as a tar stream, through a decompressor when its magic asks for one.
struct Media {
    file: File,
    unpack: Option<Child>,
}

impl Read for Media {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.unpack.as_mut().and_then(|child| child.stdout.as_mut()) {
            Some(pipe) => pipe.read(buf),
            None => self.file.read(buf),
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        if let Some(child) = &mut self.unpack {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Media {
    fn open(path: &Path) -> Outcome<Media> {
        let file = File::open(path)?;
        let mut magic = [0; 6];
        file.read_at(&mut magic, 0)?;
        let tool = match &magic {
            [0x1f, 0x8b, ..] => Some("gzip"),
            b"\xfd7zXZ\0" => Some("xz"),
            [b'B', b'Z', b'h', ..] => Some("bzip2"),
            [0x28, 0xb5, 0x2f, 0xfd, ..] => Some("zstd"),
            _ => None,
        };
        let unpack = tool.map(|tool| {
            Command::new(tool)
                .arg("-dc")
                .stdin(file.try_clone()?)
                .stdout(Stdio::piped())
                .spawn()
                .map_err(|error| io::Error::new(error.kind(), format!("{tool}: {error}")))
        });
        Ok(Media {
            file,
            unpack: unpack.transpose()?,
        })
    }

    /// The next whole block; None at the end of the data.
    fn block(&mut self) -> io::Result<Option<[u8; BLOCK as usize]>> {
        let mut block = [0; BLOCK as usize];
        match self.read_exact(&mut block) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            done => done.map(|()| Some(block)),
        }
    }

    fn skip(&mut self, count: u64) -> Outcome<()> {
        let whole = if self.unpack.is_some() {
            io::copy(&mut self.by_ref().take(count), &mut io::sink())? == count
        } else {
            let end = self.file.stream_position()?.checked_add(count);
            let inside = end.filter(|end| self.file.metadata().is_ok_and(|m| *end <= m.len()));
            if let Some(end) = inside {
                self.file.seek(io::SeekFrom::Start(end))?;
            }
            inside.is_some()
        };
        if whole {
            Ok(())
        } else {
            Err("unexpected end of data".into())
        }
    }

    /// Read to the end so a damaged compressed stream is an error, not a short archive.
    fn finish(&mut self) -> Outcome<()> {
        if self.unpack.is_some() {
            io::copy(self, &mut io::sink())?;
        }
        match self.unpack.as_mut().map(Child::wait).transpose()? {
            Some(status) if !status.success() => Err("damaged compressed data".into()),
            _ => Ok(()),
        }
    }

    /// Digest of the archive's last `index.json`; None when this is no tar or has none.
    fn index_digest(&mut self) -> Outcome<Option<String>> {
        let Some(mut header) = self.block()? else {
            return self.finish().map(|()| None);
        };
        if member_size(&header).is_none() {
            return Ok(None);
        }
        let (mut found, mut pax_size) = (None, None);
        while let Some(own_size) = member_size(&header) {
            let kind = header[156];
            let mut size = own_size;
            if kind == b'x' {
                let mut records = Vec::new();
                self.by_ref()
                    .take(size.min(1 << 20))
                    .read_to_end(&mut records)?;
                size -= records.len() as u64;
                pax_size = String::from_utf8_lossy(&records)
                    .lines()
                    .find_map(|line| line.split_once(' ')?.1.strip_prefix("size=")?.parse().ok());
                self.skip(size.saturating_add(padding(own_size)))?;
            } else {
                size = pax_size.take().unwrap_or(size);
                let index = header.starts_with(b"index.json\0") && header[345] == 0;
                match kind {
                    0 | b'0' | b'7' if index => {
                        let mut body = self.by_ref().take(size);
                        found = Some(sha256(&mut body)?);
                        if body.limit() > 0 {
                            return Err("unexpected end of data".into());
                        }
                        self.skip(padding(size))?;
                    }
                    _ if index => return Err("index.json is not a regular file".into()),
                    b'S' => return Err("sparse tar members are not supported".into()),
                    b'1'..=b'6' => {}
                    _ => self.skip(size.saturating_add(padding(size)))?,
                }
            }
            match self.block()? {
                Some(next) => header = next,
                None => break,
            }
        }
        self.finish()?;
        Ok(found)
    }
}

fn padding(size: u64) -> u64 {
    (BLOCK - size % BLOCK) % BLOCK
}

/// The size a valid tar header declares, in octal or GNU base-256; None for any other block.
fn member_size(header: &[u8; BLOCK as usize]) -> Option<u64> {
    let octal = |field: &[u8]| {
        let text = std::str::from_utf8(field).ok()?;
        let text = text.split('\0').next()?.trim();
        u64::from_str_radix(if text.is_empty() { "0" } else { text }, 8).ok()
    };
    let sum: u64 = header.iter().map(|byte| u64::from(*byte)).sum();
    let stored: u64 = header[148..156].iter().map(|byte| u64::from(*byte)).sum();
    if sum == 0 || octal(&header[148..156])? != sum - stored + 8 * u64::from(b' ') {
        return None;
    }
    match header[124] {
        0x80 => Some(u64::from_be_bytes(header[128..136].try_into().ok()?)),
        _ => octal(&header[124..136]),
    }
}

fn media_digest(path: &Path) -> Outcome<String> {
    if path.is_dir() {
        let index = path.join("index.json");
        if !index.is_file() {
            return Err("directory without index.json".into());
        }
        return Ok(sha256(File::open(index)?)?);
    }
    match Media::open(path)?.index_digest()? {
        Some(digest) => Ok(digest),
        None => Ok(sha256(File::open(path)?)?),
    }
}

fn record(media: &str, to: &Path) -> Outcome<String> {
    let digest = media_digest(Path::new(media)).map_err(|error| format!("{media}: {error}"))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let name = media.rsplit('/').next().unwrap_or_default();
    let entry = Json::Dict(vec![
        ("source".into(), Json::Str("media".into())),
        ("media".into(), Json::Str(name.into())),
        ("digest".into(), Json::Str(digest.clone())),
        ("recorded".into(), Json::Int(now as i64)),
    ]);
    to.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(to, entry.pretty(1, false, true)))
        .map_err(|error| format!("{}: {error}", to.display()))?;
    Ok(digest)
}

fn running_digest(bootc: &str) -> Option<String> {
    let argv = [bootc, "status", "--format=json"];
    let done = support::run(&argv, None, Some(Duration::from_secs(60))).ok()?;
    if done.timed_out {
        return None;
    }
    let status = Json::parse(std::str::from_utf8(&done.stdout).ok()?).ok()?;
    let image = status.get("status")?.get("booted")?.get("image")?;
    let digest = image.get("imageDigest")?.as_str()?;
    (!digest.is_empty()).then(|| digest.to_owned())
}

fn verify(from: &Path, bootc: &str) -> (Json, i32) {
    let text = |text: &str| Json::Str(text.into());
    let recorded = fs::read_to_string(from)
        .ok()
        .and_then(|text| Json::parse(&text).ok())
        .and_then(|entry| entry.get("digest")?.as_str().map(str::to_owned));
    let mut report = vec![("ok".to_owned(), Json::Bool(false))];
    let Some(recorded) = recorded else {
        report.push(("error".into(), text("no install record")));
        return (Json::Dict(report), 2);
    };
    let Some(running) = running_digest(bootc) else {
        report.push(("error".into(), text("running digest unavailable")));
        report.push(("recorded".into(), text(&recorded)));
        return (Json::Dict(report), 2);
    };
    let ok = running == recorded;
    report[0].1 = Json::Bool(ok);
    report.push(("recorded".into(), text(&recorded)));
    report.push(("running".into(), text(&running)));
    (Json::Dict(report), i32::from(!ok))
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let setting = |name: &str, default: &str| std::env::var(name).unwrap_or(default.into());
    let path = setting(
        "MIOS_INSTALL_PROVENANCE_RECORD",
        "/var/lib/mios/install-provenance.json",
    );
    let path = Path::new(&path);
    let done = match args {
        [verb, media, ..] if verb == "record" => record(media, path),
        [verb, ..] if verb == "verify" => {
            let (report, code) = verify(path, &setting("MIOS_INSTALL_PROVENANCE_BOOTC", "bootc"));
            println!("{}", report.dumps(false, true));
            return code;
        }
        [verb, ..] if verb == "show" => {
            fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()).into())
        }
        _ => {
            println!("{USAGE}");
            return 2;
        }
    };
    match done {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("mios-install-provenance: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const INDEX: &[u8] = br#"{"a":1}"#;
    const INDEX_DIGEST: &str =
        "sha256:015abd7f5cc57a2dd94b7590f04ad8084273905ee33ec5cebeae62276a97f862";

    fn member(name: &str, kind: u8, size: &str, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 512];
        out[..name.len()].copy_from_slice(name.as_bytes());
        out[124..124 + size.len()].copy_from_slice(size.as_bytes());
        out[148..156].fill(b' ');
        out[156] = kind;
        let sum: u32 = out.iter().map(|byte| u32::from(*byte)).sum();
        out[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        out.extend(body);
        out.resize(out.len().next_multiple_of(512), 0);
        out
    }

    #[test]
    fn media_is_named_by_its_last_index_or_its_bytes() {
        let tar = [
            member("index.json", b'0', "3", b"old"),
            member("blobs", b'5', "0", b""),
            member("big", b'x', "17", b"15 size=000600\n"),
            member("blobs/x", b'0', "1", &[7; 600]),
            member("index.json", b'0', "7", INDEX),
            vec![0; 1024],
        ]
        .concat();
        let packed = support::run(&["gzip", "-c"], Some(&tar), None)
            .unwrap()
            .stdout;
        let cut = member("index.json", b'0', "1000", &[1; 100]);
        let other = member("./index.json", b'0', "7", INDEX);
        let index = || Some(INDEX_DIGEST.to_owned());
        let whole = |bytes: &[u8]| Some(sha256(bytes).unwrap());

        let dir = tempfile::tempdir().unwrap();
        assert!(media_digest(dir.path()).is_err(), "directory without index");
        let media = dir.path().join("media");
        for (label, bytes, expected) in [
            ("archive", &tar[..], index()),
            ("gzip archive", &packed[..], index()),
            ("cut gzip", &packed[..packed.len() - 9], None),
            ("archive cut in a member", &tar[..512 * 6], None),
            ("archive cut in its index", &cut[..612], None),
            ("empty file", b"", whole(b"")),
            ("plain file", b"old", whole(b"old")),
            ("zeros", &[0; 2048], whole(&[0; 2048])),
            ("tar without index", &other[..], whole(&other)),
        ] {
            fs::write(&media, bytes).unwrap();
            assert_eq!(media_digest(&media).ok(), expected, "{label}");
        }
    }

    #[test]
    fn verify_tells_match_mismatch_and_unknown_apart() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).display().to_string();
        let (kept, bootc) = (dir.path().join("new/record.json"), at("bootc"));
        let check = || {
            let (report, code) = verify(&kept, &bootc);
            (report.dumps(false, true), code)
        };
        assert_eq!(
            check(),
            (r#"{"ok": false, "error": "no install record"}"#.into(), 2)
        );
        fs::write(at("index.json"), INDEX).unwrap();
        assert_eq!(record(&at(""), &kept).unwrap(), INDEX_DIGEST);
        let unknown = format!(
            r#"{{"ok": false, "error": "running digest unavailable", "recorded": "{INDEX_DIGEST}"}}"#
        );
        assert_eq!(check(), (unknown.clone(), 2), "no bootc");

        fs::write(&bootc, format!("#!/bin/sh\ncat {}\nexit 4\n", at("status"))).unwrap();
        fs::set_permissions(&bootc, fs::Permissions::from_mode(0o755)).unwrap();
        let known = |ok: bool, running: &str| {
            format!(r#"{{"ok": {ok}, "recorded": "{INDEX_DIGEST}", "running": "{running}"}}"#)
        };
        for (digest, report, code) in [
            ("null", unknown, 2),
            (
                &*format!("\"{INDEX_DIGEST}\""),
                known(true, INDEX_DIGEST),
                0,
            ),
            ("\"sha256:other\"", known(false, "sha256:other"), 1),
        ] {
            let status =
                format!(r#"{{"status":{{"booted":{{"image":{{"imageDigest":{digest}}}}}}}}}"#);
            fs::write(at("status"), status).unwrap();
            assert_eq!(check(), (report, code), "{digest}");
        }
    }
}
