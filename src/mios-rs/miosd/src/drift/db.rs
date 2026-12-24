// AI-hint: DB seed coverage, RBAC tiers, CLI SQL safety and DB-TOML roundtrip checks for miosd drift runner.
// AI-related: usr/libexec/mios/seed-db-config.py, usr/libexec/mios/materialize-config-toml.py, usr/share/mios/mios.toml, usr/libexec/mios

use super::audit;
use super::{Check, DriftCtx, Verdict};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::Value;

const SSOT: &str = "usr/share/mios/mios.toml";
const SEED: &str = "usr/libexec/mios/seed-db-config.py";
const MATERIALIZE: &str = "usr/libexec/mios/materialize-config-toml.py";
const LIBEXEC: &str = "usr/libexec/mios";

pub struct DBSeedCoverageCheck;
impl Check for DBSeedCoverageCheck {
    fn id(&self) -> &'static str {
        "check_db_seed_coverage"
    }
    fn describe(&self) -> &'static str {
        "Assert all SSOT sections and verbs are covered by DB seed script"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(seed_coverage(ctx))
    }
}

fn interpreter(doc: &Value) -> Result<String, String> {
    audit::at(doc, "drift.lint.python")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "SSOT drift.lint.python must name the Python interpreter".to_owned())
}

fn required(ctx: &DriftCtx, rel: &str, what: &str) -> Result<PathBuf, String> {
    let path = ctx.root.join(rel);
    if path.is_file() {
        // The scripts run in a scratch directory, where a relative root means nothing.
        path.canonicalize().map_err(|e| format!("{rel}: {e}"))
    } else {
        Err(format!(
            "{rel}: {what} is missing; it is a tracked deliverable, so this check cannot run"
        ))
    }
}

/// `mios.toml:LINE` of the first table header for a dotted SSOT path, so a
/// violation names where to edit. Each segment may be quoted in the header.
fn locate(text: &str, dotted: &str) -> String {
    let segments: Vec<String> = dotted
        .split('.')
        .map(|s| format!("\"?{}\"?", regex::escape(s)))
        .collect();
    Regex::new(&format!(
        r"^\s*\[\[?\s*{}\s*[\].]",
        segments.join(r"\s*\.\s*")
    ))
    .ok()
    .and_then(|re| text.lines().position(|line| re.is_match(line)))
    .map_or_else(|| SSOT.to_owned(), |index| format!("{SSOT}:{}", index + 1))
}

// Syntax facts about seed-db-config.py: the allowlist literal and its lines, who
// consults it, which sections are read by name. What get_seeded_sections()
// returns is behaviour, so SELECT_SECTIONS runs it. Rust applies the policy.
const SEED_AST: &str = r#"import ast, json, sys
tree = ast.parse(open(sys.argv[1], 'rb').read(), sys.argv[1])
def literal(node):
    kind = type(node).__name__.lower()
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in ('set', 'frozenset') and not node.keywords and len(node.args) < 2:
        kind = node.func.id
        if not node.args:
            return kind, []
        node = node.args[0]
    if isinstance(node, (ast.Set, ast.List, ast.Tuple)) and all(isinstance(e, ast.Constant) and isinstance(e.value, str) for e in node.elts):
        return kind, [[e.value, e.lineno] for e in node.elts]
    return kind, None
assigns, functions, calls, parsed, reads = [], {}, [], [], []
for node in tree.body:
    targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(node, (ast.AnnAssign, ast.AugAssign)) else []
    for target in targets:
        if isinstance(target, ast.Name):
            kind, strings = ('augmented', None) if isinstance(node, ast.AugAssign) else literal(node.value) if node.value is not None else ('declared', None)
            assigns.append({'name': target.id, 'line': node.lineno, 'kind': kind, 'strings': strings})
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
        functions[node.name] = sorted({n.id for n in ast.walk(node) if isinstance(n, ast.Name)})
def key(node):
    return node.value if isinstance(node, ast.Constant) and isinstance(node.value, str) else None
def visit(node, owner):
    for child in ast.iter_child_nodes(node):
        inner = child.name if owner is None and isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) else owner
        if isinstance(child, ast.Call):
            func = child.func
            if isinstance(func, ast.Name):
                calls.append({'name': func.id, 'owner': inner})
            elif isinstance(func, ast.Attribute) and func.attr == 'get' and isinstance(func.value, ast.Name) and child.args and key(child.args[0]) is not None:
                reads.append({'var': func.value.id, 'key': key(child.args[0])})
        elif isinstance(child, ast.Subscript) and isinstance(child.value, ast.Name) and key(child.slice) is not None:
            reads.append({'var': child.value.id, 'key': key(child.slice)})
        elif isinstance(child, ast.Assign) and isinstance(child.value, ast.Call) and isinstance(child.value.func, ast.Attribute) and isinstance(child.value.func.value, ast.Name):
            for target in child.targets:
                if isinstance(target, ast.Name):
                    parsed.append({'var': target.id, 'module': child.value.func.value.id, 'attr': child.value.func.attr})
        visit(child, inner)
visit(tree, None)
print(json.dumps({'assigns': assigns, 'functions': functions, 'calls': calls, 'parsed': parsed, 'reads': reads}))
"#;

#[derive(serde::Deserialize)]
struct SeedAssign {
    name: String,
    line: usize,
    kind: String,
    strings: Option<Vec<(String, usize)>>,
}

#[derive(serde::Deserialize)]
struct SeedCall {
    name: String,
    owner: Option<String>,
}

#[derive(serde::Deserialize)]
struct SeedParse {
    var: String,
    module: String,
    attr: String,
}

#[derive(serde::Deserialize)]
struct SeedRead {
    var: String,
    key: String,
}

#[derive(serde::Deserialize)]
struct SeedSyntax {
    assigns: Vec<SeedAssign>,
    functions: HashMap<String, Vec<String>>,
    calls: Vec<SeedCall>,
    parsed: Vec<SeedParse>,
    reads: Vec<SeedRead>,
}

