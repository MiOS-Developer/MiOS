// AI-hint: Module boundary, length, and unwired module hygiene checks for miosd drift runner.
// AI-related: usr/lib/mios/agent-pipe/, automation/98-drift-checks.sh

use super::{audit, Check, DriftCtx, Verdict};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const CORE: &str = "usr/lib/mios/agent-pipe";

pub struct ModuleBoundaryCheck;
impl Check for ModuleBoundaryCheck {
    fn id(&self) -> &'static str {
        "check_module_boundary"
    }
    fn describe(&self) -> &'static str {
        "Assert agent-pipe python modules respect architectural boundary rules"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(boundary(ctx))
    }
}

pub struct ModuleLengthCheck;
impl Check for ModuleLengthCheck {
    fn id(&self) -> &'static str {
        "check_module_length"
    }
    fn describe(&self) -> &'static str {
        "Assert no python module exceeds maximum allowed line count"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(length(ctx))
    }
}

fn boundary(ctx: &DriftCtx) -> audit::Audit {
    let mut count = 0;
    let mut errors = Vec::new();
    for path in audit::files(&ctx.root, "usr/lib/mios/agent-pipe")? {
        let filename = path.rsplit('/').next().unwrap_or("");
        if !filename.starts_with("mios_")
            || !filename.ends_with(".py")
            || path
                .trim_start_matches("usr/lib/mios/agent-pipe/")
                .contains('/')
        {
            continue;
        }
        count += 1;
        for import in audit::python_imports(ctx, &path)? {
            let forbidden = |name: &str| name == "server" || name.starts_with("server.");
            if import
                .module
                .as_deref()
                .map(forbidden)
                .unwrap_or_else(|| import.names.iter().any(|name| forbidden(name)))
            {
                errors.push(format!(
                    "{path}:{}: sibling imports server monolith",
                    import.line
                ));
            }
        }
    }
    audit::finish(
        count,
        errors,
        "top-level sibling import declarations (server-free boundary)",
    )
}

