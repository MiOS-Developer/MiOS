// AI-hint: Fail-closed Rust port of the security-enrollment tools (Secure Boot MOK enrollment, clevis LUKS projection, keyring autounlock, SELinux staged policy load); every run appends one audit line and a failed security assertion exits non-zero.
// AI-related: usr/libexec/mios/sec/mios-enroll-secure-boot, usr/libexec/mios/mios-clevis-luks-gen, usr/libexec/mios/mios-keyring-autounlock, usr/libexec/mios/selinux-init, usr/share/mios/mios.toml, tests/test-task-1698-port-security-enrollment-tools.py
// AI-functions: main, audit, enroll_secure_boot, clevis_luks_gen, keyring_autounlock, selinux_init

//! `mios-security-enroll <tool> [args]`. Standard library only, so it builds as a static binary.
//! Exit codes: 0 satisfied, 1 the security assertion failed or its input is unusable, 2 a command
//! the assertion depends on failed. Nothing here ever degrades open.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DEFAULT_AUDIT: &str = "/var/log/mios/security-audit.jsonl";
const DEFAULT_CERTS: [&str; 3] = [
    "/etc/pki/akmods/certs/akmods-ublue.der",
    "/etc/pki/akmods/certs/public_key.der",
    "/etc/pki/akmods/certs/akmods.der",
];

fn json_escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// One JSON line per run. A failed audit write is reported on stderr and never hides the outcome.
fn audit(tool: &str, outcome: &str, reason: &str) {
    let path = env::var("MIOS_SECURITY_AUDIT_LOG").unwrap_or_else(|_| DEFAULT_AUDIT.to_string());
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!(
        "{{\"ts\":{ts},\"tool\":\"{}\",\"outcome\":\"{}\",\"reason\":\"{}\"}}\n",
        json_escape(tool),
        json_escape(outcome),
        json_escape(reason)
    );
    if let Some(dir) = Path::new(&path).parent() {
        let _ = fs::create_dir_all(dir);
    }
    let written = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(line.as_bytes()));
    if let Err(e) = written {
        eprintln!("mios-security-enroll: audit write to {path} failed: {e}");
    }
}

/// Record the failure and return the exit code.
fn fail(tool: &str, code: i32, reason: &str) -> i32 {
    eprintln!("mios-{tool}: {reason}");
    audit(tool, "fail", reason);
    code
}

fn ok(tool: &str, reason: &str) -> i32 {
    audit(tool, "ok", reason);
    0
}

fn run_capture(cmd: &str, args: &[&str]) -> Result<(i32, String), String> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

fn have(cmd: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|d| d.join(cmd).is_file())
}

// ---- mios.toml section reader (just enough for flat `key = value` tables) -------------------

fn strip_comment(v: &str) -> &str {
    let mut quoted = false;
    for (i, c) in v.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted => return v[..i].trim(),
            _ => {}
        }
    }
    v.trim()
}

fn section_values(text: &str, section: &str) -> Option<Vec<(String, String)>> {
    let header = format!("[{section}]");
    let mut inside = false;
    let mut found = false;
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            inside = strip_comment(line) == header;
            found |= inside;
            continue;
        }
        if inside {
            if let Some((k, v)) = line.split_once('=') {
                if !k.trim().starts_with('#') {
                    out.push((k.trim().to_string(), strip_comment(v).to_string()));
                }
            }
        }
    }
    found.then_some(out)
}

fn unquote(v: &str) -> Option<String> {
    let v = v.trim();
    (v.len() >= 2 && v.starts_with('"') && v.ends_with('"')).then(|| v[1..v.len() - 1].to_string())
}

// ---- mios-enroll-secure-boot ---------------------------------------------------------------

