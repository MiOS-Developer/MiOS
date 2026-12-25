// AI-hint: Native Law 3 (BOUND-IMAGES) check shared by `miosd postcheck` and the drift gate; replaces the 99-postcheck.sh bash copy.
// AI-related: automation/99-postcheck.sh, automation/98-drift-checks.sh, usr/share/mios/mios.toml

use super::audit::{self, strings};
use super::{Check, DriftCtx, Verdict};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Every `*.container` under `dir`, at any depth and through linked directories.
/// One that cannot be listed is an error, not an empty answer.
fn quadlets(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        if path.is_dir() {
            // A link back up would only list the same units again.
            let real = path.canonicalize().map_err(failed)?;
            if !dir.canonicalize().map_err(failed)?.starts_with(real) {
                out.extend(quadlets(&path)?);
            }
        } else if path.extension().is_some_and(|x| x == "container") {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// Why the binding `name` binds nothing, if so. The build makes each one a link
/// to its Quadlet's installed path, which starts at the image root.
fn unbound(root: &Path, name: &str) -> Option<&'static str> {
    let link = root.join(BINDINGS).join(name);
    if link.symlink_metadata().is_err() {
        return Some("no symlink");
    }
    let Ok(target) = fs::read_link(&link) else {
        return Some("not a symlink");
    };
    let target = match target.strip_prefix("/") {
        Ok(installed) => root.join(installed),
        Err(_) => root.join(BINDINGS).join(target),
    };
    (!target.is_file()).then_some("broken symlink")
}

const BINDINGS: &str = "usr/lib/bootc/bound-images.d";

pub struct BoundImagesCheck;
impl Check for BoundImagesCheck {
    fn id(&self) -> &'static str {
        "check_bound_images"
    }
    fn describe(&self) -> &'static str {
        "Assert every Quadlet has a bound-images.d/ symlink and no binding is stale (Law 3)"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let policy = audit::ssot(ctx)?;
            let tokens = strings(&policy, "build.bake.firstboot_tokens").unwrap_or_default();
            let mut errors = Vec::new();
            let mut seen = HashSet::new();
            let mut count = 0;
            for dir in ["etc/containers/systemd", "usr/share/containers/systemd"] {
                let dir = ctx.root.join(dir);
                if !dir.exists() {
                    continue;
                }
                for quadlet in quadlets(&dir)? {
                    count += 1;
                    let base = quadlet
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    seen.insert(base.clone());
                    let Some(fault) = unbound(&ctx.root, &base) else {
                        continue;
                    };
                    let body = fs::read_to_string(&quadlet)
                        .map_err(|e| format!("{}: {e}", quadlet.display()))?;
                    let image = body
                        .lines()
                        .find_map(|l| l.strip_prefix("Image="))
                        .unwrap_or("");
                    if tokens
                        .iter()
                        .any(|t| !t.is_empty() && image.contains(t.as_str()))
                    {
                        continue;
                    }
                    errors.push(format!("{base}: {fault} in {BINDINGS}/"));
                }
            }
            let failed = |e: std::io::Error| format!("{BINDINGS}: {e}");
            let mut stale = Vec::new();
            for entry in fs::read_dir(ctx.root.join(BINDINGS)).map_err(failed)? {
                let name = entry.map_err(failed)?.file_name();
                let name = name.to_string_lossy().into_owned();
                if name.ends_with(".container") && !seen.contains(&name) {
                    stale.push(format!(
                        "{name}: stale binding in {BINDINGS}/ (no source Quadlet)"
                    ));
                }
            }
            stale.sort();
            errors.extend(stale);
            audit::finish(count, errors, "Bound-image coverage")
        })())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::laws::table::{run, Edit::*, SSOT};
    use super::*;

    const A: &str = "usr/lib/bootc/bound-images.d/a.container";
    const LATE: &str = "usr/share/containers/systemd/users/late.container";

    #[test]
    fn every_quadlet_is_bound_and_every_binding_has_one() {
        let base = [
            Put(SSOT, "[build.bake]\nfirstboot_tokens = [\"late\", \"\"]\n"),
            Put(
                "usr/share/containers/systemd/a.container",
                "[Container]\nImage=x\n",
            ),
            Put(LATE, "[Container]\nImage=host/late:1\n"),
            Link(A, "/usr/share/containers/systemd/a.container"),
            Put("usr/lib/bootc/bound-images.d/.gitkeep", ""),
        ];
        run(&[(&BoundImagesCheck, &base, &[
            ("bound, and pulled at first boot", &[], Ok("Bound-image coverage: 2 subject")),
            ("etc unit through a relative link", &[Put("etc/containers/systemd/e.container", ""), Link("usr/lib/bootc/bound-images.d/e.container", "../../../../etc/containers/systemd/e.container")], Ok("3 subject")),
            ("no symlink", &[Gone(A)], Err(&["a.container: no symlink in usr/lib/bootc/bound-images.d/"])),
            ("no symlink for a nested unit", &[Sub(LATE, "late:1", "x")], Err(&["late.container: no symlink"])),
            ("no symlink for a unit in a linked directory", &[Put("opt/units/far.container", "[Container]\nImage=x\n"), Link("etc/containers/systemd/linked", "../../../opt/units"), Link("etc/containers/systemd/loop", ".")], Err(&["far.container: no symlink"])),
            ("broken symlink", &[Gone(A), Link(A, "/usr/share/containers/systemd/gone.container")], Err(&["a.container: broken symlink in"])),
            ("a copy is no binding", &[Gone(A), Put(A, "")], Err(&["a.container: not a symlink in"])),
            ("stale binding", &[Link("usr/lib/bootc/bound-images.d/old.container", "x")], Err(&["old.container: stale binding in usr/lib/bootc/bound-images.d/ (no source Quadlet)"])),
            ("unit that is not text", &[Bytes(LATE, b"\xff")], Err(&["users/late.container: "])),
            ("no Quadlets", &[Gone("usr/share/containers"), Gone(A)], Err(&["no subjects examined"])),
            ("no bindings directory", &[Sub("usr/share/containers/systemd/a.container", "=x", "=late"), Gone("usr/lib/bootc")], Err(&["usr/lib/bootc/bound-images.d: No such file"])),
            ("no SSOT", &[Gone(SSOT)], Err(&["mios.toml: No such file"])),
        ])]);
    }
}
