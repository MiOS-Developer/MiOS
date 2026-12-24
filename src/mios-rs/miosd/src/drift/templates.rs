// AI-hint: Template conformance and verb template checks for miosd drift runner.
// AI-related: usr/share/mios/templates/, mios.toml [templates]

use super::{Check, DriftCtx, Verdict};
use std::cell::OnceCell;
use std::collections::{BTreeSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};

pub struct TemplateConformanceCheck;
impl Check for TemplateConformanceCheck {
    fn id(&self) -> &'static str {
        "check_template_conformance"
    }
    fn describe(&self) -> &'static str {
        "Assert file template conformance per Law 14 (ONE-TEMPLATE-PER-TYPE)"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-template-conform", &[])
    }
}

pub struct VerbTemplatesCheck;
impl Check for VerbTemplatesCheck {
    fn id(&self) -> &'static str {
        "check_verb_templates"
    }
    fn describe(&self) -> &'static str {
        "Assert verb templates match SSOT definitions"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict((|| {
            let policy = super::audit::ssot(ctx)?;
            let verbs = super::audit::at(&policy, "verbs")?
                .as_table()
                .ok_or("verbs must be a table")?;
            let placeholder = regex::Regex::new(r"^\{[a-zA-Z_]\w*(?:[=?!*][^}]*)?\}")
                .map_err(|e| e.to_string())?;
            let mut count = 0;
            let mut errors = Vec::new();
            for (name, spec) in verbs {
                for field in [
                    "cmd",
                    "cmd_args",
                    "cmd_positioned",
                    "cmd_pixel",
                    "cmd_resize",
                ] {
                    let Some(template) = spec.get(field).and_then(toml::Value::as_str) else {
                        continue;
                    };
                    count += 1;
                    if template.matches('{').count() != template.matches('}').count() {
                        errors.push(format!("verbs.{name}.{field}: mismatched braces"));
                        continue;
                    }
                    let mut tail = template;
                    while let Some(start) = tail.find('{') {
                        let rest = &tail[start..];
                        let Some(hit) = placeholder.find(rest) else {
                            errors.push(format!(
                                "verbs.{name}.{field}: malformed placeholder at byte {}",
                                template.len() - tail.len() + start
                            ));
                            break;
                        };
                        tail = &rest[hit.end()..];
                    }
                }
            }
            super::audit::finish(count, errors, "verb command placeholder grammar")
        })())
    }
}

/// What an image path names once every link is followed inside the image root.
enum Resolved {
    Present(PathBuf),
    /// Not in the tree, but exactly a destination the native build installs.
    Declared,
    Absent,
}

/// Components of an image path or link target. An absolute path that already
/// carries the checkout root is read as the image path below it.
fn image_parts(root: &Path, text: &str) -> Result<(bool, Vec<String>), String> {
    if text.chars().any(|c| c < ' ') {
        return Err("control character in rooted path".into());
    }
    let root = root.to_string_lossy();
    let root = root.trim_end_matches('/');
    let text = text
        .strip_prefix(root)
        .filter(|rest| !root.is_empty() && (rest.is_empty() || rest.starts_with('/')))
        .unwrap_or(text);
    let parts = text
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .map(str::to_owned)
        .collect();
    Ok((text.starts_with('/'), parts))
}

/// Follows links as the booted image would: an absolute target restarts at the
/// checkout root, so a link never reaches a file of the machine running this.
fn resolve_in_image(
    root: &Path,
    path: &str,
    declared: &BTreeSet<String>,
) -> Result<Resolved, String> {
    let join = |parts: &[String]| parts.iter().fold(root.to_path_buf(), |p, c| p.join(c));
    let mut pending = VecDeque::from(image_parts(root, path)?.1);
    let mut parts: Vec<String> = Vec::new();
    let mut followed = 0;
    while let Some(part) = pending.pop_front() {
        if part == ".." {
            if parts.pop().is_none() {
                return Err("symlink target escapes the checkout root".into());
            }
            continue;
        }
        parts.push(part);
        let here = join(&parts);
        let kind = match here.symlink_metadata() {
            Ok(meta) => meta.file_type(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                parts.extend(pending);
                let image_path = format!("/{}", parts.join("/"));
                return Ok(if declared.contains(&image_path) {
                    Resolved::Declared
                } else {
                    Resolved::Absent
                });
            }
            Err(e) => return Err(format!("{}: {e}", here.display())),
        };
        if kind.is_symlink() {
            followed += 1;
            if followed > 40 {
                return Err("symlink cycle or excessive indirection".into());
            }
            let target =
                std::fs::read_link(&here).map_err(|e| format!("{}: {e}", here.display()))?;
            let (absolute, target) = image_parts(root, &target.to_string_lossy())?;
            for part in target.into_iter().rev() {
                pending.push_front(part);
            }
            if absolute {
                parts.clear();
            } else {
                parts.pop();
            }
        } else if !pending.is_empty() && !kind.is_dir() {
            return Err(format!("{}: not a directory", here.display()));
        }
    }
    Ok(Resolved::Present(join(&parts)))
}