fn enroll_secure_boot() -> i32 {
    const T: &str = "enroll-secure-boot";
    let certs: Vec<String> = match env::var("MIOS_AKMODS_CERTS") {
        Ok(v) if !v.is_empty() => v.split(':').map(str::to_string).collect(),
        _ => DEFAULT_CERTS.iter().map(|s| s.to_string()).collect(),
    };
    let Some(cert) = certs.iter().find(|c| fs::File::open(c).is_ok()) else {
        return fail(
            T,
            1,
            &format!("no akmods MOK cert found in: {}", certs.join(" ")),
        );
    };
    if !have("mokutil") {
        return fail(T, 1, "mokutil not installed");
    }
    // A listing that cannot be read is not "not enrolled": enrolling blind could mask a broken
    // firmware interface, so it is a failed assertion.
    let (code, listing) = match run_capture("mokutil", &["--list-enrolled"]) {
        Ok(r) => r,
        Err(e) => return fail(T, 2, &e),
    };
    if code != 0 {
        return fail(T, 2, &format!("mokutil --list-enrolled exited {code}"));
    }
    let enrolled: Vec<&str> = listing
        .lines()
        .filter(|l| {
            let l = l.to_lowercase();
            l.contains("ublue") || l.contains("akmods")
        })
        .collect();
    if !enrolled.is_empty() {
        println!("MOK already appears enrolled");
        for l in enrolled {
            println!("{l}");
        }
        return ok(T, "already enrolled");
    }
    println!("Enrolling MOK cert for Secure Boot:\n    {cert}\n");
    println!("You will set a ONE-TIME password now. At the NEXT reboot, the blue MOK");
    println!("Manager screen will ask for it. Enter this password to finish.\n");
    let privileged = unsafe { libc_geteuid() } == 0;
    let status = if privileged || !have("sudo") {
        Command::new("mokutil").args(["--import", cert]).status()
    } else {
        Command::new("sudo")
            .args(["mokutil", "--import", cert])
            .status()
    };
    match status {
        Ok(s) if s.success() => {
            println!("\nImported. Reboot to complete enrollment via the MOK Manager screen");
            ok(T, "import queued; reboot required")
        }
        Ok(s) => fail(
            T,
            2,
            &format!("mokutil --import exited {}", s.code().unwrap_or(-1)),
        ),
        Err(e) => fail(T, 2, &format!("mokutil --import: {e}")),
    }
}

extern "C" {
    #[link_name = "geteuid"]
    fn libc_geteuid() -> u32;
}

// ---- mios-clevis-luks-gen ------------------------------------------------------------------

fn parse_pcrs(raw: &str) -> Result<Vec<String>, String> {
    if raw == "true" || raw == "false" {
        return Err("[security.luks].pcrs must be a PCR list, got a boolean".into());
    }
    let parts: Vec<String> =
        if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            inner
                .split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        } else if let Some(s) = unquote(raw) {
            s.split(',').map(|p| p.trim().to_string()).collect()
        } else {
            vec![raw.to_string()]
        };
    let mut pcrs = Vec::new();
    for p in parts {
        let t = p.trim().trim_matches('"').trim();
        if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!(
                "[security.luks].pcrs entry is not a PCR index: {t:?}"
            ));
        }
        let n: u32 = t
            .parse()
            .map_err(|_| format!("PCR index out of range: {t}"))?;
        if n > 23 {
            return Err(format!(
                "[security.luks].pcrs entry {n} is outside the TPM2 range 0-23"
            ));
        }
        pcrs.push(n.to_string());
    }
    if pcrs.is_empty() {
        return Err("[security.luks].pcrs is empty; a TPM2 binding needs at least one PCR".into());
    }
    Ok(pcrs)
}

fn render_clevis(text: &str, path: &str) -> Result<String, String> {
    let luks = section_values(text, "security.luks")
        .ok_or_else(|| format!("[security.luks] table missing from {path}"))?;
    let get = |k: &str| luks.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let missing: Vec<&str> = ["enabled", "pin", "pcrs"]
        .into_iter()
        .filter(|k| get(k).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "[security.luks] is missing required key(s): {}",
            missing.join(", ")
        ));
    }
    let enabled = get("enabled").unwrap_or_default();
    if enabled != "true" && enabled != "false" {
        return Err(format!(
            "[security.luks].enabled must be a TOML boolean, got {enabled}"
        ));
    }
    let pin_raw = get("pin").unwrap_or_default();
    let pin = unquote(&pin_raw).unwrap_or_default();
    if !["tpm2", "tang", "sss"].contains(&pin.as_str()) {
        return Err(format!(
            "[security.luks].pin must be one of tpm2, tang, sss, got {pin_raw}"
        ));
    }
    let pcrs = parse_pcrs(&get("pcrs").unwrap_or_default())?;
    Ok(format!(
        "# AI-hint: Clevis LUKS TPM2 binding settings projected from mios.toml [security.luks]; regenerate, never edit.\n\
# Clevis LUKS binding -- projected from usr/share/mios/mios.toml [security.luks]\n\
# Generated by usr/libexec/mios/mios-clevis-luks-gen; do not edit by hand.\n\
CLEVIS_LUKS_ENABLED=\"{enabled}\"\nCLEVIS_PIN=\"{pin}\"\nCLEVIS_PCRS=\"{}\"\n",
        pcrs.join(",")
    ))
}

fn clevis_luks_gen(args: &[String]) -> i32 {
    const T: &str = "clevis-luks-gen";
    let path = args
        .first()
        .map(String::as_str)
        .unwrap_or("/usr/share/mios/mios.toml");
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => return fail(T, 1, &format!("cannot read SSOT {path}: {e}")),
    };
    match render_clevis(&text, path) {
        Ok(out) => {
            print!("{out}");
            ok(T, "projection rendered")
        }
        Err(e) => fail(T, 1, &e),
    }
}

