// AI-hint: L1 admin hypervisor image (M7): newest SystemRescue at or above the SSOT floor, upstream .sha256 check, SBOM digest, SRM recipe for sysrescue-customize --auto, and a QEMU boot test read from the serial console.
// AI-related: usr/share/mios/mios.toml [field.hypervisor], docs/design/mios-field-hypervisor.md, src/mios-rs/mios-build/src/artifacts.rs, src/mios-rs/miosd/src/main.rs

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const NAME: &str = "field-hypervisor";

fn table(config: &toml::Value) -> Result<&toml::Value, String> {
    config
        .get("field")
        .and_then(|f| f.get("hypervisor"))
        .ok_or_else(|| "SSOT [field.hypervisor] is missing".to_string())
}

fn text<'a>(config: &'a toml::Value, key: &str) -> Result<&'a str, String> {
    table(config)?
        .get(key)
        .and_then(toml::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("SSOT [field.hypervisor].{key} must be a nonempty string"))
}

fn list(config: &toml::Value, key: &str) -> Result<Vec<String>, String> {
    let items: Vec<String> = table(config)?
        .get(key)
        .and_then(toml::Value::as_array)
        .ok_or_else(|| format!("SSOT [field.hypervisor].{key} must be an array"))?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    if items.is_empty() {
        return Err(format!("SSOT [field.hypervisor].{key} is empty"));
    }
    Ok(items)
}