fn seed_syntax(ctx: &DriftCtx, python: &str, path: &Path) -> Result<SeedSyntax, String> {
    let output = Command::new(python)
        .args(["-I", "-B", "-c", SEED_AST])
        .arg(path)
        .current_dir(&ctx.root)
        .output()
        .map_err(|e| {
            format!("Required Python interpreter {python} (SSOT drift.lint.python): {e}")
        })?;
    if !output.status.success() {
        return Err(format!(
            "{SEED}: Python AST {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("{SEED}: invalid Python AST receipt: {e}"))
}

const SELECT_SECTIONS: &str = r#"import json, os, runpy, sys, tomllib
try:
    module = runpy.run_path(sys.argv[1], run_name="seed_db_config")
    with open(os.environ["MIOS_TOML"], "rb") as f:
        found = {"selected": list(module["get_seeded_sections"](tomllib.load(f)))}
    found["allowlist"] = list(module["_CANONICAL_SECTIONS"])
except BaseException as e:
    found = {"error": type(e).__name__}
sys.__stdout__.write(json.dumps(found))
"#;

#[derive(serde::Deserialize)]
struct Selection {
    #[serde(default)]
    selected: BTreeSet<String>,
    /// `_CANONICAL_SECTIONS` as it stands once the module has run.
    #[serde(default)]
    allowlist: BTreeSet<String>,
    error: Option<String>,
}

/// What the seeder's own get_seeded_sections() returns for this SSOT.
fn selected_sections(ctx: &DriftCtx, python: &str, seed: &Path) -> Result<Selection, String> {
    let scratch = Scratch::new()?;
    let output = sandboxed(ctx, python, SELECT_SECTIONS, &scratch)?
        .arg(seed)
        .output()
        .map_err(|e| {
            format!("Required Python interpreter {python} (SSOT drift.lint.python): {e}")
        })?;
    let failed = |why: &str| format!("{SEED}: get_seeded_sections() could not be run: {why}");
    let found: Selection =
        serde_json::from_slice(&output.stdout).map_err(|_| failed("invalid receipt"))?;
    match found.error {
        Some(kind) => Err(failed(&kind)),
        None => Ok(found),
    }
}

/// `script` under the SSOT's interpreter, isolated from the caller's environment
/// and writing only to `scratch`.
fn sandboxed(
    ctx: &DriftCtx,
    python: &str,
    script: &str,
    scratch: &Scratch,
) -> Result<Command, String> {
    let ssot = required(ctx, SSOT, "the SSOT")?;
    let mut command = Command::new(python);
    command
        .args(["-I", "-B", "-c", script])
        .current_dir(&scratch.0)
        .env_clear();
    for key in ["PATH", "SYSTEMROOT"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in ["HOME", "TMPDIR", "TMP", "TEMP"] {
        command.env(key, &scratch.0);
    }
    // Nothing is dialled: a set port keeps the login helper from reading one out
    // of the SSOT that is withheld from the materializer.
    command
        .env("MIOS_PORTS_PGVECTOR", "1")
        .env("MIOS_TOML", &ssot)
        .env("MIOS_VENDOR_TOML", &ssot);
    Ok(command)
}

/// Sections with a table of their own (verb, package_set). Any other section read
/// by name still has to be in config_kv.
const OWN_TABLE: [&str; 2] = ["verbs", "packages"];

/// The seeder's `_CANONICAL_SECTIONS` literal (name, line): the sections
/// get_seeded_sections mirrors into config_kv. Absent, computed or empty is a
/// failure, because then nothing says which sections must reach the database.
fn allowlist(syntax: &SeedSyntax) -> Result<&[(String, usize)], String> {
    let canonical = syntax.assigns.iter().rev().find(|a| a.name == "_CANONICAL_SECTIONS")
        .ok_or_else(|| format!("{SEED}: _CANONICAL_SECTIONS is absent, so which SSOT sections must reach config_kv is unknown"))?;
    let listed = canonical.strings.as_deref().filter(|_| matches!(canonical.kind.as_str(), "set" | "frozenset"))
        .ok_or_else(|| format!("{SEED}:{}: _CANONICAL_SECTIONS must be a literal set of section names (found {}); a computed allowlist cannot be audited", canonical.line, canonical.kind))?;
    if listed.is_empty() {
        return Err(format!(
            "{SEED}:{}: _CANONICAL_SECTIONS is empty, so it would prove nothing",
            canonical.line
        ));
    }
    Ok(listed)
}

/// Every top-level SSOT section must reach the database: returned by the seeder's
/// get_seeded_sections() (mirrored into config_kv), or one of `OWN_TABLE` and read
/// by name from the parsed SSOT, so deleting the verb seeding path un-covers
/// [verbs]. The `_CANONICAL_SECTIONS` allowlist is checked the other way too: an
/// entry the SSOT no longer has is a rotted name from a dropped table.
fn seed_coverage(ctx: &DriftCtx) -> audit::Audit {
    let doc = audit::ssot(ctx)?;
    let text = audit::read(&ctx.root, SSOT)?;
    let seed = required(ctx, SEED, "the db seeder script")?;
    let python = interpreter(&doc)?;
    let syntax = seed_syntax(ctx, &python, &seed)?;
    let allowlist = allowlist(&syntax)?;
    let selector = "get_seeded_sections";
    let names = syntax.functions.get(selector).ok_or_else(|| format!("{SEED}: {selector}() is absent, so nothing selects which SSOT sections reach config_kv"))?;
    if !names.iter().any(|n| n == "_CANONICAL_SECTIONS") {
        return Err(format!("{SEED}: {selector}() does not consult _CANONICAL_SECTIONS, so the allowlist does not decide what is seeded"));
    }
    if !syntax
        .calls
        .iter()
        .any(|c| c.name == selector && c.owner.as_deref() != Some(selector))
    {
        return Err(format!(
            "{SEED}: {selector}() is never called, so no SSOT section is seeded into config_kv"
        ));
    }
    let parsed: BTreeSet<&str> = syntax
        .parsed
        .iter()
        .filter(|p| {
            matches!(
                (p.module.as_str(), p.attr.as_str()),
                ("tomllib" | "tomli", "load" | "loads") | ("mios_toml", "load_strict")
            )
        })
        .map(|p| p.var.as_str())
        .collect();
    if parsed.is_empty() {
        return Err(format!("{SEED}: the SSOT is never parsed with tomllib.load or mios_toml.load_strict, so the sections it seeds by name cannot be derived"));
    }
    let named: BTreeSet<&str> = syntax
        .reads
        .iter()
        .filter(|r| parsed.contains(r.var.as_str()) && OWN_TABLE.contains(&r.key.as_str()))
        .map(|r| r.key.as_str())
        .collect();
    let Selection {
        selected,
        allowlist: live,
        ..
    } = selected_sections(ctx, &python, &seed)?;
    let listed: BTreeSet<&str> = allowlist.iter().map(|(name, _)| name.as_str()).collect();
    let sections = doc
        .as_table()
        .ok_or("mios.toml: the document root is not a table")?;
    let mut errors = Vec::new();
    // Code that adds to or removes from the literal would hide a rotted entry.
    let changed: Vec<&str> = live
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .symmetric_difference(&listed)
        .copied()
        .collect();
    if !changed.is_empty() {
        errors.push(format!("{SEED}: _CANONICAL_SECTIONS is changed at run time and no longer equals its literal: {changed:?}"));
    }
    for name in sections
        .keys()
        .filter(|n| !selected.contains(n.as_str()) && !named.contains(n.as_str()))
    {
        if listed.contains(name.as_str()) {
            errors.push(format!("{}: section [{name}] is in _CANONICAL_SECTIONS but {SEED} {selector}() does not return it, so it never reaches config_kv", locate(&text, name)));
            continue;
        }
        errors.push(format!("{}: section [{name}] is not handled by {SEED}: add it to _CANONICAL_SECTIONS (seeded into config_kv) or delete the dead section", locate(&text, name)));
    }
    for (name, line) in allowlist
        .iter()
        .filter(|(name, _)| !sections.contains_key(name))
    {
        errors.push(format!("{SEED}:{line}: '{name}' is listed in _CANONICAL_SECTIONS but {SSOT} no longer has it; drop the rotted entry"));
    }
    let label = format!(
        "SSOT sections covered by {SEED} ({} allowlisted, seeded by name: {})",
        listed.len(),
        named.iter().copied().collect::<Vec<_>>().join(", ")
    );
    audit::finish(sections.len(), errors, &label)
}

pub struct RBACTiersCheck;
impl Check for RBACTiersCheck {
    fn id(&self) -> &'static str {
        "check_rbac_tiers"
    }
    fn describe(&self) -> &'static str {
        "Assert RBAC permission tiers are valid and PDP fails closed"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict(rbac(ctx))
    }
}

/// Every [agents.*]/[users.*] principal's max_permission ceiling must name a
/// tier from the SSOT catalog [ai].permission_tiers. As in the legacy gate, an
/// absent [agents] or [users] table means no such principals, and an absent or
/// empty max_permission is the documented "no ceiling" ([agents._defaults]);
/// each principal table is examined either way. A present section that is not
/// a table fails, and so does a missing or empty catalog (the legacy fell back
/// to a hard-coded read/write/interactive list).
fn rbac(ctx: &DriftCtx) -> super::audit::Audit {
    let doc = super::audit::ssot(ctx)?;
    // The Rust parser skips a byte-order mark; every tomllib reader refuses the file.
    if audit::read(&ctx.root, SSOT)?.starts_with('\u{feff}') {
        return Err(format!(
            "{SSOT}:1: starts with a byte-order mark, which the Python TOML readers refuse"
        ));
    }
    let tiers: std::collections::BTreeSet<_> = super::audit::strings(&doc, "ai.permission_tiers")?
        .into_iter()
        .map(|v| v.trim().to_lowercase())
        .collect();
    if tiers.is_empty() || tiers.contains("") {
        return Err("Permission tier catalog is empty or contains an empty identity".into());
    }
    let mut count = 0;
    let mut errors = Vec::new();
    for section in ["agents", "users"] {
        let Some(members) = doc.get(section) else {
            continue;
        };
        let members = members
            .as_table()
            .ok_or_else(|| format!("Invalid SSOT {section}: must be a table of principals"))?;
        for (name, value) in members.iter().filter(|(_, value)| value.is_table()) {
            count += 1;
            if let Some(tier) = value.get("max_permission") {
                match tier.as_str().map(|t| t.trim().to_lowercase()) {
                    Some(t) if t.is_empty() || tiers.contains(&t) => {}
                    _ => errors.push(format!(
                        "{SSOT}: {section}.{name}.max_permission {tier} not in SSOT permission tiers {tiers:?} -- name a catalog tier, or \"\" for no ceiling"
                    )),
                }
            }
        }
    }
    super::audit::finish(count, errors, "RBAC tier identities")
}

pub struct CLISQLSafetyCheck;
impl Check for CLISQLSafetyCheck {
    fn id(&self) -> &'static str {
        "check_cli_sql_safety"
    }
    fn describe(&self) -> &'static str {
        "Assert no dynamic SQL query string concatenation exists in CLI verbs"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(sql_safety(ctx))
    }
}

/// The retired legacy DB transport (post_sql/_sql/:8000/sql, surreal-ns) and
/// hand-rolled SQL escaping (_pgesc/_pgq) must not reappear in a libexec CLI.
/// Same corpus as the legacy `find -maxdepth 1 -type f`: regular files directly
/// in the directory (a symlink is not followed), minus test_* and *.pyc, with
/// comment-only lines dropped before matching.
fn sql_safety(ctx: &DriftCtx) -> audit::Audit {
    let dir = ctx.root.join(LIBEXEC);
    if !dir.is_dir() {
        return Err(format!("{LIBEXEC}: libexec dir absent -- a tracked deliverable is missing, so this check cannot run"));
    }
    let pattern = Regex::new(r#"(_pgesc\(|_pgq\(|post_sql\(|def _sql\(|/sql"|surreal-ns)"#)
        .map_err(|e| e.to_string())?;
    let mut entries = std::fs::read_dir(&dir)
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|e| format!("{LIBEXEC}: {e}"))?;
    entries.sort_by_key(|entry| entry.file_name());
    let (mut subjects, mut errors) = (0, Vec::new());
    for entry in entries {
        if !entry
            .file_type()
            .map_err(|e| format!("{LIBEXEC}: {e}"))?
            .is_file()
        {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("test_") || name.ends_with(".pyc") {
            continue;
        }
        let bytes = std::fs::read(entry.path()).map_err(|e| format!("{LIBEXEC}/{name}: {e}"))?;
        // A zero-byte CLI holds nothing to scan: not a subject.
        if bytes.is_empty() {
            continue;
        }
        subjects += 1;
        for (index, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            // sed's [[:space:]] also covers the vertical tab.
            if line
                .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b')
                .starts_with('#')
            {
                continue;
            }
            if let Some(hit) = pattern.find(line) {
                errors.push(format!("{LIBEXEC}/{name}:{}: `{}` is the retired legacy DB transport or hand-rolled SQL escaping -- use parameterized pg via mios-pg-query --exec-json / mios-db --pg-json", index + 1, hit.as_str()));
            }
        }
    }
    audit::finish(
        subjects,
        errors,
        "libexec CLIs free of legacy DB transport and hand-rolled SQL escaping",
    )
}

pub struct DriftProjectionCheck;
impl Check for DriftProjectionCheck {
    fn id(&self) -> &'static str {
        "check_drift_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert DB to TOML materialization round-trip is lossless"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(projection(ctx))
    }
}

