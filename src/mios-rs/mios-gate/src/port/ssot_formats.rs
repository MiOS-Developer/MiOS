// AI-hint: Checks that every [variants] entry and every [deploy.formats] entry of mios.toml names only things that exist, and that nothing buildable is left undeclared.
// AI-related: usr/share/mios/mios.toml, Justfile, config/artifacts, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{repr, repr_list, repr_str, ssot, text_lossy, Check};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("variant-registry", |ctx| {
        variant_registry(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("deploy-formats", |ctx| {
        deploy_formats(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const STATUSES: [&str; 3] = ["shipping", "partial", "design"];
const VARIANT_REQUIRED: [&str; 8] = [
    "title",
    "summary",
    "target",
    "config",
    "archetype",
    "artifacts",
    "doc",
    "status",
];
// The verifier requires a match for every "artifacts" glob, so a format without
// the key is one whose absence the publish gate cannot notice.
const FORMAT_REQUIRED: [&str; 8] = [
    "title",
    "summary",
    "target",
    "recipe",
    "medium",
    "gui",
    "status",
    "artifacts",
];
/// Justfile targets that orchestrate or post-process rather than produce a deployable artifact.
/// Listed so that a new artifact target cannot hide here.
const NOT_A_FORMAT: [&str; 15] = [
    "build",
    "build-logged",
    "build-verbose",
    "all",
    "publish",
    "rechunk",
    "rechunk-conv",
    "artifact",
    "sbom",
    "verify-images",
    "cloud-build",
    "embed-log",
    "log-bootstrap",
    "build-and-log",
    "all-bootstrap",
];

type Entries = BTreeMap<String, Value>;

/// The table at `dotted`, sorted by key; empty when absent, an error when it is no table.
fn table(ssot: &Value, dotted: &str) -> Result<Entries, String> {
    let mut found = ssot;
    for key in dotted.split('.') {
        let Some(next) = found.get(key) else {
            return if found.is_table() {
                Ok(Entries::new())
            } else {
                Err(format!("[{dotted}] sits below a value that is not a table"))
            };
        };
        found = next;
    }
    let found = found
        .as_table()
        .ok_or_else(|| format!("[{dotted}] is not a table"))?;
    Ok(found.clone().into_iter().collect())
}

/// The value of `key`, unless it is one of the empty values that mean "none".
fn set<'a>(spec: &'a Value, key: &str) -> Option<&'a Value> {
    spec.get(key).filter(|v| match v {
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Table(t) => !t.is_empty(),
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::Boolean(b) => *b,
        Value::Datetime(_) => true,
    })
}

fn set_path<'a>(spec: &'a Value, key: &str, at: &str) -> Result<Option<&'a str>, String> {
    set(spec, key)
        .map(|v| {
            v.as_str()
                .ok_or_else(|| format!("{at} {key} is not a string"))
        })
        .transpose()
}

fn list<'a>(spec: &'a Value, key: &str, at: &str) -> Result<&'a [Value], String> {
    match set(spec, key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(format!("{at} {key} is not a list")),
    }
}

/// A convention from [variants.naming], or its default.
fn word<'a>(naming: &'a Entries, key: &str, default: &'a str) -> Result<&'a str, String> {
    naming.get(key).map_or(Ok(default), |v| {
        v.as_str()
            .ok_or_else(|| format!("[variants.naming].{key} is not a string"))
    })
}

fn shown(value: &Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
}

fn names(value: &Value, known: &Entries) -> bool {
    value.as_str().is_some_and(|v| known.contains_key(v))
}

/// Findings both registries share: absent required fields, in the order given.
fn missing<'a>(
    spec: &'a Value,
    at: &'a str,
    required: &'a [&str],
) -> impl Iterator<Item = String> + 'a {
    required
        .iter()
        .filter(|field| spec.get(field).is_none())
        .map(move |field| format!("{at} is missing {field}"))
}

fn bad_status(spec: &Value, at: &str) -> Option<String> {
    let status = spec.get("status");
    if status
        .and_then(Value::as_str)
        .is_some_and(|s| STATUSES.contains(&s))
    {
        return None;
    }
    let status = status.map_or("None".to_owned(), repr);
    Some(format!(
        "{at} status {status} is not one of {}",
        repr_list(&STATUSES)
    ))
}