/// `13.03` -> [13, 3]; anything else is not a release.
pub fn release_key(release: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = release.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// The newest release named in an upstream directory listing that is at or above `floor`.
pub fn newest_release(listing: &str, pattern: &str, floor: &str) -> Result<String, String> {
    let floor_key = release_key(floor).ok_or(format!("min_release {floor:?} is not a release"))?;
    let (head, tail) = pattern
        .split_once("{release}")
        .ok_or("iso_pattern must hold {release}")?;
    let mut best: Option<(Vec<u64>, String)> = None;
    for piece in listing.split(head).skip(1) {
        let Some(end) = piece.find(tail) else {
            continue;
        };
        let release = &piece[..end];
        let Some(key) = release_key(release) else {
            continue;
        };
        if key >= floor_key && best.as_ref().is_none_or(|(b, _)| key > *b) {
            best = Some((key, release.to_string()));
        }
    }
    best.map(|(_, r)| r)
        .ok_or_else(|| format!("upstream lists no release at or above {floor}"))
}

/// The digest upstream's `.sha256` file gives for `iso` (`<hex>  <name>` or a bare digest).
pub fn expected_digest(sha_file: &str, iso: &str) -> Result<String, String> {
    for line in sha_file.lines() {
        let mut words = line.split_whitespace();
        let Some(digest) = words.next() else { continue };
        let named = words.next().map(|n| n.trim_start_matches('*'));
        if digest.len() == 64
            && digest.chars().all(|c| c.is_ascii_hexdigit())
            && named.is_none_or(|n| n == iso)
        {
            return Ok(digest.to_ascii_lowercase());
        }
    }
    Err(format!("upstream .sha256 holds no SHA-256 for {iso}"))
}

pub fn file_digest(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A cached or downloaded ISO is kept only if it matches upstream's digest.
pub fn verify_iso(iso: &Path, expected: &str) -> Result<String, String> {
    let actual = file_digest(iso)?;
    if actual != expected {
        return Err(format!(
            "sha256 mismatch for {}: upstream says {expected}, the file is {actual}",
            iso.display()
        ));
    }
    Ok(actual)
}

/// The sysrescue-customize recipe: `iso_delete`, `iso_add/`, `build_into_srm/` (the SRM's
/// files) and the script that installs the SSOT packages into it. Returns the written files.
pub fn write_recipe(config: &toml::Value, dir: &Path) -> Result<Vec<PathBuf>, String> {
    let packages = list(config, "packages")?;
    let modules = list(config, "modules")?;
    let services = list(config, "services")?;
    let probes = list(config, "probes")?;
    let mut files = Vec::new();
    let mut put = |rel: &str, body: String| -> Result<(), String> {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&path, body).map_err(|e| format!("{}: {e}", path.display()))?;
        files.push(path);
        Ok(())
    };
    put("iso_delete", String::new())?;
    put("iso_add/.keep", String::new())?;
    put(
        "build_into_srm/etc/modules-load.d/mios-hypervisor.conf",
        modules.join("\n") + "\n",
    )?;
    put(
        "build_into_srm/usr/local/lib/mios-hypervisor-probe",
        probe_script(&probes),
    )?;
    put(
        "build_into_srm/etc/systemd/system/mios-hypervisor-probe.service",
        "[Unit]\nDescription=MiOS admin hypervisor probes\nAfter=multi-user.target libvirtd.service\n\
         [Service]\nType=oneshot\nExecStart=/bin/sh /usr/local/lib/mios-hypervisor-probe\n\
         StandardOutput=journal+console\n[Install]\nWantedBy=multi-user.target\n"
            .into(),
    )?;
    let mut script = String::from("#!/bin/sh\nset -eu\npacman -Sy --noconfirm --needed");
    for p in &packages {
        script.push(' ');
        script.push_str(p);
    }
    script.push('\n');
    for s in services
        .iter()
        .map(String::as_str)
        .chain(["mios-hypervisor-probe"])
    {
        script.push_str(&format!("systemctl enable {s}.service\n"));
    }
    put("build_into_srm/mios-customize.sh", script)?;
    Ok(files)
}

fn probe_script(probes: &[String]) -> String {
    let mut s = String::from("#!/bin/sh\n");
    for p in probes {
        let test = match p.as_str() {
            "kvm" => "grep -q '^kvm' /proc/modules",
            "vfio" => "grep -q '^vfio' /proc/modules",
            "libvirtd" => "systemctl is-active --quiet libvirtd",
            "checksum" => "grep -qw checksum /proc/cmdline && grep -qw copytoram /proc/cmdline",
            _ => "false",
        };
        s.push_str(&format!(
            "if {test}; then echo 'MIOS-PROBE {p} ok'; else echo 'MIOS-PROBE {p} FAIL'; fi\n"
        ));
    }
    s
}

/// The probes the serial console reported, each of which must say `ok`.
pub fn read_probes(serial: &str, wanted: &[String]) -> Result<Vec<String>, String> {
    let mut failed = Vec::new();
    for p in wanted {
        let ok = format!("MIOS-PROBE {p} ok");
        if !serial.lines().any(|l| l.trim_end().ends_with(&ok)) {
            failed.push(p.as_str());
        }
    }
    if failed.is_empty() {
        Ok(wanted.to_vec())
    } else {
        Err(format!("probe(s) not passing: {}", failed.join(", ")))
    }
}

pub fn boot_args(
    config: &toml::Value,
    iso: &Path,
    boot: &Path,
    serial: &Path,
) -> Result<Vec<String>, String> {
    let append = format!(
        "archisobasedir=sysresccd archisodevice=/dev/sr0 {} console=ttyS0",
        list(config, "boot_options")?.join(" ")
    );
    Ok([
        "-enable-kvm",
        "-display",
        "none",
        "-m",
        text(config, "memory")?,
        "-cdrom",
        &iso.to_string_lossy(),
        "-kernel",
        &boot.join("vmlinuz").to_string_lossy(),
        "-initrd",
        &boot.join("sysresccd.img").to_string_lossy(),
        "-append",
        &append,
        "-serial",
        &format!("file:{}", serial.display()),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect())
}

fn curl(url: &str, dest: Option<&Path>) -> Result<String, String> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", url]);
    if let Some(d) = dest {
        cmd.arg("-o").arg(d);
    }
    let out = cmd
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("curl {url}: {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Downloads `url` to `cached` unless it is already there, and keeps the file only if it has
/// the digest `expected`. Every failure names the URL and the expected digest. A download
/// that fails is never replaced by an older copy, and a cached copy is reported when used.
pub fn fetch_iso(url: &str, cached: &Path, expected: &str) -> Result<String, String> {
    let source = format!("source {url}, expected SHA-256 {expected}");
    if cached.is_file() {
        eprintln!(
            "{NAME}: not downloading, using the cached {} ({source})",
            cached.display()
        );
        return verify_iso(cached, expected)
            .map_err(|e| format!("{e} ({source}; delete the file and try again)"));
    }
    let part = cached.with_extension("part");
    let fetched = curl(url, Some(&part))
        .map_err(|e| format!("download failed: {e} ({source})"))
        .and_then(|_| verify_iso(&part, expected).map_err(|e| format!("{e} ({source})")));
    let digest = fetched.inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })?;
    std::fs::rename(&part, cached).map_err(|e| format!("{}: {e}", cached.display()))?;
    Ok(digest)
}

/// Resolves, downloads (once), verifies, writes the recipe and SBOM, and runs
/// `sysrescue-customize --auto`. Returns the customised ISO.
pub fn build(config: &toml::Value, output: &Path) -> Result<PathBuf, String> {
    let base = text(config, "releases_url")?.trim_end_matches('/');
    let pattern = text(config, "iso_pattern")?;
    let release = newest_release(
        &curl(&format!("{base}/"), None)?,
        pattern,
        text(config, "min_release")?,
    )?;
    let name = pattern.replace("{release}", &release);
    std::fs::create_dir_all(output).map_err(|e| format!("{}: {e}", output.display()))?;
    let cached = output.join(&name);
    let expected = expected_digest(
        &curl(&format!("{base}/{release}/{name}.sha256"), None)?,
        &name,
    )?;
    let digest = fetch_iso(&format!("{base}/{release}/{name}"), &cached, &expected)?;
    let recipe = output.join("recipe");
    write_recipe(config, &recipe)?;
    let dest = output.join(format!("mios-hypervisor-{release}.iso"));
    let status = Command::new("sysrescue-customize")
        .args(["--auto", "--source"])
        .arg(&cached)
        .arg("--dest")
        .arg(&dest)
        .arg("--recipe-dir")
        .arg(&recipe)
        .status()
        .map_err(|e| format!("sysrescue-customize: {e}"))?;
    if !status.success() {
        return Err(format!("sysrescue-customize --auto failed: {status}"));
    }
    let sbom = serde_json::json!({
        "format": NAME, "release": release, "source": name, "source_sha256": digest,
        "upstream_sha256_file": format!("{base}/{release}/{name}.sha256"),
        "packages": list(config, "packages")?, "image": dest.file_name().unwrap().to_string_lossy(),
    });
    std::fs::write(
        output.join("sbom.json"),
        serde_json::to_string_pretty(&sbom).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Boots `iso` under QEMU with copytoram and checksum, and requires every probe on the serial console.
pub fn boot_test(
    config: &toml::Value,
    iso: &Path,
    serial: &Path,
) -> Result<Vec<crate::artifacts::Probe>, String> {
    let timeout = crate::artifacts::duration(text(config, "timeout")?)?;
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let status = Command::new("bsdtar")
        .args(["-xf"])
        .arg(iso)
        .arg("-C")
        .arg(scratch.path())
        .args([
            "sysresccd/boot/x86_64/vmlinuz",
            "sysresccd/boot/x86_64/sysresccd.img",
        ])
        .status()
        .map_err(|e| format!("bsdtar: {e}"))?;
    if !status.success() {
        return Err(format!(
            "could not extract the kernel from {}: {status}",
            iso.display()
        ));
    }
    let boot = scratch.path().join("sysresccd/boot/x86_64");
    let _ = std::fs::remove_file(serial);
    let wanted = list(config, "probes")?;
    let mut child = Command::new(format!("qemu-system-{}", std::env::consts::ARCH))
        .args(boot_args(config, iso, &boot, serial)?)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("qemu: {e}"))?;
    let start = std::time::Instant::now();
    let result = loop {
        let log = std::fs::read_to_string(serial).unwrap_or_default();
        if wanted
            .iter()
            .all(|p| log.contains(&format!("MIOS-PROBE {p} ")))
        {
            break read_probes(&log, &wanted);
        }
        if start.elapsed() > timeout {
            break Err(format!("no probe report within {}s (sha256/checksum or libvirtd never came up); serial log: {}", timeout.as_secs(), serial.display()));
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    };
    let _ = child.kill();
    let _ = child.wait();
    result.map(|ok| {
        ok.into_iter()
            .map(|p| crate::artifacts::Probe {
                command: p,
                output: "ok".into(),
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_at_or_above_floor() {
        let page = "systemrescue-12.01-amd64.iso systemrescue-13.03-amd64.iso systemrescue-13.10-amd64.iso";
        let p = "systemrescue-{release}-amd64.iso";
        assert_eq!(newest_release(page, p, "13.03").unwrap(), "13.10");
        assert!(newest_release(page, p, "14.00").is_err());
    }

    #[test]
    fn digest_must_name_the_iso() {
        let d = "a".repeat(64);
        assert_eq!(
            expected_digest(&format!("{d}  x.iso\n"), "x.iso").unwrap(),
            d
        );
        assert!(expected_digest(&format!("{d}  y.iso\n"), "x.iso").is_err());
    }

    /// A local file stands in for upstream: no network and no real ISO.
    fn source(dir: &Path, body: &[u8]) -> (String, String) {
        let file = dir.join("upstream.iso");
        std::fs::write(&file, body).unwrap();
        (
            format!("file://{}", file.display()),
            file_digest(&file).unwrap(),
        )
    }

    #[test]
    fn good_source_is_kept_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let (url, digest) = source(dir.path(), b"good");
        let cached = dir.path().join("cached.iso");
        assert_eq!(fetch_iso(&url, &cached, &digest).unwrap(), digest);
        assert_eq!(std::fs::read(&cached).unwrap(), b"good");
        assert_eq!(
            fetch_iso("file:///nonexistent/gone.iso", &cached, &digest).unwrap(),
            digest
        );
    }

    #[test]
    fn unreachable_source_names_url_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let (url, digest) = (
            format!("file://{}/missing.iso", dir.path().display()),
            "b".repeat(64),
        );
        let cached = dir.path().join("cached.iso");
        let err = fetch_iso(&url, &cached, &digest).unwrap_err();
        assert!(
            err.contains("download failed") && err.contains(&url) && err.contains(&digest),
            "{err}"
        );
        assert!(!cached.exists() && !cached.with_extension("part").exists());
    }

    #[test]
    fn mismatched_source_names_url_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = source(dir.path(), b"tampered");
        let digest = "c".repeat(64);
        let cached = dir.path().join("cached.iso");
        let err = fetch_iso(&url, &cached, &digest).unwrap_err();
        assert!(
            err.contains("sha256 mismatch") && err.contains(&url) && err.contains(&digest),
            "{err}"
        );
        assert!(!cached.exists() && !cached.with_extension("part").exists());
        // A stale cached copy is refused the same way, and is not silently replaced.
        std::fs::write(&cached, b"stale").unwrap();
        let err = fetch_iso(&url, &cached, &digest).unwrap_err();
        assert!(
            err.contains("sha256 mismatch") && err.contains(&url) && err.contains(&digest),
            "{err}"
        );
    }
}