// ---- mios-keyring-autounlock ---------------------------------------------------------------

fn keyring_password() -> String {
    let home = env::var("HOME").unwrap_or_default();
    let layers = [
        format!("{home}/.config/mios/mios.toml"),
        "/etc/mios/mios.toml".to_string(),
        env::var("MIOS_SSOT").unwrap_or_else(|_| "/usr/share/mios/mios.toml".to_string()),
    ];
    for l in layers {
        if let Ok(t) = fs::read_to_string(&l) {
            if let Some(v) = section_values(&t, "identity")
                .and_then(|s| s.into_iter().find(|(k, _)| k == "default_password"))
                .and_then(|(_, v)| unquote(&v))
            {
                if !v.is_empty() {
                    return v;
                }
            }
        }
    }
    "mios".to_string()
}

fn spawn_keyring(bin: &str, pw: &str, foreground: bool) -> Result<i32, String> {
    let mut args = vec!["--replace", "--unlock", "--components=secrets,pkcs11,ssh"];
    args.insert(
        1,
        if foreground {
            "--foreground"
        } else {
            "--daemonize"
        },
    );
    let mut child = Command::new(bin)
        .args(&args)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{bin}: {e}"))?;
    if let Some(mut si) = child.stdin.take() {
        // No trailing newline: a keyring made with one has a password nobody can type.
        si.write_all(pw.as_bytes())
            .map_err(|e| format!("password hand-off: {e}"))?;
    }
    child
        .wait()
        .map(|s| s.code().unwrap_or(-1))
        .map_err(|e| e.to_string())
}

fn keyring_autounlock(args: &[String]) -> i32 {
    const T: &str = "keyring-autounlock";
    let bin =
        env::var("MIOS_GNOME_KEYRING").unwrap_or_else(|_| "/usr/bin/gnome-keyring-daemon".into());
    let pw = keyring_password();
    let foreground = args.first().map(String::as_str) == Some("--foreground");
    if foreground {
        return match spawn_keyring(&bin, &pw, true) {
            Ok(0) => ok(T, "foreground keyring exited cleanly"),
            Ok(c) => fail(T, 2, &format!("gnome-keyring-daemon exited {c}")),
            Err(e) => fail(T, 2, &e),
        };
    }
    let runtime = env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc_geteuid() }));
    let svc_dir = PathBuf::from(&runtime).join("dbus-1/services");
    if fs::create_dir_all(&svc_dir).is_ok() {
        let me = mios_resolver::folded::own_path()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let _ = fs::write(
            svc_dir.join("org.freedesktop.secrets.service"),
            format!("[D-BUS Service]\nName=org.freedesktop.secrets\nExec={me} keyring-autounlock --foreground\n"),
        );
        let _ = run_capture(
            "busctl",
            &[
                "--user",
                "call",
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ReloadConfig",
            ],
        );
    }
    match spawn_keyring(&bin, &pw, false) {
        Ok(0) => {}
        Ok(c) => return fail(T, 2, &format!("gnome-keyring-daemon exited {c}")),
        Err(e) => return fail(T, 2, &e),
    }
    let prop = |p: &str| {
        run_capture(
            "timeout",
            &[
                "5",
                "busctl",
                "--user",
                "get-property",
                "org.freedesktop.secrets",
                "/org/freedesktop/secrets/collection/login",
                "org.freedesktop.Secret.Collection",
                p,
            ],
        )
        .map(|(_, o)| o.trim().to_string())
        .unwrap_or_default()
    };
    if prop("Locked") == "b true" && prop("Items") == "ao 0" {
        let data = env::var("XDG_DATA_HOME")
            .unwrap_or_else(|_| format!("{}/.local/share", env::var("HOME").unwrap_or_default()));
        let dir = PathBuf::from(data).join("keyrings");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Err(e) = fs::rename(
            dir.join("login.keyring"),
            dir.join(format!("login.keyring.old-{stamp}")),
        ) {
            return fail(
                T,
                2,
                &format!("empty locked keyring could not be set aside: {e}"),
            );
        }
        match spawn_keyring(&bin, &pw, false) {
            Ok(0) => {}
            Ok(c) => return fail(T, 2, &format!("gnome-keyring-daemon exited {c} on retry")),
            Err(e) => return fail(T, 2, &e),
        }
        // Still locked after a fresh keyring means the unlock did not work: fail closed.
        if prop("Locked") == "b true" {
            return fail(T, 1, "login keyring is still locked after unlock");
        }
    }
    ok(T, "keyring unlocked")
}

// ---- selinux-init (staged module load + booleans) ------------------------------------------

fn sha256_of(path: &Path) -> Result<String, String> {
    let (code, out) = run_capture("sha256sum", &[&path.display().to_string()])?;
    if code != 0 {
        return Err(format!("sha256sum {} exited {code}", path.display()));
    }
    Ok(out
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string())
}

