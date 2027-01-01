// AI-hint: `miosd render-{hostname,dropins,sshd,locale}`: the last small SSOT-to-config emitters, ported from bash phases 12, 48, 46 and 10 (task_1650).
// AI-related: automation/12-hostname.sh, automation/48-mios-dropin-fanout.sh, automation/46-sshd-port.sh, automation/10-locale-theme.sh, usr/share/mios/mios.toml
// AI-doc: usr/share/doc/mios/manual/automation.md

//! Each function returns `Err` on bad input; `main` turns that into exit 1.
//! `[build.native_render].enable = false` turns every subcommand into a logged no-op.

use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

type R = Result<(), Box<dyn std::error::Error>>;

fn load(path: &str, who: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let s =
        fs::read_to_string(path).map_err(|e| format!("{who}: {path} could not be read: {e}"))?;
    Ok(s.parse::<Value>()
        .map_err(|e| format!("{who}: {path} did not parse: {e}"))?)
}

fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |c, k| c.get(k))
}

fn toggle_off(v: &Value) -> bool {
    at(v, "build.native_render.enable").and_then(Value::as_bool) == Some(false)
}

fn text(v: &Value, path: &str) -> Option<String> {
    match at(v, path)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Integer(i) => Some(i.to_string()),
        _ => None,
    }
}

fn under(root: &str, abs: &str) -> PathBuf {
    Path::new(root).join(abs.trim_start_matches('/'))
}