/// Every Linux path the native build installs. A tree without a native
/// catalog installs none; a catalog that cannot be planned is an error.
fn native_destinations(root: &Path, policy: &toml::Value) -> Result<BTreeSet<String>, String> {
    if super::audit::at(policy, "build.native").is_err() {
        return Ok(BTreeSet::new());
    }
    let mut paths = BTreeSet::new();
    for target in mios_build::native_target_plan(root, "linux")? {
        let mut directories = target.compat_dirs;
        directories.push(target.install_dir);
        if target.expose_bin {
            directories.push("/usr/bin".into());
        }
        for directory in directories {
            for name in std::iter::once(&target.binary).chain(&target.named_aliases) {
                paths.insert(format!("{directory}/{name}"));
            }
        }
    }
    Ok(paths)
}

/// `declared` is asked only when no candidate is in the tree: planning the
/// native catalog runs the Cargo metadata query.
fn backend_exists<'a>(
    root: &Path,
    token: &str,
    declared: impl FnOnce() -> Result<&'a BTreeSet<String>, String>,
) -> Result<bool, String> {
    let candidates = if token.starts_with('/') {
        vec![token.to_owned()]
    } else {
        vec![
            format!("/usr/libexec/mios/{token}"),
            format!("/usr/bin/{token}"),
        ]
    };
    for path in &candidates {
        if let Resolved::Present(file) = resolve_in_image(root, path, &BTreeSet::new())? {
            if file.is_file() {
                std::fs::File::open(&file)
                    .and_then(|mut f| f.read(&mut [0; 1]))
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                return Ok(true);
            }
        }
    }
    let declared = declared()?;
    for path in &candidates {
        if let Resolved::Declared = resolve_in_image(root, path, declared)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn backend_errors(
    root: &Path,
    verbs: &toml::Table,
    destinations: impl Fn() -> Result<BTreeSet<String>, String>,
) -> Result<Vec<String>, String> {
    // A backend named with a directory is looked up there and nowhere else.
    let backend = regex::Regex::new(r"(?:/[A-Za-z0-9_./-]+/)?\bmios-[a-z0-9-]+")
        .map_err(|e| e.to_string())?;
    let planned = OnceCell::new();
    let mut errors = Vec::new();
    for (name, spec) in verbs {
        let command = spec.get("cmd").and_then(toml::Value::as_str).unwrap_or("");
        if name == "update" && command.is_empty() {
            errors.push("verbs.update: cmd missing".into());
        }
        let tokens: BTreeSet<&str> = backend.find_iter(command).map(|m| m.as_str()).collect();
        for token in tokens {
            let declared = || {
                planned
                    .get_or_init(&destinations)
                    .as_ref()
                    .map_err(Clone::clone)
            };
            match backend_exists(root, token, declared) {
                Ok(true) => {}
                Ok(false) => errors.push(format!("verbs.{name}: backend {token} missing")),
                Err(e) => errors.push(format!(
                    "verbs.{name}: backend {token} cannot be verified: {e}"
                )),
            }
        }
    }
    Ok(errors)
}

pub struct VerbBackendsCheck;
impl Check for VerbBackendsCheck {
    fn id(&self) -> &'static str {
        "check_verb_backends"
    }
    fn describe(&self) -> &'static str {
        "Assert verb backends are in the tree or installed by the native build"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict((|| {
            let policy = super::audit::ssot(ctx)?;
            let verbs = super::audit::at(&policy, "verbs")?
                .as_table()
                .ok_or("verbs must be a table")?;
            let root = std::path::absolute(&ctx.root).map_err(|e| e.to_string())?;
            let errors = backend_errors(&root, verbs, || native_destinations(&root, &policy))?;
            super::audit::finish(verbs.len(), errors, "declared verb backend existence")
        })())
    }
}

#[cfg(test)]
mod tests {
    // Test code: unwrap() is the intended failure mode -- a panic here IS the
    // assertion. Scoped to this module so production unwraps stay lint errors.
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn run(check: &dyn Check, root: &Path) -> Verdict {
        check.run(&DriftCtx::new(root.into(), false))
    }

