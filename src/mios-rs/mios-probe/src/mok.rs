// AI-hint: mios-mok -- one compiled verb for MOK key generation, enrollment (own key or the ublue akmods key) and status; every constant comes from [security.secureboot] in mios.toml.
// AI-related: usr/share/mios/mios.toml, automation/generate-mok-key.sh, automation/enroll-mok.sh

#![forbid(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

struct Cfg {
    key_dir: String,
    days: i64,
    rsa_bits: i64,
    org: String,
    ca_cn: String,
    signing_cn: String,
    log_dir: String,
    mok_candidates: Vec<String>,
    ublue_certs: Vec<String>,
}

fn load(root: &Path) -> Result<Cfg, String> {
    let v = mios_resolver::resolve_merged(Some(root), false)
        .map_err(|e| format!("mios.toml under {} did not resolve: {e}", root.display()))?;
    let t = v
        .get("security")
        .and_then(|s| s.get("secureboot"))
        .ok_or("[security.secureboot] is missing from mios.toml")?;
    let s = |k: &str| {
        t.get(k)
            .and_then(|x| x.as_str())
            .map(String::from)
            .ok_or(format!(
                "[security.secureboot].{k} is missing or not a string"
            ))
    };
    let n = |k: &str| {
        t.get(k)
            .and_then(|x| x.as_integer())
            .filter(|x| *x > 0)
            .ok_or(format!(
                "[security.secureboot].{k} is missing or not a positive integer"
            ))
    };
    let l = |k: &str| {
        let a = t.get(k).and_then(|x| x.as_array()).ok_or(format!(
            "[security.secureboot].{k} is missing or not a list"
        ))?;
        Ok::<_, String>(
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect::<Vec<_>>(),
        )
    };
    Ok(Cfg {
        key_dir: s("key_dir")?,
        days: n("days")?,
        rsa_bits: n("rsa_bits")?,
        org: s("org")?,
        ca_cn: s("ca_cn")?,
        signing_cn: s("signing_cn")?,
        log_dir: s("log_dir")?,
        mok_candidates: l("mok_candidates")?,
        ublue_certs: l("ublue_certs")?,
    })
}

/// Rooted path: `/x` under the scratch root (identity when root is `/`).
fn at(root: &Path, p: &str) -> PathBuf {
    root.join(p.trim_start_matches('/'))
}

fn have(cmd: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {cmd} >/dev/null 2>&1")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn run(cmd: &str, args: &[&str], dir: Option<&Path>) -> Result<(), String> {
    let mut c = Command::new(cmd);
    c.args(args);
    if let Some(d) = dir {
        c.current_dir(d);
    }
    match c.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{cmd} {} failed: {s}", args.first().unwrap_or(&""))),
        Err(e) => Err(format!("cannot run {cmd}: {e}")),
    }
}

fn is_root() -> bool {
    out("id", &["-u"]).trim() == "0"
}

