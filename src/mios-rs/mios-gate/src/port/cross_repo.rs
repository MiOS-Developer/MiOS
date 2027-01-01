// AI-hint: Compares the shared surfaces of this checkout with a mios-bootstrap checkout, and requires every MIOS_* name to come from one SSOT path.
// AI-related: usr/share/mios/mios.toml, usr/share/mios/reference/alias-derivation.tsv, tools/native/mios-resolver/src/names.rs
use super::support::{at, json_ascii, text, toml_file, Check, Ctx, SSOT};
use mios_resolver::names::{canonical_name, get_aliases};
use mios_resolver::walk::walk;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[("namespace-bijection", namespace_bijection)];
pub const TOOLS: &[super::Tool] = &[
    ("check-cross-repo-equivalence.py", equivalence_tool),
    ("templates-parity.py", templates_tool),
];

const TEMPLATES: &str = "usr/share/mios/templates";
const DERIVATION: &str = "usr/share/mios/reference/alias-derivation.tsv";

/// `name` in `table` as a table: empty when absent, an error when it is anything else.
fn section(table: &Value, name: &str) -> Result<Table, String> {
    match table.get(name) {
        None => Ok(Table::new()),
        Some(Value::Table(t)) => Ok(t.clone()),
        Some(_) => Err(format!("[{name}] is not a table")),
    }
}

/// The strings of the array `key`; None when absent, an error when it is not an array of strings.
fn list(table: &Table, key: &str) -> Result<Option<Vec<String>>, String> {
    let Some(value) = table.get(key) else {
        return Ok(None);
    };
    let items = value.as_array().and_then(|a| {
        let strings = a.iter().map(|v| v.as_str().map(str::to_owned));
        strings.collect()
    });
    items
        .map(Some)
        .ok_or_else(|| format!("{key} is not an array of strings"))
}

/// Whether `table` says that only mios.git has what it names; then a copy in mios-bootstrap is a finding.
fn owned_here(table: &Table, name: &str) -> Result<bool, String> {
    let text = |key: &str| table.get(key).and_then(Value::as_str).map(str::trim);
    match text("owner") {
        None if !table.contains_key("owner") => Ok(false),
        Some("mios.git") if text("reason").is_some_and(|r| !r.is_empty()) => Ok(true),
        Some("mios.git") => Err(format!("[{name}] names an owner without a `reason`")),
        _ => Err(format!("[{name}] owner can only be \"mios.git\"")),
    }
}

