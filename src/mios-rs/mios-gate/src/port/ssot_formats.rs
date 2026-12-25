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
    use super::super::support::{Ctx, SSOT};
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

    type Edit<'a> = (&'a str, &'a str);

    /// The findings, the reason it could not run or the clean summary, over the consistent tree
    /// with `edits` made to its mios.toml. An edited path stands for that file: it gets the new
    /// text, or goes when there is none.
    fn outcome(check: usize, edits: &[Edit]) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut files = BTreeMap::from([
            (SSOT, TREE.to_owned()),
            ("Justfile", JUSTFILE.to_owned()),
            ("manual.md", "m".to_owned()),
            ("config/artifacts/bib.toml", "b".to_owned()),
            ("config/artifacts/iso.toml", "i".to_owned()),
        ]);
        for (from, to) in edits {
            if let Some(body) = files.get_mut(from) {
                *body = (*to).to_owned();
            } else {
                let ssot = &files[SSOT];
                assert!(ssot.contains(from), "nothing to edit: {from}");
                let edited = ssot.replace(from, to);
                files.insert(SSOT, edited);
            }
        }
        for (file, body) in files.iter().filter(|(_, body)| !body.is_empty()) {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), body).unwrap();
        }
        let check = CHECKS[check].1(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        });
        let lines = match check.cannot_run {
            Some(why) => vec![format!("cannot run: {why}")],
            None if check.findings.is_empty() => vec![format!("clean: {}", check.summary)],
            None => check.findings,
        };
        let root = root.to_string_lossy();
        lines.iter().map(|l| l.replace(&*root, "ROOT")).collect()
    }

    #[test]
    fn each_registry_names_only_what_exists() {
        let second = r#"[variants.entries.Mios_x]
title = "MiOS-DEV"
config = ["nosuch"]
edition = "gone"
archetype = "lost"
artifacts = ["zip"]
doc = "no.md"
status = "design"
[editions.unsold]
[deploy.formats]
"#;
        let unproduced = format!("{JUSTFILE}new:\n\tmkdir\x1c-p build/x\n");
        let orchestrating = format!("{JUSTFILE}all:\n    mkdir -p build/logs\n");
        let no_file: &[&str] =
            &["cannot run: ROOT/usr/share/mios/mios.toml: No such file or directory (os error 2)"];
        let variants: &[&str] = &["clean: 1 variant(s); 1 shipping, 0 partial, 0 design"];
        let formats: &[&str] =
            &["clean: 1 format(s), 1 shipping; every target and recipe resolves"];
        // With the line before it, each status line can be edited alone.
        let (doc, last) = (
            "doc = \"manual.md\"\nstatus = \"shipping\"\n",
            "artifacts = [\"*.iso\"]\nstatus = \"shipping\"\n",
        );
        let rows: [(&str, usize, &[Edit], &[&str]); 22] = [
            ("consistent variants", 0, &[], variants),
            ("a variant naming what does not exist", 0, &[("doc = \"manual.md\"\n", ""), ("[deploy.formats]\n", second)], &[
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
            ]),
            ("a wrong base title and no ceiling", 0, &[("max_design_variants = 0\n", ""), ("title = \"MiOS\"", "title = \"Mios\"")], &[
                "[variants.entries.mios] the base variant is titled 'Mios', expected 'MiOS'",
                "[variants] has no max_design_variants -- an absent ceiling lets a design doc stay the deliverable",
            ]),
            ("a title without its suffix", 0, &[("[variants.entries.mios]", "[variants.entries.mios-x]")], &[
                "[variants.entries.mios-x] title 'MiOS' does not follow MiOS-<Suffix>",
            ]),
            ("a variant of unknown status", 0, &[(doc, "doc = \"manual.md\"\nstatus = \"done\"\n")], &[
                "[variants.entries.mios] status 'done' is not one of ['shipping', 'partial', 'design']",
            ]),
            ("a variant without status", 0, &[(doc, "doc = \"manual.md\"\n")], &[
                "[variants.entries.mios] is missing status",
                "[variants.entries.mios] status None is not one of ['shipping', 'partial', 'design']",
            ]),
            ("no variants", 0, &[("[variants.entries.mios]", "[other]")], &[
                "[variants.entries] is empty -- a registry with no entries passes every check it has and states nothing",
            ]),
            ("a variant that is no table", 0, &[("[variants.naming]\n", "entries.x = 1\n[variants.naming]\n")], &[
                "cannot run: [variants.entries.x] is not a table",
            ]),
            ("a variant config that is no list", 0, &[("config = [\"blade\"]", "config = \"blade\"")], &[
                "cannot run: [variants.entries.mios] config is not a list",
            ]),
            ("no mios.toml for the variants", 0, &[(SSOT, "")], no_file),
            ("consistent formats", 1, &[], formats),
            ("a format nothing builds and a build nothing declares", 1, &[
                ("target = \"iso\"", "target = \"gone\""),
                ("artifacts/iso.toml", "artifacts/no.toml"),
                (last, "artifacts = []\nstatus = \"done\"\n"),
                ("artifacts = [\"iso\"]", "artifacts = [\"zip\"]"),
                ("gui = \"g\"\n", ""),
            ], &[
                "[deploy.formats.iso] is missing gui",
                "[deploy.formats.iso] declares no artifacts globs, so a build that produces no iso file passes verify-images unnoticed",
                "[deploy.formats.iso] status 'done' is not one of ['shipping', 'partial', 'design']",
                "[deploy.formats.iso] names target 'gone', which the Justfile does not define",
                "[deploy.formats.iso] recipe config/artifacts/no.toml does not exist",
                "config/artifacts/iso.toml is claimed by no format -- a recipe nothing builds from is configuration for nothing",
                "Justfile target 'iso' writes a deployable artifact and is in no [deploy.formats] entry",
                "[variants.entries.mios] ships 'zip', which [deploy.formats] does not define",
            ]),
            ("no Justfile and no shared recipe", 1, &[("Justfile", ""), ("config/artifacts/bib.toml", "")], &[
                "Justfile is missing -- no format can be built",
                "[deploy.formats.iso] names target 'iso', which the Justfile does not define",
                "[deploy.formats].shared_recipe config/artifacts/bib.toml does not exist",
            ]),
            ("a control character before a producing target", 1, &[("Justfile", &unproduced)], &[
                "Justfile target 'new' writes a deployable artifact and is in no [deploy.formats] entry",
            ]),
            ("an orchestrating target", 1, &[("Justfile", &orchestrating)], formats),
            ("a registry format writes no file", 1, &[("medium = \"disk\"", "medium = \"container registry\""), ("[\"*.iso\"]", "[]")], formats),
            ("no recipe directory", 1, &[("config/artifacts/iso.toml", ""), ("config/artifacts/bib.toml", "")], &[
                "[deploy.formats.iso] recipe config/artifacts/iso.toml does not exist",
                "[deploy.formats].shared_recipe config/artifacts/bib.toml does not exist",
            ]),
            ("no format", 1, &[("[deploy.formats.iso]", "[other]")], &[
                "[deploy.formats] is empty -- a matrix with no entries supports nothing and passes every check it has",
            ]),
            ("an empty mios.toml for the variants", 0, &[(SSOT, "#")], &[
                "[variants.entries] is empty -- a registry with no entries passes every check it has and states nothing",
            ]),
            ("an empty mios.toml for the formats", 1, &[(SSOT, "#")], &[
                "[deploy.formats] is empty -- a matrix with no entries supports nothing and passes every check it has",
            ]),
            ("a recipe that is no path", 1, &[("recipe = \"config/artifacts/iso.toml\"", "recipe = 1")], &[
                "cannot run: [deploy.formats.iso] recipe is not a string",
            ]),
            ("no mios.toml for the formats", 1, &[(SSOT, "")], no_file),
        ];
        let mut wrong = Vec::new();
        for (name, check, edits, want) in rows {
            let got = outcome(check, edits);
            if got != want {
                wrong.push(format!("{name}: got {got:#?}, want {want:#?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn the_shipped_registries_are_clean_and_span_the_deployments() {
        let ctx = Ctx {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."),
            args: Vec::new(),
        };
        let mut wrong = Vec::new();
        for (name, check) in CHECKS {
            let check = check(&ctx);
            if !check.findings.is_empty() || check.cannot_run.is_some() {
                wrong.push(format!("{name}: {check:?}"));
            }
        }
        let data = ssot(&ctx.root).unwrap();
        let entries = table(&data, "variants.entries").unwrap();
        // A suffix names what the variant is for.
        for key in entries.keys() {
            let suffix = key.rsplit('-').next().unwrap_or(key).to_lowercase();
            for size in ["mini", "small", "tiny", "lite", "big"] {
                if suffix.contains(size) {
                    wrong.push(format!("{key} names a size, not a job"));
                }
            }
        }
        let (design, ceiling) = (
            with_status(&entries, "design").len(),
            &data["variants"]["max_design_variants"],
        );
        if ceiling.as_integer() != Some(design as i64) {
            wrong.push(format!(
                "max_design_variants is {ceiling} with {design} in design"
            ));
        }
        let formats = formats(&data).unwrap();
        let of = |key: &str| {
            let words = formats.values().filter_map(|f| f[key].as_str());
            words.collect::<Vec<_>>().join(" ").to_lowercase()
        };
        for medium in ["disk", "virtual machine", "usb", "wsl"] {
            if !of("medium").contains(medium) {
                wrong.push(format!("no format is for {medium}"));
            }
        }
        // The image ships enabled WSL units.
        let wsl = formats.get("wsl2").and_then(|f| f["gui"].as_str());
        if !wsl.is_some_and(|gui| gui.to_lowercase().contains("wslg")) {
            wrong.push(format!("the wsl2 format has the gui {wsl:?}"));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