/// Every non-directory under `root/under`, repository-relative and sorted.
/// Links to files are listed, links to directories are not descended into.
fn walk(
    root: &Path,
    under: &str,
    skip: &[&str],
    nested_repositories: bool,
) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut pending = vec![(root.join(under), under.trim_end_matches('/').to_owned())];
    let mut top = true;
    while let Some((directory, prefix)) = pending.pop() {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&directory).map_err(|e| format!("{prefix}: {e}"))? {
            let entry = entry.map_err(|e| format!("{prefix}: {e}"))?;
            entries.push((
                entry.file_name().to_string_lossy().into_owned(),
                entry.file_type().map_err(|e| format!("{prefix}: {e}"))?,
                entry.path(),
            ));
        }
        if !top && !nested_repositories && entries.iter().any(|(name, ..)| name == ".git") {
            continue;
        }
        top = false;
        for (name, kind, path) in entries {
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if kind.is_dir() {
                if !skip.contains(&name.as_str()) {
                    pending.push((path, rel));
                }
            } else if !path.is_dir() {
                found.push(rel);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Lines as an editor counts them: an unterminated last line is one too.
fn line_count(bytes: &[u8]) -> i64 {
    let ends = bytes.iter().filter(|byte| **byte == b'\n').count();
    let open = bytes.last().is_some_and(|byte| *byte != b'\n');
    (ends + usize::from(open)) as i64
}

fn bytes(ctx: &DriftCtx, path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"))
}

fn length(ctx: &DriftCtx) -> audit::Audit {
    let doc = audit::ssot(ctx)?;
    let limit = audit::at(&doc, "refactor.max_lines")?
        .as_integer()
        .filter(|n| *n > 0)
        .ok_or("Invalid SSOT refactor.max_lines")?;
    let (mut count, mut errors) = submodule_lengths(ctx, &doc, limit)?;
    let (tree_count, tree_errors) = tree_lengths(ctx, &doc, limit)?;
    count += tree_count;
    errors.extend(tree_errors);
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    audit::finish(count, errors, "python module line/identity ratchet")
}

/// The ceiling governs sub-modules only: a component's main modules (the
/// agent-pipe root) are where features fold in, so they carry no ceiling.
fn submodule_lengths(
    ctx: &DriftCtx,
    doc: &toml::Value,
    limit: i64,
) -> Result<(usize, Vec<String>), String> {
    let roots = audit::strings(doc, "refactor.submodule_roots")?;
    if roots.is_empty() || roots.iter().any(|r| !r.ends_with('/')) {
        return Err(
            "[refactor].submodule_roots must list package prefixes ending in '/'".to_owned(),
        );
    }
    let mut recorded = BTreeMap::new();
    if let Ok(rows) = audit::at(doc, "refactor.oversize") {
        for row in rows.as_array().ok_or("Invalid SSOT refactor.oversize")? {
            let path = row
                .get("path")
                .and_then(toml::Value::as_str)
                .ok_or("Oversize register omitted path")?;
            let lines = row
                .get("lines")
                .and_then(toml::Value::as_integer)
                .filter(|n| *n > 0)
                .ok_or("Invalid oversize registered line count")?;
            if recorded.insert(path, lines).is_some() {
                return Err(format!("Duplicate oversize module registration {path}"));
            }
        }
    }
    let mut modules = BTreeSet::new();
    for root in &roots {
        let parts: Vec<_> = root
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if root.starts_with('/') || parts.contains(&"..") {
            return Err(format!(
                "Unconfined [refactor].submodule_roots entry: {root}"
            ));
        }
        let under = format!("{CORE}/{}", parts.join("/"));
        modules.extend(walk(&ctx.root, &under, &[], true)?);
    }
    let mut seen = BTreeSet::new();
    let mut errors = Vec::new();
    let mut count = 0;
    for path in &modules {
        let rel = path
            .strip_prefix(CORE)
            .and_then(|p| p.strip_prefix('/'))
            .ok_or("Module outside agent-pipe")?;
        if !rel.ends_with(".py")
            || rel.rsplit('/').next() == Some("__init__.py")
            || !ctx.root.join(path).is_file()
        {
            continue;
        }
        let source = bytes(ctx, path)?;
        // Lossy on purpose: a stray byte must not hide a module from sizing.
        let head: String = String::from_utf8_lossy(&source)
            .replace("\r\n", "\n")
            .chars()
            .take(400)
            .collect();
        if head.contains("Re-export shim for") {
            continue;
        }
        count += 1;
        let n = line_count(&source);
        match recorded.get(rel) {
            Some(&was) => {
                seen.insert(rel);
                if n > was {
                    errors.push(format!("{rel} grew to {n} lines, above its recorded {was} -- the oversize register only ratchets DOWN"));
                } else if n < was {
                    errors.push(format!("{rel} is now {n} lines (recorded {was}) -- lower its [refactor].oversize entry to lock the win in"));
                }
            }
            None if n > limit => errors.push(format!("{rel} is {n} lines, above the {limit}-line limit -- split it; do NOT add it to [refactor].oversize")),
            None => {}
        }
    }
    for rel in recorded.keys().filter(|rel| !seen.contains(*rel)) {
        errors.push(format!(
            "[refactor].oversize names a file that no longer exists: {rel}"
        ));
    }
    Ok((count, errors))
}

const TREE_ROOTS: [&str; 3] = ["usr/libexec/mios", "usr/lib/mios", "tools"];
const TREE_SKIP: [&str; 5] = [
    "agent-pipe",
    "vendored",
    "__pycache__",
    "target",
    "node_modules",
];

fn is_python(path: &str, source: &[u8]) -> bool {
    let first = source.split(|byte| *byte == b'\n').next().unwrap_or(&[]);
    let first = &first[..first.len().min(200)];
    path.ends_with(".py")
        || (first.starts_with(b"#!") && first.windows(6).any(|word| word == b"python"))
}

/// The same ceiling for every other Python file, shebang scripts included.
fn tree_lengths(
    ctx: &DriftCtx,
    doc: &toml::Value,
    limit: i64,
) -> Result<(usize, Vec<String>), String> {
    let mut recorded = BTreeMap::new();
    if let Ok(table) = audit::at(doc, "debt.module_ceiling_grandfathered") {
        for (path, lines) in table
            .as_table()
            .ok_or("Invalid SSOT debt.module_ceiling_grandfathered")?
        {
            let lines = lines.as_integer().ok_or_else(|| {
                format!("Invalid [debt.module_ceiling_grandfathered] line count for {path}")
            })?;
            recorded.insert(path.as_str(), lines);
        }
    }
    let mut seen = BTreeSet::new();
    let mut errors = Vec::new();
    let mut count = 0;
    for top in TREE_ROOTS {
        if !ctx.root.join(top).is_dir() {
            continue;
        }
        for rel in walk(&ctx.root, top, &TREE_SKIP, true)? {
            let kind = ctx
                .root
                .join(&rel)
                .symlink_metadata()
                .map_err(|e| format!("{rel}: {e}"))?;
            if !kind.is_file() {
                continue;
            }
            let source = bytes(ctx, &rel)?;
            if !is_python(&rel, &source) {
                continue;
            }
            count += 1;
            let n = line_count(&source);
            if let Some((&path, &was)) = recorded.get_key_value(rel.as_str()) {
                seen.insert(path);
                if n > was {
                    errors.push(format!("{rel} grew to {n} lines, above its grandfathered {was} -- [debt.module_ceiling_grandfathered] only ratchets DOWN"));
                } else if n <= limit {
                    errors.push(format!("{rel} is now {n} lines, within the {limit}-line ceiling -- delete its [debt.module_ceiling_grandfathered] entry"));
                } else if n < was {
                    errors.push(format!("{rel} is now {n} lines (recorded {was}) -- lower its [debt.module_ceiling_grandfathered] entry"));
                }
            } else if n > limit {
                errors.push(format!("{rel} is {n} lines, above the {limit}-line ceiling -- split it; do NOT add it to [debt.module_ceiling_grandfathered]"));
            }
        }
    }
    for rel in recorded.keys().filter(|rel| !seen.contains(*rel)) {
        errors.push(format!(
            "[debt.module_ceiling_grandfathered] names a file that no longer exists: {rel}"
        ));
    }
    Ok((count, errors))
}

pub struct UnwiredModulesCheck;
impl Check for UnwiredModulesCheck {
    fn id(&self) -> &'static str {
        "check_unwired_modules"
    }
    fn describe(&self) -> &'static str {
        "Assert no dead or unwired modules exist without explicit allowlist"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(wiring(ctx))
    }
}