fn gen(root: &Path, cfg: &Cfg, dir_arg: Option<&str>) -> Result<(), String> {
    if root == Path::new("/") && !is_root() {
        return Err("run as root".into());
    }
    let shown = dir_arg.unwrap_or(&cfg.key_dir).to_string();
    let dir = if dir_arg.is_some() {
        PathBuf::from(&shown)
    } else {
        at(root, &shown)
    };
    if dir.join("ca.key").exists() {
        return Err(format!(
            "{shown}/ca.key already exists. The CA is generated once: rotating it means every host\nre-enrolls the new CA with mokutil. To rotate only the signing cert, issue a new one from this CA."
        ));
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let w = |n: &str, body: &str| fs::write(dir.join(n), body).map_err(|e| e.to_string());
    w("ca.ext", "basicConstraints = critical,CA:TRUE\nkeyUsage = critical,keyCertSign,cRLSign\nsubjectKeyIdentifier = hash\n")?;
    w("signing.ext", "basicConstraints = critical,CA:FALSE\nkeyUsage = critical,digitalSignature\nextendedKeyUsage = codeSigning\nsubjectKeyIdentifier = hash\nauthorityKeyIdentifier = keyid\n")?;
    let d = Some(dir.as_path());
    let bits = format!("rsa:{}", cfg.rsa_bits);
    let days = cfg.days.to_string();
    let ca_subj = format!("/O={}/CN={}", cfg.org, cfg.ca_cn);
    let sg_subj = format!("/O={}/CN={}", cfg.org, cfg.signing_cn);
    run(
        "openssl",
        &[
            "req", "-new", "-newkey", &bits, "-nodes", "-sha256", "-subj", &ca_subj, "-keyout",
            "ca.key", "-out", "ca.csr",
        ],
        d,
    )?;
    run(
        "openssl",
        &[
            "x509", "-req", "-in", "ca.csr", "-signkey", "ca.key", "-sha256", "-days", &days,
            "-extfile", "ca.ext", "-out", "ca.crt",
        ],
        d,
    )?;
    run(
        "openssl",
        &[
            "req",
            "-new",
            "-newkey",
            &bits,
            "-nodes",
            "-sha256",
            "-subj",
            &sg_subj,
            "-keyout",
            "signing.key",
            "-out",
            "signing.csr",
        ],
        d,
    )?;
    run(
        "openssl",
        &[
            "x509",
            "-req",
            "-in",
            "signing.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-sha256",
            "-days",
            &days,
            "-extfile",
            "signing.ext",
            "-out",
            "signing.crt",
        ],
        d,
    )?;
    run(
        "openssl",
        &["x509", "-in", "ca.crt", "-outform", "DER", "-out", "ca.der"],
        d,
    )?;
    run(
        "openssl",
        &[
            "x509",
            "-in",
            "signing.crt",
            "-outform",
            "DER",
            "-out",
            "signing.der",
        ],
        d,
    )?;
    run(
        "openssl",
        &["verify", "-CAfile", "ca.crt", "signing.crt"],
        d,
    )?;
    for (f, m) in [
        ("ca.key", 0o600),
        ("signing.key", 0o600),
        ("ca.der", 0o644),
        ("signing.der", 0o644),
        ("ca.crt", 0o644),
        ("signing.crt", 0o644),
    ] {
        fs::set_permissions(dir.join(f), fs::Permissions::from_mode(m))
            .map_err(|e| e.to_string())?;
    }
    for f in ["ca.csr", "signing.csr"] {
        let _ = fs::remove_file(dir.join(f));
    }
    print!("Keys in {shown}:\n  ca.key        CA private key: keep offline on this box only\n  signing.key   module signing key: the build secret\n  ca.der        commit as usr/share/mios/pki/mios-module-ca.der\n  signing.der   commit as usr/share/mios/pki/mios-module-signing.der\nBuild secret:  gh secret set MIOS_MODULE_SIGNING_KEY --repo <owner>/MiOS < {shown}/signing.key\nLocal build:   MIOS_MODULE_SIGNING_KEY_FILE={shown}/signing.key just build\nPer host once: mios-mok-enroll.service queues ca.der; confirm it in MokManager on the next boot\n               (Secure Boot must be on for the kernel to trust it).\n");
    Ok(())
}

fn pick_key(root: &Path, cfg: &Cfg, over: Option<&str>) -> Option<String> {
    if let Some(k) = over {
        return Some(k.to_string());
    }
    cfg.mok_candidates
        .iter()
        .find(|c| at(root, c).is_file())
        .map(|c| at(root, c).to_string_lossy().into_owned())
}

fn norm_fps(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.to_lowercase().contains("sha256 fingerprint"))
        .filter_map(|l| l.rsplit(": ").next())
        .map(|f| f.replace(':', "").trim().to_lowercase())
        .collect()
}

fn fingerprint(key: &str) -> Option<String> {
    let o = out(
        "openssl",
        &[
            "x509",
            "-inform",
            "DER",
            "-in",
            key,
            "-fingerprint",
            "-sha256",
            "-noout",
        ],
    );
    o.trim()
        .rsplit('=')
        .next()
        .filter(|f| !f.is_empty() && o.contains('='))
        .map(String::from)
}

