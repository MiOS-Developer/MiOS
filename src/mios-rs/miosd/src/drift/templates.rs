// AI-hint: Template conformance and verb template checks for miosd drift runner.
// AI-related: usr/share/mios/templates/, mios.toml [templates]

use super::{Check, DriftCtx, Verdict};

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

pub struct VerbBackendsCheck;
impl Check for VerbBackendsCheck {
    fn id(&self) -> &'static str {
        "check_verb_backends"
    }
    fn describe(&self) -> &'static str {
        "Assert verb backends exist and are executable"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict((|| {
            let policy = super::audit::ssot(ctx)?;
            let verbs = super::audit::at(&policy, "verbs")?
                .as_table()
                .ok_or("verbs must be a table")?;
            let backend = regex::Regex::new(r"\bmios-[a-z0-9-]+").map_err(|e| e.to_string())?;
            let mut errors = Vec::new();
            for (name, spec) in verbs {
                let command = spec.get("cmd").and_then(toml::Value::as_str).unwrap_or("");
                if name == "update" && command.is_empty() {
                    errors.push("verbs.update: cmd missing".into());
                }
                for hit in backend.find_iter(command) {
                    if !["usr/bin", "usr/libexec/mios"]
                        .iter()
                        .any(|base| ctx.root.join(base).join(hit.as_str()).is_file())
                    {
                        errors.push(format!("verbs.{name}: backend {} missing", hit.as_str()));
                    }
                }
            }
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
    use std::path::Path;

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