// In-memory stand-in for the PostgreSQL tables the seeder writes and the
// materializer reads (config_kv, verb, domain_verb, package_set). The subject
// under test IS the behaviour of the two scripts, so they run for real against
// this double. INSERT rows are mapped by the statement's own column list, and
// SELECTs answer in the statement's own column order, so a reordered column
// cannot silently shift values.
//
// The materializer backfills what the database lacks out of the vendor
// mios.toml, the very file the result is compared against. So mios_toml is
// withheld from it (every attribute raises): what it prints then came out of the
// database. One more plain run has the file open, for the backfill code itself.
//
// Then --output and --check run against a copy of the SSOT, with a table that
// cannot be read, with no database, and after one database edit. The harness
// only observes; Rust judges.
const HARNESS: &str = r#"import contextlib, importlib.util, io, json, logging, os, re, runpy, shutil, sys, traceback, types
seed, materialize = sys.argv[1], sys.argv[2]
store = {"config_kv": {}, "verb": {}, "domain_verb": [], "package_set": {}}
fault = {}
JSONB = {"value", "params", "examples", "aliases", "pkgs"}
def literal(item, params):
    item = item.strip()
    if item == "%s":
        return next(params)
    item = item.split("::")[0]
    if item.upper() == "NULL":
        return None
    return item[1:-1].replace("''", "'") if item.startswith("'") else int(item)
def insert(query, params):
    cols, vals = re.search(r"\(([^)]*)\)\s*VALUES\s*\(([^)]*)\)", query, re.I | re.S).groups()
    params = iter(params or ())
    row = {c.strip().lower(): literal(v, params) for c, v in zip(cols.split(","), vals.split(","))}
    return {k: json.loads(v) if k in JSONB and isinstance(v, str) else v for k, v in row.items()}
class Cursor:
    rows = ()
    def __enter__(self): return self
    def __exit__(self, *exc): return False
    def fetchall(self):
        rows, self.rows = list(self.rows), []
        return rows
    def fetchone(self):
        return self.rows.pop(0) if self.rows else None
    def execute(self, query, params=None):
        q = " ".join(query.upper().split())
        self.rows = []
        if "table" in fault and fault["table"] in q:
            raise RuntimeError("injected database failure")
        if "INSERT INTO CONFIG_KV" in q:
            row = insert(query, params)
            store["config_kv"][(row["scope"], row["key"], row.get("layer", 0))] = row["value"]
        elif "INSERT INTO VERB " in q or "INSERT INTO VERB(" in q:
            row = insert(query, params)
            store["verb"][row["name"]] = row
        elif "INSERT INTO PACKAGE_SET" in q:
            row = insert(query, params)
            store["package_set"][row["name"]] = row
        elif "TRUNCATE TABLE DOMAIN_VERB" in q:
            store["domain_verb"] = []
        elif "INSERT INTO DOMAIN_VERB" in q:
            store["domain_verb"].append(insert(query, params))
        elif "SELECT 1 FROM VERB WHERE NAME =" in q:
            self.rows = [(1,)] if params[0] in store["verb"] else []
        elif "SELECT SCOPE, KEY, VALUE::TEXT, LAYER FROM CONFIG_KV" in q:
            self.rows = [(s, k, json.dumps(v), l) for (s, k, l), v in sorted(store["config_kv"].items())]
        elif "SELECT VALUE FROM CONFIG_KV WHERE SCOPE = 'VERBS' AND KEY = '_DEFAULTS'" in q:
            item = store["config_kv"].get(("verbs", "_defaults", 0))
            self.rows = [(item,)] if item is not None else []
        elif "SELECT DOMAIN, DESCRIPTION, ARRAY_AGG" in q:
            groups = {}
            for row in store["domain_verb"]:
                groups.setdefault((row["domain"], row["description"]), []).append(row["verb_name"])
            self.rows = [(d, desc, sorted(v)) for (d, desc), v in sorted(groups.items())]
        elif m := re.match(r"SELECT (.*?) FROM (VERB|PACKAGE_SET) ", q + " "):
            cols, table = [c.strip().lower() for c in m.group(1).split(",")], store[m.group(2).lower()]
            self.rows = [tuple(table[n].get(c) for c in cols) for n in sorted(table)]
class Connection:
    def __enter__(self): return self
    def __exit__(self, *exc): return False
    def cursor(self): return Cursor()
    def commit(self): pass
psycopg = types.ModuleType("psycopg")
def connect(*a, **k):
    if "unreachable" in fault:
        raise RuntimeError("injected connection failure")
    return Connection()
psycopg.connect = connect
sys.modules["psycopg"] = psycopg
def withheld(name):
    raise RuntimeError("the file SSOT is withheld from the DB round trip (mios_toml.%s)" % name)
shut = types.ModuleType("mios_toml")
shut.__getattr__ = withheld
def run(path):
    out = io.StringIO()
    sys.argv = [path]
    try:
        with contextlib.redirect_stdout(out):
            runpy.run_path(path, run_name="__main__")
    except SystemExit as e:
        if e.code != 0:
            return "exit status %r" % (e.code,), out.getvalue()
    except BaseException:
        return traceback.format_exc(), out.getvalue()
    return None, out.getvalue()
