// AI-hint: `miosd root verify|git-init|sync [apply|check|dry-run]`: Rust port of usr/libexec/mios/{verify-root.sh,git-root-init.sh,mios-sync-to-root} (task_1700). verify fails CLOSED (any mismatch or unreadable input exits non-zero). sync keeps the mutable-vs-immutable gate exactly: refuse (exit 2) when /run/ostree-booted exists and DEST/usr is not writable. The bash tools stay as fallback until parity is proven.
// AI-related: usr/lib/systemd/system/mios-verify-root.service, usr/lib/systemd/system/mios-git-root-init.service, usr/libexec/mios/mios-sync-to-root, tests/test-task-1700-port-root-git-tree.py

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::net::{IpAddr, ToSocketAddrs};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::{Subcommand, ValueEnum};
use sha2::{Digest, Sha256};

const OSTREE_MARKER: &str = "/run/ostree-booted";

#[derive(Subcommand, Debug, Clone)]
pub enum RootCommand {
    /// Early-boot composefs/ostree integrity check (fail closed)
    Verify,
    /// Activate the image Git seed on / and add the loopback Forge remote
    #[command(name = "git-init")]
    GitInit,
    /// Apply the tracked workspace onto a MUTABLE MiOS root (never an immutable one)
    Sync {
        #[arg(value_enum, default_value = "apply")]
        mode: SyncMode,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    Apply,
    Check,
    #[value(name = "dry-run")]
    DryRun,
}

/// Exit code the caller should use: 0 ok, 1 failure, 2 refused.
pub fn run(cmd: RootCommand) -> i32 {
    match cmd {
        RootCommand::Verify => match root_verify(&VerifyInputs::gather()) {
            Ok(lines) => {
                for l in lines {
                    log("verify-root", &l);
                }
                log("verify-root", "root verification PASSED");
                0
            }
            Err(e) => {
                log("verify-root", &format!("FAIL: {e}"));
                1
            }
        },
        RootCommand::GitInit => match git_init() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[git-root-init] FAILED: {e}");
                1
            }
        },
        RootCommand::Sync { mode } => match sync(mode) {
            Ok(rc) => rc,
            Err(Refused(m)) => {
                eprintln!("[sync-to-root] REFUSED: {m}");
                2
            }
        },
    }
}

fn log(tag: &str, msg: &str) {
    eprintln!("[{tag}] {msg}");
}

// ---------------------------------------------------------------- verify

#[derive(Debug, Default, Clone)]
pub struct VerifyInputs {
    pub ostree_booted: bool,
    /// None = unreadable
    pub os_release: Option<String>,
    /// mount options of /usr; None = not a separate mount entry
    pub usr_mount_opts: Option<String>,
    /// fsverity present on this kernel and tool: Some(measure succeeded)
    pub fsverity: Option<bool>,
    /// ostree present: Some(admin status succeeded)
    pub ostree_status: Option<bool>,
}

impl VerifyInputs {
    fn gather() -> Self {
        let ok = |c: &mut Command| {
            c.stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        let have = |b: &str| {
            std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).any(|d| d.join(b).is_file()))
                .unwrap_or(false)
        };
        let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        VerifyInputs {
            ostree_booted: Path::new(OSTREE_MARKER).exists(),
            os_release: fs::read_to_string("/usr/lib/os-release").ok(),
            usr_mount_opts: usr_mount_opts(&mounts),
            fsverity: (have("fsverity") && Path::new("/sys/fs/fsverity").exists())
                .then(|| ok(Command::new("fsverity").args(["measure", "/usr/lib/os-release"]))),
            ostree_status: have("ostree").then(|| {
                ok(Command::new("ostree").args(["admin", "status", "--print-current-dir"]))
            }),
        }
    }
}

pub fn usr_mount_opts(mounts: &str) -> Option<String> {
    mounts
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 4 && f[1] == "/usr").then(|| f[3].to_string())
        })
        .next()
}

