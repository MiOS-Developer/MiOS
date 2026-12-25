// AI-hint: Every Exec line in a shipped systemd unit that points into /usr/libexec/mios names an executable the tree has or the build compiles.
// AI-related: src/mios-rs/mios-gate/src/port/mod.rs, src/mios-rs/mios-gate/src/port/support.rs, usr/share/mios/mios.toml, usr/lib/systemd/system
use super::support::{at, linked_to_program, ssot, text_lossy, under, Check, Ctx};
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
                Err(_) if linked_to_program(root, &root.join(file)) => {}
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
    use super::super::runtime_units::tests::{judge, plant};
    use super::super::support::SSOT;
    use super::*;

    #[test]
    fn every_exec_target_exists_or_is_built() {
        const BUILT: &str = "[unit_projection]\nbuilt_libexec = [1, \"sub/built\"]\n";
        let undeclared = "[unit_projection].built_libexec is missing from mios.toml -- the gate has no declared build set";
        // Case, mios.toml (none when empty), units, outcome.
        type Row<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], &'a str);
        let rows: &[Row] = &[
            (
                "shipped, built and linked targets resolve",
                BUILT,
                &[
                    ("a.service", "[Service]\nExecStart=-/usr/libexec/mios/ok --x\nExecStart=/usr/bin/gone\n"),
                    ("b.path", "ExecStartPre=+/usr/libexec/mios/sub/built\n"),
                    ("c.service", "ExecStart=/usr/libexec/mios/linked\n"),
                    ("notes.txt", "ExecStart=/usr/libexec/mios/gone\n"),
                ],
                "clean: 3 ExecStart reference(s) into /usr/libexec/mios resolve",
            ),
            (
                "a built target that is not declared",
                "[unit_projection]\nbuilt_libexec = []\n",
                &[("a.service", "ExecStart=/usr/libexec/mios/sub/built\n")],
                "usr/lib/systemd/system/a.service:1 ExecStart=/usr/libexec/mios/sub/built dangling (no usr/libexec/mios/sub/built and not in [unit_projection].built_libexec)",
            ),
            (
                "a target that is gone, one in a drop-in that is no program",
                BUILT,
                &[
                    ("a.service", "[Service]\r\nExecStart=-/usr/libexec/mios/gone\r\n"),
                    ("a.service.d/x.conf", "ExecStop=@/usr/libexec/mios/plain now\n"),
                ],
                "usr/lib/systemd/system/a.service:2 ExecStart=/usr/libexec/mios/gone dangling (no usr/libexec/mios/gone and not in [unit_projection].built_libexec)\nusr/lib/systemd/system/a.service.d/x.conf:1 ExecStop=/usr/libexec/mios/plain is not an executable file",
            ),
            (
                "a target that is gone, in a drop-in",
                BUILT,
                &[("a.service.d/x.conf", "[Service]\nExecStartPost=@/usr/libexec/mios/gone\n")],
                "usr/lib/systemd/system/a.service.d/x.conf:2 ExecStartPost=/usr/libexec/mios/gone dangling (no usr/libexec/mios/gone and not in [unit_projection].built_libexec)",
            ),
            (
                "a link to miosd under a name it does not answer to",
                BUILT,
                &[("a.service", "ExecStart=/usr/libexec/mios/stray\n")],
                "usr/lib/systemd/system/a.service:1 ExecStart=/usr/libexec/mios/stray dangling (no usr/libexec/mios/stray and not in [unit_projection].built_libexec)",
            ),
            (
                "a directory",
                BUILT,
                &[("a.service", "ExecStart=/usr/libexec/mios/sub\n")],
                "usr/lib/systemd/system/a.service:1 ExecStart=/usr/libexec/mios/sub is not an executable file",
            ),
            ("no build set", "[unit_projection]\n", &[("a.service", "ExecStart=/usr/libexec/mios/ok\n")], undeclared),
            ("a nested build set", "[unit_projection]\nbuilt_libexec = [[]]\n", &[], undeclared),
            ("no reference", BUILT, &[], "no /usr/libexec/mios ExecStart reference found -- the gate has no subject"),
            (
                "a unit that cannot be read",
                BUILT,
                &[("a.service", "ExecStart=/usr/libexec/mios/ok\n"), ("b.service", "-> gone")],
                "cannot run: usr/lib/systemd/system/b.service: *",
            ),
            ("no SSOT", "", &[("a.service", "ExecStart=/usr/libexec/mios/ok\n")], "cannot run: ROOT/usr/share/mios/mios.toml: *"),
        ];
        judge(rows.iter().map(|(case, ssot, units, want)| {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().to_owned();
            if !ssot.is_empty() {
                plant(&root, SSOT, ssot);
            }
            let tools = "src/mios-rs/mios-runtime/src/port/x.rs";
            plant(&root, tools, "&[(\"linked\", main)]\n");
            for (name, body, mode) in [
                ("ok", "", 0o755),
                ("plain", "", 0o644),
                ("sub/other", "", 0o755),
                ("linked", "-> ../../bin/miosd", 0),
                ("stray", "-> ../../bin/miosd", 0),
            ] {
                let rel = format!("usr/libexec/mios/{name}");
                plant(&root, &rel, body);
                if mode != 0 {
                    let mode = std::fs::Permissions::from_mode(mode);
                    std::fs::set_permissions(root.join(rel), mode).unwrap();
                }
            }
            for (unit, body) in *units {
                plant(&root, &format!("usr/lib/systemd/system/{unit}"), body);
            }
            let args = Vec::new();
            let check = exec_start_resolves(&Ctx {
                root: root.clone(),
                args,
            });
            (*case, root, check, *want)
        }));
    }
}
