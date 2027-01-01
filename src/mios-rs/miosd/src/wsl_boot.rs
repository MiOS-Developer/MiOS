// AI-hint: `miosd wsl {early,init,wslg-env,theme-bridge}`: native port of the WSL2 early-boot bootstrap family
// (usr/libexec/mios/{wsl-early,wsl-init,mios-wslg-env-import,wsl-theme-bridge.sh}). early marks / rshared and creates
// /dev/net/tun + /dev/fuse with mount/mknod syscalls; init restores /etc/wsl.conf from /usr/lib/wsl.conf, links the WSLg
// X11 socket and de-conflicts the podman/eth0 subnet, then hands the SSOT-driven tail (bootc store link, Open WebUI drive
// drop-in) to `wsl-init --tail`. Units run these first and keep the bash as a degrade-open fallback.
// AI-related: usr/lib/systemd/system/mios-wsl-early.service, usr/lib/systemd/system/mios-wsl-init.service,
// usr/lib/systemd/user/mios-wslg-env.service, usr/lib/systemd/user/mios-wsl-theme-bridge.service, usr/lib/wsl.conf
// AI-doc: usr/share/doc/mios/manual/root.md

use clap::Subcommand;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Subcommand, Debug)]
pub enum WslAction {
    /// Pre-sysinit: rshared /, /dev/net/tun, /dev/fuse, /run/mios-is-wsl
    Early {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// wsl.conf integrity, WSLg X11 link, podman/eth0 subnet repair, SSOT tail
    Init {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// Import the WSLg display/audio environment into the user manager and D-Bus
    WslgEnv,
    /// Poll the Windows light/dark preference and apply it to GNOME
    ThemeBridge,
}

pub fn run(action: &WslAction) -> Result<(), String> {
    match action {
        WslAction::Early { root } => early(Path::new(root)),
        WslAction::Init { root } => init(Path::new(root)),
        WslAction::WslgEnv => {
            wslg_env();
            Ok(())
        }
        WslAction::ThemeBridge => theme_bridge(),
    }
}

fn log(tag: &str, msg: &str) {
    let _ = Command::new("logger")
        .args(["-t", &format!("mios-{tag}"), msg])
        .stderr(Stdio::null())
        .status();
    eprintln!("[{tag}] {msg}");
}

fn under(root: &Path, abs: &str) -> PathBuf {
    root.join(abs.trim_start_matches('/'))
}

fn is_wsl(root: &Path) -> bool {
    if under(root, "/proc/sys/fs/binfmt_misc/WSLInterop").is_file()
        || under(root, "/run/WSL").is_dir()
    {
        return true;
    }
    Command::new("systemd-detect-virt")
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "wsl")
        .unwrap_or(false)
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(if d.is_empty() { "." } else { d }).join(name))
        .find(|p| executable(p))
}