/// Pure integrity decision. Every soft path of the bash version (unknown mount
/// flags, failed fsverity, failed ostree status) is an error here.
pub fn root_verify(i: &VerifyInputs) -> Result<Vec<String>, String> {
    let mut ok = Vec::new();
    if !i.ostree_booted {
        return Err(format!(
            "{OSTREE_MARKER} missing -- not an ostree/bootc rootfs"
        ));
    }
    ok.push("ostree-booted: ok".into());
    let osr = i
        .os_release
        .as_deref()
        .ok_or("/usr/lib/os-release not readable")?;
    if !osr.lines().any(|l| l.starts_with("ID=")) {
        return Err("/usr/lib/os-release missing ID=".into());
    }
    ok.push("os-release: ok".into());
    if let Some(opts) = &i.usr_mount_opts {
        let toks: Vec<&str> = opts.split(',').collect();
        if toks.contains(&"rw") {
            return Err("/usr is mounted rw -- composefs integrity unenforced".into());
        }
        if !toks.contains(&"ro") {
            return Err(format!("/usr mount flags '{opts}' carry no ro token"));
        }
        ok.push("/usr mount: ro ok".into());
    }
    if i.fsverity == Some(false) {
        return Err("fsverity measure failed -- /usr is not verity-sealed".into());
    }
    if i.ostree_status == Some(false) {
        return Err("ostree admin status failed".into());
    }
    Ok(ok)
}

// ---------------------------------------------------------------- sync

pub struct Refused(pub String);

/// The mutability gate, exactly as mios-sync-to-root: an ostree-booted host
/// whose DEST/usr is not writable is an immutable root and is never written.
pub fn sync_gate(ostree_marker: bool, usr_writable: bool) -> Result<(), String> {
    if ostree_marker && !usr_writable {
        return Err("Immutable bootc/ostree root".into());
    }
    if !usr_writable {
        return Err("DEST/usr is not writable".into());
    }
    Ok(())
}

fn writable(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let c = match std::ffi::CString::new(p.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return false,
    };
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

fn read_env_file(path: &str) -> Vec<(String, String)> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let (k, v) = l.split_once('=')?;
            (!l.starts_with('#')).then(|| {
                (
                    k.trim().to_string(),
                    v.trim().trim_matches(['"', '\'']).to_string(),
                )
            })
        })
        .collect()
}

fn env_or_file(key: &str, file: &[(String, String)]) -> Option<String> {
    std::env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| file.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
        .filter(|v| !v.is_empty())
}

fn have_bin(b: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(b).is_file()))
        .unwrap_or(false)
}

/// The files in the index of `src`. Untracked files there belong to the host and are never synced.
fn tracked_files(src: &Path) -> Result<Vec<Vec<u8>>, String> {
    let out = Command::new("git")
        .args(["-c", &format!("safe.directory={}", src.display()), "-C"])
        .arg(src)
        .args(["ls-files", "-z", "--cached"])
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("Git ls-files failed in {}", src.display()));
    }
    let files: Vec<Vec<u8>> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_vec())
        .collect();
    if files.is_empty() {
        return Err(format!(
            "Git ls-files produced no tracked files in {}",
            src.display()
        ));
    }
    Ok(files)
}

