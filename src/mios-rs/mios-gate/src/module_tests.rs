// AI-hint: Asserts every agent-pipe module is NAMED by a unit test (imported, loaded by file, or reached through its re-export shim), and every tools/ and libexec Python module has a sibling test that names it or sits in the shrink-only grandfather ledger.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, usr/share/mios/reference/python-untested-baseline.txt, usr/share/mios/mios.toml

use crate::Report;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const CHECK: &str = "module-test-coverage";

/// The component whose modules each need a unit test: its top-level `mios_*.py`
/// and every module under its `[refactor].submodule_roots` packages.
const COMPONENT: &str = "usr/lib/mios/agent-pipe";
/// Where the unit tests that may name them live. A subject suite covers several
/// modules and may sit under tests/: what counts is that a test NAMES the
/// module, not what the test file is called.
const SUITE_DIRS: [&str; 2] = [COMPONENT, "tests"];
/// Python tooling held to the sibling-test rule, and the ledger that
/// grandfathers what predates it. The ledger only shrinks.
const RATCHET_DIRS: [&str; 2] = ["tools", "usr/libexec/mios"];
const BASELINE: &str = "usr/share/mios/reference/python-untested-baseline.txt";

struct Patterns {
    import: Regex,
    from: Regex,
    dotted: Regex,
    shim: Regex,
}

impl Patterns {
    fn new() -> Result<Self, regex::Error> {
        Ok(Self {
            import: Regex::new(r"(?m)(?:^|[;:])[ \t]*import[ \t]+([^\n;]+)")?,
            from: Regex::new(
                r"(?m)(?:^|[;:])[ \t]*from[ \t]+([A-Za-z_][\w.]*)[ \t]+import[ \t]*(\([^)]*\)|[^\n;]+)",
            )?,
            dotted: Regex::new(r"^[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*$")?,
            shim: Regex::new(r#"_ShimModule\(\s*__name__\s*,\s*["']([A-Za-z_][\w.]*)["']\s*\)"#)?,
        })
    }
}

fn report(ok: bool, summary: String, findings: Vec<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary,
        findings,
    }
}

/// Splits Python source into its code, with every string literal replaced by
/// `""` and every comment removed, and the bodies of those string literals.
/// Imports are read from the code alone, so an `import` inside a string (a
/// generated sitecustomize, a doc example) or a comment never counts.
fn lex(src: &str) -> (String, Vec<String>) {
    let b = src.as_bytes();
    let mut code: Vec<u8> = Vec::with_capacity(b.len());
    let mut strings = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'"' || c == b'\'' {
            let triple = b.get(i + 1) == Some(&c) && b.get(i + 2) == Some(&c);
            let width = if triple { 3 } else { 1 };
            let start = i + width;
            let mut j = start;
            let end = loop {
                let Some(&ch) = b.get(j) else {
                    i = b.len();
                    break b.len();
                };
                if ch == b'\\' {
                    j += 2;
                } else if ch == c
                    && (!triple || (b.get(j + 1) == Some(&c) && b.get(j + 2) == Some(&c)))
                {
                    i = j + width;
                    break j;
                } else if ch == b'\n' && !triple {
                    // An unterminated one-line string ends at the line, as the
                    // tokenizer would refuse it there.
                    i = j;
                    break j;
                } else {
                    j += 1;
                }
            };
            let body = b.get(start..end.max(start)).unwrap_or_default();
            strings.push(String::from_utf8_lossy(body).into_owned());
            code.extend_from_slice(b"\"\"");
            continue;
        }
        code.push(c);
        i += 1;
    }
    (String::from_utf8_lossy(&code).into_owned(), strings)
}

fn insert_with_prefixes(dotted: &str, out: &mut BTreeSet<String>) {
    let mut acc = String::new();
    for part in dotted.split('.') {
        if !acc.is_empty() {
            acc.push('.');
        }
        acc.push_str(part);
        out.insert(acc.clone());
    }
}

