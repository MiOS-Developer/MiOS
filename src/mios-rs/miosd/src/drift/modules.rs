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
    for path in walk(&ctx.root, CORE, &[], true)? {
        let sibling = path
            .strip_prefix(CORE)
            .and_then(|p| p.strip_prefix('/'))
            .is_some_and(|p| p.starts_with("mios_") && p.ends_with(".py") && !p.contains('/'));
        if !sibling {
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
        if !rel.ends_with(".py") || rel.rsplit('/').next() == Some("__init__.py") {
            continue;
        }
        let kind = std::fs::metadata(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        if !kind.is_file() {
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
        if !super::security::present(ctx, top)? {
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
    // A tool that is now a link to a MiOS program has no Python left to parse.
    let native = |path: &String| {
        std::fs::read_link(ctx.root.join(path)).is_ok_and(|to| {
            ["bin/miosd", "bin/mios-install", "mios-agent-relay"]
                .iter()
                .any(|program| to.ends_with(program))
        })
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

/// The harness the drift modules share: each row plants a change over its
/// suite's base tree in a fresh directory and names the exact verdict wanted.
#[cfg(all(test, unix))]
pub(super) mod table {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;

    pub enum Node {
        File(Vec<u8>),
        Link(&'static str),
        Dir,
        Gone,
        Git,
    }
    pub struct Plant(PathBuf, Node);

    pub fn file(path: impl Into<PathBuf>, body: impl AsRef<[u8]>) -> Plant {
        Plant(path.into(), Node::File(body.as_ref().to_vec()))
    }
    /// `{root}` in the target stands for the checkout directory.
    pub fn link(path: impl Into<PathBuf>, target: &'static str) -> Plant {
        Plant(path.into(), Node::Link(target))
    }
    pub fn dir(path: impl Into<PathBuf>) -> Plant {
        Plant(path.into(), Node::Dir)
    }
    pub fn gone(path: impl Into<PathBuf>) -> Plant {
        Plant(path.into(), Node::Gone)
    }
    /// A repository that tracks everything planted so far.
    pub fn git() -> Plant {
        Plant(PathBuf::new(), Node::Git)
    }

    fn plant(root: &Path, Plant(rel, node): &Plant) {
        let path = root.join(rel);
        if !matches!(node, Node::Git) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            match path.symlink_metadata() {
                Ok(old) if old.is_dir() => std::fs::remove_dir_all(&path).unwrap(),
                Ok(_) => std::fs::remove_file(&path).unwrap(),
                Err(_) => {}
            }
        }
        match node {
            Node::File(body) => {
                std::fs::write(&path, body).unwrap();
                if body.starts_with(b"#!") {
                    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
                }
            }
            Node::Link(to) => symlink(to.replace("{root}", root.to_str().unwrap()), &path).unwrap(),
            Node::Dir => std::fs::create_dir_all(&path).unwrap(),
            Node::Gone => {}
            Node::Git => {
                for args in [["init", "-q"], ["add", "."]] {
                    let git = Command::new("git").arg("-C").arg(root).args(args).status();
                    assert!(git.unwrap().success());
                }
            }
        }
    }

    pub struct Row(&'static str, Vec<Plant>, String);

    /// `want` is the whole printed verdict; `*` in it stands for any text.
    pub fn row(name: &'static str, plants: Vec<Plant>, want: impl Into<String>) -> Row {
        Row(name, plants, want.into())
    }

    fn matches(want: &str, got: &str) -> bool {
        let mut parts = want.split('*');
        let Some(mut rest) = got.strip_prefix(parts.next().unwrap_or("")) else {
            return false;
        };
        let mut parts = parts.peekable();
        if parts.peek().is_none() {
            return rest.is_empty();
        }
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return rest.ends_with(part);
            }
            let Some(at) = rest.find(part) else {
                return false;
            };
            rest = &rest[at + part.len()..];
        }
        true
    }

    /// Runs every row of every suite and then reports all that differ.
    pub fn assert_rows(suites: Vec<(&dyn Check, Vec<Plant>, Vec<Row>)>) {
        let mut failed = Vec::new();
        for (check, base, rows) in &suites {
            for Row(name, plants, want) in rows {
                let temp = tempfile::tempdir().unwrap();
                for change in base.iter().chain(plants) {
                    plant(temp.path(), change);
                }
                let mut ctx = DriftCtx::new(temp.path().into(), false);
                ctx.in_image = false;
                ctx.tool_dir = Some(temp.path().join("bin"));
                let got = check.run(&ctx).to_string();
                if !matches(want, &got) {
                    failed.push(format!(
                        "{} / {name}\n--- want\n{want}\n--- got\n{got}",
                        check.id()
                    ));
                }
            }
        }
        assert!(
            failed.is_empty(),
            "{} row(s) failed:\n{}",
            failed.len(),
            failed.join("\n\n")
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::table::*;
    use super::*;

    const TOML: &str = "usr/share/mios/mios.toml";
    const SUBJECT: &str = "def ping(): return 'value'\n";

    fn pipe(name: &str, body: impl AsRef<[u8]>) -> Plant {
        file(format!("{CORE}/{name}"), body)
    }
    fn lines(n: usize) -> String {
        "x = 1\n".repeat(n)
    }
    fn sizes(roots: &str, rest: &str) -> Plant {
        file(
            TOML,
            format!("[refactor]\nmax_lines = 3\nsubmodule_roots = {roots}\n{rest}"),
        )
    }
    fn wires(denylist: &str, roots: &str) -> Plant {
        file(TOML, format!("[drift]\n{denylist}\n[drift.lint]\npython='python3'\n[drift.modules]\nimport_roots=[{roots}]\n"))
    }
    fn dead(module: &str) -> String {
        format!("[FAIL] {module}: imported by agent-pipe but no real (non-test) call site -- wire it (give it a caller) or add it to [drift].denylist with a register note")
    }
    fn stale(module: &str) -> String {
        format!("[FAIL] {module}: listed in _UNWIRED_ALLOW but now WIRED or removed -- delete it from [drift].denylist")
    }

    fn boundary_rows() -> Vec<Row> {
        let label = "top-level sibling import declarations (server-free boundary)";
        let clean = format!("[PASS] {label}: 1 subject(s) examined");
        let found = |line: usize| {
            format!("[FAIL] {CORE}/mios_example.py:{line}: sibling imports server monolith")
        };
        let example = |body: &str| vec![pipe("mios_example.py", body)];
        vec![
            row("agent-pipe is missing", vec![], format!("[FAIL] {CORE}: *")),
            row(
                "no sibling to examine",
                vec![dir(CORE)],
                format!("[FAIL] {label}: no subjects examined"),
            ),
            row(
                "a comment and a longer name",
                example(
                    "# import server\n# from server import app\nimport os\nimport serverless\n",
                ),
                clean.clone(),
            ),
            row(
                "a docstring",
                example(
                    "\"\"\"from server import app\nimport server\"\"\"\nimport os, serverless\n",
                ),
                clean.clone(),
            ),
            row(
                "a from-import",
                example("from server import app\n"),
                found(1),
            ),
            row(
                "a from-import on a later line",
                example("import os\nfrom server import app\n"),
                found(2),
            ),
            row("a bare import", example("import server\n"), found(1)),
            row(
                "an alias beside another import",
                example("import os, server as alias\n"),
                found(1),
            ),
            row(
                "a submodule import inside a function",
                example("def f():\n    import server.app\n"),
                found(2),
            ),
            row(
                "a sibling that is a link",
                vec![
                    file("usr/share/lane", "import server\n"),
                    link(format!("{CORE}/mios_example.py"), "../../../share/lane"),
                ],
                found(1),
            ),
            row(
                "files that are not siblings",
                vec![
                    pipe("mios_a.py", ""),
                    pipe("tool.py", "import server\n"),
                    pipe("mios_pipe/mios_b.py", "import server\n"),
                ],
                clean,
            ),
            row(
                "a sibling that does not parse",
                example("def malformed(:\n"),
                format!("[FAIL] {CORE}/mios_example.py: Python AST *SyntaxError*"),
            ),
        ]
    }

    fn length_rows() -> Vec<Row> {
        let label = "python module line/identity ratchet";
        let clean = |n: usize| format!("[PASS] {label}: {n} subject(s) examined");
        let sub = |name: &str, n: usize| pipe(&format!("mios_pipe/{name}"), lines(n));
        let roots = r#"["mios_pipe/"]"#;
        let both = r#"oversize = [{path = "mios_pipe/kept.py", lines = 5}, {path = "mios_pipe/grew.py", lines = 5}, {path = "mios_pipe/shrank.py", lines = 5}, {path = "mios_pipe/gone.py", lines = 5}]
[debt.module_ceiling_grandfathered]
"tools/kept.py" = 5
"tools/grew.py" = 5
"tools/shrank.py" = 6
"tools/within.py" = 5
"tools/gone.py" = 5
"#;
        let kept = "oversize = [{path = 'mios_pipe/kept.py', lines = 5}]\n[debt.module_ceiling_grandfathered]\n'tools/kept.py' = 5\n";
        vec![
            row(
                "every finding of both registers",
                vec![
                    sizes(roots, both),
                    sub("kept.py", 5),
                    sub("grew.py", 6),
                    sub("shrank.py", 4),
                    sub("a/b/new.py", 4),
                    sub("venv/new.py", 4),
                    sub("a/not__init__.py", 4),
                    sub("a/__init__.py", 9),
                    pipe("mios_pipe/bytes.py", b"# \xff\n#\n#\n#"),
                    pipe("mios_pipe/shim.py", format!("# Re-export shim for x\n{}", lines(9))),
                    pipe("main.py", lines(9)),
                    file("tools/kept.py", lines(5)),
                    file("tools/grew.py", lines(6)),
                    file("tools/shrank.py", lines(5)),
                    file("tools/within.py", lines(3)),
                    file("tools/target/built.py", lines(9)),
                    file("usr/lib/mios/a/new.py", lines(4)),
                    file("usr/libexec/mios/mios-verb", format!("#!/usr/bin/env python3\n{}", lines(3))),
                    file("usr/libexec/mios/mios-shell", format!("#!/bin/sh\n{}", lines(9))),
                ],
                "[FAIL] \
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
[debt.module_ceiling_grandfathered] names a file that no longer exists: tools/gone.py",
            ),
            row("no register, files at the limit", vec![sub("small.py", 3), file("tools/small.py", lines(3))], clean(2)),
            row("no register, a long main module", vec![sub("small.py", 1), pipe("mios_main.py", lines(9))], clean(1)),
            row("registered files at their recorded length", vec![sizes(roots, kept), sub("kept.py", 5), file("tools/kept.py", lines(5))], clean(2)),
            row("agent-pipe is missing", vec![], format!("[FAIL] {CORE}/mios_pipe: *")),
            row(
                "nothing that has a ceiling",
                vec![sub("__init__.py", 9), pipe("mios_pipe/a/notes.txt", lines(9)), pipe("mios_pipe/shim.py", format!("# Re-export shim for x\n{}", lines(9))), pipe("mios_main.py", lines(9))],
                format!("[FAIL] {label}: no subjects examined"),
            ),
            row("a dangling sub-module", vec![sub("small.py", 1), link(format!("{CORE}/mios_pipe/gone.py"), "nowhere")], format!("[FAIL] {CORE}/mios_pipe/gone.py: *")),
            row("a link under tools is sized where it points", vec![sub("small.py", 1), file("usr/share/long", lines(9)), link("tools/long.py", "../usr/share/long")], clean(1)),
            row("a tracked tree is gone", vec![sub("small.py", 1), file("tools/small.py", lines(1)), git(), gone("tools")], "[FAIL] tools: tracked directory is missing from the tree; restore it"),
            row("overlapping roots report a file once", vec![sizes(r#"["mios_pipe/", "./mios_pipe/a/"]"#, ""), sub("a/new.py", 4)], "[FAIL] mios_pipe/a/new.py is 4 lines, above the 3-line limit -- split it; do NOT add it to [refactor].oversize"),
            row("a root without its slash", vec![sizes("['mios_pipe']", ""), sub("small.py", 1)], "[FAIL] [refactor].submodule_roots must list package prefixes ending in '/'"),
            row("no roots", vec![sizes("[]", ""), sub("small.py", 1)], "[FAIL] [refactor].submodule_roots must list package prefixes ending in '/'"),
            row("roots undeclared", vec![file(TOML, "[refactor]\nmax_lines = 3\noversize = []\n"), sub("small.py", 1)], "[FAIL] SSOT refactor.submodule_roots is missing"),
            row("a root outside agent-pipe", vec![sizes("['../']", ""), sub("small.py", 1)], "[FAIL] Unconfined [refactor].submodule_roots entry: ../"),
            row("no limit", vec![file(TOML, "[refactor]\nsubmodule_roots = ['mios_pipe/']\n"), sub("small.py", 1)], "[FAIL] SSOT refactor.max_lines is missing"),
            row("a limit of zero", vec![file(TOML, "[refactor]\nmax_lines = 0\nsubmodule_roots = ['mios_pipe/']\n"), sub("small.py", 1)], "[FAIL] Invalid SSOT refactor.max_lines"),
            row("one module registered twice", vec![sizes(roots, "oversize = [{path = 'a.py', lines = 5}, {path = 'a.py', lines = 6}]"), sub("small.py", 1)], "[FAIL] Duplicate oversize module registration a.py"),
            row("a register row without a count", vec![sizes(roots, "oversize = [{path = 'a.py'}]"), sub("small.py", 1)], "[FAIL] Invalid oversize registered line count"),
        ]
    }

    fn wiring_rows() -> Vec<Row> {
        let label = "AST module import/reference and shrink-only register audit";
        let clean = |n: usize| format!("[PASS] {label}: {n} subject(s) examined");
        let caller = |body: &str| pipe("mios_caller.py", body);
        let imported = || caller("import mios_subject as subject\n");
        let calls = "import mios_subject\nmios_subject.ping()\n";
        let star = "from mios_subject import *\n";
        let core = "'usr/lib/mios/agent-pipe'";
        let all = "'usr/lib/mios/agent-pipe','usr/libexec/mios','tools'";
        vec![
            row(
                "agent-pipe is missing",
                vec![gone(CORE)],
                format!("[FAIL] {CORE}: *"),
            ),
            row(
                "no module",
                vec![dir(CORE)],
                format!("[FAIL] {label}: no subjects examined"),
            ),
            row(
                "a call through the module name",
                vec![caller(calls)],
                clean(2),
            ),
            row(
                "a call through an alias",
                vec![caller("import mios_subject as subject\nsubject.ping()\n")],
                clean(2),
            ),
            row(
                "a call through an imported name",
                vec![caller("from mios_subject import ping as call\ncall()\n")],
                clean(2),
            ),
            row("a star import", vec![caller(star)], clean(2)),
            row(
                "an import only a docstring names",
                vec![caller("'''import mios_subject'''\n")],
                clean(2),
            ),
            row(
                "only tests call it",
                vec![
                    imported(),
                    pipe("test_consumer.py", calls),
                    pipe("consumer_test.py", calls),
                    pipe("tests/a.py", calls),
                    pipe("test/a.py", calls),
                ],
                dead("mios_subject"),
            ),
            row(
                "only the module itself calls it",
                vec![imported(), pipe("mios_subject.py", calls)],
                dead("mios_subject"),
            ),
            row(
                "a registered dead module",
                vec![wires("denylist=['mios_subject']", core), imported()],
                clean(2),
            ),
            row(
                "a registered module that is wired",
                vec![wires("denylist=['mios_subject']", core), caller(calls)],
                stale("mios_subject"),
            ),
            row(
                "a registered module that is gone",
                vec![wires("denylist=['mios_gone']", core), caller(calls)],
                stale("mios_gone"),
            ),
            row(
                "callers in vendored, cloned, relative and test sources",
                // `usr/libexec/mios` is absent and there is no register: both are allowed.
                vec![
                    wires("", all),
                    pipe("pkg/user.py", "import mios_subject\n"),
                    file("tools/vendored/a.py", star),
                    file("tools/clone/a.py", star),
                    file("tools/clone/.git/HEAD", ""),
                    file("tools/pkg/a.py", "from .mios_subject import *\n"),
                    file("tools/tests/a.py", star),
                ],
                dead("mios_subject"),
            ),
            row(
                "a caller in tools",
                vec![wires("", all), imported(), file("tools/live.py", star)],
                clean(2),
            ),
            row(
                "the core never imports it",
                vec![
                    wires("", all),
                    file("tools/user.py", "import mios_subject\n"),
                ],
                clean(1),
            ),
            row(
                "a source that does not parse",
                vec![caller("def malformed(:\n")],
                format!("[FAIL] {CORE}/mios_caller.py: Python AST: *"),
            ),
            row(
                "a tool that is now a link to miosd",
                vec![link(format!("{CORE}/mios_caller.py"), "../../../bin/miosd")],
                clean(2),
            ),
            row(
                "a tool that is now a link to another MiOS program",
                vec![link(
                    format!("{CORE}/mios_caller.py"),
                    "../../../bin/mios-install",
                )],
                clean(2),
            ),
            row(
                "a dangling source",
                vec![link(format!("{CORE}/mios_caller.py"), "gone.py")],
                format!("[FAIL] {CORE}/mios_caller.py: Python AST: *"),
            ),
            row(
                "no import roots",
                vec![wires("", "")],
                "[FAIL] Module wiring import roots are empty",
            ),
            row(
                "roots without the core",
                vec![wires("", "'tools'")],
                "[FAIL] Module wiring must examine the agent-pipe core",
            ),
            row(
                "a root outside the tree",
                vec![wires("", "'usr/lib/mios/agent-pipe','../x'")],
                "[FAIL] Unconfined module import root: ../x",
            ),
            row(
                "no interpreter named",
                vec![file(
                    TOML,
                    format!("[drift.modules]\nimport_roots=[{core}]\n"),
                )],
                "[FAIL] SSOT drift.lint.python is missing",
            ),
        ]
    }

    #[test]
    fn module_checks_report_exactly_the_planted_defects() {
        assert_rows(vec![
            (&ModuleBoundaryCheck, vec![wires("", "")], boundary_rows()),
            (
                &ModuleLengthCheck,
                vec![sizes("['mios_pipe/']", "")],
                length_rows(),
            ),
            (
                &UnwiredModulesCheck,
                vec![
                    wires("denylist=[]", &format!("'{CORE}'")),
                    pipe("mios_subject.py", SUBJECT),
                ],
                wiring_rows(),
            ),
        ]);
    }
}
