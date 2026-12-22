// AI-hint: Compares the shared surfaces of this checkout with a mios-bootstrap checkout, and requires every MIOS_* name to come from one SSOT path.
// AI-related: usr/share/mios/mios.toml, usr/share/mios/reference/alias-derivation.tsv, tools/native/mios-resolver/src/names.rs
use super::support::{at, text, toml_file, Check, Ctx, SSOT};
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
    let trees = strings("trees")?;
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
            for c in quoted.chars() {
                if (' '..='~').contains(&c) {
                    out.push(c);
                } else {
                    for unit in c.encode_utf16(&mut [0; 2]) {
                        out.push_str(&format!("\\u{unit:04x}"));
                    }
                }
            }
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
        return Ok(Check::pass("SOFT skip: sibling has no mios.toml"));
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
    Ok(rows
        .filter_map(|l| {
            let mut cols = l.split('\t');
            Some((fold(cols.next()?), cols.next()?.to_owned()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, body: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    const REGISTRY: &str = "[dotfiles.registry.x]\nsurface = \"caf\u{e9}\"\non = true\n";

    fn equivalence_pair(tmp: &Path) -> (PathBuf, String) {
        let config = "[dotfiles.cross_repo]\nregistry_table = \"dotfiles.registry\"\ntrees = [\"t\"]\ntoml_candidates = [\"mios.toml\", \"usr/share/mios/mios.toml\"]\nenv = \"MIOS_NOT_SET\"\nsibling_candidates = []\n";
        let (a, b) = (tmp.join("a"), tmp.join("b"));
        write(&a, SSOT, &format!("{config}{REGISTRY}"));
        write(&b, "mios.toml", REGISTRY);
        for repo in [&a, &b] {
            write(repo, "t/d/same", "one");
        }
        (a, b.to_str().unwrap().to_owned())
    }

    #[test]
    fn identical_repositories_are_equivalent_and_an_absent_sibling_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = equivalence_pair(tmp.path());
        let check = equivalence(&a, &b).unwrap();
        assert!(check.findings.is_empty(), "{check:?}");
        assert!(check.summary.contains("registry and 1 trees identical in"));
        for absent in ["/nonexistent", ""] {
            let check = equivalence(&a, absent).unwrap();
            assert!(check.findings.is_empty() && check.summary.ends_with("; skipped"));
        }
    }

    #[test]
    fn a_flag_without_its_value_is_a_usage_error_not_an_absent_sibling() {
        let run = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(|a| (*a).to_owned()).collect();
            options(&args, "tool", "--sibling")
        };
        assert_eq!(run(&["--sibling", "--root"]), Err(2));
        assert_eq!(run(&["--sibling"]), Err(2));
        let given = (PathBuf::from("a"), Some("b".to_owned()));
        assert_eq!(run(&["--root", "a", "--sibling=b"]), Ok(given));
    }

    #[test]
    fn every_divergence_between_the_repositories_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = equivalence_pair(tmp.path());
        let sibling = Path::new(&b);
        write(sibling, "mios.toml", &REGISTRY.replace("true", "1"));
        write(sibling, "t/d/same", "two");
        write(sibling, "t/theirs", "");
        write(&a, "t/ours", "");
        assert_eq!(
            equivalence(&a, &b).unwrap().findings,
            [
                "[dotfiles.registry] differs (mios.git 27dc6be620e2 vs bootstrap ea206b223267)",
                "t/d/same: bytes differ",
                "t/ours: only in mios.git",
                "t/theirs: only in bootstrap",
            ]
        );
    }

    #[test]
    fn a_subject_neither_repository_has_is_not_equivalent() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = equivalence_pair(tmp.path());
        let ssot = std::fs::read_to_string(a.join(SSOT)).unwrap();
        write(&a, SSOT, &ssot.replace("registry.x", "other"));
        write(Path::new(&b), "mios.toml", "");
        for repo in [a.as_path(), Path::new(&b)] {
            std::fs::remove_dir_all(repo.join("t")).unwrap();
        }
        assert_eq!(
            equivalence(&a, &b).unwrap().findings,
            [
                "[dotfiles.registry] absent in both repositories",
                "t: absent in both repositories",
            ]
        );
    }

    #[test]
    fn template_keys_and_files_match_or_are_declared_with_a_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        write(&a, SSOT, "[templates.x]\n[templates.ours]\n");
        write(&b, "mios.toml", "[templates.x]\n[templates.theirs]\n");
        for (repo, file, body) in [
            (&a, "x", "one"),
            (&b, "x", "two"),
            (&a, "crate/a", ""),
            (&b, "b", ""),
        ] {
            write(repo, &format!("{TEMPLATES}/{file}"), body);
        }
        assert_eq!(
            templates_parity(&a, &b).unwrap().findings,
            [
                "[templates.ours] only in mios.git (declare in mios_only_keys or mirror it)",
                "[templates.theirs] only in mios-bootstrap (declare in bootstrap_only_keys or mirror it)",
                "usr/share/mios/templates/b missing in mios.git",
                "usr/share/mios/templates/crate/a missing in mios-bootstrap",
                "usr/share/mios/templates/x bytes differ between the repos",
            ]
        );

        let declared = "[templates.x]\n[templates.ours]\n[templates_parity]\nmios_only_keys = [\"ours\"]\nbootstrap_only_keys = [\"theirs\"]\ndiverged_files = [\"x\", \"b\", \"crate/a\"]\n";
        write(&a, SSOT, declared);
        assert_eq!(
            templates_parity(&a, &b).unwrap().findings,
            ["[templates_parity] declares divergence but `reason` is empty"]
        );
        write(&a, SSOT, &format!("{declared}reason = \"test\"\n"));
        let check = templates_parity(&a, &b).unwrap();
        assert!(check.findings.is_empty(), "{check:?}");
        assert_eq!(check.summary, "1 template keys, 1 template files compared");
    }

    #[test]
    fn a_name_two_paths_derive_must_be_allowlisted_and_the_allowlist_current() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run = || {
            namespace_bijection(&Ctx {
                root: root.to_owned(),
                args: Vec::new(),
            })
        };
        write(root, DERIVATION, "# key\tstem\nweb-ui\tWEB\nold\tWEB\n");
        write(
            root,
            SSOT,
            "[identity]\nusername = \"u\"\n[ports]\nold = 1\n",
        );
        let clean = run();
        assert!(clean.findings.is_empty() && clean.cannot_run.is_none());

        write(
            root,
            SSOT,
            "MIOS_USER = 1\n[identity]\nusername = \"u\"\n[ports]\nold = 1\nweb_ui = 2\n[namespace_bijection]\nallowed = [\"MIOS_PORT_WEB\", \"MIOS_STALE\"]\n",
        );
        assert_eq!(
            run().findings,
            [
                "MIOS_USER is derived from MIOS_USER, identity.username",
                "MIOS_WEB_PORT is derived from ports.old, ports.web_ui",
                "allowlist entry MIOS_STALE no longer collides; remove it",
            ]
        );
        std::fs::remove_file(root.join(DERIVATION)).unwrap();
        assert!(run().cannot_run.is_some());
    }
}