/// Every module a Python source names: what its import statements bind
/// (`import a.b` -> a, a.b; `from a import b` -> a, a.b) and every
/// module-shaped string literal -- an importlib or mock.patch target with its
/// dotted prefixes, or a `.py` path by each of its suffixes, so
/// `".../mios_pipe/routing/x.py"` names `mios_pipe.routing.x`.
fn named_modules(src: &str, p: &Patterns) -> BTreeSet<String> {
    let (code, strings) = lex(src);
    let code = code.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut out = BTreeSet::new();
    for cap in p.import.captures_iter(&code) {
        let Some(list) = cap.get(1) else { continue };
        for item in list.as_str().split(',') {
            if let Some(name) = item.split_whitespace().next() {
                if p.dotted.is_match(name) {
                    insert_with_prefixes(name, &mut out);
                }
            }
        }
    }
    for cap in p.from.captures_iter(&code) {
        let (Some(module), Some(list)) = (cap.get(1), cap.get(2)) else {
            continue;
        };
        let module = module.as_str().trim_end_matches('.');
        insert_with_prefixes(module, &mut out);
        let list = list.as_str().trim_start_matches('(').trim_end_matches(')');
        for item in list.split([',', '\n']) {
            if let Some(name) = item.split_whitespace().next() {
                if name != "*" && p.dotted.is_match(name) {
                    out.insert(format!("{module}.{name}"));
                }
            }
        }
    }
    for s in &strings {
        let s = s.trim();
        if p.dotted.is_match(s) {
            insert_with_prefixes(s, &mut out);
        }
        if let Some(stem) = s.strip_suffix(".py") {
            let segs: Vec<&str> = stem.split(['/', '\\']).filter(|x| !x.is_empty()).collect();
            let mut tail = segs.as_slice();
            while let Some((_, rest)) = tail.split_first() {
                out.insert(tail.join("."));
                tail = rest;
            }
        }
    }
    out
}