/// Directories that hold no live caller, whichever import root they sit under.
const REFERENCE_SKIP: [&str; 14] = [
    ".git",
    ".worktrees",
    ".devloop",
    ".agents",
    ".work",
    ".artifacts",
    ".cargo",
    ".rustup",
    ".venv",
    ".tmp.driveupload",
    "__pycache__",
    "node_modules",
    "target",
    "vendored",
];

struct Reference {
    path: String,
    imports: Vec<audit::PythonImport>,
    names: HashSet<String>,
}

/// One interpreter parses every source: a process per file takes minutes on the
/// whole tree. Parsing never executes a subject.
const PARSER: &str = r#"
import ast, json, os, sys
root, out = sys.argv[1], []
for path in json.load(sys.stdin):
    try:
        with open(os.path.join(root, path), "rb") as fh:
            nodes = list(ast.walk(ast.parse(fh.read(), path)))
    except Exception as exc:
        out.append({"Err": str(exc) or type(exc).__name__})
        continue
    out.append({"Ok": {
        "imports": [{"module": getattr(n, "module", None), "names": [a.name for a in n.names],
                     "bindings": [a.asname or a.name for a in n.names],
                     "level": getattr(n, "level", 0) or 0, "line": n.lineno}
                    for n in nodes if isinstance(n, (ast.Import, ast.ImportFrom))],
        "names": sorted({n.id for n in nodes if isinstance(n, ast.Name)}),
    }})
print(json.dumps(out))
"#;