def replace(path):
    spec = importlib.util.spec_from_file_location("mios_materialize_config_toml", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    os.mkdir("artifact")
    artifact = os.path.abspath("artifact/mios.toml")
    shutil.copyfile(os.environ["MIOS_TOML"], artifact)
    os.chmod(artifact, 0o640)
    def call(flag):
        logging.disable(logging.CRITICAL)
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                status = module.main([flag, artifact])
            return int(status) if isinstance(status, int) else None
        except BaseException:
            return None
        finally:
            logging.disable(logging.NOTSET)
    def held():
        with open(artifact, "rb") as f:
            return f.read()
    seen = {"output": call("--output"), "mode": os.stat(artifact).st_mode & 0o777, "left": sorted(os.listdir("artifact"))}
    pristine, inode = held(), os.stat(artifact).st_ino
    seen["text"] = pristine.decode("utf-8", "replace")
    seen["again"] = call("--output")
    seen["rewritten"] = os.stat(artifact).st_ino != inode
    seen["check"] = call("--check")
    seen["faults"] = []
    for name, key, value in (("an unreadable table", "table", "FROM VERB"), ("no reachable database", "unreachable", True)):
        fault[key] = value
        output, check = call("--output"), call("--check")
        fault.clear()
        seen["faults"].append({"name": name, "output": output, "check": check, "intact": held() == pristine and os.listdir("artifact") == ["mios.toml"]})
    row = next((r for r, v in sorted(store["config_kv"].items()) if r[2] == 0 and r[0] != "verbs" and type(v) is int), None)
    if row is not None:
        store["config_kv"][row] += 1
        edit = {"scope": row[0], "key": row[1], "value": store["config_kv"][row], "check": call("--check"), "intact": held() == pristine, "output": call("--output")}
        edit["text"] = held().decode("utf-8", "replace")
        seen["edit"] = dict(edit, settled=call("--check"))
    return seen
receipt = {"seed": run(seed)[0], "materialize": None, "toml": []}
if receipt["seed"] is None:
    # The seeder legitimately reads the file SSOT; the materializer must not need it.
    opened = sys.modules.get("mios_toml")
    sys.modules["mios_toml"] = shut
    receipt["materialize"], text = run(materialize)
    receipt["toml"].append(text)
    if receipt["materialize"] is None:
        del sys.modules["mios_toml"]
        if opened is not None:
            sys.modules["mios_toml"] = opened
        receipt["materialize"], text = run(materialize)
        receipt["toml"].append(text)
        sys.modules["mios_toml"] = shut
        try:
            receipt["artifact"] = replace(materialize)
        except BaseException:
            traceback.print_exc()
receipt["config_kv_scopes"] = sorted({s for s, _k, _l in store["config_kv"]})
sys.__stdout__.write(json.dumps(receipt))
"#;

#[derive(serde::Deserialize)]
struct Receipt {
    seed: Option<String>,
    materialize: Option<String>,
    /// Printed with the vendor file withheld, then with it open.
    toml: Vec<String>,
    config_kv_scopes: Vec<String>,
    artifact: Option<Artifact>,
}

/// What --output and --check did to a copy of the SSOT. An exit status is None
/// when the call raised.
#[derive(serde::Deserialize)]
struct Artifact {
    output: Option<i64>,
    mode: u32,
    left: Vec<String>,
    text: String,
    again: Option<i64>,
    rewritten: bool,
    check: Option<i64>,
    faults: Vec<Fault>,
    edit: Option<Edit>,
}

#[derive(serde::Deserialize)]
struct Fault {
    name: String,
    output: Option<i64>,
    check: Option<i64>,
    intact: bool,
}

/// One integer config_kv row raised by one.
#[derive(serde::Deserialize)]
struct Edit {
    scope: String,
    key: String,
    value: i64,
    check: Option<i64>,
    intact: bool,
    output: Option<i64>,
    text: String,
    settled: Option<i64>,
}

/// (path, kind of `want`, kind of `got`) for every place two documents differ,
/// type-strictly and with list order; values are never returned.
fn differences(
    want: &Value,
    got: &Value,
    path: &str,
    out: &mut Vec<(String, &'static str, &'static str)>,
) {
    let (Value::Table(w), Value::Table(g)) = (want, got) else {
        if want != got {
            out.push((path.to_owned(), want.type_str(), got.type_str()));
        }
        return;
    };
    for key in w.keys().chain(g.keys()).collect::<BTreeSet<_>>() {
        let at = if path.is_empty() {
            key.clone()
        } else {
            format!("{path}.{key}")
        };
        match (w.get(key), g.get(key)) {
            (Some(w), Some(g)) => differences(w, g, &at, out),
            (w, g) => out.push((
                at,
                w.map_or("absent", Value::type_str),
                g.map_or("absent", Value::type_str),
            )),
        }
    }
}

/// The database alone must reproduce mios.toml: --output replaces the artifact
/// with exactly the SSOT, atomically and only when something changed, a database
/// that cannot be read never reaches it, and --check is red for exactly the
/// row that was edited.
fn artifact_errors(doc: &Value, text: &str, seen: &Artifact) -> Vec<String> {
    let mut errors = Vec::new();
    let status = |rc: Option<i64>| rc.map_or("an exception".to_owned(), |n| n.to_string());
    if seen.output != Some(0) {
        return vec![format!(
            "{MATERIALIZE}: --output ended with {} against a seeded database",
            status(seen.output)
        )];
    }
    let parsed: Value = match seen.text.parse() {
        Ok(parsed) => parsed,
        Err(_) => {
            return vec![format!(
                "{MATERIALIZE}: the materialized artifact is not valid TOML (values withheld)"
            )]
        }
    };
    let mut lost = Vec::new();
    differences(doc, &parsed, "", &mut lost);
    for (path, want, got) in lost.iter().take(40) {
        errors.push(format!(
            "{}: drift in materialized artifact at {path}: SSOT {want} -> artifact {got}",
            std::iter::successors(Some(path.as_str()), |p| Some(p.rsplit_once('.')?.0))
                .map(|table| locate(text, table))
                .find(|at| at != SSOT)
                .unwrap_or_else(|| SSOT.to_owned())
        ));
    }
    if lost.len() > 40 {
        errors.push(format!(
            "{SSOT}: the database does not reproduce it: {} path(s) differ",
            lost.len()
        ));
    }
    let mut say = |bad: bool, what: String| {
        if bad {
            errors.push(format!("{MATERIALIZE}: {what}"));
        }
    };
    say(
        seen.mode != 0o640,
        "atomic replace changed the artifact's mode".into(),
    );
    say(
        seen.left != ["mios.toml"],
        format!(
            "atomic replace left a temporary file beside the artifact: {:?}",
            seen.left
        ),
    );
    say(
        seen.again != Some(0) || seen.rewritten,
        "--output rewrote an artifact that already matched the database".into(),
    );
    say(
        seen.check != Some(0),
        "--check is red on an artifact just materialized from the same database".into(),
    );
    for fault in &seen.faults {
        for (flag, rc) in [("--output", fault.output), ("--check", fault.check)] {
            say(
                matches!(rc, None | Some(0)),
                format!(
                    "{flag} must report a failure with {}, ended with {}",
                    fault.name,
                    status(rc)
                ),
            );
        }
        say(
            !fault.intact,
            format!(
                "a failed materialization ({}) modified the artifact or left a temporary file",
                fault.name
            ),
        );
    }
    let Some(edit) = &seen.edit else {
        say(
            true,
            "no integer config_kv row to edit, so drift detection could not be exercised".into(),
        );
        return errors;
    };
    let row = format!("{}.{}", edit.scope, edit.key);
    say(
        matches!(edit.check, None | Some(0)),
        format!(
            "--check must be red for an artifact that differs from the database at {row}, ended with {}",
            status(edit.check)
        ),
    );
    say(!edit.intact, "--check modified the artifact".into());
    say(
        edit.output != Some(0),
        format!(
            "--output after a database edit ended with {}",
            status(edit.output)
        ),
    );
    let mut changed = Vec::new();
    let after = edit.text.parse::<Value>().ok();
    if let Some(after) = &after {
        differences(&parsed, after, "", &mut changed);
    }
    let changed: Vec<_> = changed.into_iter().map(|(path, ..)| path).collect();
    let value = after
        .as_ref()
        .and_then(|doc| doc.get(&edit.scope)?.get(&edit.key)?.as_integer());
    say(
        changed != [row.clone()] || value != Some(edit.value),
        format!("a database edit of {row} materialized as a change at {changed:?}"),
    );
    say(
        edit.settled != Some(0),
        "--check is red after re-materializing the edited database".into(),
    );
    errors
}

/// A private scratch directory (cwd/HOME/TMPDIR of the harness), removed on drop.
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mios-drift-projection-{}-{nanos}-{next}",
            std::process::id()
        ));
        std::fs::create_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// The verb-table columns the seeder writes and the materializer reads back. One
// column holds aliases under either spelling, so both spellings are compared.
const VERB_FIELDS: [&str; 15] = [
    "sig",
    "desc",
    "tier",
    "permission",
    "cmd",
    "params",
    "section",
    "examples",
    "model_name",
    "hidden",
    "aliases",
    "hidden_aliases",
    "conflict_group",
    "parallel_limit",
    "max_result_chars",
];

fn entries(value: Option<&Value>) -> BTreeMap<&str, &Value> {
    value
        .and_then(Value::as_table)
        .map(|t| t.iter().map(|(k, v)| (k.as_str(), v)).collect())
        .unwrap_or_default()
}

fn show(value: Option<&Value>) -> String {
    // Any scalar or nested table may contain an operator credential. Report
    // presence/type, never serialize the value into build logs or telemetry.
    value.map_or_else(
        || "absent".to_owned(),
        |v| format!("{} (value withheld)", v.type_str()),
    )
}

/// Python truthiness, which the seeder's `or`/`bool()` coercions apply.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(Value::Integer(i)) => *i != 0,
        Some(Value::Float(f)) => *f != 0.0,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Table(t)) => !t.is_empty(),
        Some(Value::Datetime(_)) => true,
    }
}

/// Python `int(value or 0)`, the coercion the seeder applies to the limit columns.
fn py_int(value: Option<&Value>) -> Result<i64, String> {
    match value {
        _ if !truthy(value) => Ok(0),
        Some(Value::Integer(i)) => Ok(*i),
        Some(Value::Boolean(_)) => Ok(1),
        Some(Value::Float(f)) if f.is_finite() => Ok(f.trunc() as i64),
        Some(Value::String(s)) => s
            .trim()
            .parse()
            .map_err(|_| "string is not an integer (value withheld)".to_owned()),
        other => Err(format!("{} is not an integer", show(other))),
    }
}

/// The legacy equivalences: an empty string, list or table is an absent value,
/// `hidden` compares by truthiness and the limits by integer value.
fn normalize(name: &str, value: Option<&Value>) -> Result<Option<Value>, String> {
    Ok(match name {
        "sig" | "desc" | "cmd" | "section" | "model_name" | "conflict_group" => {
            value.filter(|v| v.as_str() != Some("")).cloned()
        }
        "examples" | "aliases" | "hidden_aliases" => value
            .filter(|v| !v.as_array().is_some_and(|a| a.is_empty()))
            .cloned(),
        "params" => value
            .filter(|v| !v.as_table().is_some_and(|t| t.is_empty()))
            .cloned(),
        "hidden" => Some(Value::Boolean(truthy(value))),
        "parallel_limit" | "max_result_chars" => Some(Value::Integer(py_int(value)?)),
        _ => value.cloned(),
    })
}

fn merged<'a>(
    defaults: &BTreeMap<&'a str, &'a Value>,
    verb: &'a toml::map::Map<String, Value>,
) -> BTreeMap<&'a str, &'a Value> {
    let mut out = defaults.clone();
    out.extend(verb.iter().map(|(k, v)| (k.as_str(), v)));
    out
}

