// AI-hint: `miosd dotfiles sync [--apply-home] [--check] [--bridge-only]` -- the global theme refresh orchestration
// AI-hint: (bridge -> surfaces -> optional HOME apply -> icons) ported from usr/libexec/mios/mios-sync-theme (task 2028).
// AI-related: usr/libexec/mios/mios-sync-theme, usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-theme-render, usr/libexec/mios/mios-generate-icons
//! The renderers stay delegated helpers (the engine owns every token, icon regeneration is out of scope);
//! only the sequencing, flags, chmod and messages move here, byte-identical to the bash orchestration.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const FLAGS: [&str; 4] = ["--apply-home", "--check", "--bridge-only", "--global"];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Opts {
    pub apply_home: bool,
    pub check: bool,
    pub bridge_only: bool,
}

/// True when the args select the global theme refresh rather than the plain HOME projection.
pub fn selects(args: &[String]) -> bool {
    args.iter().any(|a| FLAGS.contains(&a.as_str()))
}

/// Unknown args are ignored, matching the bash contract.
pub fn parse(args: &[String]) -> Opts {
    let has = |f: &str| args.iter().any(|a| a == f);
    Opts {
        apply_home: has("--apply-home"),
        check: has("--check"),
        bridge_only: has("--bridge-only"),
    }
}