fn sync(mode: SyncMode) -> Result<i32, Refused> {
    let r = |m: &str| Refused(m.to_string());
    let envf = read_env_file("/etc/mios/install.env");
    let dest = env_or_file("MIOS_SYNC_ROOT_DEST", &envf).unwrap_or_else(|| "/".into());
    let prune = env_or_file("MIOS_SYNC_ROOT_PRUNE", &envf).as_deref() == Some("1");
    if !have_bin("rsync") {
        return Err(r("Rsync not found on PATH"));
    }
    if !have_bin("git") {
        return Err(r("Git not found on PATH"));
    }
    let is_repo = |p: &Path| p.join(".git").exists();
    let mut src: Option<PathBuf> = ["MIOS_FRONTIER_WORKSPACE", "MIOS_A2O_WORK"]
        .iter()
        .find_map(|k| env_or_file(k, &envf))
        .map(PathBuf::from)
        .filter(|p| is_repo(p));
    if src.is_none() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        src = [
            "/mnt/mios-root".to_string(),
            format!("{home}/MiOS"),
            "/var/lib/mios/agents/MiOS".to_string(),
        ]
        .iter()
        .map(PathBuf::from)
        .find(|p| is_repo(p));
    }
    let src = src.ok_or_else(|| r("No code-server workspace repo found"))?;
    let src = fs::canonicalize(&src).map_err(|_| r("No code-server workspace repo found"))?;
    let dest_abs = fs::canonicalize(&dest)
        .map_err(|_| Refused(format!("Target root '{dest}' does not exist")))?;
    if src == dest_abs {
        return Err(r("SRC and DEST are the same path"));
    }
    let osr = ["usr/lib/os-release", "etc/os-release"]
        .iter()
        .map(|p| dest_abs.join(p))
        .find_map(|p| fs::read_to_string(p).ok());
    let is_mios = osr
        .map(|t| {
            t.lines().any(|l| {
                l.to_ascii_lowercase().starts_with("variant_id=mios")
                    || l.to_ascii_lowercase().starts_with("name=\"mios")
                    || l.to_ascii_lowercase().starts_with("name=mios")
            })
        })
        .unwrap_or(false);
    if !is_mios {
        return Err(Refused(format!(
            "Target root '{}' is not a MiOS deploy",
            dest_abs.display()
        )));
    }
    sync_gate(
        Path::new(OSTREE_MARKER).exists(),
        writable(&dest_abs.join("usr")),
    )
    .map_err(Refused)?;

    let files = tracked_files(&src).map_err(Refused)?;
    let euid = unsafe { libc::geteuid() };
    let mut rsync: Vec<String> = ["-a", "--no-implied-dirs", "--from0", "--files-from=-"]
        .map(String::from)
        .to_vec();
    if euid == 0 {
        rsync.push("--chown=0:0".into());
    } else if dest_abs == Path::new("/") && mode == SyncMode::Apply {
        return Err(r("Applying the system overlay requires root ownership"));
    }
    if mode != SyncMode::Apply {
        rsync.extend(["--dry-run".into(), "--itemize-changes".into()]);
    }
    if prune {
        rsync.push("--delete-missing-args".into());
        log(
            "sync-to-root",
            "PRUNE=1: files absent from SRC's tracked set will be removed from DEST",
        );
    }

    // Native overlay paths are protected; files with ${MIOS_ placeholders are rendered on a private stage.
    let mut protected: BTreeSet<String> = BTreeSet::new();
    let miosd = dest_abs.join("usr/bin/miosd");
    if miosd.is_file() && src.join("usr/share/mios/mios.toml").is_file() {
        let o = Command::new("/usr/bin/miosd")
            .args(["native-overlay-paths", "--root"])
            .arg(&src)
            .arg("--installed-root")
            .arg(&dest_abs)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .ok_or_else(|| r("Native catalog verification failed before sync"))?;
        for l in String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty())
        {
            let e = l
                .strip_prefix("./")
                .ok_or_else(|| r("Invalid native overlay path"))?;
            protected.insert(format!("usr/{e}"));
        }
    }
    // The retained native renderer must understand the candidate desktop schema
    // before any live source-only overlay writes. This is the native counterpart
    // of mios-sync-to-root's preflight, not a fallback to obsolete SSOT keys.
    if dest_abs == Path::new("/") && src.join("usr/share/mios/hyprland/session.lua").is_file() {
        let gen = Command::new("/usr/bin/mios-gen")
            .args(["render-hyprland", "--root"])
            .arg(&src)
            .arg("--runtime")
            .env("MIOS_VENDOR_TOML", src.join("usr/share/mios/mios.toml"))
            .env("MIOS_VENDOR_TOML_D", src.join("usr/lib/mios/mios.d"))
            .env("MIOS_HOST_TOML", dest_abs.join("etc/mios/mios.toml"))
            .env("MIOS_HOST_TOML_D", dest_abs.join("etc/mios/mios.d"))
            .stderr(std::process::Stdio::inherit())
            .output()
            .map_err(|e| Refused(format!("Missing native Hyprland renderer before sync: {e}")))?;
        if !gen.status.success() || !gen.stdout.starts_with(b"-- AI-hint:") {
            return Err(r("Installed Hyprland renderer is incompatible with candidate SSOT; install the matching native mios-gen before sync"));
        }
    }
    let (mut plain, mut units, mut private) = (Vec::new(), Vec::new(), Vec::new());
    for f in &files {
        let rel = String::from_utf8_lossy(f).to_string();
        if protected.contains(&rel) {
            continue;
        }
        if matches!(
            rel.as_str(),
            "etc/usbguard/rules.conf"
                | "etc/usbguard/usbguard-daemon.conf"
                | "usr/lib/usbguard/usbguard-daemon.conf"
        ) {
            private.push(f.clone());
            continue;
        }
        let unit_dir = [
            "usr/share/containers/systemd/",
            "etc/containers/systemd/",
            "usr/lib/systemd/system/",
            "usr/lib/systemd/user/",
            "etc/systemd/system/",
            "etc/systemd/user/",
        ]
        .iter()
        .any(|p| rel.starts_with(p));
        if unit_dir {
            let p = src.join(&rel);
            let md = fs::symlink_metadata(&p);
            if md.map(|m| m.is_file()).unwrap_or(false)
                && fs::read(&p)
                    .map(|b| b.windows(6).any(|w| w == b"${MIOS_"))
                    .unwrap_or(false)
            {
                units.push(f.clone());
                continue;
            }
        }
        plain.push(f.clone());
    }
    let mut stage: Option<PathBuf> = None;
    if !units.is_empty() {
        let renderer = "/usr/libexec/mios/mios-render-quadlets";
        if !Path::new(renderer).is_file() {
            return Err(r("Missing native Quadlet renderer"));
        }
        let vendor = "usr/share/mios/mios.toml";
        if !src.join(vendor).is_file() {
            return Err(r("Missing vendor SSOT"));
        }
        let st = std::env::temp_dir().join(format!("mios-sync-stage-{}", std::process::id()));
        fs::create_dir_all(&st).map_err(|_| r("Cannot stage unit rendering"))?;
        let mut list = vec![vendor.as_bytes().to_vec()];
        list.extend(units.iter().cloned());
        let staged = run_rsync(
            &[
                "-a",
                "--no-implied-dirs",
                "--no-owner",
                "--no-group",
                "--from0",
                "--files-from=-",
            ]
            .map(String::from),
            &list,
            &src,
            &st,
        );
        let rendered = staged == 0
            && Command::new(renderer)
                .arg("--root")
                .arg(&st)
                .env("MIOS_HOST_TOML", dest_abs.join("etc/mios/mios.toml"))
                .env("MIOS_VENDOR_TOML_D", dest_abs.join("usr/lib/mios/mios.d"))
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        if !rendered {
            let _ = fs::remove_dir_all(&st);
            return Err(r("Rendering failed before sync"));
        }
        stage = Some(st);
    }
    log(
        "sync-to-root",
        &format!(
            "Mode={mode:?}  src={}  dest={}  files={}  prune={}",
            src.display(),
            dest_abs.display(),
            files.len(),
            prune as u8
        ),
    );
    let mut rc = run_rsync(&rsync, &plain, &src, &dest_abs);
    if rc == 0 {
        if let Some(st) = &stage {
            rc = run_rsync(&rsync, &units, st, &dest_abs);
        }
    }
    if rc == 0 {
        let mut priv_args = rsync.clone();
        priv_args.push("--chmod=F600".into());
        rc = run_rsync(&priv_args, &private, &src, &dest_abs);
    }
    if let Some(st) = stage {
        let _ = fs::remove_dir_all(st);
    }
    if rc == 0 {
        if mode == SyncMode::Apply {
            log("sync-to-root", &format!("OK: applied {} tracked file(s) to {}. Restart affected services / mios-sync-env if config changed", files.len(), dest_abs.display()));
        } else {
            log(
                "sync-to-root",
                "OK: dry-run complete. Re-run 'miosd root sync apply' to make it live",
            );
        }
    } else {
        log("sync-to-root", &format!("Rsync exited rc={rc}"));
    }
    Ok(rc)
}