/// Same vocabulary the shell `status_probe` printed.
fn status(root: &Path, cfg: &Cfg, over: Option<&str>) -> &'static str {
    if !have("mokutil")
        || out("mokutil", &["--sb-state"])
            .to_lowercase()
            .contains("secureboot disabled")
    {
        return "No-secureboot";
    }
    let Some(key) = pick_key(root, cfg, over) else {
        return "Not-enrolled";
    };
    let Some(fp) = fingerprint(&key) else {
        return "Error";
    };
    let target = fp.replace(':', "").to_lowercase();
    if norm_fps(&out("mokutil", &["--list-enrolled"])).contains(&target) {
        return "Enrolled";
    }
    if norm_fps(&out("mokutil", &["--list-new"])).contains(&target) {
        return "Pending";
    }
    let subj = out(
        "openssl",
        &["x509", "-inform", "DER", "-in", &key, "-subject", "-noout"],
    );
    let cn = subj
        .split("CN")
        .nth(1)
        .map(|s| {
            s.trim_start_matches([' ', '='])
                .split('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_string()
        })
        .unwrap_or_default();
    if !cn.is_empty() && out("mokutil", &["--list-enrolled"]).contains(&cn) {
        return "Conflict";
    }
    "Not-enrolled"
}

fn enroll(root: &Path, cfg: &Cfg, over: Option<&str>) -> Result<u8, String> {
    // MIOS_MOK_LOG_DIR overrides the SSOT log_dir (golden harness scratch, tools/native/mios-golden).
    let dir = match std::env::var("MIOS_MOK_LOG_DIR") {
        Ok(d) if !d.is_empty() => std::path::PathBuf::from(d),
        _ => at(root, &cfg.log_dir),
    };
    let _ = fs::create_dir_all(&dir);
    let stamp = out("date", &["-u", "+%Y%m%dT%H%M%SZ"]);
    let logf = dir.join(format!("mok-enroll-{}.log", stamp.trim()));
    let log = |m: &str| {
        let line = format!("[mok-enroll] {m}");
        println!("{line}");
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&logf) {
            let _ = writeln!(f, "{line}");
        }
    };
    log("=== 'MiOS' MOK Enrollment ===");
    if !have("mokutil") {
        log("Mokutil not found");
        return Ok(1);
    }
    let sb = out("mokutil", &["--sb-state"]);
    if sb.to_lowercase().contains("secureboot disabled") {
        log("Secure Boot is disabled");
        return Ok(0);
    }
    log(&format!("Secure Boot state: {}", sb.trim_end()));
    let Some(key) = pick_key(root, cfg, over) else {
        log("No MOK key found. Generate one with:");
        log("  sudo mios-mok gen");
        return Ok(2);
    };
    log(&format!("Using key: {key}"));
    let Some(fp) = fingerprint(&key) else {
        log(&format!("Cannot read key fingerprint from {key}"));
        return Ok(1);
    };
    log(&format!("Key fingerprint: {fp}"));
    let st = status(root, cfg, over);
    log(&format!("Current status: {st}"));
    match st {
        "Enrolled" => {
            log("Key already enrolled");
            return Ok(0);
        }
        "Pending" => {
            log("Key already queued for enrollment");
            return Ok(0);
        }
        "No-secureboot" => {
            log("Secure Boot appears disabled");
            return Ok(0);
        }
        "Conflict" => {
            log("ERROR: A key with the same CN is already enrolled but with a different fingerprint");
            log("This indicates a key rotation. Manual steps required:");
            log("  1. mokutil --delete <old key>");
            log("  2. Reboot and complete deletion in MokManager");
            log("  3. Re-run this verb");
            return Ok(3);
        }
        _ => {}
    }
    log(&format!("Queuing {key} for MOK enrollment"));
    log("You will be prompted to confirm using the system root password; MokManager asks for the same password on next reboot");
    if run("mokutil", &["--import", &key, "--root-pw"], None).is_err() {
        log("Mokutil import failed; revoking any pending import");
        if run("mokutil", &["--revoke-import", &key], None).is_err() {
            log("Revoke-import also failed");
        }
        return Ok(1);
    }
    if run("mokutil", &["--timeout", "10"], None).is_err() {
        log("Note: could not set the MokManager timeout");
    }
    log("[ok] Key queued for enrollment");
    log("NEXT STEPS: reboot, choose 'Enroll MOK' in MokManager with the root password, reboot again");
    log("TPM2 WARNING: every MOK mutation changes PCR 7 and breaks auto-unlock of LUKS volumes sealed to it; re-seal with systemd-cryptenroll afterwards");
    log(&format!("Full log: {}", logf.display()));
    Ok(0)
}