fn executable(p: &Path) -> bool {
    fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Create a char device unless something already exists there; mode 0666 regardless of umask.
fn ensure_chardev(path: &Path, major: u32, minor: u32) -> Result<bool, String> {
    if path.symlink_metadata().is_ok() {
        return Ok(false);
    }
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let dev = libc::makedev(major, minor);
    if unsafe { libc::mknod(c.as_ptr(), libc::S_IFCHR | 0o666, dev) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o666)).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Never truncate an existing marker or write through a symlink.
fn mark_wsl(marker: &Path) -> Result<(), String> {
    match marker.symlink_metadata() {
        Ok(m) if m.is_file() => return Ok(()),
        Ok(_) => return Err("marker exists and is not a regular file".into()),
        Err(_) => {}
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(marker)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn early(root: &Path) -> Result<(), String> {
    let t = "wsl-early";
    if !is_wsl(root) {
        log(t, "not running under WSL; nothing to do");
        return Ok(());
    }
    if root == Path::new("/") {
        let r = unsafe {
            libc::mount(
                std::ptr::null(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_SHARED | libc::MS_REC,
                std::ptr::null(),
            )
        };
        if r == 0 {
            log(t, "mount --make-rshared / OK");
        } else {
            log(t, "WARN: mount --make-rshared / failed (continuing -- some namespace setups may still fail)");
        }
    }
    let _ = fs::create_dir_all(under(root, "/dev/net"));
    for (node, major, minor, why) in [
        ("/dev/net/tun", 10, 200, "slirp4netns may not work"),
        ("/dev/fuse", 10, 229, "fuse-overlayfs may not work"),
    ] {
        match ensure_chardev(&under(root, node), major, minor) {
            Ok(true) => log(t, &format!("mknod {node} (c {major}:{minor}) OK")),
            Ok(false) => {}
            Err(_) => log(t, &format!("WARN: {node} mknod failed ({why})")),
        }
    }
    match mark_wsl(&under(root, "/run/mios-is-wsl")) {
        Ok(()) => log(t, "/run/mios-is-wsl OK"),
        Err(_) => log(t, "WARN: refused WSL runtime marker"),
    }
    log(t, "WSL2 early fixups complete");
    Ok(())
}

/// Restore etc/wsl.conf from usr/lib/wsl.conf, saving a drifted copy. Returns true when it was rewritten.
pub fn restore_wsl_conf(root: &Path) -> Result<bool, String> {
    let vendor = under(root, "/usr/lib/wsl.conf");
    let live = under(root, "/etc/wsl.conf");
    if !vendor.is_file() {
        return Ok(false);
    }
    let want = fs::read(&vendor).map_err(|e| e.to_string())?;
    if live.is_file() && fs::read(&live).map_err(|e| e.to_string())? == want {
        return Ok(false);
    }
    if live.is_file() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut saved = live.clone().into_os_string();
        saved.push(format!(".drifted-{stamp}"));
        let _ = fs::copy(&live, PathBuf::from(saved));
    }
    let mut tmp = live.clone().into_os_string();
    tmp.push(".mios-tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, &want).map_err(|e| e.to_string())?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    if unsafe { libc::geteuid() } == 0 {
        let c = std::ffi::CString::new(tmp.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        unsafe { libc::chown(c.as_ptr(), 0, 0) };
    }
    fs::rename(&tmp, &live).map_err(|e| e.to_string())?;
    Ok(true)
}

fn link_x11(root: &Path) {
    let link = under(root, "/tmp/.X11-unix");
    if under(root, "/mnt/wslg").is_dir() && !link.exists() {
        let _ = fs::remove_file(&link);
        let _ = symlink("/mnt/wslg/.X11-unix", &link);
    }
}

/// "10.88.0.5/16" -> "10.88." (the bash `${ip%.*.*}.`).
pub fn subnet_prefix(cidr: &str) -> Option<String> {
    let mut parts: Vec<&str> = cidr.split('.').collect();
    (parts.len() >= 3).then(|| {
        parts.truncate(parts.len() - 2);
        format!("{}.", parts.join("."))
    })
}

fn eth0_cidr() -> Option<String> {
    let out = Command::new("ip")
        .args(["-4", "addr", "show", "eth0"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("inet ")
                .map(|r| r.split_whitespace().next().unwrap_or("").to_string())
        })
        .filter(|s| !s.is_empty())
}

fn podman_out(args: &[&str]) -> String {
    Command::new("podman")
        .args(args)
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// First subnet of a `podman network inspect` document.
pub fn inspect_subnet(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| {
            v.get(0)?
                .get("subnets")?
                .get(0)?
                .get("subnet")?
                .as_str()
                .map(String::from)
        })
        .unwrap_or_default()
}

fn repair_podman_subnet(t: &str) {
    let Some(cidr) = eth0_cidr() else {
        log(t, "subnet-repair: eth0 not found, skipping");
        return;
    };
    let Some(prefix) = subnet_prefix(&cidr) else {
        return;
    };
    let conflict = podman_out(&["network", "ls", "--format", "{{.Name}}"])
        .lines()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .find(|n| inspect_subnet(&podman_out(&["network", "inspect", n])).starts_with(&prefix))
        .map(String::from);
    match conflict {
        Some(net) => {
            log(
                t,
                &format!("subnet-repair: network '{net}' conflicts with eth0 {cidr} -- recreating"),
            );
            let _ = Command::new("podman")
                .args(["network", "rm", "-f", &net])
                .stderr(Stdio::null())
                .status();
            if net == "podman" {
                let _ = Command::new("podman")
                    .args(["network", "create", "podman"])
                    .stderr(Stdio::null())
                    .status();
            }
            log(
                t,
                "subnet-repair: done -- new default bridge will use 172.28.0.0/16",
            );
        }
        None => log(
            t,
            &format!("subnet-repair: no conflict detected for eth0 {cidr}"),
        ),
    }
}

pub fn init(root: &Path) -> Result<(), String> {
    let t = "wsl-init";
    log(t, "WSL2 runtime bridge starting");
    match restore_wsl_conf(root) {
        Ok(true) => log(t, "wsl-conf-restore: /etc/wsl.conf restored from /usr/lib/wsl.conf -- takes effect on next 'wsl --shutdown'"),
        Ok(false) => {}
        Err(e) => return Err(format!("wsl-conf-restore: {e}")),
    }
    let tmpfiles = under(root, "/usr/lib/tmpfiles.d/50-mios.conf");
    if tmpfiles.is_file() {
        let _ = Command::new("systemd-tmpfiles")
            .arg("--create")
            .arg(&tmpfiles)
            .stderr(Stdio::null())
            .status();
    }
    link_x11(root);
    if is_wsl(root) {
        repair_podman_subnet(t);
    }
    // SSOT-driven tail (bootc store link, Open WebUI drive drop-in) stays in the bash until it is ported.
    let tail = under(root, "/usr/libexec/mios/wsl-init");
    if tail.is_file() {
        let ok = Command::new(&tail)
            .arg("--tail")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return Err("wsl-init --tail failed".into());
        }
    }
    log(t, "WSL2 runtime bridge complete");
    Ok(())
}

fn wslg_env() {
    let rd = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
    let get = |k: &str, d: &str| {
        std::env::var(k)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| d.to_string())
    };
    let _ = Command::new("systemctl")
        .args(["--user", "set-environment"])
        .arg(format!("DISPLAY={}", get("DISPLAY", ":0")))
        .arg(format!(
            "WAYLAND_DISPLAY={}",
            get("WAYLAND_DISPLAY", "wayland-0")
        ))
        .arg(format!("XDG_RUNTIME_DIR={rd}"))
        .arg(format!(
            "PULSE_SERVER={}",
            get("PULSE_SERVER", "unix:/mnt/wslg/PulseServer")
        ))
        .stderr(Stdio::null())
        .status();
    if which("dbus-update-activation-environment").is_some() {
        let _ = Command::new("dbus-update-activation-environment")
            .args([
                "--systemd",
                "DISPLAY",
                "WAYLAND_DISPLAY",
                "XDG_RUNTIME_DIR",
                "PULSE_SERVER",
            ])
            .stderr(Stdio::null())
            .status();
    }
}

fn find_win_exe(name: &str, override_var: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(override_var)
        .map(PathBuf::from)
        .filter(|p| executable(p))
    {
        return Some(p);
    }
    if let Some(p) = which(name) {
        return Some(p);
    }
    if let Some(dir) = std::env::var_os("MIOS_WSL_SYSTEM32_DIR").filter(|d| !d.is_empty()) {
        return Some(Path::new(&dir).join(name)).filter(|p| executable(p));
    }
    let mut mounts: Vec<String> = fs::read_to_string("/proc/mounts")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() > 2 && (f[2] == "drvfs" || f[2] == "9p")).then(|| f[1].to_string())
        })
        .collect();
    mounts.extend(('a'..='z').map(|c| format!("/mnt/{c}")));
    mounts.iter().find_map(|m| {
        ["Windows", "WINDOWS"]
            .iter()
            .map(|w| Path::new(m).join(w).join("System32").join(name))
            .find(|p| executable(p))
    })
}

