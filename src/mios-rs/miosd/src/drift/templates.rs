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

/// Whether a `{placeholder}` sits inside shell quotes.
fn quoted_placeholder(template: &str, placeholder: &regex::Regex) -> bool {
    let (mut quote, mut chars) = (None, template.char_indices());
    while let Some((at, c)) = chars.next() {
        match quote {
            _ if c == '\\' && quote != Some('\'') => {
                chars.next();
            }
            Some(_) if placeholder.is_match(&template[at..]) => return true,
            Some(open) if c == open => quote = None,
            None if c == '\'' || c == '"' => quote = Some(c),
            _ => {}
        }
    }
    false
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
                    let Some(value) = spec.get(field) else {
                        continue;
                    };
                    count += 1;
                    let Some(template) = value.as_str() else {
                        errors.push(format!("verbs.{name}.{field}: not a string"));
                        continue;
                    };
                    if template.matches('{').count() != template.matches('}').count() {
                        errors.push(format!("verbs.{name}.{field}: mismatched braces"));
                        continue;
                    }
                    let (mut tail, before) = (template, errors.len());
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
                    if errors.len() == before && quoted_placeholder(template, &placeholder) {
                        errors.push(format!(
                            "verbs.{name}.{field}: quotes a placeholder; the renderer quotes values itself, so the two cancel out and the value runs as shell"
                        ));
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

#[cfg(all(test, unix))]
mod tests {
    // Test code: unwrap() is the intended failure mode -- a panic here IS the
    // assertion. Scoped to this module so production unwraps stay lint errors.
    #![allow(clippy::unwrap_used)]

    use super::super::modules::table::*;
    use super::*;

    const TOML: &str = "usr/share/mios/mios.toml";
    const SH: &str = "#!/bin/sh\n";

    fn ssot(body: impl AsRef<[u8]>) -> Plant {
        file(TOML, body)
    }

    /// The backend lookup against a stated set of native destinations, so a row
    /// does not depend on what the shipped catalog installs.
    struct PlannedBackends(BTreeSet<String>);
    impl Check for PlannedBackends {
        fn id(&self) -> &'static str {
            "check_verb_backends with planned destinations"
        }
        fn describe(&self) -> &'static str {
            "backend lookup"
        }
        fn run(&self, ctx: &DriftCtx) -> Verdict {
            let policy = super::super::audit::ssot(ctx).unwrap();
            let verbs = policy["verbs"].as_table().unwrap();
            let errors = backend_errors(&ctx.root, verbs, || Ok(self.0.clone()));
            super::super::audit::verdict(
                errors.and_then(|e| super::super::audit::finish(verbs.len(), e, "planned")),
            )
        }
    }

    fn template_rows() -> Vec<Row> {
        let none = "[FAIL] verb command placeholder grammar: no subjects examined";
        vec![
            row(
                "every placeholder form",
                vec![ssot(
                    "[verbs.open]\ncmd = 'mios-open {target} {mode=view} {force?} {path!} {rest*} {at?--at}'\n\
                     cmd_positioned = 'mios-open {target} --at {x} {y}'\n[verbs.list]\ncmd = 'mios-list'\n",
                )],
                "[PASS] verb command placeholder grammar: 3 subject(s) examined",
            ),
            row("an open brace", vec![ssot("[verbs.open]\ncmd = 'mios-open {target'\n")], "[FAIL] verbs.open.cmd: mismatched braces"),
            row("a name that starts with a digit", vec![ssot("[verbs.open]\ncmd_resize = 'mios-open {9lives}'\n")], "[FAIL] verbs.open.cmd_resize: malformed placeholder at byte 10"),
            row("a bad placeholder after a good one", vec![ssot("[verbs.open]\ncmd_args = '{a} {b c}'\n")], "[FAIL] verbs.open.cmd_args: malformed placeholder at byte 4"),
            row("braces the wrong way round", vec![ssot("[verbs.open]\ncmd_pixel = '}{'\n")], "[FAIL] verbs.open.cmd_pixel: malformed placeholder at byte 1"),
            row("a placeholder in double quotes", vec![ssot("[verbs.open]\ncmd = 'open \"{target}\"'\n")], "[FAIL] verbs.open.cmd: quotes a placeholder*"),
            row("a placeholder in single quotes", vec![ssot("[verbs.open]\ncmd = \"open 'at {target}'\"\n")], "[FAIL] verbs.open.cmd: quotes a placeholder*"),
            row("a backslash in single quotes escapes nothing", vec![ssot("[verbs.open]\ncmd = \"\"\"open 'a\\\\' '{t}'\"\"\"\n")], "[FAIL] verbs.open.cmd: quotes a placeholder*"),
            row(
                "closed quotes and escaped quotes around a placeholder",
                vec![ssot("[verbs.open]\ncmd = 'open \"a\" {target} \\\"{x}\\\"'\n")],
                "[PASS] verb command placeholder grammar: 1 subject(s) examined",
            ),
            row(
                "a defect in each of two verbs",
                vec![ssot("[verbs.a]\ncmd = 'x {'\n[verbs.b]\ncmd = 5\n")],
                "[FAIL] verbs.a.cmd: mismatched braces\nverbs.b.cmd: not a string",
            ),
            row("no template at all", vec![ssot("[verbs.open]\nsig = 'open(x)'\n")], none),
            row("no verb", vec![ssot("[verbs]\n")], none),
            row("no verbs table", vec![ssot("[ports]\n")], "[FAIL] SSOT verbs is missing"),
            row("verbs is not a table", vec![ssot("verbs = 1\n")], "[FAIL] verbs must be a table"),
            row("no SSOT", vec![], format!("[FAIL] {TOML}: *")),
            row("an SSOT that does not parse", vec![ssot("[verbs")], "[FAIL] mios.toml: *"),
        ]
    }

    fn backend_rows() -> Vec<Row> {
        let clean = "[PASS] declared verb backend existence: 1 subject(s) examined";
        let missing = "[FAIL] verbs.a: backend mios-tool missing";
        let verb = "[verbs.a]\ncmd = 'mios-tool'\n";
        let three = "[verbs.update]\ncmd = 'mios-update --now'\n\
                     [verbs.logs]\ncmd = 'mios-log-tail {unit} | mios-pager'\n\
                     [verbs.plain]\ncmd = 'true'\n";
        let shipped = || {
            vec![
                ssot(three),
                file("usr/bin/mios-update", SH),
                file("usr/libexec/mios/mios-log-tail", SH),
                file("usr/bin/mios-pager", SH),
            ]
        };
        let shipped_but = |change: Plant| shipped().into_iter().chain([change]).collect();
        let linked = |to| {
            vec![
                ssot(verb),
                file("usr/lib/mios/tool", SH),
                link("usr/lib/alias", "mios"),
                link("usr/bin/mios-tool", to),
            ]
        };
        vec![
            row("every backend ships", shipped(), "[PASS] declared verb backend existence: 3 subject(s) examined"),
            row("a second backend of a pipe is gone", shipped_but(gone("usr/bin/mios-pager")), "[FAIL] verbs.logs: backend mios-pager missing"),
            row("a directory of that name", shipped_but(dir("usr/bin/mios-pager")), "[FAIL] verbs.logs: backend mios-pager missing"),
            row("update without a command", vec![ssot("[verbs.update]\nsig = 'update()'\n")], "[FAIL] verbs.update: cmd missing"),
            row("no verb", vec![ssot("[verbs]\n")], "[FAIL] declared verb backend existence: no subjects examined"),
            row("no SSOT", vec![], format!("[FAIL] {TOML}: *")),
            row(
                "a full path is looked up only there",
                vec![ssot("[verbs.a]\ncmd = '/usr/lib/mios/mios-tool {x}'\n"), file("usr/bin/mios-tool", SH)],
                "[FAIL] verbs.a: backend /usr/lib/mios/mios-tool missing",
            ),
            row("a full path that ships", vec![ssot("[verbs.a]\ncmd = '/usr/lib/mios/mios-tool {x}'\n"), file("usr/lib/mios/mios-tool", SH)], clean),
            row("an absolute link", linked("/usr/lib/mios/tool"), clean),
            row("a relative link", linked("../lib/mios/tool"), clean),
            row("a link through a linked directory", linked("/usr/lib/alias/tool"), clean),
            row("a link written with the checkout path", linked("{root}/usr/lib/mios/tool"), clean),
            row("a link to a file only this machine has", linked("/proc/self/status"), missing),
            row("a link through a missing directory", linked("/missing/../usr/lib/mios/tool"), missing),
            row("a link above the root", linked("../../../x"), "[FAIL] verbs.a: backend mios-tool cannot be verified: symlink target escapes the checkout root"),
            row("a link to itself", linked("mios-tool"), "[FAIL] verbs.a: backend mios-tool cannot be verified: symlink cycle or excessive indirection"),
            row("a link below a file", linked("../lib/mios/tool/x"), "[FAIL] verbs.a: backend mios-tool cannot be verified: */usr/lib/mios/tool: not a directory"),
            // A catalog that cannot be planned is never read as "nothing declared".
            row("a native catalog that cannot be planned", vec![ssot("[build.native]\nworkspaces = []\n[verbs.a]\ncmd = 'mios-other'\n")], "[FAIL] verbs.a: backend mios-other cannot be verified: *"),
        ]
    }

    fn planned_rows(long: &str) -> Vec<Row> {
        let clean = |n: usize| format!("[PASS] planned: {n} subject(s) examined");
        let missing = |backend: &str| format!("[FAIL] verbs.a: backend {backend} missing");
        let three = "[verbs.a]\ncmd = '/usr/libexec/mios/mios-svc'\n[verbs.b]\ncmd = 'mios-svc --help'\n[verbs.c]\ncmd = '/usr/bin/mios-svc'\n";
        let verb = |cmd: &str| ssot(format!("[verbs.a]\ncmd = '{cmd}'\n"));
        let worker = "/usr/bin/mios-worker";
        vec![
            row("only the exact destination counts", vec![ssot(three)], "[FAIL] verbs.c: backend /usr/bin/mios-svc missing"),
            row(
                "a directory squats on the destination",
                vec![ssot(three), dir("usr/libexec/mios/mios-svc")],
                "[FAIL] verbs.a: backend /usr/libexec/mios/mios-svc missing\nverbs.b: backend mios-svc missing\nverbs.c: backend /usr/bin/mios-svc missing",
            ),
            row("an exposed destination", vec![verb(worker)], clean(1)),
            row("a program outside both directories", vec![verb("mios-unknown"), file("path/mios-unknown", SH)], missing("mios-unknown")),
            row("a script the catalog does not name", vec![verb("mios-script"), file("usr/libexec/mios/mios-script", SH)], clean(1)),
            row("a link to a destination", vec![verb("mios-alias"), link("usr/bin/mios-alias", "/usr/libexec/mios/mios-svc")], clean(1)),
            row("a broken link hides the destination", vec![verb(worker), link("usr/bin/mios-worker", "/missing/mios-unknown")], missing(worker)),
            row("a directory hides the destination", vec![verb(worker), dir("usr/bin/mios-worker")], missing(worker)),
            // The lookup itself fails, so being declared must not settle it.
            row("a destination that cannot be looked up", vec![verb(long), dir("usr/bin")], format!("[FAIL] verbs.a: backend {long} cannot be verified: *")),
        ]
    }

    fn conformance_rows() -> Vec<Row> {
        vec![
            row("the tool accepts", vec![], "[PASS] native mios-template-conform [] exit 0: conform: 1 file(s) checked"),
            row("the tool rejects", vec![file("nonconforming", "x\n")], "[FAIL] mios-template-conform [] exit status: 1: nonconforming: no template header\n"),
            row("the tool is not built", vec![gone("bin/mios-template-conform")], "[FAIL] required native mios-template-conform unavailable; install the SSOT release catalog"),
        ]
    }

    #[test]
    fn verb_and_template_checks_report_exactly_the_planted_defects() {
        let long = format!("/usr/bin/mios-{}", "a".repeat(300));
        let planned = PlannedBackends(BTreeSet::from([
            "/usr/libexec/mios/mios-svc".to_owned(),
            "/usr/bin/mios-worker".to_owned(),
            long.clone(),
        ]));
        // Accepts only `--root <root>` and has the real tool's exit contract.
        let conform = "#!/bin/sh\n\
             if [ \"$#\" -ne 2 ] || [ \"$1\" != --root ]; then echo \"unexpected arguments: $*\" >&2; exit 64; fi\n\
             if [ -e \"$2/nonconforming\" ]; then echo 'nonconforming: no template header'; exit 1; fi\n\
             echo 'conform: 1 file(s) checked'\n";
        assert_rows(vec![
            (&VerbTemplatesCheck, vec![], template_rows()),
            (&VerbBackendsCheck, vec![], backend_rows()),
            (&planned, vec![], planned_rows(&long)),
            (
                &TemplateConformanceCheck,
                vec![file("bin/mios-template-conform", conform)],
                conformance_rows(),
            ),
        ]);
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
        let wrong: Vec<_> = [
            ("install directory", "/usr/libexec/mios/mios-inputd", true),
            ("exposed", "/usr/bin/mios-inputd", true),
            ("installed in /usr/bin", "/usr/bin/miosd", true),
            ("compatibility directory", "/usr/libexec/mios/miosd", true),
            ("alias", "/usr/libexec/mios/mios-build-status", true),
            ("not exposed", "/usr/bin/mios-agent-relay", false),
            ("Windows only", "/usr/bin/mios-pc-control", false),
        ]
        .into_iter()
        .filter(|(_, path, want)| paths.contains(*path) != *want)
        .collect();
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