fn with_status<'a>(entries: &'a Entries, status: &str) -> Vec<&'a String> {
    let held = |spec: &Value| spec.get("status").and_then(Value::as_str) == Some(status);
    entries
        .iter()
        .filter(|(_, s)| held(s))
        .map(|(k, _)| k)
        .collect()
}

fn formats(ssot: &Value) -> Result<Entries, String> {
    let mut formats = table(ssot, "deploy.formats")?;
    formats.retain(|_, spec| spec.is_table());
    Ok(formats)
}

fn variant_registry(root: &Path) -> Result<Check, String> {
    let ssot = ssot(root)?;
    let entries = table(&ssot, "variants.entries")?;
    if entries.is_empty() {
        return Ok(Check::of(
            vec!["[variants.entries] is empty -- a registry with no entries passes every check it has and states nothing".into()],
            "",
        ));
    }
    let naming = table(&ssot, "variants.naming")?;
    let editions = table(&ssot, "editions")?;
    let archetypes = table(&ssot, "blade.archetypes")?;
    let formats = formats(&ssot)?;

    let charset = word(&naming, "key_charset", "a-z0-9-")?;
    let key_re = Regex::new(&format!(r"^[{charset}]+\n?$"))
        .map_err(|e| format!("[variants.naming].key_charset: {e}"))?;
    let prefix = word(&naming, "prefix", "MiOS")?;
    let start = format!("{prefix}{}", word(&naming, "separator", "-")?);
    let base = word(&naming, "base", "mios")?;

    let mut found = Vec::new();
    let mut claimed = BTreeSet::new();
    for (key, spec) in &entries {
        let at = format!("[variants.entries.{key}]");
        if !spec.is_table() {
            return Err(format!("{at} is not a table"));
        }
        found.extend(missing(spec, &at, &VARIANT_REQUIRED));
        if !key_re.is_match(key) {
            found.push(format!(
                "{at} key breaks {}",
                word(&naming, "key_pattern", "")?
            ));
        }

        let title = spec.get("title").map(shown).unwrap_or_default();
        let quoted = repr_str(&title);
        if key == base {
            if title != prefix {
                found.push(format!(
                    "{at} the base variant is titled {quoted}, expected {}",
                    repr_str(prefix)
                ));
            }
        } else if !title.starts_with(&start) {
            found.push(format!(
                "{at} title {quoted} does not follow {}",
                word(&naming, "title_pattern", "")?
            ));
        } else if title.to_lowercase() != *key {
            found.push(format!(
                "{at} title {quoted} and key {} are not the same name in two registers",
                repr_str(key)
            ));
        }
        found.extend(bad_status(spec, &at));

        for name in list(spec, "config", &at)? {
            if name.as_str().and_then(|n| ssot.get(n)).is_none() {
                found.push(format!(
                    "{at} config names [{}], which the SSOT does not define",
                    shown(name)
                ));
            }
        }
        if let Some(edition) = set(spec, "edition") {
            claimed.extend(edition.as_str());
            if !names(edition, &editions) {
                found.push(format!(
                    "{at} edition {} is not in [editions]",
                    repr(edition)
                ));
            }
        }
        if let Some(archetype) = set(spec, "archetype").filter(|a| !names(a, &archetypes)) {
            found.push(format!(
                "{at} archetype {} is not in [blade.archetypes]",
                repr(archetype)
            ));
        }
        for artifact in list(spec, "artifacts", &at)? {
            if !names(artifact, &formats) {
                found.push(format!(
                    "{at} artifact {} is not a declared deployment format",
                    repr(artifact)
                ));
            }
        }
        if let Some(doc) = set_path(spec, "doc", &at)?.filter(|d| !root.join(d).is_file()) {
            found.push(format!("{at} doc {doc} does not exist"));
        }
    }
    for edition in editions.keys().filter(|e| !claimed.contains(e.as_str())) {
        found.push(format!("[editions.{edition}] is claimed by no variant -- an edition nobody ships is configuration for nothing"));
    }

    let design = with_status(&entries, "design");
    match table(&ssot, "variants")?.get("max_design_variants") {
        None => found.push("[variants] has no max_design_variants -- an absent ceiling lets a design doc stay the deliverable".into()),
        Some(ceiling) => {
            let ceiling = ceiling
                .as_integer()
                .ok_or("[variants].max_design_variants is not an integer")?;
            if design.len() as i64 > ceiling {
                found.push(format!(
                    "variants still in design {} > ceiling {ceiling}: {}",
                    design.len(),
                    repr_list(&design)
                ));
            }
        }
    }
    Ok(Check::of(
        found,
        format!(
            "{} variant(s); {} shipping, {} partial, {} design",
            entries.len(),
            with_status(&entries, "shipping").len(),
            with_status(&entries, "partial").len(),
            design.len()
        ),
    ))
}