fn run_rsync(args: &[String], files: &[Vec<u8>], base: &Path, dest: &Path) -> i32 {
    if files.is_empty() {
        return 0;
    }
    let mut b = base.as_os_str().as_bytes().to_vec();
    b.push(b'/');
    let mut d = dest.as_os_str().as_bytes().to_vec();
    d.push(b'/');
    let child = Command::new("rsync")
        .args(args)
        .arg(OsStr::from_bytes(&b))
        .arg(OsStr::from_bytes(&d))
        .stdin(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(_) => return 1,
    };
    if let Some(mut si) = child.stdin.take() {
        for f in files {
            let _ = si.write_all(f);
            let _ = si.write_all(&[0]);
        }
    }
    child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
}

// ---------------------------------------------------------------- git-init

/// Parse [urls].forge: http, loopback-resolving host, explicit port, no userinfo/path.
pub fn forge_endpoint(url: &str) -> Result<(String, u16), String> {
    let bad = || "invalid Forge address [urls].forge".to_string();
    let rest = url.strip_prefix("http://").ok_or_else(bad)?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() || rest.contains(['/', '@', '?', '#']) {
        return Err(bad());
    }
    let (host, port) = rest.rsplit_once(':').ok_or_else(bad)?;
    let port: u16 = port.parse().map_err(|_| bad())?;
    if host.is_empty() || port == 0 {
        return Err(bad());
    }
    let host = host.trim_matches(['[', ']']).to_string();
    let addrs: Vec<IpAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| "Forge address [urls].forge does not resolve".to_string())?
        .map(|a| a.ip())
        .collect();
    if addrs.is_empty() || !addrs.iter().all(|a| a.is_loopback()) {
        return Err("invalid Forge loopback endpoint".into());
    }
    Ok((rest.to_string(), port))
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn cred(args: &[&str]) -> Result<String, String> {
    let o = Command::new("/usr/libexec/mios/mios-credential")
        .args(args)
        .output()
        .map_err(|e| format!("mios-credential: {e}"))?;
    if !o.status.success() {
        return Err(format!("mios-credential {} failed", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn trusted_dir(p: &Path, ancestor: bool) -> Result<(), String> {
    let m = fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let euid = unsafe { libc::geteuid() };
    let loose = m.mode() & 0o022 != 0 && !(ancestor && m.uid() == 0 && m.mode() & 0o1000 != 0);
    if !m.is_dir() || (m.uid() != 0 && m.uid() != euid) || loose {
        return Err("source/store directory is not protected".into());
    }
    Ok(())
}

fn trusted_ancestors(p: &Path) -> Result<(), String> {
    for a in p.ancestors().skip(1).collect::<Vec<_>>().into_iter().rev() {
        trusted_dir(a, true)?;
    }
    trusted_dir(p, false)
}

fn read_protected(p: &Path, max: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)
        .map_err(|e| e.to_string())?;
    let m = f.metadata().map_err(|e| e.to_string())?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
    {
        return Err("image source file is not protected and regular".into());
    }
    if m.len() as usize > max {
        return Err("image source metadata exceeds its limit".into());
    }
    let mut v = Vec::new();
    f.take(max as u64 + 1)
        .read_to_end(&mut v)
        .map_err(|e| e.to_string())?;
    Ok(v)
}

fn git_out(
    root: &Path,
    gitdir: Option<&Path>,
    args: &[&str],
) -> Result<std::process::Output, String> {
    let mut c = Command::new("git");
    c.env_clear()
        .envs(std::env::vars().filter(|(k, _)| !k.starts_with("GIT_")))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    c.arg("-c")
        .arg(format!("safe.directory={}", root.display()));
    match gitdir {
        Some(g) => c
            .arg(format!("--git-dir={}", g.display()))
            .arg(format!("--work-tree={}", root.display())),
        None => c.arg("-C").arg(root),
    };
    c.args(args).output().map_err(|e| e.to_string())
}

fn git_req(root: &Path, gitdir: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let o = git_out(root, gitdir, args)?;
    if !o.status.success() {
        return Err("Git metadata validation or configuration failed".into());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn resolve_forge_url<F>(envf: &[(String, String)], lookup: F) -> Result<String, String>
where
    F: Fn(&[&str]) -> Result<String, String>,
{
    if let Some(v) = env_or_file("MIOS_URLS_FORGE", envf) {
        return Ok(v);
    }
    if let Ok(v) = lookup(&["get", "urls.forge"]) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    Err("MIOS_URLS_FORGE does not resolve from the layered mios.toml SSOT".into())
}

fn git_init() -> Result<(), String> {
    let root = PathBuf::from(cred(&["get", "services.forge.root_path"])?);
    let store = PathBuf::from(cred(&["get", "paths.var_root_git_dir"])?);
    let source = PathBuf::from(cred(&["get", "services.forge.source_seed_dir"])?);
    let remote = cred(&["get", "services.forge.root_remote"])?;
    let mut user = cred(&["get", "services.forge.admin_user"])?;
    if user.is_empty() {
        user = cred(&["identity", "username", "--operator"])?;
    }
    let repo = cred(&["get", "services.forge.initial_repo"])?;
    let envf = read_env_file("/etc/mios/install.env");
    let forge_url = resolve_forge_url(&envf, cred)?;
    let mut staging: Option<PathBuf> = None;
    let res = git_init_inner(
        &root,
        &store,
        &source,
        &remote,
        &user,
        &repo,
        &forge_url,
        &mut staging,
    );
    if let Some(s) = staging {
        if s.parent() == store.parent()
            && s.file_name()
                .map(|n| n.as_bytes().starts_with(b".mios-root-git-"))
                .unwrap_or(false)
            && !s.is_symlink()
        {
            let _ = fs::remove_dir_all(s);
        }
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn git_init_inner(
    root: &Path,
    store: &Path,
    source: &Path,
    remote: &str,
    user: &str,
    repo: &str,
    forge_url: &str,
    staging: &mut Option<PathBuf>,
) -> Result<(), String> {
    if [root, store, source].iter().any(|p| !p.is_absolute())
        || fs::symlink_metadata(root)
            .map(|m| !m.is_dir())
            .unwrap_or(true)
    {
        return Err("root/source/store paths must be absolute directories".into());
    }
    if remote.is_empty()
        || !remote.as_bytes()[0].is_ascii_alphabetic()
        || !remote
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("invalid Forge remote name".into());
    }
    let (netloc, _) = forge_endpoint(forge_url)?;
    if user.is_empty()
        || repo.is_empty()
        || repo.contains(['/', '\\'])
        || (user.to_string() + repo).chars().any(|c| (c as u32) < 32)
    {
        return Err("invalid Forge repository identity".into());
    }
    let url = format!("http://{netloc}/{}/{}.git", pct(user), pct(repo));
    trusted_ancestors(root)?;
    let entry = root.join(".git");
    let exists = fs::symlink_metadata(&entry).is_ok();
    let marker = format!("gitdir: {}\n", store.display());
    let mut owned = false;
    let mut receipt = serde_json::Value::Null;
    let own_ptr = fs::symlink_metadata(&entry)
        .map(|m| m.is_file() && m.len() == marker.len() as u64)
        .unwrap_or(false)
        && fs::read(&entry)
            .map(|b| b == marker.as_bytes())
            .unwrap_or(false);
    if !exists || own_ptr {
        trusted_ancestors(source)?;
        receipt = serde_json::from_slice(&read_protected(&source.join("revision.json"), 16 << 20)?)
            .map_err(|e| e.to_string())?;
        let prov = &receipt["root_git"];
        let digest: String = Sha256::digest(marker.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        owned = receipt["schema"] == 1
            && prov["gitfile_installed"] == true
            && prov["metadata_path"] == store.to_str().unwrap_or("")
            && prov["gitfile_sha256"] == digest.as_str();
        if !owned {
            return Err("root Git pointer lacks matching image provenance".into());
        }
    }
    let store_exists = fs::symlink_metadata(store).is_ok();
    if owned && !exists && store_exists {
        return Err("existing persistent store has no deployed image pointer; preserved".into());
    }
    if owned && !store_exists {
        activate_seed(root, store, source, &receipt, staging)?;
    }
    if !exists {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&entry)
            .map_err(|e| e.to_string())?;
        f.write_all(marker.as_bytes()).map_err(|e| e.to_string())?;
    }
    let top = git_req(root, None, &["rev-parse", "--show-toplevel"])?;
    if fs::canonicalize(&top).ok() != fs::canonicalize(root).ok() {
        return Err("existing Git worktree is not the deployed root".into());
    }
    git_req(root, None, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let key = format!("remote.{remote}.url");
    let cur = git_out(root, None, &["config", "--get-all", &key])?;
    let code = cur.status.code().unwrap_or(2);
    if code > 1 {
        return Err("existing remote could not be inspected".into());
    }
    if code == 0
        && String::from_utf8_lossy(&cur.stdout)
            .lines()
            .collect::<Vec<_>>()
            != [url.as_str()]
    {
        return Err(
            "configured Forge remote conflicts with existing configuration; preserved".into(),
        );
    }
    let pk = format!("remote.{remote}.pushurl");
    let push = git_out(root, None, &["config", "--get-all", &pk])?;
    let pc = push.status.code().unwrap_or(2);
    if pc > 1
        || (pc == 0
            && String::from_utf8_lossy(&push.stdout)
                .lines()
                .collect::<Vec<_>>()
                != [url.as_str()])
    {
        return Err("configured Forge push destination conflicts; preserved".into());
    }
    if code == 1 {
        git_req(root, None, &["remote", "add", remote, &url])?;
    }
    println!("[git-root-init] verified root history and Forge remote; working files and origin preserved");
    Ok(())
}

fn sha256_file(p: &Path) -> Result<String, String> {
    let m = fs::symlink_metadata(p).map_err(|e| e.to_string())?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
    {
        return Err("unsafe Git pack".into());
    }
    let mut h = Sha256::new();
    std::io::copy(&mut fs::File::open(p).map_err(|e| e.to_string())?, &mut h)
        .map_err(|e| e.to_string())?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn walk(
    dir: &Path,
    base: &Path,
    files: &mut BTreeSet<String>,
    dirs: &mut BTreeSet<String>,
) -> Result<(), String> {
    trusted_dir(dir, false)?;
    for e in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let ft = e.file_type().map_err(|e| e.to_string())?;
        let rel = e
            .path()
            .strip_prefix(base)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .to_string();
        if ft.is_dir() {
            dirs.insert(rel);
            walk(&e.path(), base, files, dirs)?;
        } else {
            files.insert(rel);
        }
    }
    Ok(())
}

fn activate_seed(
    root: &Path,
    store: &Path,
    source: &Path,
    receipt: &serde_json::Value,
    staging: &mut Option<PathBuf>,
) -> Result<(), String> {
    let seed = source.join("git-seed");
    trusted_dir(&seed, false)?;
    let commit = receipt["commit"].as_str().unwrap_or("");
    let tree = receipt["tree"].as_str().unwrap_or("");
    if !is_hex(commit, 40) || !is_hex(tree, 40) {
        return Err("invalid source revision receipt".into());
    }
    let packs = receipt["pack_sha256"]
        .as_object()
        .filter(|m| m.len() == 2)
        .ok_or("invalid source pack receipt")?;
    let stems: BTreeSet<&str> = packs
        .keys()
        .filter_map(|n| n.rsplit_once('.').map(|x| x.0))
        .collect();
    let exts: BTreeSet<&str> = packs
        .keys()
        .filter_map(|n| n.rsplit_once('.').map(|x| x.1))
        .collect();
    let name_ok = |n: &str| {
        n.strip_prefix("pack-")
            .and_then(|r| r.split_once('.'))
            .map(|(h, e)| is_hex(h, 40) && (e == "pack" || e == "idx"))
            .unwrap_or(false)
    };
    if stems.len() != 1
        || exts != BTreeSet::from(["idx", "pack"])
        || !packs.keys().all(|n| name_ok(n))
    {
        return Err("invalid source pack names".into());
    }
    let mut expected: BTreeSet<String> = ["HEAD", "refs/heads/main", "shallow"]
        .map(String::from)
        .into();
    expected.extend(packs.keys().map(|n| format!("objects/pack/{n}")));
    let (mut found, mut dirs) = (BTreeSet::new(), BTreeSet::new());
    walk(&seed, &seed, &mut found, &mut dirs)?;
    let want_dirs: BTreeSet<String> = ["refs", "refs/heads", "objects", "objects/pack"]
        .map(String::from)
        .into();
    if !dirs.is_subset(&want_dirs) {
        return Err("source seed contains an unexpected or linked directory".into());
    }
    if found != expected {
        return Err("source seed contains unexpected metadata".into());
    }
    let cl = format!("{commit}\n");
    if read_protected(&seed.join("HEAD"), 128)? != b"ref: refs/heads/main\n"
        || read_protected(&seed.join("refs/heads/main"), 128)? != cl.as_bytes()
        || read_protected(&seed.join("shallow"), 128)? != cl.as_bytes()
    {
        return Err("source seed references do not match its receipt".into());
    }
    for (n, w) in packs {
        if w.as_str() != Some(sha256_file(&seed.join("objects/pack").join(n))?.as_str()) {
            return Err("source pack digest mismatch".into());
        }
    }
    if git_req(root, Some(&seed), &["rev-parse", "HEAD^{tree}"])? != tree {
        return Err("source tree differs from receipt".into());
    }
    git_req(
        root,
        Some(&seed),
        &["fsck", "--full", "--strict", "--no-reflogs"],
    )?;
    let parent = store.parent().ok_or("store has no parent")?;
    let mut cur = PathBuf::from("/");
    for part in parent.components().skip(1) {
        cur.push(part);
        if !cur.exists() {
            fs::create_dir(&cur).map_err(|e| e.to_string())?;
            fs::set_permissions(&cur, fs::Permissions::from_mode(0o755))
                .map_err(|e| e.to_string())?;
        }
        trusted_dir(&cur, true)?;
    }
    let st = parent.join(format!(".mios-root-git-{}", std::process::id()));
    fs::create_dir(&st).map_err(|e| e.to_string())?;
    *staging = Some(st.clone());
    for rel in &expected {
        let t = st.join(rel);
        fs::create_dir_all(t.parent().unwrap_or(&st)).map_err(|e| e.to_string())?;
        fs::copy(seed.join(rel), &t).map_err(|e| e.to_string())?;
        fs::set_permissions(&t, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    }
    for (k, v) in [
        ("core.repositoryformatversion", "0"),
        ("core.bare", "false"),
        ("core.worktree", root.to_str().unwrap_or("")),
    ] {
        git_req(root, Some(&st), &["config", k, v])?;
    }
    git_req(root, Some(&st), &["read-tree", "HEAD"])?; // index only; never checkout/reset
    fs::set_permissions(&st, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    let c_path =
        |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
    let (a, b) = (c_path(&st)?, c_path(store)?);
    // renameat2(RENAME_NOREPLACE): atomic, never replaces an existing store.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            1u32,
        )
    };
    if rc != 0 {
        return Err("root Git metadata appeared concurrently; existing store preserved".into());
    }
    *staging = None;
    println!("[git-root-init] activated exact local image source {commit}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_refuses_immutable() {
        assert_eq!(
            sync_gate(true, false).unwrap_err(),
            "Immutable bootc/ostree root"
        );
        assert!(sync_gate(false, false).is_err());
        assert!(sync_gate(true, true).is_ok());
        assert!(sync_gate(false, true).is_ok());
    }

    fn good() -> VerifyInputs {
        VerifyInputs {
            ostree_booted: true,
            os_release: Some("ID=mios\n".into()),
            usr_mount_opts: Some("ro,relatime".into()),
            fsverity: Some(true),
            ostree_status: Some(true),
        }
    }

    #[test]
    fn only_tracked_files_are_synced() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let done = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        fs::write(dir.path().join("host-made"), "").unwrap();
        assert!(tracked_files(dir.path())
            .unwrap_err()
            .contains("no tracked files"));
        fs::write(dir.path().join("mine"), "").unwrap();
        git(&["add", "mine"]);
        assert_eq!(tracked_files(dir.path()).unwrap(), [b"mine"]);
        fs::write(dir.path().join(".git/index"), "not an index").unwrap();
        assert!(tracked_files(dir.path())
            .unwrap_err()
            .contains("ls-files failed"));
    }

    #[test]
    fn verify_fails_closed() {
        assert!(root_verify(&good()).is_ok());
        let mut i = good();
        i.ostree_booted = false;
        assert!(root_verify(&i).is_err());
        let mut i = good();
        i.os_release = None;
        assert!(root_verify(&i).is_err());
        let mut i = good();
        i.usr_mount_opts = Some("rw".into());
        assert!(root_verify(&i).is_err());
        let mut i = good();
        i.usr_mount_opts = Some("relatime".into());
        assert!(root_verify(&i).is_err());
        let mut i = good();
        i.fsverity = Some(false);
        assert!(root_verify(&i).is_err());
        let mut i = good();
        i.ostree_status = Some(false);
        assert!(root_verify(&i).is_err());
    }

    #[test]
    fn forge_must_be_loopback_http() {
        assert!(forge_endpoint("http://127.0.0.1:3000").is_ok());
        assert!(forge_endpoint("https://127.0.0.1:3000").is_err());
        assert!(forge_endpoint("http://u@127.0.0.1:3000").is_err());
        assert!(forge_endpoint("http://127.0.0.1").is_err());
        assert!(forge_endpoint("http://8.8.8.8:3000").is_err());
    }

    #[test]
    fn forge_url_resolves_from_env_or_ssot_lookup() {
        let envf = vec![("MIOS_URLS_FORGE".into(), "http://localhost:9400".into())];
        let hit = resolve_forge_url(&envf, |_| Err("should not be called".into()));
        assert_eq!(hit.unwrap(), "http://localhost:9400");

        let empty_env: Vec<(String, String)> = Vec::new();
        let ssot = resolve_forge_url(&empty_env, |args| {
            assert_eq!(args, &["get", "urls.forge"]);
            Ok("http://localhost:8400".into())
        });
        assert_eq!(ssot.unwrap(), "http://localhost:8400");

        let missing = resolve_forge_url(&empty_env, |_| Ok(String::new()));
        assert!(missing.is_err());
    }
}
