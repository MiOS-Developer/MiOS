// AI-hint: Live-HOME apply/diff safety core, a byte-compatible port of the mios-dotfiles-render engine.
// AI-related: usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-dotfiles
//! The only dotfiles code path that mutates the operator's real files.
//!
//! Every refusal and status line keeps the exact
//! `[mios-dotfiles-render] <verb> <surface>: ...` wording that the
//! `mios-dotfiles` wrapper's `_LINE` regex parses. A destination is written
//! only when it is HOME-scoped, is not a symlink, and does not resolve outside
//! HOME through one; an existing file is copied RAW (bytes, mode, mtime) to a
//! timestamped `.mios-bak.` sibling before any overwrite. A symlink is never
//! followed out of HOME.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// Why a HOME apply target must not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetError(pub String);

/// The `[.apply.target]` sub-key for the running platform.
pub fn os_key() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

/// Backup infix timestamp, e.g. `20260717T104501Z` (UTC, filesystem-safe).
pub fn utc_stamp() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

fn expand_vars(raw: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let b: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != '$' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let (name, end) = if b.get(i + 1) == Some(&'{') {
            match b[i + 2..].iter().position(|c| *c == '}') {
                Some(p) => (b[i + 2..i + 2 + p].iter().collect::<String>(), i + 3 + p),
                None => (String::new(), i),
            }
        } else {
            let n: String = b[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .collect();
            let l = n.chars().count();
            (n, i + 1 + l)
        };
        match (name.is_empty(), env(&name)) {
            (false, Some(v)) => {
                out.push_str(&v);
                i = end;
            }
            // Unknown variable stays literal so the refusal below catches it.
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

/// Lexical `abspath`: absolute, `.`/`..` folded, no symlink resolution.
fn abspath(p: &Path) -> PathBuf {
    let base = if p.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    let mut out = base;
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `realpath` that tolerates a not-yet-existing tail: the longest existing
/// ancestor is canonicalised and the remainder appended.
fn realpath(p: &Path) -> PathBuf {
    let p = abspath(p);
    let mut tail = Vec::new();
    let mut cur = p.clone();
    loop {
        if let Ok(real) = fs::canonicalize(&cur) {
            return tail.iter().rev().fold(real, |a, t| a.join(t));
        }
        match (cur.file_name().map(|n| n.to_owned()), cur.parent()) {
            (Some(n), Some(par)) => {
                tail.push(n);
                cur = par.to_path_buf();
            }
            _ => return p,
        }
    }
}

/// Expand `~` and `$VAR`/`${VAR}`, then REFUSE if anything stayed unexpanded.
pub fn resolve_target(
    raw: &str,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf, TargetError> {
    let mut p = expand_vars(raw, env);
    if p == "~" || p.starts_with("~/") || p.starts_with("~\\") {
        p = format!("{}{}", home.display(), &p[1..]);
    }
    if p.starts_with('~') {
        return Err(TargetError(format!(
            "{raw:?}: leading ~ did not expand (no HOME/USERPROFILE?)"
        )));
    }
    if p.contains('%') || p.contains('$') {
        return Err(TargetError(format!(
            "{raw:?}: an environment variable did not expand -> {p:?}"
        )));
    }
    Ok(abspath(Path::new(&p)))
}

/// Why `dest` is unsafe to write, or `None` when it is safe.
pub fn unsafe_reason(dest: &Path, home: &Path) -> Option<String> {
    if fs::symlink_metadata(dest)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Some("destination is a symlink -- refusing (never written through)".into());
    }
    let home_logical = abspath(home);
    let home_real = realpath(&home_logical);
    if !abspath(dest).starts_with(&home_logical) {
        return Some(format!("resolves outside HOME ({})", dest.display()));
    }
    let real = realpath(dest);
    if !real.starts_with(&home_real) {
        return Some(format!(
            "resolves outside HOME via a symlink ({})",
            real.display()
        ));
    }
    None
}

/// Copy `dest` RAW (bytes, mode, mtime) to `<dest>.mios-bak.<stamp>`.
pub fn backup_raw(dest: &Path, stamp: &str) -> std::io::Result<PathBuf> {
    let mut name = dest.as_os_str().to_owned();
    name.push(format!(".mios-bak.{stamp}"));
    let bak = PathBuf::from(name);
    fs::copy(dest, &bak)?; // contents + permission bits
    let mtime = fs::metadata(dest)?.modified()?;
    fs::OpenOptions::new()
        .write(true)
        .open(&bak)?
        .set_modified(mtime)?;
    Ok(bak)
}

/// Apply (or, with `dry_run`, diff) one surface to its live-HOME target.
/// `render` receives the live file content (`None` when absent) and returns
/// the new content: whole-file for `template`, merged-onto-live for the
/// json/ini/ssh kinds. Returns the process exit contribution (0 or 2).
#[allow(clippy::too_many_arguments)]
pub fn apply_surface(
    name: &str,
    raw_target: Option<&str>,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    render: &dyn Fn(Option<&str>) -> Result<String, String>,
    dry_run: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let verb = if dry_run { "diff" } else { "apply" };
    let Some(raw) = raw_target.filter(|r| !r.is_empty()) else {
        let _ = writeln!(
            out,
            "[mios-dotfiles-render] {verb} {name}: no {} HOME target -- skipping",
            os_key()
        );
        return 0;
    };
    let dest = match resolve_target(raw, home, env) {
        Ok(d) => d,
        Err(TargetError(e)) => {
            let _ = writeln!(err, "[mios-dotfiles-render] {verb} {name}: REFUSED -- {e}");
            return 2;
        }
    };
    if let Some(reason) = unsafe_reason(&dest, home) {
        let _ = writeln!(
            err,
            "[mios-dotfiles-render] {verb} {name}: REFUSED -- {}: {reason}",
            dest.display()
        );
        return 2;
    }
    let current = if dest.is_file() {
        Some(String::from_utf8_lossy(&fs::read(&dest).unwrap_or_default()).into_owned())
    } else {
        None
    };
    let rendered = match render(current.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(err, "[mios-dotfiles-render] {verb} {name}: REFUSED -- {e}");
            return 2;
        }
    };
    if current.as_deref() == Some(rendered.as_str()) {
        let _ = writeln!(
            out,
            "[mios-dotfiles-render] {verb} {name}: up-to-date ({})",
            dest.display()
        );
        return 0;
    }
    if dry_run {
        let how = if current.is_none() {
            "create"
        } else {
            "update (existing backed up first)"
        };
        let _ = writeln!(
            out,
            "[mios-dotfiles-render] {verb} {name}: WOULD-write {} [{how}]",
            dest.display()
        );
        return 0;
    }
    if dest.exists() {
        match backup_raw(&dest, &utc_stamp()) {
            Ok(bak) => {
                let _ = writeln!(
                    out,
                    "[mios-dotfiles-render] apply {name}: backed up existing -> {}",
                    bak.display()
                );
            }
            Err(e) => {
                let _ = writeln!(
                    err,
                    "[mios-dotfiles-render] apply {name}: REFUSED -- backup failed: {e}"
                );
                return 2;
            }
        }
    }
    let written = dest
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|_| fs::write(&dest, rendered.as_bytes()));
    if let Err(e) = written {
        let _ = writeln!(
            err,
            "[mios-dotfiles-render] apply {name}: REFUSED -- write failed: {e}"
        );
        return 2;
    }
    let _ = writeln!(
        out,
        "[mios-dotfiles-render] apply {name}: wrote {}",
        dest.display()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn apply_surface_writes_with_backup_and_refuses_unsafe_targets() {
        let t = tempfile::tempdir().unwrap();
        let (h, outside) = (t.path().join("home"), t.path().join("outside"));
        fs::create_dir_all(&h).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("f"), "keep").unwrap();
        symlink(outside.join("f"), h.join("link")).unwrap();
        symlink(&outside, h.join("dir")).unwrap();
        let env = |k: &str| (k == "HOME").then(|| h.display().to_string());
        let run = |raw: &str, body: &str, dry: bool| {
            let (mut o, mut e) = (Vec::new(), Vec::new());
            let derive = |_: Option<&str>| Ok(body.to_string());
            let rc = apply_surface("s", Some(raw), &h, &env, &derive, dry, &mut o, &mut e);
            (
                rc,
                String::from_utf8(o).unwrap(),
                String::from_utf8(e).unwrap(),
            )
        };

        // Each row starts from the file the row above left.
        for (label, raw, body, dry, says, live, backups) in [
            (
                "dry run",
                "~/.cfg/a",
                "new",
                true,
                &["WOULD-write", "[create]"][..],
                None,
                0,
            ),
            (
                "first write",
                "$HOME/.cfg/a",
                "one",
                false,
                &[],
                Some("one"),
                0,
            ),
            (
                "overwrite",
                "~/.cfg/a",
                "two",
                false,
                &["backed up existing ->", "wrote"],
                Some("two"),
                1,
            ),
            (
                "same body",
                "~/.cfg/a",
                "two",
                false,
                &["up-to-date"],
                Some("two"),
                1,
            ),
        ] {
            let (rc, o, e) = run(raw, body, dry);
            assert_eq!(rc, 0, "{label}: {e}");
            assert!(says.iter().all(|s| o.contains(s)), "{label}: {o}");
            assert_eq!(
                fs::read_to_string(h.join(".cfg/a")).ok().as_deref(),
                live,
                "{label}"
            );
            let entries = fs::read_dir(h.join(".cfg")).into_iter().flatten();
            let baks = entries
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .contains(".mios-bak.")
                })
                .count();
            assert_eq!(baks, backups, "{label}: backups");
        }

        for (raw, why) in [
            ("~/link", "destination is a symlink"),
            ("~/dir/f", "resolves outside HOME via a symlink"),
            ("/etc/x", "resolves outside HOME ("),
            ("~/../outside/f", "resolves outside HOME ("),
            ("$NOPE/x", "did not expand"),
            ("~bob/x", "did not expand"),
        ] {
            let (rc, _, e) = run(raw, "pwn", false);
            assert_eq!(rc, 2, "{raw}");
            assert!(e.contains("REFUSED --") && e.contains(why), "{raw}: {e}");
            assert_eq!(
                fs::read_to_string(outside.join("f")).unwrap(),
                "keep",
                "{raw}"
            );
        }
    }
}