fn read_lossy(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// The entries of a directory, or a finding: one that cannot be listed would
/// otherwise look like one holding no module.
fn entries(dir: &Path, findings: &mut Vec<String>) -> Vec<std::fs::DirEntry> {
    std::fs::read_dir(dir)
        .and_then(|d| d.collect())
        .unwrap_or_else(|e| {
            findings.push(format!("{} could not be listed: {e}", dir.display()));
            Vec::new()
        })
}

fn walk_py(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, findings: &mut Vec<String>) {
    if depth > 32 {
        findings.push(format!(
            "{} is more than 32 directories deep, so it was not scanned",
            dir.display()
        ));
        return;
    }
    for entry in entries(dir, findings) {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !(name.starts_with('.') || name == "__pycache__" || name == "node_modules") {
                walk_py(&path, depth + 1, out, findings);
            }
        } else if name.ends_with(".py") {
            out.push(path);
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The package roots inside the component, from `[refactor].submodule_roots`.
fn submodule_roots(root: &Path) -> Result<Vec<String>, String> {
    let path = root.join("usr/share/mios/mios.toml");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let doc: toml::Value = text
        .parse()
        .map_err(|e| format!("mios.toml does not parse: {e}"))?;
    let listed = doc
        .get("refactor")
        .and_then(|r| r.get("submodule_roots"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let roots: Vec<String> = listed
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if roots.len() != listed.len() {
        return Err("[refactor].submodule_roots holds a non-string entry".into());
    }
    if roots.is_empty() {
        return Err(
            "[refactor].submodule_roots lists no package, so no package module would be checked"
                .into(),
        );
    }
    Ok(roots)
}

/// The agent-pipe leg. Returns (modules checked, test files read).
fn component_leg(root: &Path, p: &Patterns, findings: &mut Vec<String>) -> (usize, usize) {
    let comp = root.join(COMPONENT);
    if !comp.is_dir() {
        findings.push(format!(
            "{COMPONENT} is absent -- a tracked deliverable is missing, so no module was checked"
        ));
        return (0, 0);
    }
    let packages = match submodule_roots(root) {
        Ok(r) => r,
        Err(e) => {
            findings.push(e);
            Vec::new()
        }
    };

    // The modules: (dotted name, path relative to the component).
    let mut modules: Vec<(String, String)> = Vec::new();
    // Re-export shims, both ways: a test of the shim is a test of its target.
    let mut aliases: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in entries(&comp, findings) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(entry.path().is_file() && name.starts_with("mios_") && name.ends_with(".py")) {
            continue;
        }
        let stem = name.trim_end_matches(".py").to_string();
        if let Some(src) = read_lossy(&entry.path()) {
            if let Some(target) = p.shim.captures(&src).and_then(|c| c.get(1)) {
                let target = target.as_str().to_string();
                aliases
                    .entry(target.clone())
                    .or_default()
                    .insert(stem.clone());
                aliases.entry(stem.clone()).or_default().insert(target);
            }
        }
        modules.push((stem, name));
    }
    for pkg in &packages {
        let pkg = pkg.trim_end_matches('/');
        let dir = comp.join(pkg);
        if !dir.is_dir() {
            findings.push(format!(
                "[refactor].submodule_roots names {pkg}/, which is not a directory under {COMPONENT}"
            ));
            continue;
        }
        let mut files = Vec::new();
        walk_py(&dir, 0, &mut files, findings);
        for f in files {
            let name = file_name(&f);
            if name.starts_with("test_") || name == "__init__.py" {
                continue;
            }
            let r = rel(&comp, &f);
            modules.push((r.trim_end_matches(".py").replace('/', "."), r));
        }
    }
    modules.sort();

    let mut named: BTreeSet<String> = BTreeSet::new();
    let mut read = 0;
    for d in SUITE_DIRS {
        let mut files = Vec::new();
        walk_py(&root.join(d), 0, &mut files, findings);
        files.sort();
        for f in files {
            let name = file_name(&f);
            if !(name.starts_with("test_") || name.starts_with("test-")) {
                continue;
            }
            if let Some(src) = read_lossy(&f) {
                read += 1;
                named.extend(named_modules(&src, p));
            }
        }
    }

    if modules.is_empty() {
        findings.push(format!(
            "no module found under {COMPONENT}, so nothing was checked -- the scan is wrong"
        ));
    }
    if read == 0 {
        findings.push(format!(
            "no unit test file found under {} -- the corpus is wrong, so nothing can count as covered",
            SUITE_DIRS.join(" or ")
        ));
    }
    for (dotted, r) in &modules {
        let covered = named.contains(dotted)
            || aliases
                .get(dotted)
                .is_some_and(|a| a.iter().any(|alias| named.contains(alias)));
        if !covered {
            findings.push(format!(
                "{COMPONENT}/{r} is named by no unit test -- import it, load its file, or import its re-export shim from a test under {}",
                SUITE_DIRS.join(" or ")
            ));
        }
    }
    (modules.len(), read)
}

/// The tools/libexec leg. Returns (modules tested, modules grandfathered).
fn ratchet_leg(root: &Path, p: &Patterns, findings: &mut Vec<String>) -> (usize, usize) {
    let baseline_path = root.join(BASELINE);
    let baseline: BTreeSet<String> = match std::fs::read_to_string(&baseline_path) {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect(),
        Err(_) => {
            findings.push(format!(
                "{BASELINE} is missing, so the tools/libexec sibling-test ratchet has no ledger to hold new modules against"
            ));
            return (0, 0);
        }
    };

    // Whether a sibling test exists for dir/name, and whether it names the module.
    let sibling = |dir: &Path, name: &str| -> Option<(String, bool)> {
        let stem = name.trim_end_matches(".py");
        let norm = stem.replace('-', "_");
        [
            format!("test_{name}"),
            format!("test_{stem}.py"),
            format!("test_{norm}.py"),
        ]
        .into_iter()
        .map(|t| dir.join(t))
        .find(|t| t.is_file())
        .map(|t| {
            let names = read_lossy(&t)
                .map(|src| named_modules(&src, p))
                .unwrap_or_default();
            (file_name(&t), names.contains(stem) || names.contains(&norm))
        })
    };

    let (mut tested, mut grandfathered) = (0, 0);
    for d in RATCHET_DIRS {
        let dir = root.join(d);
        let mut names: Vec<String> = entries(&dir, findings)
            .into_iter()
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".py") && !n.starts_with("test_") && n != "__init__.py")
            .collect();
        names.sort();
        for name in names {
            let r = format!("{d}/{name}");
            match sibling(&dir, &name) {
                Some((_, true)) => tested += 1,
                Some((t, false)) => findings.push(format!(
                    "{r}: its sibling {t} never names it (no import, no load of its file), so it tests something else"
                )),
                None if baseline.contains(&r) => grandfathered += 1,
                None => findings.push(format!(
                    "untested python module not in baseline: {r} -- author a sibling test_<module>.py that loads it"
                )),
            }
        }
    }
    for entry in &baseline {
        let path = root.join(entry);
        if !path.is_file() {
            findings.push(format!(
                "{BASELINE} grandfathers {entry}, which no longer exists -- remove the entry (the ledger only shrinks)"
            ));
            continue;
        }
        let (dir, name) = (
            path.parent().map(Path::to_path_buf).unwrap_or_default(),
            file_name(&path),
        );
        if let Some((t, true)) = sibling(&dir, &name) {
            findings.push(format!(
                "{BASELINE} grandfathers {entry}, which {t} now tests -- remove the entry (the ledger only shrinks)"
            ));
        }
    }
    (tested, grandfathered)
}

pub fn check(root: &Path) -> Report {
    // Static patterns, but a gate never panics: a compile failure is a finding.
    let p = match Patterns::new() {
        Ok(p) => p,
        Err(e) => {
            return report(
                false,
                String::new(),
                vec![format!(
                    "internal: module-name patterns failed to compile: {e}"
                )],
            )
        }
    };
    let mut findings = Vec::new();
    let (modules, read) = component_leg(root, &p, &mut findings);
    let (tested, grandfathered) = ratchet_leg(root, &p, &mut findings);
    findings.sort();
    findings.dedup();
    let ok = findings.is_empty();
    report(
        ok,
        format!(
            "{modules} {COMPONENT} module(s) each named by one of {read} unit test file(s); \
             {tested} tools/libexec python module(s) named by a sibling test, {grandfathered} grandfathered"
        ),
        findings,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn modules_a_source_names() {
        // (case, source, modules it names, modules it does not)
        let rows: [(&str, &str, &[&str], &[&str]); 4] = [
            (
                "imports bind modules and their parents",
                "import os, mios_pipe.routing.chat as C\n\
                 from mios_pipe.routing import (dispatch_cmd as D,\n    vision_context)\n\
                 try: import mios_kvfork\nexcept ImportError: pass\n",
                &[
                    "os",
                    "mios_pipe",
                    "mios_pipe.routing",
                    "mios_pipe.routing.chat",
                    "mios_pipe.routing.dispatch_cmd",
                    "mios_pipe.routing.vision_context",
                    "mios_kvfork",
                ],
                &[],
            ),
            (
                "strings name patch targets and files",
                "patch(\"mios_pipe.memory.pg.execute\")\n\
                 p = os.path.join(ROOT, 'usr', 'lib', 'mios_net_anomaly.py')\n\
                 spec = load('tools/check-testhygiene.py')\n",
                &[
                    "mios_pipe.memory.pg",
                    "mios_net_anomaly",
                    "check-testhygiene",
                ],
                &[],
            ),
            (
                "comments, prose and code inside strings name nothing",
                "# import mios_ghost\n\
                 \"\"\"Unit test for mios_phantom.\"\"\"\n\
                 BLOB = '''import mios_hidden\nfrom mios_hidden2 import x'''\n\
                 print('testing mios_prose now')\n",
                &[],
                &[
                    "mios_ghost",
                    "mios_phantom",
                    "mios_hidden",
                    "mios_hidden2",
                    "mios_prose",
                ],
            ),
            (
                "an escaped quote does not end a string",
                "s = \"a \\\" import mios_trap\"\nimport mios_real\n",
                &["mios_real"],
                &["mios_trap"],
            ),
        ];
        let patterns = Patterns::new().unwrap();
        let mut failed = Vec::new();
        for (case, src, named, unnamed) in rows {
            let got = named_modules(src, &patterns);
            if !named.iter().all(|m| got.contains(*m)) || unnamed.iter().any(|m| got.contains(*m)) {
                failed.push(format!("{case}: {got:?}"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// A tree every module of which is named by a test, each a different way:
    /// a sibling import, a re-export shim, a file load from tests/, and a
    /// `from package import module` inside a subject suite.
    const CLEAN: [(&str, &str); 18] = [
        ("usr/share/mios/mios.toml", "[refactor]\nsubmodule_roots = [\"mios_pipe/\"]\n"),
        ("PIPE/server.py", "import mios_alpha\n"),
        ("PIPE/mios_alpha.py", "X = 1\n"),
        (
            "PIPE/mios_beta.py",
            "# AI-hint: Re-export shim for mios_pipe.pkg.beta\n\
             sys.modules[__name__] = _ShimModule(__name__, \"mios_pipe.pkg.beta\")\n",
        ),
        ("PIPE/mios_pipe/__init__.py", ""),
        ("PIPE/mios_pipe/pkg/__init__.py", ""),
        ("PIPE/mios_pipe/pkg/beta.py", "Y = 2\n"),
        ("PIPE/mios_pipe/pkg/gamma.py", "Z = 3\n"),
        ("PIPE/mios_pipe/pkg/delta.py", "W = 4\n"),
        ("PIPE/test_mios_alpha.py", "import mios_alpha as A\nassert A.X == 1\n"),
        ("PIPE/test_mios_subjects.py", "import mios_beta\nfrom mios_pipe.pkg import (\n    delta as D,\n)\n"),
        (
            "tests/test-gamma.py",
            "P = os.path.join(ROOT, 'usr', 'lib', 'mios', 'agent-pipe', 'mios_pipe/pkg/gamma.py')\n",
        ),
        ("tools/foo-bar.py", "def run(): pass\n"),
        (
            "tools/test_foo_bar.py",
            "spec = importlib.util.spec_from_file_location('foo_bar', HERE / 'foo-bar.py')\n",
        ),
        ("tools/legacy.py", "def old(): pass\n"),
        ("usr/libexec/mios/config-tool.py", "pass\n"),
        ("usr/libexec/mios/mios-shell-verb", "pass\n"),
        (BASELINE, "# grandfathered\ntools/legacy.py\nusr/libexec/mios/config-tool.py\n"),
    ];

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel.replace("PIPE", COMPONENT));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn remove(root: &Path, rel: &str) {
        let path = root.join(rel.replace("PIPE", COMPONENT));
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }

    type Change = fn(&Path);

    #[test]
    fn module_coverage() {
        const UNNAMED: &str = " is named by no unit test -- import it, load its file, or import its re-export shim from a test under PIPE or tests";
        // (case, change to the clean tree, every finding with PIPE and ROOT written so)
        let rows: &[(&str, Change, &[&str])] = &[
            ("every module is named by a test", |_| {}, &[]),
            (
                "a package module nobody names",
                |r| write(r, "PIPE/mios_pipe/pkg/epsilon.py", "V = 5\n"),
                &["PIPE/mios_pipe/pkg/epsilon.py UNNAMED"],
            ),
            (
                "an empty test named after its module is no evidence",
                |r| {
                    write(r, "PIPE/mios_omega.py", "O = 1\n");
                    write(r, "PIPE/test_mios_omega.py", "");
                },
                &["PIPE/mios_omega.py UNNAMED"],
            ),
            (
                "comments, docstrings and strings of code do not count",
                |r| {
                    write(r, "PIPE/mios_pipe/pkg/zeta.py", "pass\n");
                    write(
                        r,
                        "PIPE/test_mios_prose.py",
                        "# import mios_pipe.pkg.zeta\n\
                         \"\"\"Covers mios_pipe.pkg.zeta, honestly.\"\"\"\n\
                         CODE = '''from mios_pipe.pkg import zeta'''\n",
                    );
                },
                &["PIPE/mios_pipe/pkg/zeta.py UNNAMED"],
            ),
            (
                "a shim and its target go unnamed together",
                |r| write(r, "PIPE/test_mios_subjects.py", "from mios_pipe.pkg import delta\n"),
                &["PIPE/mios_beta.py UNNAMED", "PIPE/mios_pipe/pkg/beta.py UNNAMED"],
            ),
            (
                "a test of the target covers its shim",
                |r| write(r, "PIPE/test_mios_subjects.py", "from mios_pipe.pkg import beta, delta\n"),
                &[],
            ),
            (
                "a new untested tool",
                |r| write(r, "tools/new-tool.py", "pass\n"),
                &["untested python module not in baseline: tools/new-tool.py -- author a sibling test_<module>.py that loads it"],
            ),
            (
                "a sibling that never loads its module",
                |r| write(r, "tools/test_foo_bar.py", "def test(): assert True\n"),
                &["tools/foo-bar.py: its sibling test_foo_bar.py never names it (no import, no load of its file), so it tests something else"],
            ),
            (
                "the ledger keeps a module that is gone",
                |r| remove(r, "tools/legacy.py"),
                &["LEDGER grandfathers tools/legacy.py, which no longer exists -- remove the entry (the ledger only shrinks)"],
            ),
            (
                "the ledger keeps a module now tested",
                |r| write(r, "usr/libexec/mios/test_config_tool.py", "load('config-tool.py')\n"),
                &["LEDGER grandfathers usr/libexec/mios/config-tool.py, which test_config_tool.py now tests -- remove the entry (the ledger only shrinks)"],
            ),
            (
                "no ledger",
                |r| remove(r, BASELINE),
                &["LEDGER is missing, so the tools/libexec sibling-test ratchet has no ledger to hold new modules against"],
            ),
            (
                "no package declared",
                |r| write(r, "usr/share/mios/mios.toml", "[refactor]\nsubmodule_roots = []\n"),
                &["[refactor].submodule_roots lists no package, so no package module would be checked"],
            ),
            (
                "a package entry that is no name",
                |r| write(r, "usr/share/mios/mios.toml", "[refactor]\nsubmodule_roots = [\"mios_pipe/\", 7]\n"),
                &["[refactor].submodule_roots holds a non-string entry"],
            ),
            (
                "a declared package that is gone",
                |r| write(r, "usr/share/mios/mios.toml", "[refactor]\nsubmodule_roots = [\"mios_pipe/\", \"gone/\"]\n"),
                &["[refactor].submodule_roots names gone/, which is not a directory under PIPE"],
            ),
            (
                "no component",
                |r| remove(r, "PIPE"),
                &["PIPE is absent -- a tracked deliverable is missing, so no module was checked"],
            ),
            (
                "a tool directory that cannot be listed",
                |r| {
                    remove(r, "tools");
                    write(r, BASELINE, "usr/libexec/mios/config-tool.py\n");
                },
                &["ROOT/tools could not be listed: No such file or directory (os error 2)"],
            ),
        ];
        let mut failed = Vec::new();
        for (name, change, want) in rows {
            let dir = tempfile::tempdir().unwrap();
            for (rel, text) in CLEAN {
                write(dir.path(), rel, text);
            }
            change(dir.path());
            let report = check(dir.path());
            let want: Vec<String> = want
                .iter()
                .map(|f| {
                    f.replace(" UNNAMED", UNNAMED)
                        .replace("LEDGER", BASELINE)
                        .replace("PIPE", COMPONENT)
                        .replace("ROOT", dir.path().to_str().unwrap())
                })
                .collect();
            // alpha, beta and its shim, gamma, delta; one tool tested, two in the ledger.
            let clean = "5 usr/lib/mios/agent-pipe module(s) each named by one of 3 unit test file(s); 1 tools/libexec python module(s) named by a sibling test, 2 grandfathered";
            if report.findings != want
                || report.code() != u8::from(!want.is_empty())
                || (want.is_empty() && report.summary != clean)
            {
                failed.push(format!("{name}: {:#?} {}", report.findings, report.summary));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