/// Every file below `base` with its bytes; links to directories are not followed.
fn files(base: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    fn go(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            // A lossy name could match a different one in the other repository.
            let name = entry.file_name().into_string().map_err(|n| {
                std::io::Error::other(format!("{} is not a UTF-8 name", n.to_string_lossy()))
            })?;
            let name = format!("{prefix}{name}");
            let kind = std::fs::metadata(&path)
                .map_err(|e| std::io::Error::new(e.kind(), format!("{name}: {e}")))?;
            if kind.is_file() {
                out.insert(name, std::fs::read(&path)?);
            } else if kind.is_dir() && !path.is_symlink() {
                go(&path, &format!("{name}/"), out)?;
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    go(base, "", &mut out).map_err(|e| format!("{}: {e}", base.display()))?;
    Ok(out)
}

/// `--root DIR` and the sibling checkout when given; the error is the exit status to return.
fn options(args: &[String], name: &str, flag: &str) -> Result<(PathBuf, Option<String>), i32> {
    let usage = format!("usage: {name} [--root DIR] [{flag} DIR]");
    let (mut root, mut sibling) = (PathBuf::from("."), None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Err(0);
        }
        let (key, value) = match arg.split_once('=') {
            Some((key, value)) => (key, Some(value.to_owned())),
            // A flag in the value's place is a missing value, not a sibling that is absent.
            None => {
                let value = args.next().filter(|v| !v.starts_with("--"));
                (arg.as_str(), value.cloned())
            }
        };
        match value {
            Some(value) if key == "--root" => root = value.into(),
            Some(value) if key == flag => sibling = Some(value),
            _ => {
                eprintln!("{usage}\n{name}: error: bad argument {arg}");
                return Err(2);
            }
        }
    }
    Ok((root, sibling))
}

fn equivalence_tool(args: &[String]) -> i32 {
    let (root, sibling) = match options(args, "check-cross-repo-equivalence.py", "--bootstrap") {
        Ok(found) => found,
        Err(code) => return code,
    };
    match equivalence(&root, &sibling.unwrap_or_default()) {
        Err(why) => {
            eprintln!("{why}");
            2
        }
        Ok(check) if check.findings.is_empty() => {
            println!("{}", check.summary);
            0
        }
        Ok(check) => {
            check.findings.iter().for_each(|f| println!("DIVERGED {f}"));
            1
        }
    }
}

fn equivalence(root: &Path, sibling: &str) -> Result<Check, String> {
    let config = at(&toml_file(&root.join(SSOT))?, "dotfiles.cross_repo")
        .and_then(Value::as_table)
        .filter(|t| !t.is_empty())
        .cloned()
        .ok_or("[dotfiles.cross_repo] missing from the SSOT")?;
    let absent = |key: &str| format!("[dotfiles.cross_repo] has no {key}");
    let strings = |key: &str| list(&config, key)?.ok_or_else(|| absent(key));
    let string = |key: &str| {
        let value = config.get(key).and_then(Value::as_str);
        value.ok_or_else(|| absent(key))
    };

    let mut boot = sibling.to_owned();
    if boot.is_empty() {
        boot = std::env::var(string("env")?).unwrap_or_default();
    }
    if boot.is_empty() {
        // Joining an absolute candidate yields the candidate itself.
        let found = strings("sibling_candidates")?
            .into_iter()
            .find(|c| root.join(c).is_dir());
        boot = match found {
            Some(c) if c.starts_with('/') => c,
            Some(c) => std::fs::canonicalize(root.join(&c))
                .map_err(|e| format!("{c}: {e}"))?
                .to_string_lossy()
                .into_owned(),
            None => boot,
        };
    }
    if boot.is_empty() || !Path::new(&boot).is_dir() {
        return Ok(Check::pass(
            "cross-repo equivalence: sibling mios-bootstrap not present; skipped",
        ));
    }

    let mut bad = Vec::new();
    let candidates = strings("toml_candidates")?;
    let table = string("registry_table")?;
    let ours = registry_hash(root, &candidates, table)?;
    let theirs = registry_hash(Path::new(&boot), &candidates, table)?;
    let trees = strings("trees")?;
    if owned_here(&config, "dotfiles.cross_repo")? {
        let mut sides = vec![(format!("[{table}]"), ours.is_some(), theirs.is_some())];
        sides.extend(trees.iter().map(|rel| {
            let there = Path::new(&boot).join(rel).exists();
            (rel.clone(), root.join(rel).is_dir(), there)
        }));
        for (what, here, there) in sides {
            if !here {
                bad.push(format!("{what}: absent in mios.git, its owner"));
            }
            if there {
                bad.push(format!(
                    "{what}: only mios.git owns it, but bootstrap has one"
                ));
            }
        }
        let count = trees.len();
        return Ok(Check::of(
            bad,
            format!("cross-repo equivalence: registry and {count} trees are in mios.git alone"),
        ));
    }
    if ours.is_none() && theirs.is_none() {
        bad.push(format!("[{table}] absent in both repositories"));
    } else if ours != theirs {
        let short = |hash: &Option<String>| hash.as_deref().map_or("None", |h| &h[..12]).to_owned();
        bad.push(format!(
            "[{table}] differs (mios.git {} vs bootstrap {})",
            short(&ours),
            short(&theirs)
        ));
    }
    for rel in &trees {
        let (here, there) = (root.join(rel), Path::new(&boot).join(rel));
        let side = match (here.is_dir(), there.is_dir()) {
            (true, true) => {
                let (a, b) = (files(&here)?, files(&there)?);
                let names: BTreeSet<_> = a.keys().chain(b.keys()).collect();
                for name in names {
                    let side = match (a.get(name), b.get(name)) {
                        (Some(x), Some(y)) if x == y => continue,
                        (Some(_), Some(_)) => "bytes differ",
                        (Some(_), None) => "only in mios.git",
                        _ => "only in bootstrap",
                    };
                    bad.push(format!("{rel}/{name}: {side}"));
                }
                continue;
            }
            (true, false) => "bootstrap",
            (false, true) => "mios.git",
            (false, false) => "both repositories",
        };
        bad.push(format!("{rel}: absent in {side}"));
    }
    let count = trees.len();
    Ok(Check::of(
        bad,
        format!("cross-repo equivalence: registry and {count} trees identical in {boot}"),
    ))
}

/// The digest of `table` in the first candidate file `repo` has; None when either is absent.
fn registry_hash(
    repo: &Path,
    candidates: &[String],
    table: &str,
) -> Result<Option<String>, String> {
    let Some(path) = candidates
        .iter()
        .map(|c| repo.join(c))
        .find(|p| p.is_file())
    else {
        return Ok(None);
    };
    let doc = toml_file(&path)?;
    let Some(node) = at(&doc, table) else {
        return Ok(None);
    };
    let mut json = String::new();
    python_json(node, &mut json).map_err(|e| format!("{}: [{table}]: {e}", path.display()))?;
    Ok(Some(format!("{:x}", Sha256::digest(json))))
}

/// `json.dumps(value, sort_keys=True)`; the digest of it is part of a finding's text.
fn python_json(value: &Value, out: &mut String) -> Result<(), String> {
    match value {
        Value::String(s) => {
            let quoted = serde_json::to_string(s).map_err(|e| e.to_string())?;
            out.push_str(&json_ascii(&quoted));
        }
        Value::Integer(i) => out.push_str(&i.to_string()),
        Value::Float(f) => out.push_str(&format!("{f:?}")),
        Value::Boolean(b) => out.push_str(&b.to_string()),
        Value::Datetime(d) => return Err(format!("{d} has no JSON form")),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                out.push_str(if i > 0 { ", " } else { "" });
                python_json(item, out)?;
            }
            out.push(']');
        }
        Value::Table(table) => {
            out.push('{');
            let keys: BTreeMap<_, _> = table.iter().collect();
            for (i, (key, item)) in keys.into_iter().enumerate() {
                out.push_str(if i > 0 { ", " } else { "" });
                python_json(&Value::String(key.clone()), out)?;
                out.push_str(": ");
                python_json(item, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn templates_tool(args: &[String]) -> i32 {
    let (root, sibling) = match options(args, "templates-parity.py", "--sibling") {
        Ok(found) => found,
        Err(code) => return code,
    };
    let sibling = sibling
        .or_else(|| std::env::var("MIOS_BOOTSTRAP_ROOT").ok())
        .unwrap_or_default();
    let sibling = if sibling.is_empty() {
        root.join("../mios-bootstrap")
    } else {
        sibling.into()
    };
    match templates_parity(&root, &sibling) {
        Err(why) => {
            eprintln!("    {why}");
            2
        }
        Ok(check) if check.findings.is_empty() => {
            println!("[templates-parity] {}", check.summary);
            0
        }
        Ok(check) => {
            check.findings.iter().for_each(|f| eprintln!("    {f}"));
            1
        }
    }
}

fn templates_parity(root: &Path, sibling: &Path) -> Result<Check, String> {
    if !sibling.is_dir() {
        return Ok(Check::pass(
            "SOFT skip: mios-bootstrap checkout not found (set MIOS_BOOTSTRAP_ROOT)",
        ));
    }
    let here = toml_file(&root.join(SSOT))?;
    let candidates = ["mios.toml", SSOT].map(|c| sibling.join(c));
    let Some(path) = candidates.iter().find(|p| p.is_file()) else {
        return Err(format!(
            "{} has no mios.toml, so nothing was compared",
            sibling.display()
        ));
    };
    let there = toml_file(path)?;

    let declared = section(&here, "templates_parity")?;
    let names = |key| Ok::<_, String>(list(&declared, key)?.unwrap_or_default());
    let only_here = names("mios_only_keys")?;
    let only_there = names("bootstrap_only_keys")?;
    let diverged = names("diverged_files")?;
    let unexplained = match declared.get("reason") {
        None => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    };
    let mut bad = Vec::new();
    if unexplained && !(only_here.is_empty() && only_there.is_empty() && diverged.is_empty()) {
        bad.push("[templates_parity] declares divergence but `reason` is empty".to_owned());
    }

    let keys = |doc| -> Result<BTreeSet<String>, String> {
        Ok(section(doc, "templates")?
            .into_iter()
            .map(|(k, _)| k)
            .collect())
    };
    let (ours, theirs) = (keys(&here)?, keys(&there)?);
    let templates = |repo: &Path| {
        let base = repo.join(TEMPLATES);
        if base.is_dir() {
            files(&base)
        } else {
            Ok(BTreeMap::new())
        }
    };
    let (a, b) = (templates(root)?, templates(sibling)?);
    let all: BTreeSet<_> = a.keys().chain(b.keys()).collect();
    if ours.is_empty() && theirs.is_empty() && all.is_empty() {
        return Err(format!(
            "neither repository has [templates.*] keys or files under {TEMPLATES}, so nothing was compared"
        ));
    }
    if owned_here(&declared, "templates_parity")? {
        let copies = theirs.iter().map(|k| format!("[templates.{k}]"));
        let copies = copies.chain(b.keys().map(|n| format!("{TEMPLATES}/{n}")));
        bad.extend(copies.map(|c| format!("{c} is in mios-bootstrap, but only mios.git owns it")));
        let (keys, count) = (ours.len(), a.len());
        return Ok(Check::of(
            bad,
            format!("{keys} template keys and {count} template files are in mios.git alone"),
        ));
    }
    for key in ours.difference(&theirs).filter(|k| !only_here.contains(k)) {
        bad.push(format!(
            "[templates.{key}] only in mios.git (declare in mios_only_keys or mirror it)"
        ));
    }
    for key in theirs.difference(&ours).filter(|k| !only_there.contains(k)) {
        bad.push(format!(
            "[templates.{key}] only in mios-bootstrap (declare in bootstrap_only_keys or mirror it)"
        ));
    }

    for name in all.into_iter().filter(|n| !diverged.contains(n)) {
        let what = match (a.get(name), b.get(name)) {
            (Some(x), Some(y)) if x == y => continue,
            (Some(_), Some(_)) => "bytes differ between the repos",
            (Some(_), None) => "missing in mios-bootstrap",
            _ => "missing in mios.git",
        };
        bad.push(format!("{TEMPLATES}/{name} {what}"));
    }
    let shared = a.keys().filter(|n| b.contains_key(*n)).count();
    let keys = ours.intersection(&theirs).count();
    Ok(Check::of(
        bad,
        format!("{keys} template keys, {shared} template files compared"),
    ))
}

/// Operand: another mios.toml to read in place of the tree's own.
fn namespace_bijection(ctx: &Ctx) -> Check {
    let path = match ctx.args.first() {
        Some(path) => PathBuf::from(path),
        None => ctx.root.join(SSOT),
    };
    bijection(&ctx.root, &path).unwrap_or_else(Check::cannot_run)
}

fn bijection(root: &Path, path: &Path) -> Result<Check, String> {
    let data = toml_file(path)?;
    let allowed = list(&section(&data, "namespace_bijection")?, "allowed")?;
    let allowed: BTreeSet<_> = allowed.into_iter().flatten().collect();
    let stems = port_stems(root)?;
    let mut owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, _) in walk(&data) {
        let port = path
            .strip_prefix("ports.")
            .filter(|key| !key.starts_with("categories."));
        let mut names = match port {
            // The resolver holds the port table it was built with; the tree's own is what counts.
            Some(key) => stems.get(&fold(key)).map_or_else(Vec::new, |stem| {
                let names = [format!("MIOS_PORT_{stem}"), format!("MIOS_{stem}_PORT")];
                names.iter().map(|n| canonical_name(n)).collect()
            }),
            None => get_aliases(&path),
        };
        names.push(canonical_name(&path));
        for name in names {
            owners.entry(name).or_default().insert(path.clone());
        }
    }
    if owners.is_empty() {
        return Err(format!("{} holds no SSOT path", path.display()));
    }
    owners.retain(|_, paths| paths.len() > 1);
    let mut bad = Vec::new();
    for (name, paths) in owners.iter().filter(|(n, _)| !allowed.contains(*n)) {
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        bad.push(format!("{name} is derived from {}", paths.join(", ")));
    }
    for name in allowed.iter().filter(|n| !owners.contains_key(*n)) {
        bad.push(format!(
            "allowlist entry {name} no longer collides; remove it"
        ));
    }
    Ok(Check::of(
        bad,
        "namespace derivation is injective (allowlist honoured)",
    ))
}

fn fold(key: &str) -> String {
    key.to_uppercase().replace(['.', '-'], "_")
}

/// Folded `[ports]` key to the stem of its legacy names.
fn port_stems(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let table = text(&root.join(DERIVATION))?;
    let rows = table.lines().filter(|l| !l.starts_with('#'));
    let stems = rows.filter_map(|l| {
        let mut cols = l.split('\t');
        Some((fold(cols.next()?), cols.next()?.to_owned()))
    });
    let stems: BTreeMap<_, _> = stems.collect();
    if stems.is_empty() {
        return Err(format!("{DERIVATION} lists no port name"));
    }
    Ok(stems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::registrations::fixture::*;

    const SHARED: &str =
        "[dotfiles.registry.x]\nsurface = \"caf\u{e9}\"\non = true\n[templates.x]\nmatch = \"a\"\n";
    const CONFIG: &str = "[identity]
username = \"u\"
[ports]
old = 1
[dotfiles.cross_repo]
registry_table = \"dotfiles.registry\"
trees = [\"t\"]
toml_candidates = [\"mios.toml\", \"usr/share/mios/mios.toml\"]
env = \"MIOS_NOT_SET\"
sibling_candidates = [\"../none\"]
";
    const OURS: &str = "a/usr/share/mios/mios.toml";
    const THEIRS: &str = "b/mios.toml";
    const EQUIVALENT: &str = "ok: cross-repo equivalence: registry and 1 trees identical in ROOT/b";
    const NO_SIBLING: &str =
        "ok: cross-repo equivalence: sibling mios-bootstrap not present; skipped";
    const PARITY: &str = "ok: 1 template keys, 1 template files compared";
    const INJECTIVE: &str = "ok: namespace derivation is injective (allowlist honoured)";
    const NO_REASON: &str = "[templates_parity] declares divergence but `reason` is empty";

    const OWN_TREES: Edit = Swap(
        OURS,
        "trees =",
        "owner = \"mios.git\"\nreason = \"test\"\ntrees =",
    );
    const OWN_TEMPLATES: Edit = Swap(
        OURS,
        "[templates.x]",
        "[templates_parity]\nowner = \"mios.git\"\nreason = \"test\"\n[templates.x]",
    );

    /// Name, the comparison, the planted changes and what it says.
    type Row = (
        &'static str,
        What,
        &'static [Edit<'static>],
        &'static [&'static str],
    );
    enum What {
        /// With this sibling below the tree, or none given.
        Equivalence(Option<&'static str>),
        Templates(&'static str),
        /// Of this SSOT below the tree, or the repository's own.
        Names(Option<&'static str>),
    }
    use What::{Equivalence, Names, Templates};

    const ROWS: &[Row] = &[
        ("identical repositories", Equivalence(Some("b")), &[], &[EQUIVALENT]),
        ("a sibling that is not there", Equivalence(Some("nope")), &[], &[NO_SIBLING]),
        ("no sibling given or found", Equivalence(None), &[], &[NO_SIBLING]),
        ("a sibling found beside the tree", Equivalence(None), &[Swap(OURS, "\"../none\"", "\"../none\", \"../b\"")], &[EQUIVALENT]),
        (
            "every divergence between the repositories",
            Equivalence(Some("b")),
            &[
                Swap(THEIRS, "true", "1"),
                Put("b/t/d/same", "two"),
                Put("b/t/theirs", ""),
                Put("a/t/ours", ""),
            ],
            &[
                "[dotfiles.registry] differs (mios.git 27dc6be620e2 vs bootstrap ea206b223267)",
                "t/d/same: bytes differ",
                "t/ours: only in mios.git",
                "t/theirs: only in bootstrap",
            ],
        ),
        (
            "a registry and a tree only this repository has",
            Equivalence(Some("b")),
            &[Put(THEIRS, ""), Del("b/t")],
            &["[dotfiles.registry] differs (mios.git 27dc6be620e2 vs bootstrap None)", "t: absent in bootstrap"],
        ),
        (
            "a tree only the sibling has",
            Equivalence(Some("b")),
            &[Del("a/t")],
            &["t: absent in mios.git"],
        ),
        (
            "a registry and a tree neither repository has",
            Equivalence(Some("b")),
            &[Swap(OURS, "registry.x", "other"), Put(THEIRS, ""), Del("a/t"), Del("b/t")],
            &["[dotfiles.registry] absent in both repositories", "t: absent in both repositories"],
        ),
        (
            "a registry without a digest",
            Equivalence(Some("b")),
            &[Swap(OURS, "on = true", "on = 2030-01-02")],
            &["cannot run: ROOT/a/usr/share/mios/mios.toml: [dotfiles.registry]: 2030-01-02 has no JSON form"],
        ),
        ("no comparison declared", Equivalence(Some("b")), &[Swap(OURS, "cross_repo", "other")], &["cannot run: [dotfiles.cross_repo] missing from the SSOT"]),
        ("a comparison without its trees", Equivalence(Some("b")), &[Swap(OURS, "trees = [\"t\"]", "")], &["cannot run: [dotfiles.cross_repo] has no trees"]),
        ("trees that are no list", Equivalence(Some("b")), &[Swap(OURS, "[\"t\"]", "1")], &["cannot run: trees is not an array of strings"]),
        ("equivalence without an SSOT", Equivalence(Some("b")), &[Del(OURS)], &["cannot run: ROOT/a/usr/share/mios/mios.toml: No such file*"]),
        ("a sibling SSOT that does not parse", Equivalence(Some("b")), &[Put(THEIRS, "x = [")], &["cannot run: ROOT/b/mios.toml: *"]),
        (
            "what only this repository owns",
            Equivalence(Some("b")),
            &[OWN_TREES, Put(THEIRS, ""), Del("b/t")],
            &["ok: cross-repo equivalence: registry and 1 trees are in mios.git alone"],
        ),
        (
            "a copy of what only this repository owns",
            Equivalence(Some("b")),
            &[OWN_TREES],
            &["[dotfiles.registry]: only mios.git owns it, but bootstrap has one", "t: only mios.git owns it, but bootstrap has one"],
        ),
        (
            "an owner that lost what it owns",
            Equivalence(Some("b")),
            &[OWN_TREES, Put(THEIRS, ""), Del("b/t"), Del("a/t")],
            &["t: absent in mios.git, its owner"],
        ),
        ("an owner without a reason", Equivalence(Some("b")), &[OWN_TREES, Swap(OURS, "\"test\"", "\" \"")], &["cannot run: [dotfiles.cross_repo] names an owner without a `reason`"]),
        ("another owner", Equivalence(Some("b")), &[OWN_TREES, Swap(OURS, "\"mios.git\"", "\"x\"")], &["cannot run: [dotfiles.cross_repo] owner can only be \"mios.git\""]),
        // [templates.*] and the files below usr/share/mios/templates.
        ("identical templates", Templates("b"), &[], &[PARITY]),
        ("no sibling to compare templates with", Templates("nope"), &[], &["ok: SOFT skip: mios-bootstrap checkout not found (set MIOS_BOOTSTRAP_ROOT)"]),
        (
            "every template divergence",
            Templates("b"),
            &[
                Swap(OURS, "[templates.x]", "[templates.ours]\n[templates.x]"),
                Swap(THEIRS, "[templates.x]", "[templates.theirs]\n[templates.x]"),
                Put("b/usr/share/mios/templates/x", "two"),
                Put("a/usr/share/mios/templates/crate/a", ""),
                Put("b/usr/share/mios/templates/b", ""),
            ],
            &[
                "[templates.ours] only in mios.git (declare in mios_only_keys or mirror it)",
                "[templates.theirs] only in mios-bootstrap (declare in bootstrap_only_keys or mirror it)",
                "usr/share/mios/templates/b missing in mios.git",
                "usr/share/mios/templates/crate/a missing in mios-bootstrap",
                "usr/share/mios/templates/x bytes differ between the repos",
            ],
        ),
        (
            "declared divergence without a reason",
            Templates("b"),
            &[
                Swap(OURS, "[templates.x]", "[templates.ours]\n[templates_parity]\nmios_only_keys = [\"ours\"]\nreason = \" \"\n[templates.x]"),
            ],
            &[NO_REASON],
        ),
        (
            "declared divergence with a reason",
            Templates("b"),
            &[
                Swap(OURS, "[templates.x]", "[templates.ours]\n[templates_parity]\nmios_only_keys = [\"ours\"]\nbootstrap_only_keys = [\"theirs\"]\ndiverged_files = [\"x\", \"b\", \"crate/a\"]\nreason = \"test\"\n[templates.x]"),
                Swap(THEIRS, "[templates.x]", "[templates.theirs]\n[templates.x]"),
                Put("b/usr/share/mios/templates/x", "two"),
                Put("a/usr/share/mios/templates/crate/a", ""),
                Put("b/usr/share/mios/templates/b", ""),
            ],
            &[PARITY],
        ),
        (
            "templates only this repository owns",
            Templates("b"),
            &[OWN_TEMPLATES, Swap(THEIRS, "templates.x", "x"), Del("b/usr/share/mios/templates")],
            &["ok: 1 template keys and 1 template files are in mios.git alone"],
        ),
        (
            "a copy of a template only this repository owns",
            Templates("b"),
            &[OWN_TEMPLATES],
            &["[templates.x] is in mios-bootstrap, but only mios.git owns it", "usr/share/mios/templates/x is in mios-bootstrap, but only mios.git owns it"],
        ),
        (
            "no template on either side",
            Templates("b"),
            &[Swap(OURS, "templates.x", "x"), Swap(THEIRS, "templates.x", "x"), Del("a/usr/share/mios/templates"), Del("b/usr/share/mios/templates")],
            &["cannot run: neither repository has [templates.*] keys or files under usr/share/mios/templates, so nothing was compared"],
        ),
        ("a sibling without an SSOT", Templates("b"), &[Del(THEIRS)], &["cannot run: ROOT/b has no mios.toml, so nothing was compared"]),
        ("templates without an SSOT", Templates("b"), &[Del(OURS)], &["cannot run: ROOT/a/usr/share/mios/mios.toml: No such file*"]),
        // MIOS_* names and the SSOT paths they come from.
        ("one path per name", Names(None), &[], &[INJECTIVE]),
        (
            "a name two paths derive",
            Names(None),
            &[Swap(OURS, "[identity]", "MIOS_USER = 1\n[identity]")],
            &["MIOS_USER is derived from MIOS_USER, identity.username"],
        ),
        (
            "two tables whose names fold together",
            Names(None),
            &[Swap(OURS, "[identity]", "[ports_x]\nzz = 1\n[mios_ports_x]\nzz = 2\n[identity]")],
            &["MIOS_PORTS_X_ZZ is derived from mios_ports_x.zz, ports_x.zz"],
        ),
        (
            "ports that share a legacy name, one of them allowed, and a stale allowance",
            Names(None),
            &[Swap(OURS, "old = 1", "old = 1\nweb_ui = 2\n[namespace_bijection]\nallowed = [\"MIOS_PORT_WEB\", \"MIOS_STALE\"]")],
            &[
                "MIOS_WEB_PORT is derived from ports.old, ports.web_ui",
                "allowlist entry MIOS_STALE no longer collides; remove it",
            ],
        ),
        (
            "ports that share a legacy name, all allowed",
            Names(None),
            &[Swap(OURS, "old = 1", "old = 1\nweb_ui = 2\n[namespace_bijection]\nallowed = [\"MIOS_PORT_WEB\", \"MIOS_WEB_PORT\"]")],
            &[INJECTIVE],
        ),
        ("an allowlist that is no list", Names(None), &[Swap(OURS, "[identity]", "[namespace_bijection]\nallowed = 1\n[identity]")], &["cannot run: allowed is not an array of strings"]),
        ("an empty SSOT", Names(None), &[Put(OURS, "")], &["cannot run: ROOT/a/usr/share/mios/mios.toml holds no SSOT path"]),
        ("names without an SSOT", Names(None), &[Del(OURS)], &["cannot run: ROOT/a/usr/share/mios/mios.toml: No such file*"]),
        (
            "another SSOT as operand",
            Names(Some("b/mios.toml")),
            &[Put("b/mios.toml", "MIOS_USER = 1\n[identity]\nusername = \"u\"\n")],
            &["MIOS_USER is derived from MIOS_USER, identity.username"],
        ),
        ("no port names", Names(None), &[Del("a/usr/share/mios/reference")], &["cannot run: ROOT/a/usr/share/mios/reference/alias-derivation.tsv: No such file*"]),
        (
            "an empty list of port names",
            Names(None),
            &[Put("a/usr/share/mios/reference/alias-derivation.tsv", "# key\tstem\n")],
            &["cannot run: usr/share/mios/reference/alias-derivation.tsv lists no port name"],
        ),
    ];

    #[test]
    fn two_repositories_and_their_names_agree_or_every_difference_is_named() {
        let mut table = Rows::default();
        for (name, what, edits, want) in ROWS {
            let tmp = tree(&[
                (OURS, &format!("{CONFIG}{SHARED}")),
                (THEIRS, SHARED),
                ("a/t/d/same", "one"),
                ("b/t/d/same", "one"),
                ("a/usr/share/mios/templates/x", "one"),
                ("b/usr/share/mios/templates/x", "one"),
                (
                    &format!("a/{DERIVATION}"),
                    "# key\tstem\nweb-ui\tWEB\nold\tWEB\n",
                ),
            ]);
            // A sibling found from the SSOT is reported by its real path.
            let base = std::fs::canonicalize(tmp.path()).unwrap();
            plant(&base, edits);
            let root = base.join("a");
            let check = match what {
                Equivalence(sibling) => {
                    let sibling = sibling.map(|s| base.join(s).to_str().unwrap().to_owned());
                    equivalence(&root, &sibling.unwrap_or_default())
                }
                Templates(sibling) => templates_parity(&root, &base.join(sibling)),
                Names(operand) => Ok(namespace_bijection(&Ctx {
                    root,
                    args: operand
                        .iter()
                        .map(|o| base.join(o).to_str().unwrap().to_owned())
                        .collect(),
                })),
            };
            let check = check.unwrap_or_else(Check::cannot_run);
            table.row(name, &said(check, &base), want);
        }
        table.done();
    }

    #[test]
    fn the_programs_tell_a_missing_value_from_an_absent_sibling() {
        let given = "Ok((\"a\", Some(\"b\")))";
        let mut table = Rows::default();
        for (args, want) in [
            (&["--root", "a", "--sibling=b"][..], given),
            (&["--sibling", "b", "--root=a"], given),
            (&[], "Ok((\".\", None))"),
            (&["--sibling", "--root"], "Err(2)"),
            (&["--sibling"], "Err(2)"),
            (&["--other", "b"], "Err(2)"),
            (&["--help"], "Err(0)"),
        ] {
            let owned: Vec<_> = args.iter().map(|a| (*a).to_owned()).collect();
            let got = options(&owned, "tool", "--sibling");
            table.row(&format!("{args:?}"), &[format!("{got:?}")], &[want]);
        }
        table.done();
    }
}