/// Each Justfile target with its text up to the next one; the first definition of a name counts.
fn just_targets(just: &str) -> Result<BTreeMap<&str, &str>, String> {
    let header = Regex::new(r"(?m)^([a-z0-9][a-z0-9_-]*):").map_err(|e| e.to_string())?;
    let heads: Vec<_> = header.find_iter(just).collect();
    let mut targets = BTreeMap::new();
    for (i, head) in heads.iter().enumerate() {
        let end = heads.get(i + 1).map_or(just.len(), |next| next.start());
        let name = head.as_str().trim_end_matches(':');
        targets.entry(name).or_insert(&just[head.start()..end]);
    }
    Ok(targets)
}

fn base_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

fn deploy_formats(root: &Path) -> Result<Check, String> {
    let ssot = ssot(root)?;
    let formats = formats(&ssot)?;
    if formats.is_empty() {
        return Ok(Check::of(
            vec!["[deploy.formats] is empty -- a matrix with no entries supports nothing and passes every check it has".into()],
            "",
        ));
    }

    let mut found = Vec::new();
    let mut just = String::new();
    let path = root.join("Justfile");
    if path.is_file() {
        just = text_lossy(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .replace('\r', "\n");
    } else {
        found.push("Justfile is missing -- no format can be built".into());
    }
    let targets = just_targets(&just)?;

    let mut claimed_recipes = BTreeSet::new();
    let mut declared_targets = BTreeSet::new();
    for (name, spec) in &formats {
        let at = format!("[deploy.formats.{name}]");
        found.extend(missing(spec, &at, &FORMAT_REQUIRED));
        // The registry format writes no file.
        let medium = spec.get("medium").and_then(Value::as_str);
        if set(spec, "artifacts").is_none() && medium != Some("container registry") {
            found.push(format!("{at} declares no artifacts globs, so a build that produces no {name} file passes verify-images unnoticed"));
        }
        found.extend(bad_status(spec, &at));
        // An empty list or table is no way to say "no target".
        let target = set(spec, "target")
            .or_else(|| spec.get("target").filter(|t| t.is_array() || t.is_table()));
        if let Some(target) = target {
            declared_targets.extend(target.as_str());
            if !target.as_str().is_some_and(|t| targets.contains_key(t)) {
                found.push(format!(
                    "{at} names target {}, which the Justfile does not define",
                    repr(target)
                ));
            }
        }
        if let Some(recipe) = set_path(spec, "recipe", &at)? {
            claimed_recipes.insert(base_name(recipe));
            if !root.join(recipe).is_file() {
                found.push(format!("{at} recipe {recipe} does not exist"));
            }
        }
    }
    let matrix = &ssot["deploy"]["formats"];
    if let Some(shared) = set_path(matrix, "shared_recipe", "[deploy.formats]")? {
        claimed_recipes.insert(base_name(shared));
        if !root.join(shared).is_file() {
            found.push(format!(
                "[deploy.formats].shared_recipe {shared} does not exist"
            ));
        }
    }

    let recipes = root.join("config/artifacts");
    if recipes.is_dir() {
        let mut files = BTreeSet::new();
        for entry in
            std::fs::read_dir(&recipes).map_err(|e| format!("{}: {e}", recipes.display()))?
        {
            let entry = entry.map_err(|e| format!("{}: {e}", recipes.display()))?;
            files.insert(entry.file_name().to_string_lossy().into_owned());
        }
        for file in files
            .difference(&claimed_recipes)
            .filter(|f| f.ends_with(".toml"))
        {
            found.push(format!("config/artifacts/{file} is claimed by no format -- a recipe nothing builds from is configuration for nothing"));
        }
    }

    // Creating the output directory is what a producing target does; a status
    // target only reads the same paths.
    // Python's \s also takes the separators 0x1c-0x1f.
    let writes =
        Regex::new(r"mkdir[\s\x1c-\x1f]+-p[\s\x1c-\x1f]+build/").map_err(|e| e.to_string())?;
    for (target, body) in &targets {
        if !NOT_A_FORMAT.contains(target)
            && !declared_targets.contains(target)
            && writes.is_match(body)
        {
            found.push(format!(
                "Justfile target {} writes a deployable artifact and is in no [deploy.formats] entry",
                repr_str(target)
            ));
        }
    }
    for (name, spec) in &table(&ssot, "variants.entries")? {
        let at = format!("[variants.entries.{name}]");
        if !spec.is_table() {
            return Err(format!("{at} is not a table"));
        }
        for artifact in list(spec, "artifacts", &at)? {
            if !names(artifact, &formats) {
                found.push(format!(
                    "{at} ships {}, which [deploy.formats] does not define",
                    repr(artifact)
                ));
            }
        }
    }
    Ok(Check::of(
        found,
        format!(
            "{} format(s), {} shipping; every target and recipe resolves",
            formats.len(),
            with_status(&formats, "shipping").len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = r#"
[editions.mios]
[blade.archetypes]
hybrid = []
[variants]
max_design_variants = 0
[variants.naming]
key_pattern = "mios-<suffix>"
title_pattern = "MiOS-<Suffix>"
[variants.entries.mios]
title = "MiOS"
summary = "s"
target = "t"
config = ["blade"]
edition = "mios"
archetype = "hybrid"
artifacts = ["iso"]
doc = "manual.md"
status = "shipping"
[deploy.formats]
shared_recipe = "config/artifacts/bib.toml"
[deploy.formats.iso]
title = "t"
summary = "s"
target = "iso"
recipe = "config/artifacts/iso.toml"
medium = "disk"
gui = "g"
artifacts = ["*.iso"]
status = "shipping"
"#;
    const JUSTFILE: &str = "iso: build\n    mkdir -p build/iso\nstatus:\n    ls build/\n";

    fn tree(ssot: &str, justfile: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["usr/share/mios", "config/artifacts"] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        for (file, body) in [
            (super::super::support::SSOT, ssot),
            ("Justfile", justfile),
            ("manual.md", ""),
            ("config/artifacts/bib.toml", ""),
            ("config/artifacts/iso.toml", ""),
        ] {
            std::fs::write(tmp.path().join(file), body).unwrap();
        }
        tmp
    }

    #[test]
    fn a_consistent_tree_is_clean() {
        let tmp = tree(TREE, JUSTFILE);
        let variants = variant_registry(tmp.path()).unwrap();
        assert_eq!(variants.findings, [""; 0]);
        assert_eq!(
            variants.summary,
            "1 variant(s); 1 shipping, 0 partial, 0 design"
        );
        let formats = deploy_formats(tmp.path()).unwrap();
        assert_eq!(formats.findings, [""; 0]);
        assert_eq!(
            formats.summary,
            "1 format(s), 1 shipping; every target and recipe resolves"
        );
    }

    #[test]
    fn a_variant_naming_what_does_not_exist_is_found() {
        let broken = TREE.replace("doc = \"manual.md\"\n", "").replace(
            "[deploy.formats]\n",
            r#"[variants.entries.Mios_x]
title = "MiOS-DEV"
config = ["nosuch"]
edition = "gone"
archetype = "lost"
artifacts = ["zip"]
doc = "no.md"
status = "design"
[editions.unsold]
[deploy.formats]
"#,
        );
        let tmp = tree(&broken, JUSTFILE);
        assert_eq!(
            variant_registry(tmp.path()).unwrap().findings,
            [
                "[variants.entries.Mios_x] is missing summary",
                "[variants.entries.Mios_x] is missing target",
                "[variants.entries.Mios_x] key breaks mios-<suffix>",
                "[variants.entries.Mios_x] title 'MiOS-DEV' and key 'Mios_x' are not the same name in two registers",
                "[variants.entries.Mios_x] config names [nosuch], which the SSOT does not define",
                "[variants.entries.Mios_x] edition 'gone' is not in [editions]",
                "[variants.entries.Mios_x] archetype 'lost' is not in [blade.archetypes]",
                "[variants.entries.Mios_x] artifact 'zip' is not a declared deployment format",
                "[variants.entries.Mios_x] doc no.md does not exist",
                "[variants.entries.mios] is missing doc",
                "[editions.unsold] is claimed by no variant -- an edition nobody ships is configuration for nothing",
                "variants still in design 1 > ceiling 0: ['Mios_x']",
            ]
        );
    }

    #[test]
    fn a_format_nothing_builds_and_a_build_nothing_declares_are_found() {
        let broken = TREE
            .replace("target = \"iso\"", "target = \"gone\"")
            .replace("artifacts/iso.toml", "artifacts/no.toml")
            .replace("artifacts = [\"*.iso\"]", "artifacts = []")
            .replace("artifacts = [\"iso\"]", "artifacts = [\"zip\"]")
            .replace("gui = \"g\"\n", "");
        let broken = format!(
            "{}status = \"done\"\n",
            broken.trim_end_matches("status = \"shipping\"\n")
        );
        let tmp = tree(&broken, JUSTFILE);
        assert_eq!(
            deploy_formats(tmp.path()).unwrap().findings,
            [
                "[deploy.formats.iso] is missing gui",
                "[deploy.formats.iso] declares no artifacts globs, so a build that produces no iso file passes verify-images unnoticed",
                "[deploy.formats.iso] status 'done' is not one of ['shipping', 'partial', 'design']",
                "[deploy.formats.iso] names target 'gone', which the Justfile does not define",
                "[deploy.formats.iso] recipe config/artifacts/no.toml does not exist",
                "config/artifacts/iso.toml is claimed by no format -- a recipe nothing builds from is configuration for nothing",
                "Justfile target 'iso' writes a deployable artifact and is in no [deploy.formats] entry",
                "[variants.entries.mios] ships 'zip', which [deploy.formats] does not define",
            ]
        );
    }

    #[test]
    fn a_wrong_title_and_an_absent_ceiling_are_found() {
        let broken = TREE
            .replace("max_design_variants = 0\n", "")
            .replace("title = \"MiOS\"", "title = \"Mios\"");
        let tmp = tree(&broken, JUSTFILE);
        assert_eq!(
            variant_registry(tmp.path()).unwrap().findings,
            [
                "[variants.entries.mios] the base variant is titled 'Mios', expected 'MiOS'",
                "[variants] has no max_design_variants -- an absent ceiling lets a design doc stay the deliverable",
            ]
        );
        let tmp = tree(
            &TREE.replace("[variants.entries.mios]", "[variants.entries.mios-x]"),
            JUSTFILE,
        );
        assert_eq!(
            variant_registry(tmp.path()).unwrap().findings,
            ["[variants.entries.mios-x] title 'MiOS' does not follow MiOS-<Suffix>"]
        );
    }

    #[test]
    fn a_missing_justfile_or_shared_recipe_is_found() {
        let tmp = tree(TREE, JUSTFILE);
        std::fs::remove_file(tmp.path().join("Justfile")).unwrap();
        std::fs::remove_file(tmp.path().join("config/artifacts/bib.toml")).unwrap();
        assert_eq!(
            deploy_formats(tmp.path()).unwrap().findings,
            [
                "Justfile is missing -- no format can be built",
                "[deploy.formats.iso] names target 'iso', which the Justfile does not define",
                "[deploy.formats].shared_recipe config/artifacts/bib.toml does not exist",
            ]
        );
    }

    #[test]
    fn a_control_character_does_not_hide_a_producing_target() {
        let tmp = tree(TREE, &format!("{JUSTFILE}new:\n\tmkdir\x1c-p build/x\n"));
        assert_eq!(
            deploy_formats(tmp.path()).unwrap().findings,
            ["Justfile target 'new' writes a deployable artifact and is in no [deploy.formats] entry"]
        );
    }

    #[test]
    fn an_empty_or_unreadable_registry_is_not_clean() {
        let tmp = tree("", JUSTFILE);
        assert_eq!(variant_registry(tmp.path()).unwrap().findings.len(), 1);
        assert_eq!(deploy_formats(tmp.path()).unwrap().findings.len(), 1);
        let tmp = tempfile::tempdir().unwrap();
        assert!(variant_registry(tmp.path()).is_err());
        assert!(deploy_formats(tmp.path()).is_err());
    }
}
