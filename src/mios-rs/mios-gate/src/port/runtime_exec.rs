// AI-hint: Every Exec line in a shipped systemd unit that points into /usr/libexec/mios names an executable the tree has or the build compiles.
// AI-related: src/mios-rs/mios-gate/src/port/mod.rs, src/mios-rs/mios-gate/src/port/support.rs, usr/share/mios/mios.toml, usr/lib/systemd/system
use super::support::{at, linked_to_miosd, ssot, text_lossy, under, Check, Ctx};
use regex::Regex;
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const CHECKS: &[super::Named] = &[("exec-start-resolves", exec_start_resolves)];
pub const TOOLS: &[super::Tool] = &[];

const LIBEXEC: &str = "/usr/libexec/mios/";

/// Adds every unit, path unit and drop-in below `dir`, not following links to directories. Not
/// `support::walk`: that passes over unreadable directories and ones named like build output.
fn unit_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type()?.is_dir() {
            unit_files(&path, out)?;
        } else if [".service", ".path", ".conf"]
            .iter()
            .any(|s| name.ends_with(s))
            && !path.is_dir()
        {
            out.push(path);
        }
    }
    Ok(())
}

/// The number of libexec references in the units, and a finding for each that does not resolve.
fn scan(root: &Path, built: &BTreeSet<&str>) -> Result<(usize, Vec<String>), String> {
    let exec = Regex::new(&format!(
        r"^[\s\x1c-\x1f]*(Exec\w+)=[\s\x1c-\x1f]*[-+@!:]*({LIBEXEC}([^\s\x1c-\x1f]+))"
    ))
    .map_err(|e| e.to_string())?;
    let (mut count, mut bad) = (0, Vec::new());
    let mut units = Vec::new();
    let dir = root.join("usr/lib/systemd/system");
    if dir.exists() {
        unit_files(&dir, &mut units).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    units.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    for path in units {
        let rel = under(&path, root);
        let text = text_lossy(&path).map_err(|e| format!("{rel}: {e}"))?;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        for (index, line) in text.split('\n').enumerate() {
            let Some(found) = exec.captures(line) else {
                continue;
            };
            count += 1;
            let (_, [directive, target, name]) = found.extract();
            if built.contains(name) {
                continue;
            }
            let file = target.trim_start_matches('/');
            let at = format!("{rel}:{} {directive}={target}", index + 1);
            match root.join(file).metadata() {
                Err(_) if linked_to_miosd(root, &root.join(file)) => {}
                Err(_) => bad.push(format!(
                    "{at} dangling (no {file} and not in [unit_projection].built_libexec)"
                )),
                Ok(meta) if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 => {
                    bad.push(format!("{at} is not an executable file"));
                }
                Ok(_) => {}
            }
        }
    }
    Ok((count, bad))
}

fn exec_start_resolves(ctx: &Ctx) -> Check {
    let ssot = match ssot(&ctx.root) {
        Ok(ssot) => ssot,
        Err(why) => return Check::cannot_run(why),
    };
    let built = at(&ssot, "unit_projection.built_libexec")
        .and_then(toml::Value::as_array)
        .and_then(|names| {
            // Python's set() takes any scalar and refuses a nested array or table.
            let kept = names
                .iter()
                .filter(|n| n.is_str() || n.is_array() || n.is_table());
            kept.map(toml::Value::as_str).collect()
        });
    let Some(built) = built else {
        return Check::of(
            vec!["[unit_projection].built_libexec is missing from mios.toml -- the gate has no declared build set".into()],
            "",
        );
    };
    match scan(&ctx.root, &built) {
        Err(why) => Check::cannot_run(why),
        Ok((0, _)) => Check::of(
            vec![
                "no /usr/libexec/mios ExecStart reference found -- the gate has no subject".into(),
            ],
            "",
        ),
        Ok((count, bad)) => Check::of(
            bad,
            format!("{count} ExecStart reference(s) into /usr/libexec/mios resolve"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A tree declaring `built` as compiled, shipping libexec `ok` (0755) and `plain` (0644).
    fn tree(built: &str, units: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let put = |path: String, text: &str, mode: u32| {
            let path = tmp.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        };
        put(super::super::support::SSOT.into(), built, 0o644);
        put("usr/libexec/mios/ok".into(), "", 0o755);
        put("usr/libexec/mios/plain".into(), "", 0o644);
        for (name, text) in units {
            put(format!("usr/lib/systemd/system/{name}"), text, 0o644);
        }
        tmp
    }

    fn run(tree: &tempfile::TempDir) -> Check {
        exec_start_resolves(&Ctx {
            root: tree.path().into(),
            args: Vec::new(),
        })
    }

    const BUILT: &str = "[unit_projection]\nbuilt_libexec = [1, \"sub/built\"]\n";

    #[test]
    fn shipped_and_built_targets_resolve() {
        let check = run(&tree(
            BUILT,
            &[
                (
                    "a.service",
                    "[Service]\nExecStart=-/usr/libexec/mios/ok --x\n",
                ),
                ("b.path", "ExecStartPre=+/usr/libexec/mios/sub/built\n"),
            ],
        ));
        assert_eq!((check.findings, check.cannot_run), (vec![], None));
        assert_eq!(
            check.summary,
            "2 ExecStart reference(s) into /usr/libexec/mios resolve"
        );
    }

    #[test]
    fn dangling_and_non_executable_targets_are_found() {
        let check = run(&tree(
            BUILT,
            &[
                (
                    "a.service",
                    "[Service]\r\nExecStart=-/usr/libexec/mios/gone\r\n",
                ),
                (
                    "a.service.d/x.conf",
                    "ExecStop=@/usr/libexec/mios/plain now\n",
                ),
            ],
        ));
        assert_eq!(
            check.findings,
            [
                "usr/lib/systemd/system/a.service:2 ExecStart=/usr/libexec/mios/gone dangling (no usr/libexec/mios/gone and not in [unit_projection].built_libexec)",
                "usr/lib/systemd/system/a.service.d/x.conf:1 ExecStop=/usr/libexec/mios/plain is not an executable file",
            ]
        );
    }

    #[test]
    fn nothing_to_check_is_not_clean() {
        for undeclared in [
            "[unit_projection]\n",
            "[unit_projection]\nbuilt_libexec = [[]]\n",
        ] {
            assert_eq!(
                run(&tree(undeclared, &[])).findings,
                ["[unit_projection].built_libexec is missing from mios.toml -- the gate has no declared build set"]
            );
        }
        assert_eq!(
            run(&tree(BUILT, &[])).findings,
            ["no /usr/libexec/mios ExecStart reference found -- the gate has no subject"]
        );
        let unreadable = tree(BUILT, &[("a.service", "ExecStart=/usr/libexec/mios/ok\n")]);
        let link = unreadable.path().join("usr/lib/systemd/system/b.service");
        std::os::unix::fs::symlink("gone", link).unwrap();
        assert!(run(&unreadable).cannot_run.is_some());
    }
}