/// Remove every leaf whose dotted path (spelled as mios_resolver's walk spells
/// it, routing.domains skipped) is in `secret`; parent tables stay, as the
/// seeder's without_secrets leaves them.
fn withhold(table: &mut toml::map::Map<String, Value>, prefix: &str, secret: &BTreeSet<String>) {
    let path = |k: &str| {
        if prefix.is_empty() {
            k.to_owned()
        } else {
            format!("{prefix}.{k}")
        }
    };
    let drop: Vec<String> = table
        .iter()
        .filter(|(k, v)| !v.is_table() && secret.contains(&path(k)))
        .map(|(k, _)| k.clone())
        .collect();
    for k in drop {
        table.remove(&k);
    }
    for (k, v) in table.iter_mut() {
        let child = path(k);
        if let (Value::Table(t), false) = (v, child == "routing.domains") {
            withhold(t, &child, secret);
        }
    }
}

type Domains = BTreeMap<String, (Value, Vec<String>)>;

/// routing.domains normalized as the legacy gate did: desc defaults to "", and
/// the verb list compares as a sorted list (domain_verb has no order).
fn domains(root: &Value, side: &str) -> Result<Domains, String> {
    let mut out = BTreeMap::new();
    for (name, value) in entries(
        root.get("routing")
            .and_then(|routing| routing.get("domains")),
    ) {
        let table = value
            .as_table()
            .ok_or_else(|| format!("{side}: routing.domains.{name} is not a table"))?;
        let desc = table
            .get("desc")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new()));
        let mut verbs = match table.get("verbs") {
            None => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    format!("{side}: routing.domains.{name}.verbs holds a non-string")
                })?,
            Some(other) => {
                return Err(format!(
                    "{side}: routing.domains.{name}.verbs must be a list, found {}",
                    show(Some(other))
                ))
            }
        };
        verbs.sort();
        out.insert(name.to_owned(), (desc, verbs));
    }
    Ok(out)
}

/// Seed the SSOT into an in-memory database with seed-db-config.py, materialize
/// it back with materialize-config-toml.py, and require the result to equal the
/// SSOT for every config_kv scope, for routing.domains (via domain_verb) and for
/// [verbs] (via the verb table, field by field). The scopes that must round-trip
/// are every SSOT table the seeder's `_CANONICAL_SECTIONS` allowlists (so a seeder
/// that silently skips one at runtime is caught) plus any scope it actually wrote
/// (so nothing seeded goes uncompared). `artifact_errors` judges --output/--check.
fn projection(ctx: &DriftCtx) -> audit::Audit {
    let text = audit::read(&ctx.root, SSOT)?;
    let doc: Value = text.parse().map_err(|e: toml::de::Error| {
        format!(
            "{SSOT}: invalid TOML at byte range {:?} (values withheld)",
            e.span()
        )
    })?;
    let python = interpreter(&doc)?;
    let seed = required(ctx, SEED, "the db seeder script")?;
    let materialize = required(ctx, MATERIALIZE, "the DB->TOML materializer")?;
    let syntax = seed_syntax(ctx, &python, &seed)?;
    let listed: BTreeSet<&str> = allowlist(&syntax)?
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    let scratch = Scratch::new()?;
    let mut command = sandboxed(ctx, &python, HARNESS, &scratch)?;
    command.arg(&seed).arg(&materialize);
    // The seeder's build-phase catalog needs a native miosd, and env_clear()
    // drops any MIOS_MIOSD_BIN. An explicit one is kept; otherwise the running
    // miosd serves, so a fresh checkout with no target/ build and no installed
    // binary still seeds.
    if let Some(bin) = std::env::var_os("MIOS_MIOSD_BIN")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
    {
        command.env("MIOS_MIOSD_BIN", bin);
    }
    let output = command.output().map_err(|e| {
        format!("Required Python interpreter {python} (SSOT drift.lint.python): {e}")
    })?;
    // Seeder/materializer exceptions, stderr and TOML parse snippets can echo
    // arbitrary SSOT values. Keep the failing component and exit status only.
    let log = format!("{} stderr byte(s) withheld", output.stderr.len());
    if !output.status.success() {
        return Err(format!("DB round-trip harness {}:\n{log}", output.status));
    }
    let receipt: Receipt = serde_json::from_slice(&output.stdout).map_err(|e| {
        format!(
            "DB round-trip harness: invalid receipt at line {}, column {} (values withheld)\n{log}",
            e.line(),
            e.column()
        )
    })?;
    if receipt.seed.is_some() {
        return Err(format!(
            "{SEED}: seeding the in-memory database failed (diagnostic values withheld)\n{log}"
        ));
    }
    if receipt.materialize.is_some() {
        return Err(format!(
            "{MATERIALIZE}: materializing from the seeded database failed (diagnostic values withheld)\n{log}"
        ));
    }
    let printed = receipt
        .toml
        .iter()
        .map(|toml| toml.parse())
        .collect::<Result<Vec<Value>, toml::de::Error>>()
        .map_err(|e| format!("{MATERIALIZE}: the materialized TOML does not parse at byte range {:?} (values withheld)", e.span()))?;
    let mut scopes: BTreeSet<&str> = entries(Some(&doc))
        .into_iter()
        .filter(|(name, value)| value.is_table() && listed.contains(name))
        .map(|(name, _)| name)
        .collect();
    scopes.extend(receipt.config_kv_scopes.iter().map(String::as_str));
    scopes.remove("verbs");
    if scopes.is_empty() {
        return Err(format!("{SEED}: no config_kv scope is allowlisted for or written by the seeder, so nothing round-tripped through the database"));
    }
    // A [security.secret_keys] credential is kept out of config_kv by the seeder,
    // so exactly those leaves are exempt from the comparison, on both sides. The
    // set comes from the SSOT's own list through the resolver's projection (no
    // second copy); every other lost or gained key still fails. Whether the seeder
    // withholds them is test_mios_firstboot_seeders' TestSeedNoSecret, not this gate.
    let secret = mios_resolver::names::secret_projection(&doc).0;
    let mut errors = Vec::new();
    for mat in &printed {
        for error in round_trip_errors(&doc, mat, &text, &scopes, &secret)? {
            if !errors.contains(&error) {
                errors.push(error);
            }
        }
    }
    match &receipt.artifact {
        Some(seen) => errors.extend(artifact_errors(&doc, &text, seen)),
        None => errors.push(format!(
            "{MATERIALIZE}: running --output and --check failed (diagnostic values withheld)\n{log}"
        )),
    }
    let domains = domains(&doc, SSOT)?.len();
    let verbs = entries(doc.get("verbs"))
        .keys()
        .filter(|name| **name != "_defaults")
        .count();
    let label = format!(
        "DB->TOML round trip lossless ({} config_kv scopes, {domains} routing domains, {verbs} verbs)",
        scopes.len()
    );
    audit::finish(scopes.len() + domains + verbs, errors, &label)
}