/// The last field of the AppsUseLightTheme line of `reg query` output (CRs dropped), else "".
pub fn parse_light_theme(output: &str) -> String {
    output
        .replace('\r', "")
        .lines()
        .filter(|l| l.contains("AppsUseLightTheme"))
        .filter_map(|l| l.split_whitespace().next_back())
        .next_back()
        .unwrap_or("")
        .to_string()
}

/// (color-scheme, gtk-theme) for a registry value, if recognised.
pub fn theme_for(value: &str) -> Option<(&'static str, &'static str)> {
    match value {
        "0x0" => Some(("prefer-dark", "adw-gtk3-dark")),
        "0x1" => Some(("default", "adw-gtk3")),
        _ => None,
    }
}

fn theme_bridge() -> Result<(), String> {
    let wslg = std::env::var("MIOS_THEME_WSLG_DIR").unwrap_or_else(|_| "/mnt/wslg".into());
    if !Path::new(&wslg).is_dir() {
        return Ok(());
    }
    let interval = std::env::var("MIOS_THEME_POLL_INTERVAL")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(15);
    let once = std::env::var("MIOS_THEME_ONCE").as_deref() == Ok("1");
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    let query: Vec<String> = if let Some(reg) = find_win_exe("reg.exe", "MIOS_WSL_REG_EXE") {
        vec![
            reg.to_string_lossy().into(),
            "query".into(),
            key.into(),
            "/v".into(),
            "AppsUseLightTheme".into(),
        ]
    } else if let Some(cmd) = find_win_exe("cmd.exe", "MIOS_WSL_CMD_EXE") {
        vec![
            cmd.to_string_lossy().into(),
            "/c".into(),
            "reg".into(),
            "query".into(),
            key.into(),
            "/v".into(),
            "AppsUseLightTheme".into(),
        ]
    } else {
        return Ok(());
    };
    if which("gsettings").is_none() {
        return Ok(());
    }
    let mut last = "";
    loop {
        let out = Command::new(&query[0])
            .args(&query[1..])
            .stderr(Stdio::null())
            .output();
        let value = out
            .map(|o| parse_light_theme(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default();
        if let Some((scheme, gtk)) = theme_for(&value) {
            if scheme != last {
                for (k, v) in [("color-scheme", scheme), ("gtk-theme", gtk)] {
                    let _ = Command::new("gsettings")
                        .args(["set", "org.gnome.desktop.interface", k, v])
                        .stderr(Stdio::null())
                        .status();
                }
                last = scheme;
            }
        }
        if once {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(interval));
        let _ = std::io::stderr().flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_and_theme_parsing() {
        assert_eq!(subnet_prefix("10.88.0.5/16").as_deref(), Some("10.88."));
        assert_eq!(subnet_prefix("nope"), None);
        assert_eq!(
            inspect_subnet(r#"[{"subnets":[{"subnet":"10.88.0.0/16"}]}]"#),
            "10.88.0.0/16"
        );
        assert_eq!(inspect_subnet("garbage"), "");
        assert_eq!(
            parse_light_theme("    AppsUseLightTheme    REG_DWORD    0x0\r\n"),
            "0x0"
        );
        assert_eq!(theme_for("0x1"), Some(("default", "adw-gtk3")));
        assert_eq!(theme_for(""), None);
    }

    #[test]
    fn wsl_conf_restore_and_marker() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        fs::create_dir_all(r.join("usr/lib")).unwrap();
        fs::create_dir_all(r.join("etc")).unwrap();
        fs::write(r.join("usr/lib/wsl.conf"), "[boot]\nsystemd=true\n").unwrap();
        fs::write(r.join("etc/wsl.conf"), "drift\n").unwrap();
        assert!(restore_wsl_conf(r).unwrap());
        assert_eq!(
            fs::read_to_string(r.join("etc/wsl.conf")).unwrap(),
            "[boot]\nsystemd=true\n"
        );
        assert!(fs::read_dir(r.join("etc")).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("drifted-")));
        assert!(!restore_wsl_conf(r).unwrap());
        // marker refuses symlinks, keeps an existing regular file
        let m = r.join("marker");
        symlink("/nonexistent", &m).unwrap();
        assert!(mark_wsl(&m).is_err());
        let ok = r.join("ok");
        mark_wsl(&ok).unwrap();
        mark_wsl(&ok).unwrap();
    }
}