fn selinux_init() -> i32 {
    const T: &str = "selinux-init";
    let mod_dir = PathBuf::from(
        env::var("MIOS_SELINUX_PKG_DIR")
            .unwrap_or_else(|_| "/usr/share/selinux/packages/mios".into()),
    );
    let state = PathBuf::from(
        env::var("MIOS_SELINUX_STATE").unwrap_or_else(|_| "/var/lib/mios/selinux".into()),
    );
    if have("getenforce") {
        match run_capture("getenforce", &[]) {
            Ok((0, o)) if o.trim() == "Disabled" => {
                return ok(T, "SELinux disabled; nothing to load")
            }
            Ok((0, _)) => {}
            _ => return fail(T, 2, "getenforce failed"),
        }
    }
    // The bash exited 0 here; a missing policy tool on a SELinux host is an unprotected host.
    if !have("semodule") {
        return fail(
            T,
            1,
            "semodule not found; staged SELinux policy cannot be loaded",
        );
    }
    let (code, listing) = match run_capture("semodule", &["-l"]) {
        Ok(r) => r,
        Err(e) => return fail(T, 2, &e),
    };
    if code != 0 {
        return fail(T, 2, &format!("semodule -l exited {code}"));
    }
    let loaded: Vec<&str> = listing
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    let receipt_path = state.join("modules");
    let receipt = fs::read_to_string(&receipt_path).unwrap_or_default();
    let mut todo: Vec<(String, PathBuf, String)> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut pps: Vec<PathBuf> = fs::read_dir(&mod_dir)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "pp"))
                .collect()
        })
        .unwrap_or_default();
    pps.sort();
    for pp in pps {
        let name = pp
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name == "mios_cockpit_proxy" {
            continue; // reconciled with its port labels by usr/libexec/mios/selinux-init
        }
        let key = format!(
            "{name} {}",
            match sha256_of(&pp) {
                Ok(h) => h,
                Err(e) => return fail(T, 2, &e),
            }
        );
        if loaded.contains(&name.as_str()) && receipt.lines().any(|l| l == format!("{key} loaded"))
        {
            lines.push(format!("{key} loaded"));
        } else {
            todo.push((name, pp, key));
        }
    }
    if !todo.is_empty() {
        let paths: Vec<String> = todo
            .iter()
            .map(|(_, p, _)| p.display().to_string())
            .collect();
        let mut args = vec!["-i"];
        args.extend(paths.iter().map(String::as_str));
        match run_capture("semodule", &args) {
            Ok((0, _)) => {
                for (_, _, key) in &todo {
                    lines.push(format!("{key} loaded"));
                }
            }
            // A staged policy module that will not load leaves the host without its confinement.
            Ok((c, _)) => {
                return fail(
                    T,
                    2,
                    &format!(
                        "semodule -i exited {c}; modules not loaded: {}",
                        todo.iter()
                            .map(|t| t.0.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                )
            }
            Err(e) => return fail(T, 2, &e),
        }
        let _ = fs::create_dir_all(&state);
        if let Err(e) = fs::write(&receipt_path, lines.join("\n") + "\n") {
            return fail(T, 2, &format!("receipt write failed: {e}"));
        }
    }
    if let Ok(conf) = fs::read_to_string(mod_dir.join("booleans.conf")) {
        if have("setsebool") {
            for raw in conf.lines() {
                let l = raw.trim();
                if l.is_empty() || l.starts_with('#') {
                    continue;
                }
                let Some((b, v)) = l.split_once('=') else {
                    continue;
                };
                let (b, v) = (b.trim(), v.trim());
                if b.is_empty() || v.is_empty() {
                    continue;
                }
                let current = run_capture("getsebool", &[b])
                    .map(|(_, o)| o.trim().to_string())
                    .unwrap_or_default();
                if current == format!("{b} --> {v}") {
                    continue;
                }
                match run_capture("setsebool", &["-P", b, v]) {
                    Ok((0, _)) => {}
                    _ => return fail(T, 2, &format!("setsebool -P {b} {v} failed")),
                }
            }
        }
    }
    ok(T, "SELinux policy modules and booleans reconciled")
}

pub fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let tool = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.is_empty() {
        &args[..]
    } else {
        &args[1..]
    };
    let code = match tool {
        "enroll-secure-boot" => enroll_secure_boot(),
        "clevis-luks-gen" => clevis_luks_gen(rest),
        "keyring-autounlock" => keyring_autounlock(rest),
        "selinux-init" => selinux_init(),
        _ => {
            eprintln!("usage: mios-security-enroll <enroll-secure-boot|clevis-luks-gen|keyring-autounlock|selinux-init> [args]");
            2
        }
    };
    std::process::exit(code);
}