/// Every place the printed document `mat` lost or changed something of `doc`.
fn round_trip_errors(
    doc: &Value,
    mat: &Value,
    text: &str,
    scopes: &BTreeSet<&str>,
    secret: &BTreeSet<String>,
) -> Result<Vec<String>, String> {
    let (mut want_doc, mut got_doc) = (doc.clone(), mat.clone());
    for tree in [&mut want_doc, &mut got_doc] {
        if let Value::Table(table) = tree {
            withhold(table, "", secret);
        }
    }
    let mut errors = Vec::new();
    for scope in scopes {
        let (mut want, mut got) = (entries(want_doc.get(scope)), entries(got_doc.get(scope)));
        if *scope == "routing" {
            want.remove("domains");
            got.remove("domains");
        }
        let keys: BTreeSet<&str> = want.keys().chain(got.keys()).copied().collect();
        for key in keys.into_iter().filter(|key| want.get(key) != got.get(key)) {
            errors.push(format!(
                "{}: [{scope}].{key} is not lossless through config_kv: SSOT {} -> materialized {}",
                locate(text, scope),
                show(want.get(key).copied()),
                show(got.get(key).copied())
            ));
        }
    }
    let (want_domains, got_domains) = (domains(doc, SSOT)?, domains(mat, MATERIALIZE)?);
    let at = locate(text, "routing.domains");
    for name in want_domains
        .keys()
        .chain(got_domains.keys())
        .collect::<BTreeSet<_>>()
    {
        match (want_domains.get(name), got_domains.get(name)) {
            (Some((want_desc, want_verbs)), Some((got_desc, got_verbs))) => {
                if want_desc != got_desc { errors.push(format!("{at}: routing.domains.{name}.desc is not lossless through domain_verb: SSOT {} -> materialized {}", show(Some(want_desc)), show(Some(got_desc)))); }
                if want_verbs != got_verbs {
                    let lost: Vec<_> = want_verbs.iter().filter(|v| !got_verbs.contains(v)).collect();
                    let gained: Vec<_> = got_verbs.iter().filter(|v| !want_verbs.contains(v)).collect();
                    errors.push(format!("{at}: routing.domains.{name}.verbs is not lossless through domain_verb: lost {lost:?}, gained {gained:?} (a domain verb must name a seeded [verbs] entry)"));
                }
            }
            (Some(_), None) => errors.push(format!("{at}: routing.domains.{name} is lost through domain_verb (a domain with no seeded verb has no rows)")),
            (None, _) => errors.push(format!("{at}: routing.domains.{name} appears after the round trip but is not in the SSOT")),
        }
    }
    let (want_verbs, got_verbs) = (entries(doc.get("verbs")), entries(mat.get("verbs")));
    if want_verbs.get("_defaults") != got_verbs.get("_defaults") {
        errors.push(format!(
            "{}: [verbs._defaults] is not lossless through config_kv: SSOT {} -> materialized {}",
            locate(text, "verbs._defaults"),
            show(want_verbs.get("_defaults").copied()),
            show(got_verbs.get("_defaults").copied())
        ));
    }
    let (want_defaults, got_defaults) = (
        entries(want_verbs.get("_defaults").copied()),
        entries(got_verbs.get("_defaults").copied()),
    );
    for (name, value) in want_verbs.iter().filter(|(name, _)| **name != "_defaults") {
        let at = locate(text, &format!("verbs.{name}"));
        let Some(want) = value.as_table() else {
            errors.push(format!(
                "{at}: verbs.{name} is not a table, so the seeder skips it"
            ));
            continue;
        };
        let Some(got) = got_verbs.get(name).and_then(|v| v.as_table()) else {
            errors.push(format!("{at}: verbs.{name} is lost through the verb table"));
            continue;
        };
        let (want, got) = (merged(&want_defaults, want), merged(&got_defaults, got));
        for column in VERB_FIELDS {
            match (normalize(column, want.get(column).copied()), normalize(column, got.get(column).copied())) {
                (Ok(w), Ok(g)) if w == g => {}
                (Ok(w), Ok(g)) => errors.push(format!("{at}: verbs.{name}.{column} is not lossless through the verb table: SSOT {} -> materialized {}", show(w.as_ref()), show(g.as_ref()))),
                (Err(e), _) | (_, Err(e)) => errors.push(format!("{at}: verbs.{name}.{column}: {e}")),
            }
        }
    }
    for name in got_verbs
        .keys()
        .filter(|name| !want_verbs.contains_key(*name))
    {
        errors.push(format!(
            "{}: verbs.{name} appears after the round trip but is not in the SSOT",
            locate(text, "verbs")
        ));
    }
    Ok(errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rbac_operator_tiers_apply_and_unknown_empty_and_missing_catalog_fail(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        let path = temp.path().join("usr/share/mios/mios.toml");
        let ctx = DriftCtx::new(temp.path().into(), false);
        std::fs::write(&path, "[ai]\npermission_tiers=['observe','operator']\n[agents.example]\nmax_permission='OPERATOR'\n[users]\n")?;
        assert!(rbac(&ctx).is_ok());
        // An absent [users] means no users; "" (or no key) is the documented "no ceiling".
        std::fs::write(&path, "[ai]\npermission_tiers=['observe','operator']\n[agents._defaults]\nmax_permission=''\n[agents.edge]\nmax_permission=' '\n[agents.example]\nmax_permission='observe'\n[agents.inherits]\nlane='gpu'\n")?;
        assert!(rbac(&ctx)?.contains("4 subject"));
        std::fs::write(&path, "[ai]\npermission_tiers=['observe']\n[agents.example]\nmax_permission='operator'\n[users]\n")?;
        assert!(rbac(&ctx).is_err_and(|e| e.contains("agents.example.max_permission")));
        std::fs::write(&path, "users='alice'\n[ai]\npermission_tiers=['observe']\n[agents.example]\nmax_permission='observe'\n")?;
        assert!(rbac(&ctx).is_err_and(|e| e.contains("Invalid SSOT users")));
        std::fs::write(
            &path,
            "[ai]\npermission_tiers=['observe']\n[agents]\nnot_a_principal='x'\n",
        )?;
        assert!(rbac(&ctx).is_err_and(|e| e.contains("no subjects")));
        std::fs::write(&path, "[ai]\npermission_tiers=[]\n[agents]\n[users]\n")?;
        assert!(rbac(&ctx).is_err());
        std::fs::write(&path, "[agents]\n[users]\n")?;
        assert!(rbac(&ctx).is_err());
        std::fs::write(&path, "\u{feff}[ai]\npermission_tiers=['observe']\n[agents.example]\nmax_permission='observe'\n")?;
        assert!(rbac(&ctx).is_err_and(|e| e.contains("byte-order mark")));
        Ok(())
    }

    fn fixture(ssot: &str) -> Result<(tempfile::TempDir, DriftCtx), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        std::fs::create_dir_all(temp.path().join(LIBEXEC))?;
        std::fs::write(temp.path().join(SSOT), ssot)?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        Ok((temp, ctx))
    }

    /// The same tree through a relative root, as `--root .` and the default give.
    #[cfg(unix)]
    fn relative(temp: &tempfile::TempDir) -> Result<DriftCtx, Box<dyn std::error::Error>> {
        let up = std::env::current_dir()?
            .components()
            .skip(1)
            .map(|_| "..")
            .collect::<PathBuf>();
        Ok(DriftCtx::new(
            up.join(temp.path().strip_prefix("/")?),
            false,
        ))
    }

    #[cfg(unix)]
    const COVERAGE_SSOT: &str = "[drift.lint]\npython='python3'\n[ports]\nweb=1\n[verbs.fetch]\nsig='fetch(url)'\n[packages.base]\npkgs=['bash']\n";
    #[cfg(unix)]
    const COVERAGE_SEED: &str = "import tomllib\n_CANONICAL_SECTIONS = {\n    'drift', 'ports',\n}\ndef get_seeded_sections(data):\n    return [k for k in data if k in _CANONICAL_SECTIONS]\ndef main():\n    data = tomllib.load(open('x', 'rb'))\n    drift = data['drift']\n    for sec in get_seeded_sections(data):\n        pass\n    verbs = data.get('verbs') or {}\n    packages = data['packages']\nopen('MODULE-BODY-RAN', 'w')\n";

    #[cfg(unix)]
    #[test]
    fn seed_coverage_derives_named_sections_and_fails_unseeded_rotted_and_unauditable_allowlists(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (temp, ctx) = fixture(COVERAGE_SSOT)?;
        assert!(seed_coverage(&ctx).is_err_and(|e| e.contains(SEED) && e.contains("missing")));
        let seed = temp.path().join(SEED);
        std::fs::write(&seed, COVERAGE_SEED)?;
        seed_coverage(&relative(&temp)?)?;
        let passed = seed_coverage(&ctx)?;
        assert!(
            passed.contains("4 subject") && passed.contains("packages, verbs"),
            "{passed}"
        );
        assert!(!temp.path().join("MODULE-BODY-RAN").exists());
        std::fs::write(
            temp.path().join(SSOT),
            format!("{COVERAGE_SSOT}[orphan]\nx=1\n"),
        )?;
        assert!(seed_coverage(&ctx)
            .is_err_and(|e| e.contains("mios.toml:9: section [orphan] is not handled")));
        std::fs::write(temp.path().join(SSOT), COVERAGE_SSOT)?;
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace("'drift', 'ports',", "'drift', 'ports',\n    'gone',"),
        )?;
        assert!(
            seed_coverage(&ctx).is_err_and(|e| e.contains(&format!("{SEED}:4: 'gone' is listed")))
        );
        // Reading [drift] by name does not put it in config_kv.
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace("'drift', 'ports',", "'ports',"),
        )?;
        assert!(seed_coverage(&ctx).is_err_and(|e| e.contains("section [drift] is not handled")));
        // The allowlist still names [ports]; the selector drops it.
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace(
                "if k in _CANONICAL_SECTIONS]",
                "if k in _CANONICAL_SECTIONS and k != 'ports']",
            ),
        )?;
        assert!(seed_coverage(&ctx).is_err_and(|e| e.contains(
            "section [ports] is in _CANONICAL_SECTIONS but usr/libexec/mios/seed-db-config.py get_seeded_sections() does not return it"
        )));
        std::fs::write(&seed, format!("{COVERAGE_SEED}raise RuntimeError('x')\n"))?;
        assert!(seed_coverage(&ctx)
            .is_err_and(|e| e.contains("get_seeded_sections() could not be run: RuntimeError")));
        // An entry added outside the literal is still an allowlist entry.
        for grow in [
            "_CANONICAL_SECTIONS.add('gone')\n",
            "if True:\n    _CANONICAL_SECTIONS = _CANONICAL_SECTIONS | {'gone'}\n",
        ] {
            std::fs::write(&seed, format!("{COVERAGE_SEED}{grow}"))?;
            assert!(seed_coverage(&ctx)
                .is_err_and(|e| e
                    .contains("changed at run time and no longer equals its literal: [\"gone\"]")));
        }
        // The strict loader is a parse of the SSOT too.
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace(
                "tomllib.load(open('x', 'rb'))",
                "mios_toml.load_strict(['x'])",
            ),
        )?;
        assert!(seed_coverage(&ctx).is_ok());
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace("    verbs = data.get('verbs') or {}\n", ""),
        )?;
        assert!(seed_coverage(&ctx).is_err_and(|e| e.contains("section [verbs] is not handled")));
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace(
                "_CANONICAL_SECTIONS = {\n    'drift', 'ports',\n}",
                "_CANONICAL_SECTIONS = ['drift', 'ports']",
            ),
        )?;
        assert!(seed_coverage(&ctx).is_err_and(|e| e.contains("must be a literal set")));
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace(
                "return [k for k in data if k in _CANONICAL_SECTIONS]",
                "return list(data)",
            ),
        )?;
        assert!(
            seed_coverage(&ctx).is_err_and(|e| e.contains("does not consult _CANONICAL_SECTIONS"))
        );
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace("in get_seeded_sections(data)", "in data"),
        )?;
        assert!(seed_coverage(&ctx).is_err_and(|e| e.contains("never called")));
        std::fs::write(
            &seed,
            COVERAGE_SEED.replace(
                "_CANONICAL_SECTIONS = {\n    'drift', 'ports',\n}",
                "_CANONICAL_SECTIONS = set()",
            ),
        )?;
        assert!(seed_coverage(&ctx).is_err_and(|e| e.contains("is empty")));
        Ok(())
    }

    #[test]
    fn sql_safety_names_file_and_line_skips_comments_tests_and_subdirs_and_fails_empty_or_absent(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (temp, ctx) = fixture("")?;
        let dir = temp.path().join(LIBEXEC);
        assert!(sql_safety(&ctx).is_err_and(|e| e.contains("no subjects")));
        std::fs::write(dir.join("mios-db"), "#!/bin/bash\n  # post_sql( in a comment is history\nmios-pg-query --exec-json \"$1\"\n")?;
        std::fs::write(dir.join("test_mios_db.py"), "post_sql(\"x\")\n")?;
        std::fs::write(dir.join("stale.pyc"), "_pgesc(\n")?;
        std::fs::create_dir_all(dir.join("nested"))?;
        std::fs::write(dir.join("nested/legacy"), "post_sql(\"x\")\n")?;
        assert!(sql_safety(&ctx)?.contains("1 subject"));
        std::fs::write(
            dir.join("mios-kv"),
            "#!/usr/bin/env python3\nimport json\nq = _pgq(name)  # hand-rolled\n",
        )?;
        assert!(
            sql_safety(&ctx).is_err_and(|e| e.contains(&format!("{LIBEXEC}/mios-kv:3: `_pgq(`")))
        );
        std::fs::write(
            dir.join("mios-kv"),
            "curl -s http://127.0.0.1:8000/sql\" -H surreal-ns: mios\n",
        )?;
        assert!(sql_safety(&ctx).is_err_and(|e| e.contains("mios-kv:1: `/sql\"`")));
        std::fs::remove_dir_all(&dir)?;
        assert!(sql_safety(&ctx).is_err_and(|e| e.contains("libexec dir absent")));
        Ok(())
    }

    #[cfg(unix)]
    const PROJECTION_SSOT: &str = "[drift.lint]\npython='python3'\n[ports]\nweb=8080\nratio=0.5\n[routing]\nmode='council'\n[routing.domains.web]\ndesc='Web'\nverbs=['fetch']\n[verbs._defaults]\ntier='common'\n[verbs.fetch]\nsig='fetch(url)'\ndesc='Fetch a page'\nhidden_aliases=['get']\n";
    // Mirrors the real seeder's statements: config_kv per allowlisted section
    // (routing minus domains), the verbs._defaults literal row, verb rows, and
    // domain_verb rows guarded by the verb lookup.
    #[cfg(unix)]
    const PROJECTION_SEED: &str = r#"import json, os, sys, tomllib, psycopg