fn enroll_ublue(root: &Path, cfg: &Cfg) -> Result<u8, String> {
    let Some(cert) = cfg
        .ublue_certs
        .iter()
        .map(|c| at(root, c))
        .find(|c| c.is_file())
    else {
        eprintln!("mios-mok: no akmods MOK cert found in:");
        for c in &cfg.ublue_certs {
            eprintln!("  {c}");
        }
        return Ok(1);
    };
    if !have("mokutil") {
        eprintln!("mios-mok: mokutil not installed");
        return Ok(1);
    }
    let enrolled = out("mokutil", &["--list-enrolled"]);
    let hit: Vec<&str> = enrolled
        .lines()
        .filter(|l| {
            let l = l.to_lowercase();
            l.contains("ublue") || l.contains("akmods")
        })
        .collect();
    if !hit.is_empty() {
        println!("MOK already appears enrolled");
        for l in hit {
            println!("{l}");
        }
        return Ok(0);
    }
    println!("Enrolling MOK cert for Secure Boot:\n    {}\n\nYou will set a ONE-TIME password now. At the NEXT reboot, the blue MOK\nManager screen will ask for it\n", cert.display());
    let c = cert.to_string_lossy();
    let (prog, args): (&str, Vec<&str>) = if is_root() {
        ("mokutil", vec!["--import", &c])
    } else {
        ("sudo", vec!["mokutil", "--import", &c])
    };
    run(prog, &args, None)?;
    println!("\nImported. Reboot to complete enrollment via the MOK Manager screen\nVerify afterwards with:  mokutil");
    Ok(0)
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = PathBuf::from(std::env::var("MIOS_ROOT").unwrap_or_else(|_| "/".into()));
    let usage =
        "usage: mios-mok gen [KEY_DIR] | enroll [--key DER] | enroll-ublue | status [--key DER]";
    let Some(mut sub) = args.first().map(String::as_str) else {
        eprintln!("{usage}");
        return ExitCode::from(2);
    };
    let mut key: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--key" => key = it.next().cloned(),
            // enroll-mok.sh takes it after --key too; ignored, a question would enroll the key.
            "--status" => sub = "status",
            x if x.starts_with('-') => {
                eprintln!("Unknown option: {x}");
                return ExitCode::from(1);
            }
            x => pos.push(x.to_string()),
        }
    }
    let cfg = match load(&root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mios-mok: {e}");
            return ExitCode::from(1);
        }
    };
    let r = match sub {
        "gen" => gen(&root, &cfg, pos.first().map(String::as_str)).map(|_| 0),
        "enroll" => enroll(&root, &cfg, key.as_deref()),
        "enroll-ublue" => enroll_ublue(&root, &cfg),
        "status" => {
            println!("{}", status(&root, &cfg, key.as_deref()));
            Ok(0)
        }
        _ => {
            eprintln!("{usage}");
            Ok(2)
        }
    };
    match r {
        Ok(c) => ExitCode::from(c),
        Err(e) => {
            eprintln!("ERROR: {e}");
            ExitCode::from(1)
        }
    }
}
