// AI-hint: Native Law 3 (BOUND-IMAGES) check shared by `miosd postcheck` and the drift gate; replaces the 99-postcheck.sh bash copy.
// AI-related: automation/99-postcheck.sh, automation/98-drift-checks.sh, usr/share/mios/mios.toml [build.bake].firstboot_tokens

use super::audit::{self, strings};
use super::{Check, DriftCtx, Verdict};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// `*.container` names directly under `dir` or one directory below it
/// (the `"$d"/*.container "$d"/*/*.container` glob of the old bash copy).
fn quadlets(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Ok(sub) = fs::read_dir(&p) {
                out.extend(sub.flatten().map(|s| s.path()).filter(|s| is_container(s)));
            }
        } else if is_container(&p) {
            out.push(p);
        }
    }
    out.sort();
    out
}

fn is_container(p: &Path) -> bool {
    p.is_file() && p.extension().is_some_and(|x| x == "container")
}

pub struct BoundImagesCheck;
impl Check for BoundImagesCheck {
    fn id(&self) -> &'static str {
        "check_bound_images"
    }
    fn describe(&self) -> &'static str {
        "Assert every Quadlet has a bound-images.d/ symlink and no binding is stale (Law 3)"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        let bind = ctx.root.join("usr/lib/bootc/bound-images.d");
        if !bind.is_dir() {
            return Verdict::Skip("usr/lib/bootc/bound-images.d not present".into());
        }
        audit::verdict((|| {
            let policy = audit::ssot(ctx)?;
            let tokens = strings(&policy, "build.bake.firstboot_tokens").unwrap_or_default();
            let mut errors = Vec::new();
            let mut seen = HashSet::new();
            let mut count = 0;
            for d in ["etc/containers/systemd", "usr/share/containers/systemd"] {
                for f in quadlets(&ctx.root.join(d)) {
                    count += 1;
                    let base = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    seen.insert(base.clone());
                    if bind.join(&base).symlink_metadata().is_ok() {
                        continue;
                    }
                    let body = fs::read_to_string(&f).unwrap_or_default();
                    let image = body
                        .lines()
                        .find_map(|l| l.strip_prefix("Image="))
                        .unwrap_or("");
                    if tokens.iter().any(|t| !t.is_empty() && image.contains(t.as_str())) {
                        continue;
                    }
                    errors.push(format!("{base}: no symlink in usr/lib/bootc/bound-images.d/"));
                }
            }
            if let Ok(rd) = fs::read_dir(&bind) {
                let mut stale: Vec<String> = rd
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.ends_with(".container") && !seen.contains(n))
                    .collect();
                stale.sort();
                errors.extend(stale.into_iter().map(|n| {
                    format!("{n}: stale binding in usr/lib/bootc/bound-images.d/ (no source Quadlet)")
                }));
            }
            audit::finish(count, errors, "Bound-image coverage")
        })())
    }
}