    fn fails_with(check: &dyn Check, root: &Path, needle: &str) -> bool {
        matches!(run(check, root), Verdict::Fail(ref text) if text.contains(needle))
    }

    fn ssot(root: &Path, body: &str) {
        put(root, "usr/share/mios/mios.toml", body);
    }

    #[test]
    fn verb_templates_pass_well_formed_and_fail_each_planted_defect() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let good = "[verbs.open]\ncmd = 'mios-open {target} {mode=view} {force?}'\n\
                    cmd_positioned = 'mios-open {target} --at {x} {y}'\n\
                    [verbs.list]\ncmd = 'mios-list'\n";
        ssot(root, good);
        let verdict = run(&VerbTemplatesCheck, root);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("3 subject")),
            "{verdict:?}"
        );

        ssot(root, "[verbs.open]\ncmd = 'mios-open {target'\n");
        assert!(fails_with(
            &VerbTemplatesCheck,
            root,
            "verbs.open.cmd: mismatched braces"
        ));

        ssot(root, "[verbs.open]\ncmd_resize = 'mios-open {9lives}'\n");
        assert!(fails_with(
            &VerbTemplatesCheck,
            root,
            "verbs.open.cmd_resize: malformed placeholder at byte 10"
        ));

        // A defect in a later placeholder is still found after a good one.
        ssot(root, "[verbs.open]\ncmd_args = '{a} {b c}'\n");
        assert!(fails_with(
            &VerbTemplatesCheck,
            root,
            "verbs.open.cmd_args: malformed placeholder at byte 4"
        ));

        // No template fields at all: nothing examined is not a pass.
        ssot(root, "[verbs.open]\nsig = 'open(x)'\n");
        assert!(fails_with(
            &VerbTemplatesCheck,
            root,
            "no subjects examined"
        ));
        ssot(root, "[ports]\n");
        assert!(fails_with(
            &VerbTemplatesCheck,
            root,
            "SSOT verbs is missing"
        ));
        let empty = tempfile::tempdir().unwrap();
        assert!(!matches!(
            run(&VerbTemplatesCheck, empty.path()),
            Verdict::Pass(_)
        ));
    }

    #[test]
    fn verb_backends_pass_when_present_and_fail_when_planted_missing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        ssot(
            root,
            "[verbs.update]\ncmd = 'mios-update --now'\n\
             [verbs.logs]\ncmd = 'mios-log-tail {unit} | mios-pager'\n\
             [verbs.plain]\ncmd = 'true'\n",
        );
        put(root, "usr/bin/mios-update", "#!/bin/sh\n");
        put(root, "usr/libexec/mios/mios-log-tail", "#!/bin/sh\n");
        put(root, "usr/bin/mios-pager", "#!/bin/sh\n");
        let verdict = run(&VerbBackendsCheck, root);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("3 subject")),
            "{verdict:?}"
        );

        std::fs::remove_file(root.join("usr/bin/mios-pager")).unwrap();
        assert!(fails_with(
            &VerbBackendsCheck,
            root,
            "verbs.logs: backend mios-pager missing"
        ));
        // A directory named like the backend is not a backend.
        std::fs::create_dir_all(root.join("usr/bin/mios-pager")).unwrap();
        assert!(fails_with(
            &VerbBackendsCheck,
            root,
            "verbs.logs: backend mios-pager missing"
        ));

        ssot(root, "[verbs.update]\nsig = 'update()'\n");
        assert!(fails_with(
            &VerbBackendsCheck,
            root,
            "verbs.update: cmd missing"
        ));
        ssot(root, "[verbs]\n");
        assert!(fails_with(&VerbBackendsCheck, root, "no subjects examined"));
    }

    #[test]
    fn verb_backend_with_a_directory_is_looked_up_only_there() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        ssot(root, "[verbs.a]\ncmd = '/usr/lib/mios/mios-tool {x}'\n");
        put(root, "usr/bin/mios-tool", "#!/bin/sh\n");
        assert!(fails_with(
            &VerbBackendsCheck,
            root,
            "verbs.a: backend /usr/lib/mios/mios-tool missing"
        ));
        put(root, "usr/lib/mios/mios-tool", "#!/bin/sh\n");
        std::fs::remove_file(root.join("usr/bin/mios-tool")).unwrap();
        let verdict = run(&VerbBackendsCheck, root);
        assert!(matches!(verdict, Verdict::Pass(_)), "{verdict:?}");
    }

    #[cfg(unix)]
    #[test]
    fn verb_backend_links_resolve_inside_the_image() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        ssot(root, "[verbs.a]\ncmd = 'mios-tool'\n");
        put(root, "usr/lib/mios/tool", "#!/bin/sh\n");
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        let link = root.join("usr/bin/mios-tool");
        let relink = |target: &str| {
            let _ = std::fs::remove_file(&link);
            symlink(target, &link).unwrap();
            run(&VerbBackendsCheck, root)
        };
        for good in ["/usr/lib/mios/tool", "../lib/mios/tool"] {
            let verdict = relink(good);
            assert!(matches!(verdict, Verdict::Pass(_)), "{good}: {verdict:?}");
        }
        for (bad, reason) in [
            // On the machine running the check, never in the image.
            ("/proc/self/status", "backend mios-tool missing"),
            ("../../../x", "symlink target escapes the checkout root"),
            ("mios-tool", "symlink cycle"),
            ("../lib/mios/tool/x", "not a directory"),
        ] {
            let verdict = relink(bad);
            assert!(
                matches!(verdict, Verdict::Fail(ref t) if t.contains(reason)),
                "{bad}: {verdict:?}"
            );
        }
    }

    #[test]
    fn verb_backend_may_be_a_native_destination_not_yet_built() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let verbs: toml::Table = "[a]\ncmd = '/usr/libexec/mios/mios-svc'\n\
             [b]\ncmd = 'mios-svc'\n[c]\ncmd = '/usr/bin/mios-svc'\n"
            .parse()
            .unwrap();
        let plan = || Ok(BTreeSet::from(["/usr/libexec/mios/mios-svc".to_owned()]));
        assert_eq!(
            backend_errors(root, &verbs, plan).unwrap(),
            ["verbs.c: backend /usr/bin/mios-svc missing"]
        );
        // A directory squatting on the destination is not the built program.
        std::fs::create_dir_all(root.join("usr/libexec/mios/mios-svc")).unwrap();
        assert_eq!(backend_errors(root, &verbs, plan).unwrap().len(), 3);

        // A catalog that cannot be planned is never read as "nothing declared".
        ssot(
            root,
            "[build.native]\nworkspaces = []\n[verbs.a]\ncmd = 'mios-other'\n",
        );
        assert!(fails_with(
            &VerbBackendsCheck,
            root,
            "backend mios-other cannot be verified"
        ));
    }

    /// Every kind of destination the shipped catalog declares: the install
    /// directory, a compatibility directory, the /usr/bin link and an alias.
    #[test]
    fn native_destinations_cover_each_declared_directory_and_alias() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap();
        let policy = super::super::audit::ssot(&DriftCtx::new(root.into(), false)).unwrap();
        let paths = native_destinations(root, &policy).unwrap();
        for expected in [
            "/usr/libexec/mios/mios-inputd",
            "/usr/bin/mios-inputd",
            "/usr/bin/miosd",
            "/usr/libexec/mios/miosd",
            "/usr/libexec/mios/mios-build-status",
        ] {
            assert!(paths.contains(expected), "{expected}");
        }
        // Not exposed, and Windows-only.
        assert!(!paths.contains("/usr/bin/mios-agent-relay"));
        assert!(!paths.contains("/usr/bin/mios-pc-control"));
    }

    /// `mios-template-conform` is a native tool. A stand-in at the checkout
    /// path the resolver tries for the fixture root accepts only
    /// `--root <root>`, records that it ran, and fails when a planted
    /// non-conforming file exists -- the tool's exit contract.
    #[cfg(unix)]
    #[test]
    fn template_conformance_maps_native_exit_both_ways() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let rel = "tools/native/target/release/mios-template-conform";
        put(
            root,
            rel,
            "#!/bin/sh\n\
             if [ \"$#\" -ne 2 ] || [ \"$1\" != --root ]; then echo \"unexpected arguments: $*\" >&2; exit 64; fi\n\
             : > \"$2/.fake-ran\"\n\
             if [ -e \"$2/nonconforming\" ]; then echo 'nonconforming: no template header'; exit 1; fi\n\
             echo 'conform: 1 file(s) checked'\n",
        );
        std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(0o755)).unwrap();
        let verdict = run(&TemplateConformanceCheck, root);
        assert!(
            root.join(".fake-ran").exists(),
            "fixture tool shadowed (MIOS_TEMPLATE_CONFORM_BIN / MIOS_NATIVE_BIN_DIR or a built tool?): {verdict:?}"
        );
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("1 file(s) checked")),
            "{verdict:?}"
        );
        put(root, "nonconforming", "x\n");
        assert!(fails_with(
            &TemplateConformanceCheck,
            root,
            "no template header"
        ));
    }
}