fn parse(
    ctx: &DriftCtx,
    policy: &toml::Value,
    paths: BTreeSet<String>,
) -> Result<Vec<Reference>, String> {
    let python = audit::at(policy, "drift.lint.python")?
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing Python syntax compiler")?;
    // A tool that is now a link to miosd has no Python left to parse.
    let native = |path: &String| {
        std::fs::read_link(ctx.root.join(path)).is_ok_and(|to| to.ends_with("bin/miosd"))
    };
    let paths: BTreeSet<String> = paths.into_iter().filter(|p| !native(p)).collect();
    let request = serde_json::to_vec(&paths).map_err(|e| e.to_string())?;
    let mut child = Command::new(python)
        .args(["-I", "-W", "ignore", "-c", PARSER])
        .arg(&ctx.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Python syntax parser: {e}"))?;
    // A child that died early shows in its status; the write error would mask it.
    let sent = child
        .stdin
        .take()
        .ok_or("Python syntax parser has no input")?
        .write_all(&request);
    let output = child
        .wait_with_output()
        .map_err(|e| format!("Python syntax parser: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Python syntax parser {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    sent.map_err(|e| format!("Python syntax parser: {e}"))?;
    let parsed: Vec<Result<audit::PythonSyntax, String>> =
        serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("Invalid Python AST receipt: {e}"))?;
    if parsed.len() != paths.len() {
        return Err("Python AST receipt does not cover every source".into());
    }
    let mut references = Vec::new();
    let mut errors = Vec::new();
    for (path, syntax) in paths.into_iter().zip(parsed) {
        match syntax {
            Ok(syntax) => references.push(Reference {
                path,
                imports: syntax.imports,
                names: syntax.names.into_iter().collect(),
            }),
            Err(error) => errors.push(format!("{path}: Python AST: {error}")),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok(references)
}

fn wiring(ctx: &DriftCtx) -> audit::Audit {
    let policy = audit::ssot(ctx)?;
    let allowed: BTreeSet<_> = match audit::at(&policy, "drift.denylist") {
        Ok(_) => audit::strings(&policy, "drift.denylist")?
            .into_iter()
            .collect(),
        Err(_) => BTreeSet::new(),
    };
    let roots = audit::strings(&policy, "drift.modules.import_roots")?;
    if roots.is_empty() {
        return Err("Module wiring import roots are empty".into());
    }
    if !roots.iter().any(|root| root == CORE) {
        return Err("Module wiring must examine the agent-pipe core".into());
    }
    let is_test = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or("");
        name.starts_with("test_")
            || name.ends_with("_test.py")
            || path.split('/').any(|part| matches!(part, "test" | "tests"))
    };
    let mut sources = BTreeSet::new();
    for root in &roots {
        if root.starts_with('/') || root.contains('\\') || root.split('/').any(|part| part == "..")
        {
            return Err(format!("Unconfined module import root: {root}"));
        }
        // An absent caller tree only removes callers, so it cannot hide a dead module.
        if root != CORE && !ctx.root.join(root).is_dir() {
            continue;
        }
        sources.extend(
            walk(&ctx.root, root, &REFERENCE_SKIP, false)?
                .into_iter()
                .filter(|path| path.ends_with(".py") && !is_test(path)),
        );
    }
    let modules: BTreeSet<String> = sources
        .iter()
        .filter_map(|path| path.strip_prefix(CORE)?.strip_prefix('/'))
        .filter(|name| name.starts_with("mios_") && !name.contains('/'))
        .filter_map(|name| name.strip_suffix(".py"))
        .map(str::to_owned)
        .collect();
    let references = parse(ctx, &policy, sources)?;
    let mut dead = BTreeSet::new();
    for module in &modules {
        let own = format!("{CORE}/{module}.py");
        let binds = |node: &audit::PythonImport| {
            node.level == 0
                && (node.module.as_deref() == Some(module.as_str())
                    || (node.module.is_none() && node.names.iter().any(|name| name == module)))
        };
        let others = || references.iter().filter(|source| source.path != own);
        let imported = others().any(|source| {
            source.path.starts_with(&format!("{CORE}/")) && source.imports.iter().any(binds)
        });
        if !imported {
            continue;
        }
        let wired = others().any(|source| {
            source
                .imports
                .iter()
                .filter(|node| binds(node))
                .any(|node| {
                    node.names
                        .iter()
                        .zip(&node.bindings)
                        .any(|(name, binding)| {
                            name == "*"
                                || ((node.module.is_some() || name == module)
                                    && source.names.contains(binding))
                        })
                })
        });
        if !wired {
            dead.insert(module.clone());
        }
    }
    let mut errors: Vec<_> = dead
        .difference(&allowed)
        .map(|module| {
            format!("{module}: imported by agent-pipe but no real (non-test) call site -- wire it (give it a caller) or add it to [drift].denylist with a register note")
        })
        .collect();
    errors.extend(allowed.difference(&dead).map(|module| {
        format!("{module}: listed in _UNWIRED_ALLOW but now WIRED or removed -- delete it from [drift].denylist")
    }));
    audit::finish(
        modules.len(),
        errors,
        "AST module import/reference and shrink-only register audit",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wiring_distinguishes_alias_references_tests_docstrings_and_stale_allowances(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("usr/lib/mios/agent-pipe");
        std::fs::create_dir_all(&base)?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        let policy = temp.path().join("usr/share/mios/mios.toml");
        let config = "[drift]\ndenylist=[]\n[drift.lint]\npython='python3'\n[drift.modules]\nimport_roots=['usr/lib/mios/agent-pipe']\n";
        std::fs::write(&policy, config)?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        assert!(wiring(&ctx).is_err());
        std::fs::write(base.join("mios_subject.py"), "def ping(): return 'value'\n")?;
        let caller = base.join("mios_caller.py");
        std::fs::write(&caller, "import mios_subject as subject\nsubject.ping()\n")?;
        assert!(wiring(&ctx).is_ok());
        std::fs::write(&caller, "import mios_subject as subject\n")?;
        std::fs::write(
            base.join("test_consumer.py"),
            "import mios_subject\nmios_subject.ping()\n",
        )?;
        assert!(wiring(&ctx).is_err_and(|error| error
            .contains("mios_subject: imported by agent-pipe but no real (non-test) call site")));
        std::fs::write(
            &policy,
            config.replace("denylist=[]", "denylist=['mios_subject']"),
        )?;
        assert!(wiring(&ctx).is_ok());
        std::fs::write(&caller, "from mios_subject import ping as call\ncall()\n")?;
        assert!(wiring(&ctx).is_err_and(|error| error
            .contains("mios_subject: listed in _UNWIRED_ALLOW but now WIRED or removed")));
        std::fs::write(&policy, config)?;
        assert!(wiring(&ctx).is_ok());
        std::fs::write(&caller, "'''import mios_subject'''\n")?;
        assert!(wiring(&ctx).is_ok());
        std::fs::write(&caller, "def malformed(:\n")?;
        assert!(wiring(&ctx).is_err_and(|error| error.contains("Python AST")));
        #[cfg(unix)]
        {
            std::fs::remove_file(&caller)?;
            std::os::unix::fs::symlink("../../../bin/miosd", &caller)?;
            assert!(wiring(&ctx).is_ok());
            std::fs::remove_file(&caller)?;
            std::os::unix::fs::symlink("gone.py", &caller)?;
            assert!(wiring(&ctx).is_err());
        }
        Ok(())
    }

    #[test]
    fn boundary_and_length_read_subjects_and_detect_injected_import_growth_and_stale_identity(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("usr/lib/mios/agent-pipe");
        std::fs::create_dir_all(&base)?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        let policy = temp.path().join("usr/share/mios/mios.toml");
        std::fs::write(
            &policy,
            "[drift.lint]\npython='python3'\n[refactor]\nmax_lines = 2\nsubmodule_roots = ['mios_pipe/']\noversize = []\n",
        )?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        assert!(boundary(&ctx).is_err());
        assert!(length(&ctx).is_err());
        let subject = base.join("mios_example.py");
        std::fs::write(&subject, "# import server\nimport serverless\n")?;
        assert!(boundary(&ctx).is_ok());
        assert!(length(&ctx).is_err_and(|e| e.contains("mios_pipe: ")));
        std::fs::create_dir_all(base.join("mios_pipe"))?;
        // A root module is the component's main module and carries no ceiling,
        // so with no sub-module yet the ratchet has nothing to examine.
        assert!(length(&ctx).is_err_and(|e| e.contains("no subjects")));
        let sub = base.join("mios_pipe/example.py");
        std::fs::write(&sub, "a = 1\n")?;
        assert!(length(&ctx).is_ok());
        std::fs::write(
            &subject,
            "\"\"\"from server import app\nimport server\"\"\"\nimport os, serverless\n",
        )?;
        assert!(boundary(&ctx).is_ok());
        std::fs::write(&subject, "from server import app\n")?;
        assert!(boundary(&ctx).is_err_and(|e| e.contains("mios_example.py:1")));
        std::fs::write(&subject, "import os, server as alias\n")?;
        assert!(boundary(&ctx).is_err());
        // Main modules absorb folded features; sub-modules hold the ceiling.
        std::fs::write(&subject, "a = 1\nb = 2\nc = 3\n")?;
        assert!(length(&ctx).is_ok());
        std::fs::write(&sub, "a = 1\nb = 2\nc = 3\n")?;
        assert!(length(&ctx).is_err_and(|e| e.contains("above the 2-line limit")));
        std::fs::write(&policy, "[drift.lint]\npython='python3'\n[refactor]\nmax_lines = 2\nsubmodule_roots = ['mios_pipe/']\noversize = [{path='mios_pipe/example.py',lines=3}]\n")?;
        assert!(length(&ctx).is_ok());
        std::fs::write(&sub, "a = 1\n")?;
        assert!(length(&ctx).is_err_and(|e| e.contains("lower its [refactor].oversize entry")));
        std::fs::write(&policy, "[drift.lint]\npython='python3'\n[refactor]\nmax_lines = 2\nsubmodule_roots = ['mios_pipe']\noversize = []\n")?;
        assert!(length(&ctx).is_err_and(|e| e.contains("submodule_roots")));
        std::fs::remove_file(sub)?;
        assert!(length(&ctx).is_err());
        Ok(())
    }

    // The registered checks, not only their helpers: a fixture is a Pass and
    // a planted defect a Fail through `Check::run`.

    #[test]
    fn module_boundary_check_passes_server_free_siblings_and_fails_a_planted_server_import(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("usr/lib/mios/agent-pipe");
        std::fs::create_dir_all(&base)?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        std::fs::write(
            temp.path().join("usr/share/mios/mios.toml"),
            "[drift.lint]\npython='python3'\n",
        )?;
        let subject = base.join("mios_example.py");
        std::fs::write(&subject, "import os\nimport serverless\n")?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        let verdict = ModuleBoundaryCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("1 subject")),
            "{verdict:?}"
        );
        std::fs::write(&subject, "import os\nfrom server import app\n")?;
        let verdict = ModuleBoundaryCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("mios_example.py:2: sibling imports server monolith")),
            "{verdict:?}"
        );
        Ok(())
    }

    #[test]
    fn unwired_modules_check_passes_a_referenced_import_and_fails_a_planted_dead_one(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("usr/lib/mios/agent-pipe");
        std::fs::create_dir_all(&base)?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        std::fs::write(
            temp.path().join("usr/share/mios/mios.toml"),
            "[drift]\ndenylist=[]\n[drift.lint]\npython='python3'\n[drift.modules]\nimport_roots=['usr/lib/mios/agent-pipe']\n",
        )?;
        std::fs::write(base.join("mios_subject.py"), "def ping(): return 'value'\n")?;
        let caller = base.join("mios_caller.py");
        std::fs::write(&caller, "import mios_subject\nmios_subject.ping()\n")?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        let verdict = UnwiredModulesCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("2 subject")),
            "{verdict:?}"
        );
        std::fs::write(&caller, "import mios_subject\n")?;
        let verdict = UnwiredModulesCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("mios_subject: imported by agent-pipe but no real (non-test) call site")),
            "{verdict:?}"
        );
        Ok(())
    }

    type Outcome = Result<(), Box<dyn std::error::Error>>;

    fn put(root: &Path, path: &str, text: impl AsRef<[u8]>) -> Outcome {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        Ok(std::fs::write(path, text)?)
    }

    fn lines(n: usize) -> String {
        "x = 1\n".repeat(n)
    }

    const PIPE: &str = "usr/lib/mios/agent-pipe/mios_pipe";

    #[test]
    fn module_length_check_reports_each_kind_of_finding_in_both_registers() -> Outcome {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        put(
            root,
            "usr/share/mios/mios.toml",
            r#"[refactor]
max_lines = 3
submodule_roots = ["mios_pipe/"]
oversize = [{path = "mios_pipe/kept.py", lines = 5}, {path = "mios_pipe/grew.py", lines = 5}, {path = "mios_pipe/shrank.py", lines = 5}, {path = "mios_pipe/gone.py", lines = 5}]
[debt.module_ceiling_grandfathered]
"tools/kept.py" = 5
"tools/grew.py" = 5
"tools/shrank.py" = 6
"tools/within.py" = 5
"tools/gone.py" = 5
"#,
        )?;
        for (path, n) in [
            ("kept.py", 5),
            ("grew.py", 6),
            ("shrank.py", 4),
            ("a/b/new.py", 4),
            ("venv/new.py", 4),
            ("a/not__init__.py", 4),
            ("a/__init__.py", 9),
        ] {
            put(root, &format!("{PIPE}/{path}"), lines(n))?;
        }
        put(root, &format!("{PIPE}/bytes.py"), b"# \xff\n#\n#\n#")?;
        put(
            root,
            &format!("{PIPE}/shim.py"),
            format!("# Re-export shim for x\n{}", lines(9)),
        )?;
        for (path, n) in [
            ("tools/kept.py", 5),
            ("tools/grew.py", 6),
            ("tools/shrank.py", 5),
            ("tools/within.py", 3),
            ("usr/lib/mios/a/new.py", 4),
            ("usr/lib/mios/agent-pipe/main.py", 9),
            ("tools/target/built.py", 9),
        ] {
            put(root, path, lines(n))?;
        }
        put(
            root,
            "usr/libexec/mios/mios-verb",
            format!("#!/usr/bin/env python3\n{}", lines(3)),
        )?;
        put(
            root,
            "usr/libexec/mios/mios-shell",
            format!("#!/bin/sh\n{}", lines(9)),
        )?;
        let expected = "\
mios_pipe/a/b/new.py is 4 lines, above the 3-line limit -- split it; do NOT add it to [refactor].oversize
mios_pipe/a/not__init__.py is 4 lines, above the 3-line limit -- split it; do NOT add it to [refactor].oversize
mios_pipe/bytes.py is 4 lines, above the 3-line limit -- split it; do NOT add it to [refactor].oversize
mios_pipe/grew.py grew to 6 lines, above its recorded 5 -- the oversize register only ratchets DOWN
mios_pipe/shrank.py is now 4 lines (recorded 5) -- lower its [refactor].oversize entry to lock the win in
mios_pipe/venv/new.py is 4 lines, above the 3-line limit -- split it; do NOT add it to [refactor].oversize
[refactor].oversize names a file that no longer exists: mios_pipe/gone.py
usr/libexec/mios/mios-verb is 4 lines, above the 3-line ceiling -- split it; do NOT add it to [debt.module_ceiling_grandfathered]
usr/lib/mios/a/new.py is 4 lines, above the 3-line ceiling -- split it; do NOT add it to [debt.module_ceiling_grandfathered]
tools/grew.py grew to 6 lines, above its grandfathered 5 -- [debt.module_ceiling_grandfathered] only ratchets DOWN
tools/shrank.py is now 5 lines (recorded 6) -- lower its [debt.module_ceiling_grandfathered] entry
tools/within.py is now 3 lines, within the 3-line ceiling -- delete its [debt.module_ceiling_grandfathered] entry
[debt.module_ceiling_grandfathered] names a file that no longer exists: tools/gone.py";
        let verdict = ModuleLengthCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t == expected),
            "{verdict:?}"
        );
        Ok(())
    }

    #[test]
    fn module_length_check_accepts_a_tree_with_neither_register() -> Outcome {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        put(
            root,
            "usr/share/mios/mios.toml",
            "[refactor]\nmax_lines = 3\nsubmodule_roots = ['mios_pipe/']\n",
        )?;
        put(root, &format!("{PIPE}/small.py"), lines(3))?;
        put(root, "tools/small.py", lines(3))?;
        let verdict = ModuleLengthCheck.run(&DriftCtx::new(root.into(), false));
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("2 subject")),
            "{verdict:?}"
        );
        Ok(())
    }

    #[test]
    fn a_caller_in_a_vendored_or_nested_repository_does_not_wire_a_module() -> Outcome {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        // `usr/libexec/mios` is absent and there is no register: both are allowed.
        put(
            root,
            "usr/share/mios/mios.toml",
            "[drift.lint]\npython='python3'\n[drift.modules]\nimport_roots=['usr/lib/mios/agent-pipe','usr/libexec/mios','tools']\n",
        )?;
        put(root, &format!("{CORE}/mios_dead.py"), "")?;
        put(root, &format!("{CORE}/pkg/user.py"), "import mios_dead\n")?;
        let caller = "from mios_dead import *\n";
        put(root, "tools/vendored/a.py", caller)?;
        put(root, "tools/clone/a.py", caller)?;
        put(root, "tools/clone/.git/HEAD", "")?;
        // A relative import names a sibling, and a test is not a live caller.
        put(root, "tools/pkg/a.py", "from .mios_dead import *\n")?;
        put(root, "tools/tests/a.py", caller)?;
        assert!(wiring(&ctx).is_err_and(|e| e.starts_with("mios_dead: imported by agent-pipe")));
        put(root, "tools/live.py", caller)?;
        assert!(wiring(&ctx).is_ok());
        Ok(())
    }
}