fn write_mode(p: &Path, body: &str) -> R {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(p, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// `render-hostname`: `<hostname>\n` to `out` (the image's hostname.default).
pub fn render_hostname(hostname: &str, out: &str, toml: Option<&str>) -> R {
    if let Some(t) = toml {
        if toggle_off(&load(t, "render-hostname")?) {
            eprintln!("[render-hostname] [build.native_render].enable = false: skipped");
            return Ok(());
        }
    }
    let ok = !hostname.is_empty()
        && hostname.len() <= 253
        && hostname
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if !ok {
        return Err(format!("render-hostname: {hostname:?} is not a valid hostname").into());
    }
    write_mode(Path::new(out), &format!("{hostname}\n"))?;
    println!("[render-hostname] wrote {out}: {hostname}");
    Ok(())
}

fn enabled(d: &Value, service: &str) -> bool {
    let svc = service.strip_suffix(".service").unwrap_or(service);
    let short = svc.strip_prefix("mios-").unwrap_or(svc);
    for name in [svc, short] {
        for table in ["containers", "services"] {
            let off = at(d, &format!("{table}.{name}"))
                .and_then(|c| c.get("enable"))
                .and_then(Value::as_bool)
                == Some(false);
            if off {
                return false;
            }
        }
    }
    true
}

/// `render-dropins`: fan `[blade.requires]` capabilities out as unit drop-ins under `root`.
pub fn render_dropins(root: &str) -> R {
    let toml_path = Path::new(root).join("usr/share/mios/mios.toml");
    if !toml_path.is_file() {
        eprintln!(
            "WARN: mios.toml not found at {}, skipping fanout.",
            toml_path.display()
        );
        return Ok(());
    }
    let d = load(&toml_path.to_string_lossy(), "render-dropins")?;
    if toggle_off(&d) {
        eprintln!("[render-dropins] [build.native_render].enable = false: skipped");
        return Ok(());
    }
    let user_scope: Vec<&str> = at(&d, "quadlets.scope.user")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let unit_of = |service: &str| -> String {
        if [".service", ".socket", ".timer", ".path", ".target"]
            .iter()
            .any(|s| service.ends_with(s))
        {
            service.to_string()
        } else {
            format!("{service}.service")
        }
    };
    let empty = toml::map::Map::new();
    let requires = at(&d, "blade.requires")
        .and_then(Value::as_table)
        .unwrap_or(&empty);
    for (service, caps) in requires {
        if !enabled(&d, service) {
            println!("[dropin-fanout] Skipping disabled service {service}");
            continue;
        }
        let caps: Vec<String> = match caps {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a
                .iter()
                .map(|c| {
                    c.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| c.to_string())
                })
                .collect(),
            _ => vec![],
        };
        let unit = if [".service", ".socket", ".timer", ".path", ".target"]
            .iter()
            .any(|s| service.ends_with(s))
        {
            service.clone()
        } else {
            format!("{service}.service")
        };
        let base = if user_scope.contains(&service.as_str()) {
            "usr/lib/systemd/user"
        } else {
            "usr/lib/systemd/system"
        };
        for cap in caps.iter().map(|c| c.trim()).filter(|c| !c.is_empty()) {
            let src = Path::new(root).join(format!("usr/share/mios/dropins/blade-{cap}.conf"));
            if !src.is_file() {
                return Err(format!(
                    "capability drop-in not found at {} for service {unit}",
                    src.display()
                )
                .into());
            }
            let dir = Path::new(root).join(base).join(format!("{unit}.d"));
            fs::create_dir_all(&dir)?;
            let dst = dir.join(format!("50-blade-{cap}.conf"));
            fs::copy(&src, &dst)?;
            if let Ok(m) = fs::metadata(&src).and_then(|m| m.modified()) {
                fs::File::options()
                    .write(true)
                    .open(&dst)?
                    .set_modified(m)?;
            }
            println!(
                "[dropin-fanout] Mapped {} -> {}",
                src.display(),
                dst.display()
            );
        }
    }
    // [blade.any_of]: ONE generated per-unit drop-in (OR of `|` conditions).
    if let Some(any_of) = at(&d, "blade.any_of").and_then(Value::as_table) {
        for service in any_of.keys() {
            if !enabled(&d, service) {
                println!("[dropin-fanout] Skipping disabled service {service}");
                continue;
            }
            let unit = unit_of(service);
            let base = if user_scope.contains(&service.as_str()) {
                "usr/lib/systemd/user"
            } else {
                "usr/lib/systemd/system"
            };
            let src =
                Path::new(root).join(format!("usr/share/mios/dropins/blade-any-{service}.conf"));
            if !src.is_file() {
                return Err(format!(
                    "any-of drop-in not found at {} for service {unit}",
                    src.display()
                )
                .into());
            }
            let dir = Path::new(root).join(base).join(format!("{unit}.d"));
            fs::create_dir_all(&dir)?;
            let dst = dir.join("50-blade-any.conf");
            fs::copy(&src, &dst)?;
            println!(
                "[dropin-fanout] Mapped {} -> {}",
                src.display(),
                dst.display()
            );
        }
    }
    Ok(())
}

/// `render-sshd`: sshd drop-ins from `[ports]`, `[ssh]`, `[ssh.ca]`, `[ssh.host_ca]` under `root`.
/// SELinux labelling and `sshd -t` stay with the shim: they act on the live system, not on files.
pub fn render_sshd(toml: &str, root: &str) -> R {
    let d = load(toml, "render-sshd")?;
    if toggle_off(&d) {
        eprintln!("[render-sshd] [build.native_render].enable = false: skipped");
        return Ok(());
    }
    let need = |k: &str| text(&d, k).ok_or_else(|| format!("render-sshd: [{k}] is unset"));
    let port = need("ports.ssh")?;
    let mut ports = vec![port.clone()];
    if let Some(w) = text(&d, "ports.ssh_wsl") {
        if w != port {
            ports.push(w);
        }
    }
    let etc = under(root, "/etc/ssh/sshd_config.d");
    write_mode(
        &etc.join("09-mios-ssh-port.conf"),
        &ports
            .iter()
            .map(|p| format!("Port {p}\n"))
            .collect::<String>(),
    )?;
    write_mode(
        &etc.join("05-mios-vendor.conf"),
        "Include /usr/lib/ssh/sshd_config.d/*.conf\n",
    )?;

    let nets: Vec<&str> = at(&d, "ssh.login_networks")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let pw = etc.join("04-mios-password-login.conf");
    if nets.is_empty() {
        let _ = fs::remove_file(&pw);
    } else {
        write_mode(&pw, &format!(
            "Match Address {} User *,!root\n    PasswordAuthentication yes\n    KbdInteractiveAuthentication yes\n    AuthenticationMethods any\nMatch all\n",
            nets.join(",")))?;
    }

    let ca = need("ssh.ca.ca_file")?;
    let principals = need("ssh.ca.principals_dir")?;
    let login = need("ssh.user")?;
    write_mode(
        &under(root, "/usr/lib/ssh/sshd_config.d/20-mios-user-ca.conf"),
        &format!("TrustedUserCAKeys {ca}\nAuthorizedPrincipalsFile {principals}/%u\n"),
    )?;
    write_mode(
        &under(root, &format!("{principals}/{login}")),
        &format!("{login}\n"),
    )?;

    let cert = text(&d, "ssh.host_ca.host_cert_file")
        .unwrap_or_else(|| "/etc/ssh/ssh_host_ed25519_key-cert.pub".into());
    let dropin = under(
        root,
        &text(&d, "ssh.host_ca.sshd_dropin")
            .unwrap_or_else(|| "/etc/ssh/sshd_config.d/25-mios-host-cert.conf".into()),
    );
    if fs::metadata(under(root, &cert))
        .map(|m| m.len() > 0)
        .unwrap_or(false)
    {
        write_mode(&dropin, &format!("HostCertificate {cert}\n"))?;
    } else {
        let _ = fs::remove_file(&dropin);
    }
    println!("[render-sshd] admin sshd ports: {}", ports.join(" "));
    Ok(())
}

/// Argument lists of the `flatpak override --system` calls for `[flatpak.overrides.global]`.
pub fn locale_overrides(d: &Value) -> Result<Vec<Vec<String>>, String> {
    let mut out = vec![];
    if let Some(env) = at(d, "flatpak.overrides.global.environment_from").and_then(Value::as_table)
    {
        for (var, key) in env {
            let key = key.as_str().ok_or(format!(
                "render-locale: environment_from.{var} is not a string"
            ))?;
            let val = text(d, key).ok_or(format!("render-locale: {key} (for {var}) is unset"))?;
            out.push(vec![format!("--env={var}={val}")]);
        }
    }
    out.push(vec!["--unset-env=GTK_THEME".into()]);
    if let Some(fs) = at(d, "flatpak.overrides.global.filesystems").and_then(Value::as_array) {
        for f in fs.iter().filter_map(Value::as_str) {
            out.push(vec![match f.strip_prefix('!') {
                Some(p) => format!("--nofilesystem={p}"),
                None => format!("--filesystem={f}"),
            }]);
        }
    }
    Ok(out)
}

/// `render-locale`: print the override commands, or with `apply` run them (failures are tolerated, as before).
pub fn render_locale(toml: &str, apply: bool) -> R {
    let d = load(toml, "render-locale")?;
    if toggle_off(&d) {
        eprintln!("[render-locale] [build.native_render].enable = false: skipped");
        return Ok(());
    }
    for args in locale_overrides(&d)? {
        if apply {
            let _ = std::process::Command::new("flatpak")
                .args(["override", "--system"])
                .args(&args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        } else {
            println!("flatpak override --system {}", args.join(" "));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_matches_the_old_script_order_and_set() {
        let d: Value = r#"[flatpak.overrides.global]
filesystems = ["xdg-config/gtk-3.0:ro", "!/usr/share/fonts"]
[flatpak.overrides.global.environment_from]
XCURSOR_SIZE = "appearance.cursor_size"
[appearance]
cursor_size = 24"#
            .parse()
            .unwrap();
        let a: Vec<String> = locale_overrides(&d).unwrap().concat();
        assert_eq!(
            a,
            [
                "--env=XCURSOR_SIZE=24",
                "--unset-env=GTK_THEME",
                "--filesystem=xdg-config/gtk-3.0:ro",
                "--nofilesystem=/usr/share/fonts"
            ]
        );
    }

    #[test]
    fn hostname_rejects_bad_input() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("h");
        assert!(render_hostname("a b", p.to_str().unwrap(), None).is_err());
        assert!(!p.exists());
        render_hostname("mios", p.to_str().unwrap(), None).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"mios\n");
    }
}