_CANONICAL_SECTIONS = {"drift", "ports", "routing"}
data = tomllib.load(open(os.environ["MIOS_TOML"], "rb"))
with psycopg.connect("") as conn, conn.cursor() as cur:
    for sec in ("drift", "ports", "routing", "security"):
        for k, v in data.get(sec, {}).items():
            if k != "domains":
                cur.execute("INSERT INTO config_kv (scope, key, value, layer, description) VALUES (%s, %s, %s, 0, %s)", (sec, k, json.dumps(v), "d"))
    verbs = data["verbs"]
    cur.execute("INSERT INTO config_kv (scope, key, value, layer, description) VALUES ('verbs', '_defaults', %s, 0, 'Verbs defaults')", (json.dumps(verbs["_defaults"]),))
    for name, v in verbs.items():
        if name != "_defaults":
            m = dict(verbs["_defaults"], **v)
            aliases = m.get("hidden_aliases") or m.get("aliases")
            cur.execute("INSERT INTO verb (name, sig, desc_default, tier, aliases) VALUES (%s, %s, %s, %s, %s)", (name, m.get("sig", ""), m.get("desc", ""), m.get("tier", "common"), json.dumps(aliases)))
    for dom, d in data["routing"]["domains"].items():
        for verb in d["verbs"]:
            cur.execute("SELECT 1 FROM verb WHERE name = %s", (verb,))
            if cur.fetchone():
                cur.execute("INSERT INTO domain_verb (domain, verb_name, description) VALUES (%s, %s, %s)", (dom, verb, d.get("desc", "")))
"#;
    #[cfg(unix)]
    const PROJECTION_MATERIALIZE: &str = r#"import json, os, sys, tempfile, tomllib, psycopg
def document(out):
    with psycopg.connect("") as conn, conn.cursor() as cur:
        cur.execute("SELECT scope, key, value::text, layer FROM config_kv ORDER BY layer, scope, key")
        for s, k, v, _ in cur.fetchall():
            out.setdefault(s, {})[k] = json.loads(v)
        cur.execute("SELECT domain, description, array_agg(verb_name ORDER BY verb_name) FROM domain_verb GROUP BY domain, description")
        for dom, desc, verbs in cur.fetchall():
            out.setdefault("routing", {}).setdefault("domains", {})[dom] = {"desc": desc, "verbs": verbs}
        cur.execute("SELECT name, desc_default, sig, aliases FROM verb ORDER BY name")
        for name, desc, sig, aliases in cur.fetchall():
            out["verbs"][name] = {k: v for k, v in (("sig", sig), ("desc", desc), ("hidden_aliases", aliases)) if v}
    return out
def emit(prefix, table):
    text = "[" + prefix + "]\n"
    for k, v in table.items():
        if not isinstance(v, dict):
            text += k + " = " + json.dumps(v) + "\n"
    for k, v in table.items():
        if isinstance(v, dict):
            text += emit(prefix + "." + k, v)
    return text
def load(path):
    with open(path, "rb") as f:
        return tomllib.load(f)
def main(argv):
    if not argv:
        print("".join(emit(s, t) for s, t in document({}).items()))
        return 0
    flag, path = argv
    try:
        out = document({})
    except RuntimeError:
        return 2
    held = load(path)
    keys = out.get("security", {}).get("secret_keys", {}).get("keys", [])
    for s, t in held.items():
        for k, v in t.items():
            if "MIOS_%s_%s" % (s.upper(), k.upper()) in keys:
                out[s][k] = v
    if flag == "--check":
        return 0 if held == out else 1
    text = "".join(emit(s, t) for s, t in out.items())
    if open(path).read() != text:
        fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path))
        os.write(fd, text.encode())
        os.close(fd)
        os.chmod(tmp, os.stat(path).st_mode)
        os.replace(tmp, path)
    return 0