fn libexec() -> PathBuf {
    if let Some(p) = std::env::var_os("MIOS_SYNC_THEME_LIBEXEC") {
        return PathBuf::from(p);
    }
    let root = std::env::var_os("MIOS_THEME_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    root.join("usr/libexec/mios")
}

fn py(script: &Path, args: &[&str]) -> std::io::Result<std::process::ExitStatus> {
    let python = std::env::var("MIOS_PYTHON").unwrap_or_else(|_| "python3".into());
    Command::new(python)
        .arg(script)
        .args(args)
        .stdin(Stdio::null())
        .status()
}

/// A fresh private directory for `--check`, the bash path's `mktemp -d`: created, never adopted, so a
/// directory or link already sitting under the shared temp dir is not written through.
fn scratch_dir() -> std::io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let mut last = std::io::Error::from(std::io::ErrorKind::AlreadyExists);
    for n in 0..64u32 {
        let d = base.join(format!("mios-sync-theme-{}-{n}", std::process::id()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&d) {
            Ok(()) => return Ok(d),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

#[cfg(unix)]
fn chmod(p: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
}
#[cfg(not(unix))]
fn chmod(_: &Path, _: u32) -> std::io::Result<()> {
    Ok(())
}

/// Run the refresh; returns the process exit code (bash-equivalent).
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let o = parse(args);
    let lib = libexec();
    let out_dir = PathBuf::from(
        std::env::var_os("MIOS_THEME_OUT_DIR").unwrap_or_else(|| "/etc/mios/theme".into()),
    );
    let bridge_dir = if o.check {
        match scratch_dir() {
            Ok(d) => d,
            Err(e) => {
                let _ = writeln!(err, "[mios-sync-theme] cannot create scratch dir: {e}");
                return 1;
            }
        }
    } else {
        out_dir.clone()
    };

    // 1. bridge: two registry surfaces, engine owns every token.
    let python = std::env::var("MIOS_PYTHON").unwrap_or_else(|_| "python3".into());
    let rendered = Command::new(&python)
        .arg(lib.join("mios-dotfiles-render"))
        .args(["render", "theme-bridge-json", "theme-bridge-css"])
        .env("MIOS_THEME_OUT_DIR", &bridge_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status();
    let rc = match rendered {
        Ok(s) => s.code().unwrap_or(1),
        Err(_) => {
            if o.check {
                let _ = fs::remove_dir_all(&bridge_dir);
            }
            let _ = writeln!(err, "[mios-sync-theme] python3 not found");
            return 1;
        }
    };
    if rc != 0 {
        if o.check {
            let _ = fs::remove_dir_all(&bridge_dir);
        }
        return rc;
    }
    if o.check {
        for f in ["theme.json", "mios-theme.css"] {
            let _ = writeln!(out, "-- would write {}/{} --", out_dir.display(), f);
            // The bash path `cat`s the file under `set -e`: an engine that wrote nothing is a failure.
            let body = match fs::read(bridge_dir.join(f)) {
                Ok(b) => b,
                Err(e) => {
                    let _ = writeln!(err, "[mios-sync-theme] {}: {e}", bridge_dir.join(f).display());
                    let _ = fs::remove_dir_all(&bridge_dir);
                    return 1;
                }
            };
            let _ = out.write_all(&body);
        }
        let _ = fs::remove_dir_all(&bridge_dir);
    } else {
        for (path, mode) in [
            (out_dir.clone(), 0o755),
            (out_dir.join("theme.json"), 0o644),
            (out_dir.join("mios-theme.css"), 0o644),
        ] {
            if let Err(e) = chmod(&path, mode) {
                let _ = writeln!(err, "[mios-sync-theme] chmod {}: {e}", path.display());
                return 1;
            }
        }
        let _ = writeln!(
            out,
            "[mios-sync-theme] wrote {0}/theme.json + {0}/mios-theme.css",
            out_dir.display()
        );
    }
    if o.bridge_only {
        return 0;
    }

    // 2. every surface (failures degrade to a warning, as before).
    let render = lib.join("mios-theme-render");
    if render.is_file() {
        if o.check {
            let _ = py(&render, &["check"]);
        } else if !matches!(py(&render, &["render"]), Ok(s) if s.success()) {
            let _ = writeln!(
                err,
                "[mios-sync-theme] WARNING: surface projection reported errors"
            );
        }
    } else {
        let _ = writeln!(
            err,
            "[mios-sync-theme] note: mios-theme-render/python3 unavailable"
        );
    }

    // 3. optional HOME apply.
    if o.apply_home {
        let dotfiles = lib.join("mios-dotfiles");
        if dotfiles.is_file() {
            if o.check {
                let _ = py(&dotfiles, &["diff"]);
            } else if !matches!(py(&dotfiles, &["sync"]), Ok(s) if s.success()) {
                let _ = writeln!(err, "[mios-sync-theme] WARNING:");
            }
        } else {
            let _ = writeln!(
                err,
                "[mios-sync-theme] note: mios-dotfiles/python3 unavailable"
            );
        }
    }

    // 4. icon regeneration stays delegated to mios-generate-icons.
    if !o.check {
        let icons = lib.join("mios-generate-icons");
        if icons.is_file() {
            let python = std::env::var("MIOS_PYTHON").unwrap_or_else(|_| "python3".into());
            let ok = Command::new(python)
                .arg(&icons)
                .env("MIOS_THEME_JSON", out_dir.join("theme.json"))
                .stdin(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                let _ = writeln!(
                    err,
                    "[mios-sync-theme] WARNING: mios-generate-icons reported errors"
                );
            }
            let _ = Command::new("gtk-update-icon-cache")
                .args(["-f", "-t", "/usr/share/icons/MiOS"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        } else {
            let _ = writeln!(
                err,
                "[mios-sync-theme] note: mios-generate-icons/python3 unavailable"
            );
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn flags_select_global_refresh() {
        assert!(selects(&v(&["--apply-home"])));
        assert!(selects(&v(&["--bridge-only"])));
        assert!(!selects(&v(&["shell", "tmux"])));
        assert_eq!(
            parse(&v(&["--check", "--apply-home", "bogus"])),
            Opts {
                apply_home: true,
                check: true,
                bridge_only: false
            }
        );
    }

    #[test]
    fn scratch_dir_is_new_each_time_and_private() {
        let (a, b) = (scratch_dir().unwrap(), scratch_dir().unwrap());
        assert_ne!(a, b, "an existing directory is never adopted");
        assert!(a.is_dir() && b.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = fs::remove_dir_all(a);
        let _ = fs::remove_dir_all(b);
    }
}