if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
"#;

    #[cfg(unix)]
    #[test]
    fn projection_diagnostics_do_not_disclose_operator_values(
    ) -> Result<(), Box<dyn std::error::Error>> {
        const SECRET: &str = "synthetic-private-roundtrip-sentinel";
        let config = format!(
            "{PROJECTION_SSOT}\n[auth]\npassword='{SECRET}'\n[auth.nested]\napi_key='{SECRET}'\n"
        );
        let (temp, ctx) = fixture(&config)?;
        let seed = temp.path().join(SEED);
        let materialize = temp.path().join(MATERIALIZE);
        let seeder = PROJECTION_SEED.replace(
            "{\"drift\", \"ports\", \"routing\"}",
            "{\"drift\", \"ports\", \"routing\", \"auth\"}",
        );
        std::fs::write(&seed, &seeder)?;
        std::fs::write(&materialize, PROJECTION_MATERIALIZE)?;
        let drift = projection(&ctx)
            .err()
            .ok_or("the unseeded auth scope must fail")?;
        assert!(
            drift.contains("[auth].password") && drift.contains("[auth].nested"),
            "{drift}"
        );
        assert!(!drift.contains(SECRET), "operator values must be withheld");
        std::fs::write(&seed, format!("{seeder}\nraise RuntimeError('{SECRET}')\n"))?;
        let failure = projection(&ctx)
            .err()
            .ok_or("the broken seeder must fail")?;
        assert!(failure.contains("seeding the in-memory database failed"));
        assert!(
            !failure.contains(SECRET),
            "exception diagnostics must be withheld"
        );
        std::fs::write(
            temp.path().join(SSOT),
            format!("[auth]\npassword = {SECRET}\n"),
        )?;
        let invalid = projection(&ctx).err().ok_or("malformed SSOT must fail")?;
        assert!(invalid.contains("invalid TOML at byte range"));
        assert!(!invalid.contains(SECRET), "parse snippets must be withheld");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn projection_round_trips_through_the_scripts_and_catches_loss_without_vendor_backfill(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (temp, ctx) = fixture(PROJECTION_SSOT)?;
        assert!(projection(&ctx).is_err_and(|e| e.contains(SEED) && e.contains("missing")));
        let (seed, materialize) = (temp.path().join(SEED), temp.path().join(MATERIALIZE));
        std::fs::write(&seed, PROJECTION_SEED)?;
        std::fs::write(&materialize, PROJECTION_MATERIALIZE)?;
        projection(&relative(&temp)?)?;
        let passed = projection(&ctx)?;
        assert!(
            passed.contains("3 config_kv scopes, 1 routing domains, 1 verbs"),
            "{passed}"
        );
        // A seeder that drops a key loses it; the file SSOT cannot paper over it.
        std::fs::write(
            &seed,
            PROJECTION_SEED.replace(
                "if k != \"domains\":",
                "if k not in (\"domains\", \"ratio\"):",
            ),
        )?;
        assert!(projection(&ctx).is_err_and(|e| e.contains("mios.toml:3: [ports].ratio is not lossless through config_kv: SSOT float (value withheld) -> materialized absent")));
        // Listed in the SSOT's own [security.secret_keys], the same leaf is exempt
        // (a credential is never a config_kv row), and only that leaf.
        let listed =
            |keys: &str| format!("{PROJECTION_SSOT}[security.secret_keys]\nkeys=[{keys}]\n");
        std::fs::write(temp.path().join(SSOT), listed("'MIOS_PORTS_RATIO'"))?;
        projection(&ctx)?;
        std::fs::write(temp.path().join(SSOT), listed("'MIOS_PORTS_WEB'"))?;
        assert!(projection(&ctx).is_err_and(|e| e.contains("[ports].ratio is not lossless")));
        std::fs::write(temp.path().join(SSOT), PROJECTION_SSOT)?;
        // A seeder that skips a whole allowlisted section at runtime is caught too.
        std::fs::write(
            &seed,
            PROJECTION_SEED.replace(
                "for sec in (\"drift\", \"ports\",",
                "for sec in (\"drift\",",
            ),
        )?;
        assert!(projection(&ctx).is_err_and(|e| e.contains(
            "[ports].web is not lossless through config_kv: SSOT integer (value withheld) -> materialized absent"
        )));
        // A materializer that falls back to the vendor file is refused, not trusted.
        std::fs::write(&seed, PROJECTION_SEED)?;
        std::fs::write(
            &materialize,
            "import mios_toml\nprint(mios_toml.load_vendor())\n",
        )?;
        assert!(projection(&ctx).is_err_and(|e| e.contains("withheld")));
        // Aliases are compared as spelled: one lost, and one invented beside it.
        for (put, lost) in [
            ("(\"hidden_aliases\", None)", "hidden_aliases"),
            (
                "(\"hidden_aliases\", aliases), (\"aliases\", [\"x\"])",
                "aliases",
            ),
        ] {
            std::fs::write(
                &materialize,
                PROJECTION_MATERIALIZE.replace("(\"hidden_aliases\", aliases)", put),
            )?;
            assert!(projection(&ctx)
                .is_err_and(|e| e.contains(&format!("verbs.fetch.{lost} is not lossless"))));
        }
        // A domain verb that is not a seeded verb is dropped by domain_verb.
        std::fs::write(&materialize, PROJECTION_MATERIALIZE)?;
        std::fs::write(
            temp.path().join(SSOT),
            PROJECTION_SSOT.replace("verbs=['fetch']", "verbs=['fetch', 'ghost']"),
        )?;
        assert!(projection(&ctx).is_err_and(|e| e.contains(
            "routing.domains.web.verbs is not lossless through domain_verb: lost [\"ghost\"]"
        )));
        std::fs::write(temp.path().join(SSOT), PROJECTION_SSOT)?;
        std::fs::write(
            &seed,
            "_CANONICAL_SECTIONS = {'ports'}\nimport sys\nsys.exit(3)\n",
        )?;
        assert!(projection(&ctx)
            .is_err_and(|e| e
                .contains("seeding the in-memory database failed (diagnostic values withheld)")));
        std::fs::write(&seed, "pass\n")?;
        assert!(projection(&ctx).is_err_and(|e| e.contains("_CANONICAL_SECTIONS is absent")));
        std::fs::write(&seed, "_CANONICAL_SECTIONS = {'retired'}\n")?;
        assert!(projection(&ctx).is_err_and(
            |e| e.contains("no config_kv scope is allowlisted for or written by the seeder")
        ));
        Ok(())
    }

    /// One broken materializer or seeder per finding only --output and --check show.
    #[cfg(unix)]
    #[test]
    fn projection_judges_the_replaced_artifact_and_the_drift_gate(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (temp, ctx) = fixture(PROJECTION_SSOT)?;
        let (seed, materialize) = (temp.path().join(SEED), temp.path().join(MATERIALIZE));
        std::fs::write(&seed, PROJECTION_SEED)?;
        std::fs::write(&materialize, PROJECTION_MATERIALIZE)?;
        projection(&ctx)?;
        for (from, to, finding) in [
            ("        return 2\n", "        return 0\n", "--output must report a failure with an unreadable table, ended with 0"),
            ("        return 2\n", "        raise\n", "--check must report a failure with no reachable database, ended with an exception"),
            ("        return 2\n", "        open(path, 'w').close(); return 2\n", "a failed materialization (no reachable database) modified the artifact"),
            ("        os.replace(tmp, path)\n", "        open(path, 'w').write(text)\n", "atomic replace left a temporary file beside the artifact"),
            ("        os.chmod(tmp, os.stat(path).st_mode)\n", "", "atomic replace changed the artifact's mode"),
            ("    if open(path).read() != text:\n", "    if True:\n", "--output rewrote an artifact that already matched"),
            ("0 if held == out else 1", "0", "--check must be red for an artifact that differs from the database at ports.web, ended with 0"),
            ("0 if held == out else 1", "1", "--check is red on an artifact just materialized"),
            ("    text = \"\".join(", "    out['ports'] = held['ports']\n    text = \"\".join(", "a database edit of ports.web materialized as a change at []"),
            ("    held = load(path)\n", "    held = load(path); out['ports']['ratio'] = 1\n", "drift in materialized artifact at ports.ratio: SSOT float -> artifact integer"),
            ("    held = load(path)\n", "    return 3\n", "--output ended with 3 against a seeded database"),
        ] {
            assert!(PROJECTION_MATERIALIZE.contains(from), "{from}");
            std::fs::write(&materialize, PROJECTION_MATERIALIZE.replace(from, to))?;
            let found = projection(&ctx).err().ok_or(finding)?;
            assert!(found.contains(finding), "{finding}: {found}");
        }
        std::fs::write(&materialize, PROJECTION_MATERIALIZE)?;
        // A section the seeder does not know, a verb field the table has no column
        // for, and the written order of a domain's verbs are all lost.
        let more = PROJECTION_SSOT
            .replace("verbs=['fetch']", "verbs=['fetch','echo']")
            .replace("hidden_aliases=['get']", "hidden_aliases=['get']\nhint='x'")
            + "[verbs.echo]\nsig='echo(text)'\n[orphan]\nx=1\n";
        std::fs::write(temp.path().join(SSOT), more)?;
        let found = projection(&ctx).err().ok_or("lost keys must fail")?;
        for finding in [
            "at orphan: SSOT table -> artifact absent",
            "at verbs.fetch.hint: SSOT string -> artifact absent",
            "at routing.domains.web.verbs: SSOT array -> artifact array",
        ] {
            assert!(found.contains(finding), "{finding}: {found}");
        }
        Ok(())
    }

    // The registered checks, not only their helpers: a fixture is a Pass and
    // a planted defect a Fail through `Check::run`.

    #[test]
    fn rbac_tiers_check_passes_catalog_ceilings_and_fails_a_planted_unknown_tier(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        let path = temp.path().join(SSOT);
        let good = "[ai]\npermission_tiers=['read','write']\n[agents.example]\nmax_permission='write'\n[users.op]\nmax_permission=''\n";
        std::fs::write(&path, good)?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        let verdict = RBACTiersCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("2 subject")),
            "{verdict:?}"
        );
        std::fs::write(
            &path,
            good.replace("max_permission='write'", "max_permission='root'"),
        )?;
        let verdict = RBACTiersCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("agents.example.max_permission \"root\" not in SSOT permission tiers")),
            "{verdict:?}"
        );
        Ok(())
    }

    #[test]
    fn cli_sql_safety_check_passes_clean_clis_and_fails_a_planted_legacy_transport(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join(LIBEXEC);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("mios-query"),
            "#!/bin/sh\n# post_sql( is only named in a comment\nmios-pg-query --exec-json \"$1\"\n",
        )?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        let verdict = CLISQLSafetyCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("1 subject")),
            "{verdict:?}"
        );
        std::fs::write(
            dir.join("mios-legacy"),
            "#!/usr/bin/env python3\nimport x\nx.post_sql(\"SELECT 1\")\n",
        )?;
        let verdict = CLISQLSafetyCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("usr/libexec/mios/mios-legacy:3: `post_sql(`")),
            "{verdict:?}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod empty_subject_tests {
    use super::*;
    use std::path::Path;

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn passes(check: &dyn Check, root: &Path) -> bool {
        matches!(
            check.run(&DriftCtx::new(root.into(), false)),
            Verdict::Pass(_)
        )
    }

    #[test]
    fn zero_byte_clis_are_not_scanned_subjects() {
        let temp = tempfile::tempdir().unwrap();
        put(temp.path(), "usr/libexec/mios/mios-x", "");
        assert!(!passes(&CLISQLSafetyCheck, temp.path()));
        put(
            temp.path(),
            "usr/libexec/mios/mios-x",
            "#!/bin/sh\necho ok\n",
        );
        assert!(passes(&CLISQLSafetyCheck, temp.path()));
    }
}
